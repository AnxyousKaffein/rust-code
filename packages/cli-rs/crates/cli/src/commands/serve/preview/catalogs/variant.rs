//! Port of `packages/core/src/variant.ts`: reasoning supports and the per-protocol variant
//! spellings each API package speaks. `resolve` mirrors TS `Variant.resolve`.

use std::collections::HashSet;
use std::sync::OnceLock;

use indexmap::IndexMap;
use opencode_api_types::{ConfigModelReasoning, ModelVariant, ModelVariantSettings};
use regex::Regex;

use super::provider_packages::package_spec;

#[derive(Clone, Debug)]
pub(super) enum Support {
    Effort(Option<Vec<String>>),
    Toggle,
    Budget { min: Option<i64>, max: Option<i64> },
}

impl Support {
    fn is_toggle(&self) -> bool {
        matches!(self, Support::Toggle)
    }
}

/// TS `Variant.supports`: toggle, effort (minus "default"), budget — in that order.
pub(super) fn supports(reasoning: &ConfigModelReasoning) -> Vec<Support> {
    let ConfigModelReasoning::True(value) = reasoning else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if value.toggle == Some(true) {
        out.push(Support::Toggle);
    }
    if let Some(effort) = &value.effort {
        out.push(Support::Effort(Some(effort.iter().filter(|item| item.as_str() != "default").cloned().collect())));
    }
    if let Some(budget) = &value.budget {
        out.push(Support::Budget { min: budget.min, max: budget.max });
    }
    out
}

const EFFORTS: [&str; 3] = ["low", "medium", "high"];
const ENCRYPTED_REASONING: &str = "reasoning.encrypted_content";
const ANTHROPIC_OUTPUT_TOKEN_MAX: i64 = 32_000;
const ALIBABA_THINKING_BUDGET_MAX: i64 = 64_000;

/// What a protocol needs from the model being resolved.
pub(super) struct Ctx<'a> {
    /// `model.modelID ?? model.id` in TS (the catalog model's own id).
    pub model_id: &'a str,
    pub provider_id: &'a str,
    /// The route package, as TS passes `{ ...base, package: source.route.package }`.
    pub package: &'a str,
    pub output_limit: i64,
}

#[derive(Clone)]
struct Overlay {
    settings: Option<IndexMap<String, serde_json::Value>>,
    headers: Option<IndexMap<String, String>>,
    body: Option<IndexMap<String, serde_json::Value>>,
}

fn settings_overlay(settings: IndexMap<String, serde_json::Value>) -> Overlay {
    Overlay { settings: Some(settings), headers: None, body: None }
}

fn body_overlay(body: IndexMap<String, serde_json::Value>) -> Overlay {
    Overlay { settings: None, headers: None, body: Some(body) }
}

fn settings_body_overlay(
    settings: IndexMap<String, serde_json::Value>,
    body: IndexMap<String, serde_json::Value>,
) -> Overlay {
    Overlay { settings: Some(settings), headers: None, body: Some(body) }
}

fn map(entries: Vec<(&str, serde_json::Value)>) -> IndexMap<String, serde_json::Value> {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

fn json(value: &str) -> serde_json::Value {
    serde_json::Value::String(value.to_owned())
}

fn thinking(kind: &str) -> Overlay {
    settings_overlay(map(vec![("thinking", serde_json::json!({"type": kind}))]))
}

fn thinking_extra(kind: &str, extra: Vec<(&str, serde_json::Value)>) -> Overlay {
    let mut object: IndexMap<String, serde_json::Value> = vec![("type".to_owned(), json(kind))].into_iter().collect();
    for (key, value) in extra {
        object.insert(key.to_owned(), value);
    }
    settings_overlay(map(vec![("thinking", serde_json::Value::Object(object.into_iter().collect()))]))
}

fn adaptive_thinking() -> serde_json::Value {
    serde_json::json!({"type": "adaptive", "display": "summarized"})
}

fn thinking_settings(kind: &str, extra: Vec<(&str, serde_json::Value)>) -> IndexMap<String, serde_json::Value> {
    let mut object: IndexMap<String, serde_json::Value> = vec![("type".to_owned(), json(kind))].into_iter().collect();
    for (key, value) in extra {
        object.insert(key.to_owned(), value);
    }
    map(vec![("thinking", serde_json::Value::Object(object.into_iter().collect()))])
}

fn thinking_budget(tokens: i64) -> Overlay {
    thinking_extra("enabled", vec![("budgetTokens", serde_json::json!(tokens))])
}

fn thinking_body(kind: &str) -> Overlay {
    body_overlay(map(vec![("thinking", serde_json::json!({"type": kind}))]))
}

fn reasoning_effort(effort: &str) -> Overlay {
    settings_overlay(map(vec![("reasoningEffort", json(effort))]))
}

fn reasoning_enabled(enabled: bool) -> Overlay {
    settings_overlay(map(vec![("reasoning", serde_json::json!({"enabled": enabled}))]))
}

fn enable_thinking(enabled: bool) -> Overlay {
    settings_overlay(map(vec![("enableThinking", serde_json::json!(enabled))]))
}

fn chat_template(kwargs: Vec<(&str, serde_json::Value)>) -> Overlay {
    body_overlay(map(vec![("chat_template_kwargs", serde_json::Value::Object(map(kwargs).into_iter().collect()))]))
}

fn template_toggle(key: &str) -> Vec<Overlay> {
    vec![chat_template(vec![(key, serde_json::json!(false))]), chat_template(vec![(key, serde_json::json!(true))])]
}

fn efforts(values: &[String], spell: impl Fn(&str) -> Overlay) -> Vec<Overlay> {
    values.iter().map(|effort| spell(effort)).collect()
}

fn effort_values(support: &Support, defaults: &[&str]) -> Vec<String> {
    match support {
        Support::Effort(Some(values)) => values.clone(),
        _ => defaults.iter().map(|value| value.to_string()).collect(),
    }
}

fn budget_spell(ctx: &Ctx<'_>, support: &Support, spell: impl Fn(i64) -> Overlay, ceiling: i64) -> Vec<Overlay> {
    let Support::Budget { min, max } = support else { return Vec::new() };
    let maximum = (*max).unwrap_or(ceiling - 1).min(ctx.output_limit - 1).min(ceiling - 1);
    if maximum <= 0 {
        return Vec::new();
    }
    let high = (*min).unwrap_or(0).max((maximum + 1) / 2).min(maximum);
    vec![spell(high), spell(maximum)]
}

struct ClaudeInfo {
    family: Option<String>,
    major: Option<u64>,
    minor: u64,
    manual: bool,
    always: bool,
}

fn claude_regexes() -> &'static (Regex, Regex) {
    static REGEXES: OnceLock<(Regex, Regex)> = OnceLock::new();
    REGEXES.get_or_init(|| {
        (
            Regex::new(r"(?i)(?:claude-)?(opus|sonnet|haiku|fable|mythos)-(\d+)(?:[.-](\d+))?").unwrap(),
            Regex::new(r"(?i)claude-(\d+)(?:[.-](\d+))?-(opus|sonnet|haiku|fable|mythos)").unwrap(),
        )
    })
}

fn claude_info(model_id: &str) -> ClaudeInfo {
    let (family_first, version_first) = claude_regexes();
    let first = family_first.captures(model_id);
    let version = version_first.captures(model_id);
    let family = first
        .as_ref()
        .and_then(|caps| caps.get(1))
        .or_else(|| version.as_ref().and_then(|caps| caps.get(3)))
        .map(|found| found.as_str().to_lowercase());
    let major = first
        .as_ref()
        .and_then(|caps| caps.get(2))
        .or_else(|| version.as_ref().and_then(|caps| caps.get(1)))
        .and_then(|found| found.as_str().parse::<u64>().ok());
    let minor = first
        .as_ref()
        .and_then(|caps| caps.get(3))
        .or_else(|| version.as_ref().and_then(|caps| caps.get(2)))
        .and_then(|found| found.as_str().parse::<u64>().ok())
        .unwrap_or(0);
    ClaudeInfo {
        manual: (major == Some(3) && minor == 7) || (major == Some(4) && minor < 6),
        always: matches!(family.as_deref(), Some("fable" | "mythos"))
            || model_id.to_lowercase().contains("mythos-preview"),
        family,
        major,
        minor,
    }
}

fn manual_thinking(ctx: &Ctx<'_>) -> Option<Overlay> {
    let tokens = 16_000.min(ctx.output_limit - 1);
    if tokens < 1024 {
        return None;
    }
    Some(thinking_budget(tokens))
}

fn toggle_ids(overlays: Vec<Overlay>) -> Vec<(String, Overlay)> {
    overlays
        .into_iter()
        .enumerate()
        .map(|(index, overlay)| (if index == 0 { "none".to_owned() } else { "thinking".to_owned() }, overlay))
        .collect()
}

fn named(overlays: Vec<Overlay>, ids: &[&str]) -> Vec<(String, Overlay)> {
    overlays.into_iter().zip(ids.iter()).map(|(overlay, id)| (id.to_string(), overlay)).collect()
}

fn with_ids(overlays: Vec<Overlay>, values: &[String]) -> Vec<(String, Overlay)> {
    overlays.into_iter().zip(values.iter()).map(|(overlay, id)| (id.clone(), overlay)).collect()
}

/// TS `Variant.resolve`.
pub(super) fn resolve(ctx: &Ctx<'_>, supports: &[Support]) -> Vec<ModelVariant> {
    let Some(protocol) = protocol_for(ctx.package) else {
        return Vec::new();
    };
    let toggle = if supports.iter().any(Support::is_toggle) {
        apply(ctx, protocol, &Support::Toggle, supports)
    } else {
        Vec::new()
    };
    let effort = supports.iter().find(|support| matches!(support, Support::Effort(_)));
    let budget = supports.iter().find(|support| matches!(support, Support::Budget { .. }));
    let main = match (effort, budget) {
        (Some(support), _) => apply(ctx, protocol, support, supports),
        (None, Some(support)) => apply(ctx, protocol, support, supports),
        (None, None) => toggle.clone(),
    };
    let mut variants: Vec<(String, Overlay)> = toggle.iter().filter(|(id, _)| id == "none").cloned().collect();
    variants.extend(main);
    let mut seen: HashSet<String> = HashSet::new();
    variants
        .into_iter()
        .filter(|(id, _)| seen.insert(id.clone()))
        .map(|(id, overlay)| to_variant(id, overlay))
        .collect()
}

fn to_variant(id: String, overlay: Overlay) -> ModelVariant {
    let settings = overlay.settings.map(|entries| {
        let value = serde_json::Value::Object(entries.into_iter().collect());
        serde_json::from_value::<ModelVariantSettings>(value.clone()).unwrap_or_else(|_| {
            let mut settings = ModelVariantSettings::default();
            if let serde_json::Value::Object(map) = value {
                for (key, value) in map {
                    settings.extra.insert(key, value);
                }
            }
            settings
        })
    });
    ModelVariant { id, settings, headers: overlay.headers, body: overlay.body }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    OpenaiChat,
    VertexChat,
    OpenaiResponses,
    OpenResponses,
    GoogleInteractions,
    GoogleInteractionsImages,
    CloudflareAiGateway,
    DeepseekChat,
    #[allow(dead_code)]
    NvidiaChat,
    WorkersAiChat,
    BasetenChat,
    DeepinfraChat,
    VeniceChat,
    MoonshotChat,
    AlibabaChat,
    ZaiChat,
    AnthropicMessages,
    MinimaxMessages,
    #[allow(dead_code)]
    MoonshotMessages,
    AlibabaMessages,
    ZaiMessages,
    Gemini,
    Openrouter,
    BedrockConverse,
    Cohere,
    VercelGateway,
    VercelResponses,
    VercelMessages,
    VercelChat,
    SapAiCore,
    Gitlab,
    #[allow(dead_code)]
    GitlabAnthropic,
}

type Named = Vec<(String, Overlay)>;

fn openai_chat(support: &Support) -> Named {
    let Support::Effort(_) = support else { return Vec::new() };
    let values = effort_values(support, &EFFORTS);
    with_ids(efforts(&values, reasoning_effort), &values)
}

fn openai_responses(ctx: &Ctx<'_>, support: &Support) -> Named {
    let _ = ctx;
    let Support::Effort(_) = support else { return Vec::new() };
    let values = effort_values(support, &["none", "minimal", "low", "medium", "high", "xhigh"]);
    with_ids(
        efforts(&values, |effort| {
            settings_overlay(map(vec![
                ("reasoningEffort", json(effort)),
                ("reasoningSummary", json("auto")),
                ("include", serde_json::json!([ENCRYPTED_REASONING])),
            ]))
        }),
        &values,
    )
}

fn open_responses(support: &Support) -> Named {
    let Support::Effort(_) = support else { return Vec::new() };
    let values = effort_values(support, &EFFORTS);
    with_ids(
        efforts(&values, |effort| {
            settings_overlay(map(vec![
                ("reasoningEffort", json(effort)),
                ("reasoningSummary", json("auto")),
                ("include", serde_json::json!([ENCRYPTED_REASONING])),
            ]))
        }),
        &values,
    )
}

fn google_interactions(support: &Support, supports: &[Support]) -> Named {
    if support.is_toggle() && supports.iter().all(Support::is_toggle) {
        return toggle_ids(vec![
            settings_overlay(map(vec![("thinkingLevel", json("minimal"))])),
            settings_overlay(map(vec![("thinkingLevel", json("high")), ("thinkingSummaries", json("auto"))])),
        ]);
    }
    let Support::Effort(_) = support else { return Vec::new() };
    let values = effort_values(support, &EFFORTS);
    with_ids(
        efforts(&values, |effort| {
            settings_overlay(map(vec![("thinkingLevel", json(effort)), ("thinkingSummaries", json("auto"))]))
        }),
        &values,
    )
}

fn google_interactions_images(support: &Support, supports: &[Support]) -> Named {
    if support.is_toggle() && supports.iter().all(Support::is_toggle) {
        return toggle_ids(vec![
            settings_overlay(map(vec![("generation_config", serde_json::json!({"thinking_level": "minimal"}))])),
            settings_overlay(map(vec![("generation_config", serde_json::json!({"thinking_level": "high"}))])),
        ]);
    }
    let Support::Effort(_) = support else { return Vec::new() };
    let values = effort_values(support, &EFFORTS);
    with_ids(
        efforts(&values, |effort| {
            settings_overlay(map(vec![("generation_config", serde_json::json!({"thinking_level": effort}))]))
        }),
        &values,
    )
}

fn anthropic_messages(ctx: &Ctx<'_>, support: &Support) -> Named {
    let info = claude_info(ctx.model_id);
    let opus45 = info.family.as_deref() == Some("opus") && info.major == Some(4) && info.minor == 5;
    match support {
        Support::Effort(_) => {
            if info.manual && !opus45 {
                return anthropic_messages(ctx, &Support::Budget { min: Some(1024), max: None });
            }
            let enabled: IndexMap<String, serde_json::Value> = if opus45 {
                match manual_thinking(ctx) {
                    Some(overlay) => overlay.settings.unwrap_or_default(),
                    None => return Vec::new(),
                }
            } else {
                map(vec![("thinking", adaptive_thinking())])
            };
            let defaults: Vec<String> = if info.major == Some(4) && info.minor == 6 {
                ["low", "medium", "high", "max"].iter().map(|s| s.to_string()).collect()
            } else {
                ["low", "medium", "high", "xhigh", "max"].iter().map(|s| s.to_string()).collect()
            };
            let values: Vec<String> = effort_values(support, &defaults.iter().map(|s| s.as_str()).collect::<Vec<_>>())
                .into_iter()
                .filter(|effort| !info.always || effort != "none")
                .collect();
            with_ids(
                efforts(&values, |effort| {
                    if effort == "none" {
                        thinking("disabled")
                    } else {
                        let mut settings = enabled.clone();
                        settings.insert("effort".to_owned(), json(effort));
                        settings_overlay(settings)
                    }
                }),
                &values,
            )
        }
        Support::Toggle => {
            if info.always {
                return Vec::new();
            }
            let enabled = if info.manual {
                match manual_thinking(ctx) {
                    Some(overlay) => overlay,
                    None => return Vec::new(),
                }
            } else {
                settings_overlay(map(vec![("thinking", adaptive_thinking())]))
            };
            toggle_ids(vec![thinking("disabled"), enabled])
        }
        Support::Budget { .. } => {
            let overlays = budget_spell(ctx, support, thinking_budget, ANTHROPIC_OUTPUT_TOKEN_MAX);
            named(overlays, &["high", "max"])
        }
    }
}

fn gemini(ctx: &Ctx<'_>, support: &Support) -> Named {
    match support {
        Support::Effort(_) => {
            let values = effort_values(support, &EFFORTS);
            with_ids(
                efforts(&values, |effort| {
                    settings_overlay(map(vec![(
                        "thinkingConfig",
                        serde_json::json!({"includeThoughts": true, "thinkingLevel": effort}),
                    )]))
                }),
                &values,
            )
        }
        Support::Toggle => toggle_ids(vec![
            settings_overlay(map(vec![(
                "thinkingConfig",
                serde_json::json!({"includeThoughts": false, "thinkingBudget": 0}),
            )])),
            settings_overlay(map(vec![(
                "thinkingConfig",
                serde_json::json!({"includeThoughts": true, "thinkingBudget": -1}),
            )])),
        ]),
        Support::Budget { .. } => named(
            budget_spell(
                ctx,
                support,
                |tokens| {
                    settings_overlay(map(vec![(
                        "thinkingConfig",
                        serde_json::json!({"includeThoughts": true, "thinkingBudget": tokens}),
                    )]))
                },
                ctx.output_limit,
            ),
            &["high", "max"],
        ),
    }
}

fn bedrock_converse(ctx: &Ctx<'_>, support: &Support) -> Named {
    let id = ctx.model_id;
    let claude = id.contains("anthropic");
    let fields = |value: serde_json::Value| body_overlay(map(vec![("additionalModelRequestFields", value)]));
    match support {
        Support::Effort(_) => {
            let values = effort_values(support, &EFFORTS);
            with_ids(
                efforts(&values, |effort| {
                    if claude {
                        let info = claude_info(ctx.model_id);
                        let mut object: IndexMap<String, serde_json::Value> = IndexMap::new();
                        if !info.manual {
                            object.insert("thinking".to_owned(), adaptive_thinking());
                        }
                        object.insert("output_config".to_owned(), serde_json::json!({"effort": effort}));
                        fields(serde_json::Value::Object(object.into_iter().collect()))
                    } else if id.contains("openai.gpt-oss") {
                        fields(serde_json::json!({"reasoning_effort": effort}))
                    } else if id.contains("openai.") || id.contains("xai.") {
                        fields(serde_json::json!({"reasoning": {"effort": effort}}))
                    } else {
                        fields(
                            serde_json::json!({"reasoningConfig": {"type": "enabled", "maxReasoningEffort": effort}}),
                        )
                    }
                }),
                &values,
            )
        }
        Support::Toggle => {
            if claude {
                toggle_ids(vec![
                    fields(serde_json::json!({"thinking": {"type": "disabled"}})),
                    fields(serde_json::json!({"thinking": adaptive_thinking()})),
                ])
            } else {
                toggle_ids(vec![
                    fields(serde_json::json!({"reasoningConfig": {"type": "disabled"}})),
                    fields(serde_json::json!({"reasoningConfig": {"type": "enabled"}})),
                ])
            }
        }
        Support::Budget { .. } => {
            let ceiling = if claude { ANTHROPIC_OUTPUT_TOKEN_MAX } else { ctx.output_limit };
            let overlays = budget_spell(
                ctx,
                support,
                |tokens| {
                    if claude {
                        thinking_budget(tokens)
                    } else {
                        fields(serde_json::json!({"reasoningConfig": {"type": "enabled", "budgetTokens": tokens}}))
                    }
                },
                ceiling,
            );
            named(overlays, &["high", "max"])
        }
    }
}

fn protocol_for(package: &str) -> Option<Protocol> {
    match package {
        "@opencode/ai/providers/vercel-ai-gateway" => return Some(Protocol::VercelGateway),
        "@opencode/ai/providers/opencode" => return None,
        _ => {}
    }
    let resolved = match package {
        "@opencode/ai/providers/openai-compatible-responses" => "@opencode/ai/providers/openai-compatible/responses",
        other => other,
    };
    if let Some((provider, api)) = package_spec(resolved) {
        return Some(match (provider, api) {
            ("alibaba", "chat-completions") => Protocol::AlibabaChat,
            ("alibaba", "messages") => Protocol::AlibabaMessages,
            ("baseten", "chat-completions") => Protocol::BasetenChat,
            ("cloudflare-ai-gateway", "chat-completions") => Protocol::CloudflareAiGateway,
            ("cloudflare-workers-ai", "chat-completions") => Protocol::WorkersAiChat,
            ("deepinfra", "chat-completions") => Protocol::DeepinfraChat,
            ("deepseek", "chat-completions") => Protocol::DeepseekChat,
            ("digitalocean", "responses") => Protocol::OpenResponses,
            ("google-vertex", "chat-completions") => Protocol::VertexChat,
            ("google-vertex", "responses") => Protocol::OpenResponses,
            ("minimax", "messages") => Protocol::MinimaxMessages,
            ("moonshotai", "chat-completions") => Protocol::MoonshotChat,
            ("openai-compatible", "chat-completions") => Protocol::OpenaiChat,
            ("openai-compatible", "responses") => Protocol::OpenResponses,
            ("openrouter", "chat-completions") => Protocol::Openrouter,
            ("openrouter", "responses") => Protocol::OpenResponses,
            ("venice", "chat-completions") => Protocol::VeniceChat,
            ("venice", "responses") => Protocol::OpenResponses,
            ("vercel-ai-gateway", "chat-completions") => Protocol::VercelChat,
            ("vercel-ai-gateway", "messages") => Protocol::VercelMessages,
            ("vercel-ai-gateway", "responses") => Protocol::VercelResponses,
            ("xai", "responses") => Protocol::OpenResponses,
            ("zai", "chat-completions") => Protocol::ZaiChat,
            ("zai-coding-plan", "chat-completions") => Protocol::ZaiChat,
            ("zai-coding-plan", "messages") => Protocol::ZaiMessages,
            (_, "chat-completions") => Protocol::OpenaiChat,
            (_, "responses") => Protocol::OpenaiResponses,
            (_, "messages") => Protocol::AnthropicMessages,
            (_, "generate-content" | "google-images") => Protocol::Gemini,
            (_, "interactions") => Protocol::GoogleInteractions,
            (_, "interactions-images") => Protocol::GoogleInteractionsImages,
            (_, "mistral-chat") => Protocol::OpenaiChat,
            (_, "converse") => Protocol::BedrockConverse,
            (_, "cohere-chat") => Protocol::Cohere,
            _ => match package {
                "aisdk:venice-ai-sdk-provider" => Protocol::VeniceChat,
                "aisdk:@ai-sdk/gateway" => Protocol::VercelGateway,
                "aisdk:@jerome-benoit/sap-ai-provider-v2" | "aisdk:@jerome-benoit/sap-ai-provider" => {
                    Protocol::SapAiCore
                }
                "aisdk:gitlab-ai-provider" => Protocol::Gitlab,
                _ => return None,
            },
        });
    }
    match package {
        "aisdk:venice-ai-sdk-provider" => Some(Protocol::VeniceChat),
        "aisdk:@ai-sdk/gateway" => Some(Protocol::VercelGateway),
        "aisdk:@jerome-benoit/sap-ai-provider-v2" | "aisdk:@jerome-benoit/sap-ai-provider" => Some(Protocol::SapAiCore),
        "aisdk:gitlab-ai-provider" => Some(Protocol::Gitlab),
        _ => None,
    }
}

fn apply(ctx: &Ctx<'_>, protocol: Protocol, support: &Support, supports: &[Support]) -> Named {
    match protocol {
        Protocol::OpenaiChat => {
            // openaiCompatible dispatches to nvidiaChat for the nvidia provider.
            if ctx.provider_id == "nvidia" && ctx.package == "@opencode/ai/providers/openai-compatible" {
                return nvidia_chat(ctx, support);
            }
            openai_chat(support)
        }
        Protocol::VertexChat => {
            if support.is_toggle() {
                let key = if ctx.model_id.to_lowercase().contains("deepseek") { "thinking" } else { "enable_thinking" };
                toggle_ids(template_toggle(key))
            } else {
                openai_chat(support)
            }
        }
        Protocol::OpenaiResponses => openai_responses(ctx, support),
        Protocol::OpenResponses => open_responses(support),
        Protocol::GoogleInteractions => google_interactions(support, supports),
        Protocol::GoogleInteractionsImages => google_interactions_images(support, supports),
        Protocol::CloudflareAiGateway => {
            if ctx.model_id.starts_with("openai/") {
                openai_responses(ctx, support)
            } else if ctx.model_id.starts_with("anthropic/") {
                anthropic_messages(ctx, support)
            } else {
                openai_chat(support)
            }
        }
        Protocol::DeepseekChat => match support {
            Support::Effort(_) => {
                let values = effort_values(support, &["low", "high", "max"]);
                with_ids(
                    efforts(&values, |effort| {
                        if effort == "none" {
                            thinking_body("disabled")
                        } else {
                            settings_body_overlay(
                                map(vec![("reasoningEffort", json(effort))]),
                                map(vec![("thinking", serde_json::json!({"type": "enabled"}))]),
                            )
                        }
                    }),
                    &values,
                )
            }
            Support::Toggle => toggle_ids(vec![thinking_body("disabled"), thinking_body("enabled")]),
            Support::Budget { .. } => Vec::new(),
        },
        Protocol::NvidiaChat => nvidia_chat(ctx, support),
        Protocol::WorkersAiChat => {
            let template = |enabled: bool| {
                body_overlay(map(vec![(
                    "chat_template_kwargs",
                    serde_json::json!({"enable_thinking": enabled, "thinking": enabled}),
                )]))
            };
            match support {
                Support::Effort(_) => {
                    let values = effort_values(support, &EFFORTS);
                    with_ids(
                        efforts(
                            &values,
                            |effort| {
                                if effort == "none" { template(false) } else { reasoning_effort(effort) }
                            },
                        ),
                        &values,
                    )
                }
                Support::Toggle => toggle_ids(vec![template(false), template(true)]),
                Support::Budget { .. } => Vec::new(),
            }
        }
        Protocol::BasetenChat => {
            let id = ctx.model_id.to_lowercase();
            match support {
                Support::Effort(_) => {
                    let values = effort_values(support, &EFFORTS);
                    let glm = id.contains("glm-5.2") || id.contains("glm-5-2") || id.contains("glm-5p2");
                    let deepseek = id.contains("deepseek-v4-pro-0813");
                    with_ids(
                        efforts(&values, |effort| {
                            let mut overlay = reasoning_effort(effort);
                            if glm {
                                overlay.body = Some(map(vec![(
                                    "chat_template_args",
                                    serde_json::json!({"enable_thinking": effort != "none"}),
                                )]));
                            }
                            if deepseek && effort != "none" {
                                overlay.body = Some(map(vec![("thinking", serde_json::json!({"type": "enabled"}))]));
                            }
                            overlay
                        }),
                        &values,
                    )
                }
                Support::Toggle => toggle_ids(vec![
                    body_overlay(map(vec![("chat_template_args", serde_json::json!({"enable_thinking": false}))])),
                    body_overlay(map(vec![("chat_template_args", serde_json::json!({"enable_thinking": true}))])),
                ]),
                Support::Budget { .. } => Vec::new(),
            }
        }
        Protocol::DeepinfraChat => {
            if kimi27_code().is_match(ctx.model_id) {
                return Vec::new();
            }
            match support {
                Support::Effort(_) => {
                    let values = effort_values(support, &EFFORTS);
                    with_ids(efforts(&values, reasoning_effort), &values)
                }
                Support::Toggle => toggle_ids(vec![
                    body_overlay(map(vec![("reasoning", serde_json::json!({"enabled": false}))])),
                    body_overlay(map(vec![("reasoning", serde_json::json!({"enabled": true}))])),
                ]),
                Support::Budget { .. } => Vec::new(),
            }
        }
        Protocol::VeniceChat => match support {
            Support::Effort(_) => {
                let values = effort_values(support, &EFFORTS);
                with_ids(efforts(&values, reasoning_effort), &values)
            }
            Support::Toggle => toggle_ids(vec![reasoning_enabled(false), reasoning_enabled(true)]),
            Support::Budget { .. } => Vec::new(),
        },
        Protocol::MoonshotChat => {
            let id = ctx.model_id.to_lowercase();
            let toggleable = id.contains("k2.5") || id.contains("k2-5") || id.contains("k2.6") || id.contains("k2-6");
            let fixed = id.contains("k2-thinking") || id.contains("k2.7-code") || id.contains("k2-7-code");
            if fixed {
                return Vec::new();
            }
            let effort_without_values = matches!(support, Support::Effort(None));
            if toggleable && (support.is_toggle() || effort_without_values) {
                return toggle_ids(vec![thinking("disabled"), thinking("enabled")]);
            }
            if toggleable || !matches!(support, Support::Effort(_)) {
                return Vec::new();
            }
            let values = effort_values(support, &["low", "high", "max"]);
            with_ids(efforts(&values, reasoning_effort), &values)
        }
        Protocol::AlibabaChat => {
            let id = ctx.model_id.to_lowercase();
            let fixed = id.contains("-thinking")
                || id.contains("qwq")
                || id.contains("deepseek-r1")
                || id.contains("minimax-m2");
            match support {
                Support::Effort(_) => {
                    if fixed && matches!(support, Support::Effort(None)) {
                        return Vec::new();
                    }
                    let hosted = id.contains("glm") || id.contains("deepseek");
                    let defaults: &[&str] = if hosted { &["high", "max"] } else { &["low", "medium", "xhigh"] };
                    let values = effort_values(support, defaults);
                    with_ids(
                        efforts(&values, |effort| {
                            if effort == "none" {
                                enable_thinking(false)
                            } else {
                                settings_overlay(map(vec![
                                    ("enableThinking", serde_json::json!(true)),
                                    ("reasoningEffort", json(effort)),
                                ]))
                            }
                        }),
                        &values,
                    )
                }
                Support::Toggle => toggle_ids(vec![enable_thinking(false), enable_thinking(true)]),
                Support::Budget { .. } => named(
                    budget_spell(
                        ctx,
                        support,
                        |tokens| {
                            settings_overlay(map(vec![
                                ("enableThinking", serde_json::json!(true)),
                                ("thinkingBudget", serde_json::json!(tokens)),
                            ]))
                        },
                        ALIBABA_THINKING_BUDGET_MAX,
                    ),
                    &["high", "max"],
                ),
            }
        }
        Protocol::ZaiChat => zai_chat(ctx, support),
        Protocol::AnthropicMessages => anthropic_messages(ctx, support),
        Protocol::MinimaxMessages => {
            if minimax_m2().is_match(ctx.model_id) {
                return Vec::new();
            }
            let configurable = support.is_toggle() || matches!(support, Support::Effort(None));
            if !configurable {
                return Vec::new();
            }
            toggle_ids(vec![thinking("disabled"), thinking("adaptive")])
        }
        Protocol::MoonshotMessages => {
            if !matches!(support, Support::Effort(_)) || kimi_k2().is_match(ctx.model_id) {
                return Vec::new();
            }
            let values = effort_values(support, &["low", "high", "max"]);
            with_ids(efforts(&values, |effort| settings_overlay(map(vec![("effort", json(effort))]))), &values)
        }
        Protocol::AlibabaMessages => {
            let id = ctx.model_id.to_lowercase();
            match support {
                Support::Effort(_) => {
                    let hosted = id.contains("glm") || id.contains("deepseek");
                    let defaults: &[&str] = if hosted { &["high", "max"] } else { &["low", "medium", "xhigh"] };
                    let values = effort_values(support, defaults);
                    with_ids(
                        efforts(&values, |effort| {
                            if effort == "none" {
                                thinking("disabled")
                            } else {
                                let mut settings = thinking_settings("enabled", Vec::new());
                                settings.insert("effort".to_owned(), json(effort));
                                settings_overlay(settings)
                            }
                        }),
                        &values,
                    )
                }
                Support::Toggle => toggle_ids(vec![thinking("disabled"), thinking("enabled")]),
                Support::Budget { .. } => {
                    named(budget_spell(ctx, support, thinking_budget, ALIBABA_THINKING_BUDGET_MAX), &["high", "max"])
                }
            }
        }
        Protocol::ZaiMessages => {
            let id = ctx.model_id.to_lowercase();
            let forced = id.contains("glm-5.3") || id.contains("glm-5-3") || id.contains("glm-5p3");
            match support {
                Support::Effort(_) => {
                    let defaults: &[&str] = if forced { &["low", "high", "max"] } else { &["high", "max"] };
                    let values = effort_values(support, defaults);
                    with_ids(
                        efforts(&values, |effort| {
                            let kind = if effort == "none" || effort == "minimal" { "disabled" } else { "enabled" };
                            let mut settings = thinking_settings(kind, Vec::new());
                            settings.insert("effort".to_owned(), json(effort));
                            settings_overlay(settings)
                        }),
                        &values,
                    )
                }
                Support::Toggle => {
                    if forced {
                        Vec::new()
                    } else {
                        toggle_ids(vec![thinking("disabled"), thinking("enabled")])
                    }
                }
                Support::Budget { .. } => Vec::new(),
            }
        }
        Protocol::Gemini => gemini(ctx, support),
        Protocol::Openrouter => match support {
            Support::Effort(_) => {
                let values = effort_values(support, &EFFORTS);
                with_ids(
                    efforts(&values, |effort| {
                        settings_overlay(map(vec![("reasoning", serde_json::json!({"effort": effort}))]))
                    }),
                    &values,
                )
            }
            Support::Toggle => toggle_ids(vec![reasoning_enabled(false), reasoning_enabled(true)]),
            Support::Budget { .. } => named(
                budget_spell(
                    ctx,
                    support,
                    |tokens| settings_overlay(map(vec![("reasoning", serde_json::json!({"max_tokens": tokens}))])),
                    ctx.output_limit,
                ),
                &["high", "max"],
            ),
        },
        Protocol::BedrockConverse => bedrock_converse(ctx, support),
        Protocol::Cohere => match support {
            Support::Effort(_) => Vec::new(),
            Support::Toggle => toggle_ids(vec![thinking("disabled"), thinking("enabled")]),
            Support::Budget { .. } => named(
                budget_spell(
                    ctx,
                    support,
                    |tokens| thinking_extra("enabled", vec![("tokenBudget", serde_json::json!(tokens))]),
                    ctx.output_limit,
                ),
                &["high", "max"],
            ),
        },
        Protocol::VercelGateway => {
            if ctx.model_id.starts_with("openai/gpt-") {
                openai_responses(ctx, support)
            } else if ctx.model_id.starts_with("spacexai/grok-") {
                open_responses(support)
            } else {
                apply(ctx, Protocol::VercelMessages, support, supports)
            }
        }
        Protocol::VercelResponses => {
            if ctx.model_id.starts_with("openai/gpt-") {
                openai_responses(ctx, support)
            } else {
                open_responses(support)
            }
        }
        Protocol::VercelMessages => {
            if ctx.model_id.starts_with("anthropic/") {
                anthropic_messages(ctx, support)
            } else {
                apply(ctx, Protocol::VercelChat, support, supports)
            }
        }
        Protocol::VercelChat => match support {
            Support::Effort(_) => openai_chat(support),
            Support::Toggle => toggle_ids(vec![thinking("disabled"), thinking("adaptive")]),
            Support::Budget { .. } => {
                let ceiling =
                    if ctx.model_id.starts_with("alibaba/") { ALIBABA_THINKING_BUDGET_MAX } else { ctx.output_limit };
                named(budget_spell(ctx, support, thinking_budget, ceiling), &["high", "max"])
            }
        },
        Protocol::SapAiCore => sap_ai_core(ctx, support),
        Protocol::Gitlab => {
            let id = ctx.model_id.to_lowercase();
            if id.starts_with("duo-workflow") {
                return Vec::new();
            }
            if claude_info(ctx.model_id).family.is_some() {
                return gitlab_anthropic(ctx, support);
            }
            if id.contains("gpt") || id.contains("codex") {
                return openai_chat(support);
            }
            Vec::new()
        }
        Protocol::GitlabAnthropic => gitlab_anthropic(ctx, support),
    }
}

fn nvidia_chat(ctx: &Ctx<'_>, support: &Support) -> Named {
    let id = ctx.model_id.to_lowercase();
    if id.contains("deepseek-v4") {
        match support {
            Support::Toggle => return toggle_ids(template_toggle("thinking")),
            Support::Effort(_) => {
                let values = effort_values(support, &["none", "high", "max"]);
                return with_ids(
                    efforts(&values, |effort| {
                        if effort == "none" {
                            chat_template(vec![("thinking", serde_json::json!(false))])
                        } else {
                            chat_template(vec![
                                ("thinking", serde_json::json!(true)),
                                ("reasoning_effort", json(effort)),
                            ])
                        }
                    }),
                    &values,
                );
            }
            Support::Budget { .. } => return Vec::new(),
        }
    }
    if id.contains("kimi-k2.6") || id.contains("kimi-k2-6") {
        return toggle_ids(template_toggle("thinking"));
    }
    if id.contains("kimi-k3") {
        match support {
            Support::Toggle => return toggle_ids(template_toggle("thinking")),
            Support::Effort(_) => {
                let values = effort_values(support, &["low", "high", "max"]);
                return with_ids(efforts(&values, reasoning_effort), &values);
            }
            Support::Budget { .. } => return Vec::new(),
        }
    }
    if id.contains("minimax-m3") {
        return toggle_ids(vec![
            chat_template(vec![("thinking_mode", json("disabled"))]),
            chat_template(vec![("thinking_mode", json("enabled"))]),
        ]);
    }
    if id.contains("glm") {
        return toggle_ids(vec![
            chat_template(vec![("enable_thinking", serde_json::json!(false))]),
            chat_template(vec![
                ("enable_thinking", serde_json::json!(true)),
                ("clear_thinking", serde_json::json!(false)),
            ]),
        ]);
    }
    let toggle_only = id.contains("qwen") || id.contains("gemma") || id.contains("nemotron");
    match support {
        Support::Effort(_) => {
            if toggle_only && matches!(support, Support::Effort(None)) {
                toggle_ids(template_toggle("enable_thinking"))
            } else {
                openai_chat(support)
            }
        }
        Support::Toggle => toggle_ids(template_toggle("enable_thinking")),
        Support::Budget { .. } => named(
            budget_spell(
                ctx,
                support,
                |tokens| {
                    body_overlay(map(vec![
                        ("chat_template_kwargs", serde_json::json!({"enable_thinking": true})),
                        ("reasoning_budget", serde_json::json!(tokens)),
                    ]))
                },
                ctx.output_limit,
            ),
            &["high", "max"],
        ),
    }
}

fn zai_chat(ctx: &Ctx<'_>, support: &Support) -> Named {
    let id = ctx.model_id.to_lowercase();
    let version = glm_version().captures(&id);
    let major: Option<u64> =
        version.as_ref().and_then(|caps| caps.get(1)).and_then(|found| found.as_str().parse().ok());
    let minor: u64 =
        version.as_ref().and_then(|caps| caps.get(2)).and_then(|found| found.as_str().parse().ok()).unwrap_or(0);
    let coding = ctx.package.contains("zai-coding-plan");
    let latest = coding || major.is_none() || major.is_some_and(|value| value > 5) || (major == Some(5) && minor >= 3);
    let fifth_two = major == Some(5) && minor == 2;
    if support.is_toggle() || (!latest && !fifth_two && matches!(support, Support::Effort(None))) {
        if latest {
            return Vec::new();
        }
        return toggle_ids(vec![
            thinking("disabled"),
            thinking_extra("enabled", vec![("clear_thinking", serde_json::json!(false))]),
        ]);
    }
    if !matches!(support, Support::Effort(_)) {
        return Vec::new();
    }
    let defaults: &[&str] = if latest { &["low", "high", "max"] } else { &["high", "max"] };
    let values = effort_values(support, defaults);
    with_ids(
        efforts(&values, |value| {
            if value == "none" || value == "minimal" {
                thinking("disabled")
            } else {
                settings_overlay(map(vec![
                    ("thinking", serde_json::json!({"type": "enabled", "clear_thinking": false})),
                    ("reasoningEffort", json(value)),
                ]))
            }
        }),
        &values,
    )
}

fn sap_ai_core(ctx: &Ctx<'_>, support: &Support) -> Named {
    let id = ctx.model_id;
    let sap = |value: serde_json::Value| settings_overlay(map(vec![("modelParams", value)]));
    match support {
        Support::Effort(_) => {
            let values = effort_values(support, &EFFORTS);
            with_ids(
                efforts(&values, |effort| {
                    if id.contains("anthropic") {
                        let info = claude_info(ctx.model_id);
                        let mut fields: IndexMap<String, serde_json::Value> = IndexMap::new();
                        if !info.manual {
                            fields.insert("thinking".to_owned(), adaptive_thinking());
                        }
                        fields.insert("output_config".to_owned(), serde_json::json!({"effort": effort}));
                        sap(
                            serde_json::json!({"additionalModelRequestFields": serde_json::Value::Object(fields.into_iter().collect())}),
                        )
                    } else if id.contains("gemini") {
                        sap(serde_json::json!({"thinkingConfig": {"includeThoughts": true, "thinkingLevel": effort}}))
                    } else if id.contains("amazon--nova") {
                        sap(serde_json::json!({"additionalModelRequestFields": {"output_config": {"effort": effort}}}))
                    } else {
                        sap(serde_json::json!({"reasoning_effort": effort}))
                    }
                }),
                &values,
            )
        }
        Support::Toggle => {
            if id.contains("gemini") {
                toggle_ids(vec![
                    sap(serde_json::json!({"thinkingConfig": {"includeThoughts": false, "thinkingBudget": 0}})),
                    sap(serde_json::json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": -1}})),
                ])
            } else if id.contains("cohere") {
                toggle_ids(vec![
                    sap(serde_json::json!({"thinking": {"type": "disabled"}})),
                    sap(serde_json::json!({"thinking": {"type": "enabled"}})),
                ])
            } else if id.contains("amazon--nova") {
                toggle_ids(vec![
                    sap(serde_json::json!({"additionalModelRequestFields": {"thinking": {"type": "disabled"}}})),
                    sap(serde_json::json!({"additionalModelRequestFields": {"thinking": {"type": "enabled"}}})),
                ])
            } else if id.contains("anthropic") {
                toggle_ids(vec![
                    sap(serde_json::json!({"additionalModelRequestFields": {"thinking": {"type": "disabled"}}})),
                    sap(serde_json::json!({"additionalModelRequestFields": {"thinking": adaptive_thinking()}})),
                ])
            } else {
                Vec::new()
            }
        }
        Support::Budget { .. } => {
            if id.contains("anthropic") {
                named(
                    budget_spell(
                        ctx,
                        support,
                        |tokens| {
                            sap(
                                serde_json::json!({"additionalModelRequestFields": {"thinking": {"type": "enabled", "budget_tokens": tokens}}}),
                            )
                        },
                        ANTHROPIC_OUTPUT_TOKEN_MAX,
                    ),
                    &["high", "max"],
                )
            } else if id.contains("gemini") {
                named(
                    budget_spell(
                        ctx,
                        support,
                        |tokens| {
                            sap(
                                serde_json::json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": tokens}}),
                            )
                        },
                        ctx.output_limit,
                    ),
                    &["high", "max"],
                )
            } else if id.contains("cohere") {
                named(
                    budget_spell(
                        ctx,
                        support,
                        |tokens| sap(serde_json::json!({"thinking": {"type": "enabled", "token_budget": tokens}})),
                        ctx.output_limit,
                    ),
                    &["high", "max"],
                )
            } else {
                Vec::new()
            }
        }
    }
}

fn gitlab_anthropic(ctx: &Ctx<'_>, support: &Support) -> Named {
    let info = claude_info(ctx.model_id);
    let adaptive = |effort: &str| thinking_extra("adaptive", vec![("effort", json(effort))]);
    match support {
        Support::Effort(_) => {
            if info.manual {
                return gitlab_anthropic(ctx, &Support::Budget { min: Some(1024), max: None });
            }
            let defaults: Vec<String> = if info.major == Some(4) && info.minor == 6 {
                ["low", "medium", "high", "max"].iter().map(|s| s.to_string()).collect()
            } else {
                ["low", "medium", "high", "xhigh", "max"].iter().map(|s| s.to_string()).collect()
            };
            let values = effort_values(support, &defaults.iter().map(|s| s.as_str()).collect::<Vec<_>>());
            with_ids(
                efforts(&values, |effort| if effort == "none" { thinking("disabled") } else { adaptive(effort) }),
                &values,
            )
        }
        Support::Toggle => {
            if info.always {
                return Vec::new();
            }
            let enabled = if info.manual {
                match manual_thinking(ctx) {
                    Some(overlay) => overlay,
                    None => return Vec::new(),
                }
            } else {
                adaptive("high")
            };
            toggle_ids(vec![thinking("disabled"), enabled])
        }
        Support::Budget { .. } => {
            named(budget_spell(ctx, support, thinking_budget, ANTHROPIC_OUTPUT_TOKEN_MAX), &["high", "max"])
        }
    }
}

fn kimi27_code() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"(?i)kimi[-.]?k2[.-]7-code").unwrap())
}

fn kimi_k2() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"(?i)kimi[-.]?k2").unwrap())
}

fn minimax_m2() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"(?i)minimax[-.]?m2(?:[.-]|$)").unwrap())
}

fn glm_version() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"glm-?(\d+)(?:(?:[.-]|p)(\d+))?").unwrap())
}
