//! Port of `ModelsDev.normalize` and friends in `packages/core/src/models-dev.ts` for the
//! bundled catalog: only the fields the TS decoders read are decoded, a model that fails to
//! decode is skipped, each model routes through its first eligible API (or
//! `recommended_api`), the provider package/baseURL are the mode of its packaged models,
//! service tiers become speeds in the speeds view, and dated prices/promotions resolve
//! against today's UTC day. The plugin `snapshots()` filter (deprecated models, Bedrock
//! profile-only ids, non-text chat models) is applied on the way out.

use std::collections::HashSet;
use std::io::Read;
use std::sync::OnceLock;

use base64::Engine as _;
use flate2::read::GzDecoder;
use indexmap::IndexMap;
use opencode_api_types::{
    ConfigModelReasoning, ModelCapabilities, ModelCompatibility, ModelCost, ModelCostCache, ModelCostTier, ModelInfo,
    ModelInfoExperimental, ModelInfoLimit, ModelInfoStatus, ModelInfoTime, ModelMaxTokensField, ModelMediaInput,
    ModelPromotion, ModelSpeed, ProviderInfo, ProviderInfoActivation, ProviderSettings, ToolFreeformFormat,
};

use super::aisdk_native::{SAP_AI_CORE_PACKAGES, native as aisdk_native};
use super::package_name;
use super::provider_packages::is_builtin_package;
use super::variant::{self, Ctx as VariantCtx};

const BUNDLED_SNAPSHOT: &str = include_str!("assets/models-dev-snapshot.b64");

const TYPES: [&str; 7] = ["chat", "decision", "image", "video", "realtime", "embedding", "transcription"];

const OPENAI_SUBSCRIPTIONS: [&str; 2] = ["openai-codex", "openai-chatgpt"];

const INTERACTIONS_IMAGE_PACKAGES: [&str; 2] =
    ["@opencode/ai/providers/google/interactions-images", "@opencode/ai/providers/google-vertex/interactions-images"];

const COMPATIBLE: [&str; 2] =
    ["@opencode/ai/providers/openai-compatible", "@opencode/ai/providers/anthropic-compatible"];

/// Bundled catalog providers whose snapshot aliases are replaced by canonical providers.
const FILTERED_PROVIDERS: [&str; 2] = ["azure-cognitive-services", "google-vertex-anthropic"];

const BEDROCK_PROFILE_ONLY_IDS: [&str; 19] = [
    "amazon.nova-2-lite-v1:0",
    "anthropic.claude-fable-5",
    "anthropic.claude-fable-5-1",
    "anthropic.claude-haiku-4-5-20251001-v1:0",
    "anthropic.claude-haiku-5-5",
    "anthropic.claude-opus-4-1-20250805-v1:0",
    "anthropic.claude-opus-4-5-20251101-v1:0",
    "anthropic.claude-opus-4-7",
    "anthropic.claude-opus-4-8",
    "anthropic.claude-opus-5",
    "anthropic.claude-sonnet-4-5-20250929-v1:0",
    "anthropic.claude-sonnet-5",
    "anthropic.claude-sonnet-5-5",
    "deepseek.r1-v1:0",
    "meta.llama4-maverick-17b-instruct-v1:0",
    "meta.llama4-scout-17b-instruct-v1:0",
    "mistral.pixtral-large-2502-v1:0",
    "writer.palmyra-x4-v1:0",
    "writer.palmyra-x5-v1:0",
];

#[derive(Clone)]
struct SourceApi {
    base_url: Option<String>,
    aisdk: Option<String>,
    opencodeai: Option<String>,
    freeform: Option<Vec<ToolFreeformFormat>>,
    effort_updates: Option<bool>,
    system_updates: Option<bool>,
    reasoning_field: Option<String>,
    max_tokens_field: Option<ModelMaxTokensField>,
    media_input: Option<ModelMediaInput>,
}

#[derive(Clone, Default)]
struct SourceMode {
    service_tier: Option<String>,
    cost: Option<serde_json::Value>,
    body: Option<IndexMap<String, serde_json::Value>>,
    headers: Option<IndexMap<String, String>>,
}

#[derive(Clone)]
struct SourceModel {
    id: String,
    r#type: String,
    name: String,
    family: Option<String>,
    release_date: String,
    status: Option<String>,
    modalities_input: Vec<String>,
    modalities_output: Vec<String>,
    tools_supported: bool,
    reasoning: ConfigModelReasoning,
    temperature: Option<bool>,
    service_tiers: Vec<String>,
    limit_context: Option<i64>,
    limit_input: Option<i64>,
    limit_output: Option<i64>,
    cost: Option<serde_json::Value>,
    api: IndexMap<String, serde_json::Value>,
    recommended_api: Option<String>,
    modes: IndexMap<String, serde_json::Value>,
}

#[derive(Clone)]
struct Route {
    protocol: String,
    package: Option<String>,
    freeform: Option<Vec<ToolFreeformFormat>>,
    base_url: Option<String>,
    compatibility: Option<ModelCompatibility>,
}

#[derive(Clone)]
struct Snapshot {
    info: ProviderInfo,
    models: Vec<ModelInfo>,
    speeds: Option<Vec<ModelInfo>>,
    voices: Vec<VoiceEntry>,
    environment: Vec<String>,
    #[allow(dead_code)]
    subscriptions: Option<IndexMap<String, Vec<String>>>,
}

/// The normalized catalog, decoded once per process (mirrors the TS bundled cache).
pub(super) type CatalogView = std::sync::Arc<Vec<(ProviderInfo, Vec<ModelInfo>, Vec<String>)>>;

pub(super) fn snapshots(speeds: bool, promotions: bool) -> CatalogView {
    static VIEW_CACHE: OnceLock<std::sync::Mutex<std::collections::HashMap<(bool, bool), CatalogView>>> =
        OnceLock::new();
    let cache = VIEW_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&(speeds, promotions))
    {
        return hit.clone();
    }
    let all = all_snapshots();
    let mut out = Vec::new();
    for snapshot in all {
        if FILTERED_PROVIDERS.contains(&snapshot.info.id.as_str()) {
            continue;
        }
        let listed = if speeds {
            snapshot.speeds.clone().unwrap_or_else(|| snapshot.models.clone())
        } else {
            snapshot.models.clone()
        };
        let models: Vec<ModelInfo> = listed
            .into_iter()
            .filter(|model| {
                model.status != ModelInfoStatus::Deprecated
                    && (model.r#type.as_deref().unwrap_or("chat") != "chat" || super::supports_text_pub(model))
                    && !(snapshot.info.id.as_str() == "amazon-bedrock"
                        && BEDROCK_PROFILE_ONLY_IDS.contains(&model.model_id.as_str()))
            })
            .map(|mut model| {
                if !promotions && model.experimental.as_ref().is_some_and(|e| e.promotion.is_some()) {
                    let experimental = model.experimental.take();
                    if let Some(mut experimental) = experimental {
                        experimental.promotion = None;
                        if experimental.speed.is_some() {
                            model.experimental = Some(experimental);
                        }
                    }
                }
                model
            })
            .collect();
        out.push((snapshot.info.clone(), models, snapshot.environment.clone()));
    }
    let out = std::sync::Arc::new(out);
    if let Ok(mut guard) = cache.lock() {
        guard.insert((speeds, promotions), out.clone());
    }
    out
}

/// Decode the bundled catalog off the request path so the first provider/model read
/// does not pay the full normalization cost inline.
pub(super) fn warm_up() {
    let _ = all_snapshots();
    let _ = snapshots(false, false);
}

fn all_snapshots() -> &'static [Snapshot] {
    static CACHE: OnceLock<Vec<Snapshot>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let catalog = load_catalog();
        normalize(&catalog, &utc_day())
    })
}

/// `OPENCODE_MODELS_PATH` is the custom catalog file (`populate` reads it and skips the
/// KV/bundled sources); anything unreadable or undecodable falls back to the bundled
/// snapshot, like the TS `orElseSucceed` around the file read.
fn load_catalog() -> serde_json::Value {
    if let Ok(path) = std::env::var("OPENCODE_MODELS_PATH")
        && !path.is_empty()
        && let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(catalog) = serde_json::from_str::<serde_json::Value>(&text)
    {
        return catalog;
    }
    decode_bundled().unwrap_or(serde_json::Value::Object(serde_json::Map::new()))
}

fn decode_bundled() -> Option<serde_json::Value> {
    let compressed = base64::engine::general_purpose::STANDARD.decode(BUNDLED_SNAPSHOT.trim()).ok()?;
    let mut decoder = GzDecoder::new(&compressed[..]);
    let mut text = String::new();
    decoder.read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

fn utc_day() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn next_day(day: &str) -> Option<String> {
    let (year, month, day_of_month) = parse_day(day)?;
    let days = days_from_civil(year, month, day_of_month) + 1;
    let (year, month, day_of_month) = civil_from_days(days);
    Some(format!("{year:04}-{month:02}-{day_of_month:02}"))
}

fn parse_day(day: &str) -> Option<(i64, i64, i64)> {
    let bytes = day.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = day[..4].parse().ok()?;
    let month: i64 = day[5..7].parse().ok()?;
    let day: i64 = day[8..10].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((year, month, day))
}

fn released_millis(date: &str) -> f64 {
    let Some((year, month, day)) = parse_day_prefix(date) else { return 0.0 };
    let mut millis = days_from_civil(year, month, day) as f64 * 86_400_000.0;
    if date.len() > 10
        && date.as_bytes().get(10) == Some(&b'T')
        && let Ok(extra) = parse_time_of_day(&date[11..])
    {
        millis += extra as f64;
    }
    millis
}

fn parse_day_prefix(date: &str) -> Option<(i64, i64, i64)> {
    if date.len() < 10 {
        return None;
    }
    parse_day(&date[..10])
}

fn parse_time_of_day(time: &str) -> Result<i64, ()> {
    let mut parts = time.split(':');
    let hour: i64 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    let minute: i64 = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    let mut millis = (hour * 3600 + minute * 60) * 1000;
    if let Some(seconds) = parts.next() {
        let second_text = seconds.split(['.', 'Z', '+', '-']).next().unwrap_or(seconds);
        let second: i64 = second_text.parse().map_err(|_| ())?;
        millis += second * 1000;
        if seconds.contains('.') {
            let fraction = seconds.split('.').nth(1).unwrap_or("");
            let digits: String = fraction.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                let padded = format!("{digits:0<3}");
                let amount: i64 = padded[..3.min(padded.len())].parse().map_err(|_| ())?;
                millis += amount;
            }
        }
    }
    Ok(millis)
}

fn is_v1(catalog: &serde_json::Value) -> bool {
    let Some(providers) = catalog.as_object() else { return false };
    providers.values().any(|provider| provider.get("npm").and_then(serde_json::Value::as_str).is_some())
}

fn normalize(catalog: &serde_json::Value, today: &str) -> Vec<Snapshot> {
    let catalog = if is_v1(catalog) { to_v2(catalog) } else { catalog.clone() };
    let Some(providers) = catalog.as_object() else { return Vec::new() };
    let subscriptions = subscription_lists(&catalog);
    let mut out = Vec::new();
    for value in providers.values() {
        if let Some(snapshot) = normalize_provider(value, today, &subscriptions) {
            out.push(snapshot);
        }
    }
    out
}

fn subscription_lists(catalog: &serde_json::Value) -> IndexMap<String, Vec<String>> {
    let mut out = IndexMap::new();
    for id in OPENAI_SUBSCRIPTIONS {
        let Some(list) = catalog.get(id) else { continue };
        let Some(models) = list.get("models").and_then(serde_json::Value::as_object) else { continue };
        let mut ids = Vec::new();
        for model in models.values() {
            let Some(model_id) = model.get("id").and_then(serde_json::Value::as_str) else { continue };
            ids.push(model_id.to_owned());
            if let Some(modes) = model
                .get("experimental")
                .and_then(|experimental| experimental.get("modes"))
                .and_then(serde_json::Value::as_object)
            {
                for mode in modes.keys() {
                    ids.push(format!("{model_id}-{mode}"));
                }
            }
        }
        out.insert(id.to_owned(), ids);
    }
    out
}

type DecodedProvider = (String, String, Vec<String>, IndexMap<String, serde_json::Value>);

fn decode_provider(value: &serde_json::Value) -> Option<DecodedProvider> {
    let object = value.as_object()?;
    let id = object.get("id")?.as_str()?.to_owned();
    let name = object.get("name")?.as_str()?.to_owned();
    let env = string_array(object.get("env"));
    let models: IndexMap<String, serde_json::Value> =
        object.get("models")?.as_object()?.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
    // TS decodes `env` as a required array of strings; a provider without one is skipped.
    object.get("env").and_then(serde_json::Value::as_array)?;
    Some((id, name, env, models))
}

fn normalize_provider(
    value: &serde_json::Value,
    today: &str,
    subscriptions: &IndexMap<String, Vec<String>>,
) -> Option<Snapshot> {
    let (id, name, env, models) = decode_provider(value)?;
    if OPENAI_SUBSCRIPTIONS.contains(&id.as_str()) {
        return None;
    }
    let prefer = id != "google-vertex";
    let mut sources: Vec<(SourceModel, Route)> = Vec::new();
    let mut voices: Vec<VoiceEntry> = Vec::new();
    for model_value in models.values() {
        let Some(model) = decode_source_model(model_value) else { continue };
        // TS `normalize`: realtime models that speak audio and support tools
        // become voice entries keyed by their first catalog API.
        if model.r#type == "realtime"
            && model.modalities_output.iter().any(|output| output.starts_with("audio"))
            && model.tools_supported
            && model.status.as_deref() != Some("deprecated")
            && let Some(api) = model.api.keys().next()
        {
            voices.push(VoiceEntry {
                id: model.id.clone(),
                name: model.name.clone(),
                api: api.clone(),
                release_date: model.release_date.clone(),
            });
        }
        let Some(route) = route_model(&model, &id, prefer) else { continue };
        sources.push((model, route));
    }
    if sources.is_empty() {
        return None;
    }
    let packaged: Vec<&Route> =
        sources.iter().map(|(_, route)| route).filter(|route| route.package.is_some()).collect();
    let package_name = most_common(packaged.iter().filter_map(|route| route.package.clone()))?;
    let urls: Vec<Option<String>> = packaged.iter().map(|route| route.base_url.clone()).collect();
    let base_url = if urls.iter().all(|url| url.is_some()) { most_common(urls.into_iter().flatten()) } else { None };
    let mut settings: Option<ProviderSettings> = None;
    if let Some(base_url) = &base_url {
        let mut value = ProviderSettings::default();
        value.extra.insert("baseURL".into(), serde_json::json!(base_url));
        settings = Some(value);
    }
    let info = ProviderInfo {
        id: id.clone().into(),
        canonical: None,
        integration_id: Some(id.clone().into()),
        name,
        activation: ProviderInfoActivation::Auto,
        package: package_name.clone(),
        compatibility: None,
        settings,
        headers: None,
        body: None,
        experimental: None,
    };
    let ids: HashSet<String> = sources.iter().map(|(model, _)| model.id.clone()).collect();
    let models = build_models(&id, &package_name, base_url.as_deref(), &sources, &ids, today, false);
    // The speeds view only differs when a model carries service tiers or speed modes;
    // building it for every provider doubles the normalization cost for no output.
    let has_speeds = sources
        .iter()
        .any(|(source, _)| !source.service_tiers.is_empty() || source.modes.keys().any(|mode| is_tier_name(mode)));
    let speeds = if has_speeds {
        let speeds_models = build_models(&id, &package_name, base_url.as_deref(), &sources, &ids, today, true);
        if speeds_models.iter().any(|model| model.experimental.as_ref().is_some_and(|e| e.speed.is_some())) {
            Some(speeds_models)
        } else {
            None
        }
    } else {
        None
    };
    let subscriptions_field =
        if id == "openai" && !subscriptions.is_empty() { Some(subscriptions.clone()) } else { None };
    Some(Snapshot { info, models, speeds, voices, environment: env, subscriptions: subscriptions_field })
}

fn build_models(
    provider_id: &str,
    package_name: &str,
    base_url: Option<&str>,
    sources: &[(SourceModel, Route)],
    ids: &HashSet<String>,
    today: &str,
    speeds: bool,
) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    for (source, route) in sources {
        let base_cost = catalog_cost(source.cost.as_ref());
        let promotion = if speeds { None } else { base_promotion(source, &base_cost, today) };
        let mut base = ModelInfo {
            id: source.id.clone(),
            model_id: source.id.clone(),
            provider_id: provider_id.into(),
            canonical: None,
            r#type: Some(source.r#type.clone()),
            family: source.family.clone(),
            name: source.name.clone(),
            compatibility: route.compatibility.clone(),
            package: None,
            settings: None,
            headers: None,
            body: None,
            capabilities: capabilities_of(source, route),
            variants: Vec::new(),
            experimental: experimental_of(None, promotion),
            time: ModelInfoTime { released: released_millis(&source.release_date) },
            cost: base_cost.clone(),
            status: status_of(source.status.as_deref()),
            enabled: true,
            limit: ModelInfoLimit {
                context: source.limit_context.unwrap_or(0),
                input: source.limit_input,
                output: source.limit_output.unwrap_or(0),
            },
        };
        apply_model_settings(&mut base, provider_id, package_name, base_url, route, None);
        let Some(package) = &route.package else {
            out.push(base);
            continue;
        };
        let variants = variant::resolve(
            &VariantCtx { model_id: &source.id, provider_id, package, output_limit: base.limit.output },
            &variant::supports(&source.reasoning),
        );
        base.package = route.package.clone().filter(|item| item != package_name);
        base.variants = variants.clone();
        out.push(base);

        let tiers: Vec<String> = if speeds && !package.starts_with("aisdk:") {
            let mut tiers = source.service_tiers.clone();
            tiers.sort_by_key(|tier| tier_rank(tier));
            tiers
        } else {
            Vec::new()
        };
        for tier in &tiers {
            let mut found_mode: Option<SourceMode> = None;
            let mut found_key: Option<String> = None;
            for (key, value) in &source.modes {
                let options = decode_source_mode(value);
                let effective = options.service_tier.clone().unwrap_or_else(|| key.clone());
                if effective == *tier {
                    found_key = Some(key.clone());
                    found_mode = Some(options);
                    break;
                }
            }
            let name = match found_key {
                Some(key) => key,
                None => {
                    if tier == "priority" && !tiers.iter().any(|item| item == "fast") {
                        "fast".to_owned()
                    } else {
                        tier.clone()
                    }
                }
            };
            let speed_id = format!("{}-{name}", source.id);
            if ids.contains(&speed_id) {
                continue;
            }
            let priced = mode_cost(source, &base_cost, tier, found_mode.as_ref(), today);
            let speed = ModelSpeed { base: source.id.clone(), id: name.clone(), faster: !is_slower(tier) };
            let mut model = derived_model(
                source,
                route,
                provider_id,
                package_name,
                base_url,
                &speed_id,
                Some(format!("{} {}", source.name, capitalize(&name))),
                priced.cost.clone(),
                Some(speed),
                priced.promotion.clone(),
                None,
            );
            model.variants = variants.clone();
            apply_request(&mut model, &tier_request(&route.protocol, tier));
            out.push(model);
        }
        for (mode_name, mode_value) in &source.modes {
            let mode = decode_source_mode(mode_value);
            let effective_tier = mode.service_tier.clone().unwrap_or_else(|| mode_name.clone());
            if tiers.contains(&effective_tier) {
                continue;
            }
            let mode_id = format!("{}-{mode_name}", source.id);
            let priced = mode_cost(source, &base_cost, mode_name, Some(&mode), today);
            // TS `speed()` only marks `experimental.speed` in the speeds view; in the
            // base view tier modes are plain models.
            let (name, speed) = if is_tier_name(mode_name) {
                // TS names a speed "{model} {Tier}" with the tier capitalized, in both views.
                let titled = format!("{} {}", source.name, capitalize(mode_name));
                let speed = if speeds {
                    Some(ModelSpeed { base: source.id.clone(), id: mode_name.clone(), faster: !is_slower(mode_name) })
                } else {
                    None
                };
                (titled, speed)
            } else {
                (format!("{} {}", source.name, capitalize(mode_name)), None)
            };
            let mut model = derived_model(
                source,
                route,
                provider_id,
                package_name,
                base_url,
                &mode_id,
                Some(name),
                priced.cost.clone(),
                speed,
                priced.promotion.clone(),
                None,
            );
            model.variants = variants.clone();
            if mode.body.is_some() || mode.headers.is_some() {
                let request = TierRequest { settings: None, headers: mode.headers.clone(), body: mode.body.clone() };
                apply_request(&mut model, &request);
            }
            out.push(model);
        }
    }
    out
}

fn is_tier_name(value: &str) -> bool {
    matches!(value, "standby" | "flex" | "priority" | "fast" | "ultrafast")
}

fn is_slower(tier: &str) -> bool {
    matches!(tier, "standby" | "flex")
}

fn tier_rank(tier: &str) -> usize {
    match tier {
        "standby" => 0,
        "flex" => 1,
        "priority" => 2,
        "fast" => 3,
        "ultrafast" => 4,
        _ => 5,
    }
}

fn capitalize(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn experimental_of(speed: Option<ModelSpeed>, promotion: Option<ModelPromotion>) -> Option<ModelInfoExperimental> {
    if speed.is_none() && promotion.is_none() {
        return None;
    }
    Some(ModelInfoExperimental { speed, promotion })
}

fn status_of(status: Option<&str>) -> ModelInfoStatus {
    match status {
        Some("alpha") => ModelInfoStatus::Alpha,
        Some("beta") => ModelInfoStatus::Beta,
        Some("deprecated") => ModelInfoStatus::Deprecated,
        _ => ModelInfoStatus::Active,
    }
}

fn capabilities_of(source: &SourceModel, route: &Route) -> ModelCapabilities {
    ModelCapabilities {
        tools: source.tools_supported,
        freeform: route.freeform.clone(),
        input: modalities(&source.modalities_input),
        output: modalities(&source.modalities_output),
        temperature: source.temperature,
    }
}

fn apply_model_settings(
    model: &mut ModelInfo,
    _provider_id: &str,
    _package_name: &str,
    _base_url: Option<&str>,
    route: &Route,
    request_settings: Option<&IndexMap<String, serde_json::Value>>,
) {
    let mut settings = opencode_api_types::ModelSettings::default();
    let mut has = false;
    if let Some(url) = &route.base_url
        && Some(url.as_str()) != _base_url
    {
        settings.extra.insert("baseURL".into(), serde_json::json!(url));
        has = true;
    }
    if let Some(package) = &route.package
        && COMPATIBLE.contains(&package.as_str())
    {
        settings.extra.insert("provider".into(), serde_json::json!(_provider_id));
        has = true;
    }
    if let Some(request_settings) = request_settings {
        for (key, value) in request_settings {
            settings.extra.insert(key.clone(), value.clone());
            has = true;
        }
    }
    model.settings = if has { Some(settings) } else { None };
}

#[allow(clippy::too_many_arguments)]
fn derived_model(
    source: &SourceModel,
    route: &Route,
    provider_id: &str,
    package_name: &str,
    base_url: Option<&str>,
    id: &str,
    name: Option<String>,
    cost: Vec<ModelCost>,
    speed: Option<ModelSpeed>,
    promotion: Option<ModelPromotion>,
    request_settings: Option<&IndexMap<String, serde_json::Value>>,
) -> ModelInfo {
    let mut model = ModelInfo {
        id: id.to_owned(),
        model_id: source.id.clone(),
        provider_id: provider_id.into(),
        canonical: None,
        r#type: Some(source.r#type.clone()),
        family: source.family.clone(),
        name: name.unwrap_or_else(|| source.name.clone()),
        compatibility: route.compatibility.clone(),
        package: route.package.clone().filter(|package| package != package_name),
        settings: None,
        headers: None,
        body: None,
        capabilities: capabilities_of(source, route),
        variants: Vec::new(),
        experimental: experimental_of(speed, promotion),
        time: ModelInfoTime { released: released_millis(&source.release_date) },
        cost,
        status: status_of(source.status.as_deref()),
        enabled: true,
        limit: ModelInfoLimit {
            context: source.limit_context.unwrap_or(0),
            input: source.limit_input,
            output: source.limit_output.unwrap_or(0),
        },
    };
    apply_model_settings(&mut model, provider_id, package_name, base_url, route, request_settings);
    model
}

#[derive(Clone)]
struct TierRequest {
    settings: Option<IndexMap<String, serde_json::Value>>,
    headers: Option<IndexMap<String, String>>,
    body: Option<IndexMap<String, serde_json::Value>>,
}

fn tier_request(protocol: &str, tier: &str) -> TierRequest {
    if protocol == "messages" && tier == "fast" {
        let mut settings = IndexMap::new();
        settings.insert("speed".into(), serde_json::json!("fast"));
        return TierRequest { settings: Some(settings), headers: None, body: None };
    }
    if protocol == "converse" && tier != "priority" && tier != "flex" {
        let mut body = IndexMap::new();
        body.insert("additionalModelRequestFields".into(), serde_json::json!({"service_tier": tier}));
        return TierRequest { settings: None, headers: None, body: Some(body) };
    }
    let mut settings = IndexMap::new();
    settings.insert("serviceTier".into(), serde_json::json!(tier));
    TierRequest { settings: Some(settings), headers: None, body: None }
}

fn apply_request(model: &mut ModelInfo, request: &TierRequest) {
    if let Some(settings) = &request.settings {
        let mut current = model.settings.clone().unwrap_or_default();
        for (key, value) in settings {
            current.extra.insert(key.clone(), value.clone());
        }
        model.settings = Some(current);
    }
    if let Some(headers) = &request.headers {
        model.headers = Some(headers.clone());
    }
    if let Some(body) = &request.body {
        model.body = Some(body.clone());
    }
}

fn decode_source_model(value: &serde_json::Value) -> Option<SourceModel> {
    let object = value.as_object()?;
    let id = object.get("id")?.as_str()?.to_owned();
    let r#type = object.get("type")?.as_str()?.to_owned();
    let name = object.get("name")?.as_str()?.to_owned();
    let release_date = object.get("release_date")?.as_str()?.to_owned();
    let modalities = object.get("modalities")?.as_object()?;
    let modalities_input = string_array(modalities.get("input"));
    if modalities.get("input").and_then(serde_json::Value::as_array).is_none()
        || modalities.get("output").and_then(serde_json::Value::as_array).is_none()
    {
        return None;
    }
    let modalities_output = string_array(modalities.get("output"));
    let capabilities = object.get("capabilities")?.as_object()?;
    let tools_supported =
        capabilities.get("tools").and_then(|tools| tools.get("supported")).and_then(serde_json::Value::as_bool)?;
    let reasoning = decode_reasoning(capabilities.get("reasoning"))?;
    let temperature = capabilities.get("temperature").and_then(serde_json::Value::as_bool);
    let service_tiers = string_array(capabilities.get("service_tier"));
    let limit = object.get("limit").and_then(serde_json::Value::as_object);
    let limit_context = limit.and_then(|limit| limit.get("context")).and_then(json_as_i64);
    let limit_input = limit.and_then(|limit| limit.get("input")).and_then(json_as_i64);
    let limit_output = limit.and_then(|limit| limit.get("output")).and_then(json_as_i64);
    let api: IndexMap<String, serde_json::Value> =
        object.get("api")?.as_object()?.iter().map(|(key, value)| (key.clone(), value.clone())).collect();
    let modes = object
        .get("experimental")
        .and_then(|experimental| experimental.get("modes"))
        .and_then(serde_json::Value::as_object)
        .map(|modes| modes.iter().map(|(key, value)| (key.clone(), value.clone())).collect())
        .unwrap_or_default();
    Some(SourceModel {
        id,
        r#type,
        name,
        family: object.get("family").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        release_date,
        status: object.get("status").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        modalities_input,
        modalities_output,
        tools_supported,
        reasoning,
        temperature,
        service_tiers,
        limit_context,
        limit_input,
        limit_output,
        cost: object.get("cost").cloned(),
        api,
        recommended_api: object.get("recommended_api").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        modes,
    })
}

fn json_as_i64(value: &serde_json::Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().map(|number| number as i64))
}

fn string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
        .unwrap_or_default()
}

fn decode_reasoning(value: Option<&serde_json::Value>) -> Option<ConfigModelReasoning> {
    let object = value?.as_object()?;
    let supported = object.get("supported")?.as_bool()?;
    if !supported {
        return Some(ConfigModelReasoning::False(opencode_api_types::ConfigModelReasoningFalse { supported }));
    }
    Some(ConfigModelReasoning::True(opencode_api_types::ConfigModelReasoningTrue {
        supported,
        toggle: object.get("toggle").and_then(serde_json::Value::as_bool),
        effort: object
            .get("effort")
            .and_then(serde_json::Value::as_array)
            .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect()),
        budget: object.get("budget").and_then(|budget| {
            let budget = budget.as_object()?;
            Some(opencode_api_types::ConfigModelReasoningTrueBudget {
                min: budget.get("min").and_then(serde_json::Value::as_i64),
                max: budget.get("max").and_then(serde_json::Value::as_i64),
            })
        }),
    }))
}

fn decode_source_api(value: &serde_json::Value) -> Option<SourceApi> {
    let object = value.as_object()?;
    let sdk = object.get("sdk").and_then(serde_json::Value::as_object);
    let capabilities = object.get("capabilities").and_then(serde_json::Value::as_object);
    let freeform = capabilities
        .and_then(|caps| caps.get("tools"))
        .and_then(|tools| tools.get("freeform"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().filter(|name| matches!(*name, "text" | "regex" | "lark")))
                .map(ToolFreeformFormat::from)
                .collect()
        });
    let compatibility = object.get("compatibility").and_then(serde_json::Value::as_object);
    Some(SourceApi {
        base_url: object.get("base_url").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        aisdk: sdk.and_then(|sdk| sdk.get("aisdk")).and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
        opencodeai: sdk
            .and_then(|sdk| sdk.get("opencodeai"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
        freeform,
        effort_updates: capabilities.and_then(|caps| caps.get("effort_updates")).and_then(serde_json::Value::as_bool),
        system_updates: capabilities.and_then(|caps| caps.get("system_updates")).and_then(serde_json::Value::as_bool),
        reasoning_field: compatibility
            .and_then(|compat| compat.get("reasoning_field"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned),
        max_tokens_field: compatibility
            .and_then(|compat| compat.get("max_tokens_field"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| matches!(*value, "max_completion_tokens" | "max_tokens"))
            .map(ModelMaxTokensField::from),
        media_input: compatibility
            .and_then(|compat| compat.get("media_input"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| matches!(*value, "assets" | "state" | "root"))
            .map(ModelMediaInput::from),
    })
}

fn catalog_compatibility(api: &SourceApi) -> Option<ModelCompatibility> {
    let mut compat = ModelCompatibility {
        reasoning_field: api.reasoning_field.clone(),
        max_tokens_field: api.max_tokens_field.clone(),
        media_input: api.media_input.clone(),
        ..Default::default()
    };
    if api.effort_updates == Some(true) {
        compat.supports_effort_updates = Some(true);
    }
    if api.system_updates == Some(true) {
        compat.supports_system_updates = Some(true);
    }
    let serialized = serde_json::to_value(&compat).ok()?;
    match serialized {
        serde_json::Value::Object(map) if map.is_empty() => None,
        _ => Some(compat),
    }
}

fn loadable_package(package: Option<&str>) -> Option<String> {
    let package = package?;
    let name = package_name(package);
    if !name.starts_with("@opencode/ai/") || is_builtin_package(&name) { Some(package.to_owned()) } else { None }
}

fn builds_own_url(package: &str) -> bool {
    matches!(
        package,
        "@opencode/ai/providers/amazon-bedrock"
            | "@opencode/ai/providers/azure/chat"
            | "@opencode/ai/providers/azure/images"
            | "@opencode/ai/providers/azure/messages"
            | "@opencode/ai/providers/azure/responses"
            | "@opencode/ai/providers/cloudflare-ai-gateway"
            | "@opencode/ai/providers/cloudflare-ai-gateway/decisions"
            | "@opencode/ai/providers/cloudflare-workers-ai"
            | "@opencode/ai/providers/cloudflare-workers-ai/decisions"
            | "@opencode/ai/providers/cloudflare-workers-ai/images"
            | "@opencode/ai/providers/google-vertex/gemini"
            | "@opencode/ai/providers/google-vertex/images"
            | "@opencode/ai/providers/google-vertex/interactions-images"
            | "@opencode/ai/providers/google-vertex/messages"
    ) || SAP_AI_CORE_PACKAGES.iter().any(|sap| package == format!("aisdk:{sap}"))
        || package == "aisdk:watsonx-ai-provider"
}

fn route_model(model: &SourceModel, provider_id: &str, recommended: bool) -> Option<Route> {
    if !TYPES.contains(&model.r#type.as_str()) {
        return None;
    }
    let mut apis: Vec<(String, SourceApi, Option<String>)> = Vec::new();
    for (protocol, entry) in &model.api {
        let Some(api) = decode_source_api(entry) else { continue };
        let loadable = loadable_package(api.opencodeai.as_deref());
        apis.push((protocol.clone(), api, loadable));
    }
    if model.r#type == "realtime" {
        let (protocol, api, _) = apis.into_iter().next()?;
        return Some(Route {
            protocol,
            package: None,
            freeform: None,
            base_url: api.base_url.filter(|url| !url.is_empty()),
            compatibility: None,
        });
    }
    if model.r#type == "transcription" {
        let (_, api, _) =
            apis.iter().find(|(protocol, api, _)| protocol == "transcriptions" && api.opencodeai.is_some())?;
        let package = api.opencodeai.clone()?;
        return Some(Route {
            protocol: "transcriptions".into(),
            package: Some(package),
            freeform: None,
            base_url: api.base_url.clone().filter(|url| !url.is_empty()),
            compatibility: None,
        });
    }
    let eligible = |entry: &SourceApi, opencodeai: &Option<String>| -> bool {
        if model.r#type == "chat" {
            opencodeai.is_some() || entry.aisdk.is_some()
        } else {
            opencodeai.as_deref().is_some_and(|package| {
                package.ends_with(&format!("/{}s", model.r#type))
                    || (model.r#type == "image" && INTERACTIONS_IMAGE_PACKAGES.contains(&package))
            })
        }
    };
    let preferred = if recommended {
        model.recommended_api.as_ref().and_then(|wanted| {
            apis.iter().find(|(protocol, api, loadable)| protocol == wanted && eligible(api, loadable))
        })
    } else {
        None
    };
    let chosen = preferred.or_else(|| apis.iter().find(|(_, api, loadable)| eligible(api, loadable)))?;
    let (protocol, api, opencodeai) = chosen;
    let package: String = match opencodeai {
        Some(package) => package.clone(),
        None => {
            let aisdk = api.aisdk.as_deref()?;
            let shape = match protocol.as_str() {
                "responses" => Some("responses"),
                "chat-completions" => Some("completions"),
                _ => None,
            };
            aisdk_native(aisdk, provider_id, Some(&model.id), shape).unwrap_or_else(|| format!("aisdk:{aisdk}"))
        }
    };
    let compatibility = catalog_compatibility(api);
    Some(Route {
        protocol: protocol.clone(),
        package: Some(package.clone()),
        freeform: api.freeform.clone(),
        base_url: if builds_own_url(&package) { None } else { api.base_url.clone().filter(|url| !url.is_empty()) },
        compatibility,
    })
}

fn price_of(entry: &serde_json::Value) -> f64 {
    entry.get("price").and_then(serde_json::Value::as_f64).unwrap_or(0.0)
}

fn cache_read(entry: &serde_json::Value) -> f64 {
    entry.get("cache").and_then(|cache| cache.get("read")).and_then(serde_json::Value::as_f64).unwrap_or(0.0)
}

fn cache_write(entry: &serde_json::Value) -> f64 {
    let Some(cache) = entry.get("cache") else { return 0.0 };
    let first = |value: Option<&serde_json::Value>| -> Option<f64> {
        match value {
            Some(serde_json::Value::Number(number)) => number.as_f64(),
            Some(serde_json::Value::Object(map)) => map.values().next().and_then(serde_json::Value::as_f64),
            _ => None,
        }
    };
    first(cache.get("write"))
        .or_else(|| {
            cache.get("explicit").and_then(|explicit| explicit.get("write")).and_then(|write| match write {
                serde_json::Value::Object(map) => map.values().next().and_then(serde_json::Value::as_f64),
                other => other.as_f64(),
            })
        })
        .unwrap_or(0.0)
}

fn context_tier_size(when: Option<&serde_json::Value>) -> Option<i64> {
    let when = when?.as_object()?;
    if when.len() != 1 {
        return None;
    }
    let context = when.get("context")?.as_object()?;
    let gt = context.get("gt").and_then(json_as_i64);
    let gte = context.get("gte").and_then(json_as_i64);
    gt.or(gte)
}

fn per_token_text(cost: Option<&serde_json::Value>) -> Option<(serde_json::Value, serde_json::Value)> {
    let text = cost?.get("text")?;
    let input = text.get("input")?;
    let output = text.get("output")?;
    let per_token = |entry: &serde_json::Value| match entry.get("unit") {
        None => true,
        Some(serde_json::Value::String(unit)) => unit == "token",
        Some(_) => false,
    };
    if !per_token(input) || !per_token(output) {
        return None;
    }
    Some((input.clone(), output.clone()))
}

fn zero_cost() -> ModelCost {
    ModelCost { tier: None, input: 0.0, output: 0.0, cache: ModelCostCache { read: 0.0, write: 0.0 } }
}

fn catalog_cost(cost: Option<&serde_json::Value>) -> Vec<ModelCost> {
    let Some(text) = per_token_text(cost) else { return vec![zero_cost()] };
    let input = &text.0;
    let output = &text.1;
    let base = ModelCost {
        tier: None,
        input: price_of(input),
        output: price_of(output),
        cache: ModelCostCache { read: cache_read(input), write: cache_write(input) },
    };
    let mut tiers: IndexMap<i64, ModelCost> = IndexMap::new();
    let apply = |tiers: &mut IndexMap<i64, ModelCost>, source: &serde_json::Value, is_input: bool| {
        let Some(overrides) = source.get("overrides").and_then(serde_json::Value::as_array) else { return };
        for entry in overrides {
            let Some(size) = context_tier_size(entry.get("when")) else { continue };
            let current = tiers.entry(size).or_insert_with(|| ModelCost {
                tier: Some(ModelCostTier { r#type: "context".into(), size }),
                ..base.clone()
            });
            if is_input {
                if let Some(price) = entry.get("price").and_then(serde_json::Value::as_f64) {
                    current.input = price;
                }
                if let Some(read) =
                    entry.get("cache").and_then(|cache| cache.get("read")).and_then(serde_json::Value::as_f64)
                {
                    current.cache.read = read;
                }
                let write = cache_write(entry);
                if write != 0.0 {
                    current.cache.write = write;
                }
            } else if let Some(price) = entry.get("price").and_then(serde_json::Value::as_f64) {
                current.output = price;
            }
        }
    };
    apply(&mut tiers, input, true);
    apply(&mut tiers, output, false);
    let mut out = vec![base];
    out.extend(tiers.into_values());
    out
}

#[derive(Clone)]
struct DateCase {
    date: Option<DateRange>,
    cost: Vec<ModelCost>,
    promotion: Option<ModelPromotion>,
}

#[derive(Clone)]
struct DateRange {
    lt: Option<String>,
    lte: Option<String>,
    gt: Option<String>,
    gte: Option<String>,
}

fn date_range(when: &serde_json::Value) -> Option<DateRange> {
    let object = when.as_object()?;
    if !object.keys().all(|key| matches!(key.as_str(), "lt" | "lte" | "gt" | "gte")) {
        return None;
    }
    let string = |key: &str| object.get(key).and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    Some(DateRange { lt: string("lt"), lte: string("lte"), gt: string("gt"), gte: string("gte") })
}

fn matches_date(date: &DateRange, today: &str) -> bool {
    date.lt.as_deref().is_none_or(|value| today < value)
        && date.lte.as_deref().is_none_or(|value| today <= value)
        && date.gt.as_deref().is_none_or(|value| today > value)
        && date.gte.as_deref().is_none_or(|value| today >= value)
}

fn with_promotions(cases: &[DateCase]) -> Vec<DateCase> {
    cases
        .iter()
        .map(|item| {
            let until =
                item.date.as_ref().and_then(|date| date.lt.clone().or_else(|| date.lte.as_deref().and_then(next_day)));
            let Some(until) = until else { return item.clone() };
            let now = item.cost.first().map(|cost| cost.input);
            let after = cases
                .iter()
                .find(|other| other.date.as_ref().is_none_or(|date| matches_date(date, &until)))
                .and_then(|other| other.cost.first())
                .map(|cost| cost.input);
            match (now, after) {
                (Some(now), Some(after)) if now < after && after != 0.0 => DateCase {
                    date: item.date.clone(),
                    cost: item.cost.clone(),
                    promotion: Some(ModelPromotion { factor: (now / after * 100.0).round() / 100.0, until }),
                },
                _ => item.clone(),
            }
        })
        .collect()
}

#[derive(Clone)]
struct Priced {
    cost: Vec<ModelCost>,
    promotion: Option<ModelPromotion>,
}

fn scale_mode_cost(base: &[ModelCost], factor: &serde_json::Value) -> Vec<ModelCost> {
    let Some(first) = base.first() else { return base.to_vec() };
    let scale = |price: f64, path: &[&str]| -> f64 { (price * factor_at(factor, path) * 1e10).round() / 1e10 };
    let mut out = vec![ModelCost {
        tier: first.tier.clone(),
        input: scale(first.input, &["text", "input", "price"]),
        output: scale(first.output, &["text", "output", "price"]),
        cache: ModelCostCache {
            read: scale(first.cache.read, &["text", "input", "cache", "read"]),
            write: scale(first.cache.write, &["text", "input", "cache", "write"]),
        },
    }];
    out.extend(base.iter().skip(1).cloned());
    out
}

fn factor_at(factor: &serde_json::Value, path: &[&str]) -> f64 {
    let mut node = factor;
    for key in path {
        match node {
            serde_json::Value::Object(map) => match map.get(*key) {
                Some(next) => node = next,
                None => return 1.0,
            },
            serde_json::Value::Number(number) => return number.as_f64().unwrap_or(1.0),
            _ => return 1.0,
        }
    }
    match node {
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(1.0),
        serde_json::Value::Object(map) => map.values().next().and_then(serde_json::Value::as_f64).unwrap_or(1.0),
        _ => 1.0,
    }
}

fn tier_prices(source: Option<&serde_json::Value>, base: &ModelCost, tier: &str) -> ModelCost {
    let Some((input, output)) = per_token_text(source) else { return base.clone() };
    let matches = |when: &serde_json::Value| -> bool {
        let Some(when) = when.as_object() else { return false };
        let expected = if base.tier.is_some() { 2 } else { 1 };
        if when.len() != expected {
            return false;
        }
        let equals = when.get("service_tier").and_then(|value| value.get("equals")).and_then(serde_json::Value::as_str);
        if equals != Some(tier) {
            return false;
        }
        if let Some(tier_entry) = &base.tier {
            let context = when.get("context").and_then(|value| value.as_object());
            let size =
                context.and_then(|context| context.get("gt").or_else(|| context.get("gte"))).and_then(json_as_i64);
            size == Some(tier_entry.size)
        } else {
            true
        }
    };
    let find_override = |entry: &serde_json::Value| -> Option<serde_json::Value> {
        entry.get("overrides").and_then(serde_json::Value::as_array).and_then(|overrides| {
            overrides
                .iter()
                .find(|candidate| matches(candidate.get("when").unwrap_or(&serde_json::Value::Null)))
                .cloned()
        })
    };
    let mut result = base.clone();
    if let Some(found) = find_override(&input) {
        if let Some(price) = found.get("price").and_then(serde_json::Value::as_f64) {
            result.input = price;
        }
        if let Some(read) = found.get("cache").and_then(|cache| cache.get("read")).and_then(serde_json::Value::as_f64) {
            result.cache.read = read;
        }
        let write = cache_write(&found);
        if write != 0.0 {
            result.cache.write = write;
        }
    }
    if let Some(found) = find_override(&output)
        && let Some(price) = found.get("price").and_then(serde_json::Value::as_f64)
    {
        result.output = price;
    }
    result
}

fn mode_cost(source: &SourceModel, base: &[ModelCost], name: &str, mode: Option<&SourceMode>, today: &str) -> Priced {
    if let Some(mode) = mode
        && let Some(mode_costs) = &mode.cost
    {
        let priced = catalog_cost(Some(mode_costs));
        let tiers: Vec<ModelCost> = base.iter().skip(1).cloned().collect();
        let mut out =
            vec![priced.into_iter().next().unwrap_or_else(|| base.first().cloned().unwrap_or_else(zero_cost))];
        out.extend(tiers);
        return Priced { cost: out, promotion: None };
    }
    if base.is_empty() {
        return Priced { cost: base.to_vec(), promotion: None };
    }
    let tier = mode.and_then(|mode| mode.service_tier.clone()).unwrap_or_else(|| name.to_owned());
    let mut cases: Vec<DateCase> = Vec::new();
    if let Some(multipliers) =
        source.cost.as_ref().and_then(|cost| cost.get("multipliers")).and_then(serde_json::Value::as_array)
    {
        for multiplier in multipliers {
            let Some(when) = multiplier.get("when").and_then(serde_json::Value::as_object) else { continue };
            if !when.keys().all(|key| key == "service_tier" || key == "date") {
                continue;
            }
            let equals =
                when.get("service_tier").and_then(|value| value.get("equals")).and_then(serde_json::Value::as_str);
            if equals != Some(tier.as_str()) {
                continue;
            }
            let Some(factor) = multiplier.get("factor") else { continue };
            if !when.contains_key("date") {
                cases.push(DateCase { date: None, cost: scale_mode_cost(base, factor), promotion: None });
                break;
            }
            let Some(date) = when.get("date").and_then(date_range) else { continue };
            cases.push(DateCase { date: Some(date), cost: scale_mode_cost(base, factor), promotion: None });
        }
    }
    let last = cases.last();
    let fallback_from_last = last.is_some_and(|case| case.date.is_none());
    let fallback = if fallback_from_last {
        cases.last().expect("last case").cost.clone()
    } else {
        base.iter().map(|entry| tier_prices(source.cost.as_ref(), entry, &tier)).collect()
    };
    if !fallback_from_last {
        cases.push(DateCase { date: None, cost: fallback.clone(), promotion: None });
    }
    let priced = with_promotions(&cases);
    let now = priced.iter().find(|item| item.date.as_ref().is_none_or(|date| matches_date(date, today)));
    match now {
        Some(case) => Priced { cost: case.cost.clone(), promotion: case.promotion.clone() },
        None => Priced { cost: fallback, promotion: None },
    }
}

fn base_promotion(source: &SourceModel, base: &[ModelCost], today: &str) -> Option<ModelPromotion> {
    let mut cases: Vec<DateCase> = Vec::new();
    if let Some(multipliers) =
        source.cost.as_ref().and_then(|cost| cost.get("multipliers")).and_then(serde_json::Value::as_array)
    {
        for multiplier in multipliers {
            let Some(when) = multiplier.get("when").and_then(serde_json::Value::as_object) else { continue };
            if when.len() != 1 || !when.contains_key("date") {
                continue;
            }
            let Some(date) = when.get("date").and_then(date_range) else { continue };
            let Some(factor) = multiplier.get("factor") else { continue };
            cases.push(DateCase { date: Some(date), cost: scale_mode_cost(base, factor), promotion: None });
        }
    }
    if cases.is_empty() {
        return None;
    }
    cases.push(DateCase { date: None, cost: base.to_vec(), promotion: None });
    let priced = with_promotions(&cases);
    priced
        .iter()
        .find(|item| item.date.as_ref().is_none_or(|date| matches_date(date, today)))
        .and_then(|item| item.promotion.clone())
}

fn decode_source_mode(value: &serde_json::Value) -> SourceMode {
    let Some(object) = value.as_object() else { return SourceMode::default() };
    let service_tier = object.get("service_tier").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let cost = object.get("cost").cloned();
    let body = object
        .get("body")
        .and_then(serde_json::Value::as_object)
        .map(|body| body.iter().map(|(key, value)| (key.clone(), value.clone())).collect());
    let headers = object.get("headers").and_then(serde_json::Value::as_object).map(|headers| {
        let mut out = IndexMap::new();
        for (key, value) in headers {
            if let Some(value) = value.as_str() {
                out.insert(key.clone(), value.to_owned());
            }
        }
        out
    });
    // TS decodes SourceMode strictly: a non-object body/headers or a non-string
    // service_tier fails the whole decode. Keep the entry only when it decodes cleanly.
    if object.contains_key("service_tier") && service_tier.is_none() {
        return SourceMode::default();
    }
    SourceMode { service_tier, cost, body, headers }
}

/// One raw catalog voice entry (`voices[]` in the models.dev snapshot).
#[derive(Clone, Debug)]
pub(super) struct VoiceEntry {
    pub id: String,
    pub name: String,
    pub api: String,
    pub release_date: String,
}

/// Voice entries for one provider from the normalized snapshot (`Voice`
/// offered list when no connection exists).
pub(super) fn voice_entries(provider_id: &str) -> Vec<VoiceEntry> {
    all_snapshots()
        .iter()
        .find(|snapshot| snapshot.info.id.as_str() == provider_id)
        .map(|snapshot| snapshot.voices.clone())
        .unwrap_or_default()
}

pub(super) fn environments() -> std::sync::Arc<std::collections::HashMap<String, Vec<String>>> {
    static ENV_CACHE: OnceLock<std::sync::Arc<std::collections::HashMap<String, Vec<String>>>> = OnceLock::new();
    ENV_CACHE
        .get_or_init(|| {
            std::sync::Arc::new(
                all_snapshots()
                    .iter()
                    .map(|snapshot| (snapshot.info.id.as_str().to_owned(), snapshot.environment.clone()))
                    .collect(),
            )
        })
        .clone()
}

#[allow(dead_code)]
pub(super) fn subscription_ids(provider_id: &str, key: &str) -> Option<Vec<String>> {
    all_snapshots()
        .iter()
        .find(|snapshot| snapshot.info.id.as_str() == provider_id)
        .and_then(|snapshot| snapshot.subscriptions.clone())
        .and_then(|subscriptions| subscriptions.get(key).cloned())
}

fn most_common<T: Clone + Eq + std::hash::Hash>(values: impl Iterator<Item = T>) -> Option<T> {
    let mut counts: IndexMap<T, usize> = IndexMap::new();
    for value in values {
        *counts.entry(value).or_insert(0) += 1;
    }
    let mut best: Option<(T, usize)> = None;
    for (value, count) in counts {
        if best.as_ref().is_none_or(|(_, best_count)| count > *best_count) {
            best = Some((value, count));
        }
    }
    best.map(|(value, _)| value)
}

fn modalities(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let kind = modality(value);
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    out
}

fn modality(value: &str) -> String {
    if value == "application/pdf" {
        return "pdf".into();
    }
    let kind = value.split('/').next().unwrap_or(value);
    match kind {
        "text" | "image" | "audio" | "video" => kind.to_owned(),
        _ => value.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// v1 -> v2 conversion (port of packages/core/src/models-dev/v1.ts)
// ---------------------------------------------------------------------------

fn to_v2(catalog: &serde_json::Value) -> serde_json::Value {
    let Some(providers) = catalog.as_object() else {
        return serde_json::Value::Object(serde_json::Map::new());
    };
    let mut out = serde_json::Map::new();
    for (key, value) in providers {
        let Some(object) = value.as_object() else { continue };
        let (Some(id), Some(name), Some(env_value), Some(npm)) = (
            object.get("id").and_then(serde_json::Value::as_str),
            object.get("name").and_then(serde_json::Value::as_str),
            object.get("env").and_then(serde_json::Value::as_array),
            object.get("npm").and_then(serde_json::Value::as_str),
        ) else {
            continue;
        };
        let env: Vec<String> = env_value.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect();
        let Some(models) = object.get("models").and_then(serde_json::Value::as_object) else { continue };
        let mut converted = serde_json::Map::new();
        for (model_key, model_value) in models {
            if let Some(converted_model) =
                convert_v1_model(model_value, npm, object.get("api").and_then(serde_json::Value::as_str))
            {
                converted.insert(model_key.clone(), converted_model);
            }
        }
        out.insert(
            key.clone(),
            serde_json::json!({"id": id, "name": name, "env": env, "models": serde_json::Value::Object(converted)}),
        );
    }
    serde_json::Value::Object(out)
}

fn convert_v1_model(
    value: &serde_json::Value,
    provider_npm: &str,
    provider_api: Option<&str>,
) -> Option<serde_json::Value> {
    let object = value.as_object()?;
    let id = object.get("id")?.as_str()?.to_owned();
    let name = object.get("name")?.as_str()?.to_owned();
    let release_date = object.get("release_date")?.as_str()?.to_owned();
    let provider = object.get("provider").and_then(serde_json::Value::as_object);
    let npm = provider
        .and_then(|provider| provider.get("npm"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(provider_npm)
        .to_owned();
    let shape = provider.and_then(|provider| provider.get("shape")).and_then(serde_json::Value::as_str);
    let responses_by_default = matches!(npm.as_str(), "@ai-sdk/openai" | "@ai-sdk/azure" | "@ai-sdk/xai");
    let protocol = if shape == Some("responses") || (shape.is_none() && responses_by_default) {
        "responses"
    } else {
        "chat-completions"
    };
    let field = match object.get("interleaved") {
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        Some(serde_json::Value::Object(map)) => {
            map.get("field").and_then(serde_json::Value::as_str).map(ToOwned::to_owned)
        }
        _ => None,
    };
    let reasoning = {
        if object.get("reasoning").and_then(serde_json::Value::as_bool) != Some(true) {
            serde_json::json!({"supported": false})
        } else {
            let options =
                object.get("reasoning_options").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
            let find = |kind: &str| {
                options.iter().find(|option| option.get("type").and_then(serde_json::Value::as_str) == Some(kind))
            };
            let mut out = serde_json::Map::new();
            out.insert("supported".into(), serde_json::json!(true));
            if options.iter().any(|option| option.get("type").and_then(serde_json::Value::as_str) == Some("toggle")) {
                out.insert("toggle".into(), serde_json::json!(true));
            }
            if let Some(effort) = find("effort") {
                let values: Vec<serde_json::Value> = effort
                    .get("values")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|value| value.as_str().is_some_and(|text| text != "null"))
                    .collect();
                out.insert("effort".into(), serde_json::Value::Array(values));
            }
            if let Some(budget) = find("budget_tokens") {
                let mut bounds = serde_json::Map::new();
                if let Some(min) = budget.get("min") {
                    bounds.insert("min".into(), min.clone());
                }
                if let Some(max) = budget.get("max") {
                    bounds.insert("max".into(), max.clone());
                }
                out.insert("budget".into(), serde_json::Value::Object(bounds));
            }
            serde_json::Value::Object(out)
        }
    };
    let modalities =
        object.get("modalities").cloned().unwrap_or_else(|| serde_json::json!({"input": ["text"], "output": ["text"]}));
    let base_url = provider
        .and_then(|provider| provider.get("api"))
        .and_then(serde_json::Value::as_str)
        .or(provider_api)
        .unwrap_or("")
        .to_owned();
    let mut api_entry = serde_json::Map::new();
    api_entry.insert("base_url".into(), serde_json::json!(base_url));
    api_entry.insert("sdk".into(), serde_json::json!({"aisdk": npm}));
    if let Some(field) = field {
        api_entry.insert("compatibility".into(), serde_json::json!({"reasoning_field": field}));
    }
    let experimental = object
        .get("experimental")
        .and_then(|experimental| experimental.get("modes"))
        .and_then(serde_json::Value::as_object)
        .map(|modes| {
            let mut out = serde_json::Map::new();
            for (name, mode) in modes {
                let mut entry = serde_json::Map::new();
                if let Some(cost) = mode.get("cost") {
                    entry.insert("cost".into(), convert_v1_cost(cost));
                }
                if let Some(body) = mode.get("provider").and_then(|provider| provider.get("body")) {
                    entry.insert("body".into(), body.clone());
                }
                if let Some(headers) = mode.get("provider").and_then(|provider| provider.get("headers")) {
                    entry.insert("headers".into(), headers.clone());
                }
                out.insert(name.clone(), serde_json::Value::Object(entry));
            }
            serde_json::json!({"modes": serde_json::Value::Object(out)})
        });
    let mut model = serde_json::Map::new();
    model.insert("id".into(), serde_json::json!(id));
    model.insert(
        "type".into(),
        serde_json::json!(object.get("type").and_then(serde_json::Value::as_str).unwrap_or("chat")),
    );
    model.insert("name".into(), serde_json::json!(name));
    if let Some(family) = object.get("family") {
        model.insert("family".into(), family.clone());
    }
    model.insert("release_date".into(), serde_json::json!(release_date));
    if let Some(status) = object.get("status") {
        model.insert("status".into(), status.clone());
    }
    model.insert("modalities".into(), modalities);
    let mut capabilities = serde_json::Map::new();
    capabilities.insert(
        "tools".into(),
        serde_json::json!({"supported": object.get("tool_call").and_then(serde_json::Value::as_bool).unwrap_or(false)}),
    );
    capabilities.insert("reasoning".into(), reasoning);
    if let Some(temperature) = object.get("temperature") {
        capabilities.insert("temperature".into(), temperature.clone());
    }
    model.insert("capabilities".into(), serde_json::Value::Object(capabilities));
    if let Some(limit) = object.get("limit") {
        model.insert("limit".into(), limit.clone());
    }
    if let Some(cost) = object.get("cost") {
        model.insert("cost".into(), convert_v1_cost(cost));
    }
    model.insert("api".into(), serde_json::json!({protocol: serde_json::Value::Object(api_entry)}));
    if let Some(experimental) = experimental {
        model.insert("experimental".into(), experimental);
    }
    Some(serde_json::Value::Object(model))
}

fn convert_v1_cost(cost: &serde_json::Value) -> serde_json::Value {
    let tiers = cost.get("tiers").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let input_overrides: Vec<serde_json::Value> = tiers
        .iter()
        .map(|tier| {
            let size = tier.get("tier").and_then(|tier| tier.get("size")).cloned().unwrap_or(serde_json::json!(0));
            serde_json::json!({
                "when": {"context": {"gt": size}},
                "price": tier.get("input").cloned().unwrap_or(serde_json::Value::Null),
                "cache": {
                    "read": tier.get("cache_read").cloned().unwrap_or(serde_json::Value::Null),
                    "write": tier.get("cache_write").cloned().unwrap_or(serde_json::Value::Null),
                },
            })
        })
        .collect();
    let output_overrides: Vec<serde_json::Value> = tiers
        .iter()
        .map(|tier| {
            let size = tier.get("tier").and_then(|tier| tier.get("size")).cloned().unwrap_or(serde_json::json!(0));
            serde_json::json!({
                "when": {"context": {"gt": size}},
                "price": tier.get("output").cloned().unwrap_or(serde_json::Value::Null),
            })
        })
        .collect();
    serde_json::json!({
        "text": {
            "input": {
                "price": cost.get("input").cloned().unwrap_or(serde_json::Value::Null),
                "cache": {
                    "read": cost.get("cache_read").cloned().unwrap_or(serde_json::Value::Null),
                    "write": cost.get("cache_write").cloned().unwrap_or(serde_json::Value::Null),
                },
                "overrides": input_overrides,
            },
            "output": {
                "price": cost.get("output").cloned().unwrap_or(serde_json::Value::Null),
                "overrides": output_overrides,
            },
        },
    })
}
