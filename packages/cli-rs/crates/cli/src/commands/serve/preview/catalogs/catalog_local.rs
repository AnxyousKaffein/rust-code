//! Local provider discovery (ollama / LM Studio / vLLM) — a port of TS
//! `packages/core/src/plugin/provider/{local,ollama,lmstudio,vllm}.ts`.
//!
//! Each plugin resolves its endpoint from the folded config settings
//! (`baseURL`, falling back to the default origin + `/v1`), strips the
//! configured path suffix, and queries the local HTTP API: ollama model
//! tags + per-model info, LM Studio's model list, vLLM's health + model list.
//! Results are cached per endpoint root + apiKey (TS interval 30s), fetched
//! lazily on the first catalog read that needs them, with a 15s request
//! timeout and a bearer token when an apiKey is configured.
//!
//! `Environment` remoteness and saved credential connections (`/connect`) are
//! not modeled by the preview: endpoints always resolve locally and the
//! config-folded apiKey is the only credential consulted.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use hyper::body::Bytes;
use opencode_api_types::ConfigEntry;

use super::{LocalModelSpec, LocalProvider, documents};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ollama,
    LmStudio,
    Vllm,
}

struct Plugin {
    id: &'static str,
    name: &'static str,
    origin: &'static str,
    kind: Kind,
}

const PLUGINS: [Plugin; 3] = [
    Plugin { id: "ollama", name: "Ollama", origin: "http://127.0.0.1:11434", kind: Kind::Ollama },
    Plugin { id: "lmstudio", name: "LM Studio", origin: "http://127.0.0.1:1234", kind: Kind::LmStudio },
    Plugin { id: "vllm", name: "vLLM", origin: "http://127.0.0.1:8000", kind: Kind::Vllm },
];

const CACHE_TTL: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

struct CacheEntry {
    checked: Instant,
    api_key: Option<String>,
    models: Vec<LocalModelSpec>,
}

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn locks() -> &'static Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn endpoint_lock(root: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let mut guard = locks().lock().expect("local discovery locks poisoned");
    guard.entry(root.to_owned()).or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(()))).clone()
}

/// Discover every local provider for one location's config entries.
pub(super) async fn discover(entries: &[ConfigEntry]) -> Vec<LocalProvider> {
    let mut found = Vec::new();
    for plugin in &PLUGINS {
        let source = configured(entries, plugin);
        let Some(endpoint) = source.endpoint(plugin.kind) else {
            continue;
        };
        let api_key = source.api_key.clone().filter(|key| !key.is_empty());
        let root = endpoint.root();
        let models = discover_cached(plugin.kind, &endpoint, &root, &api_key).await;
        found.push(LocalProvider {
            id: plugin.id.to_owned(),
            name: plugin.name.to_owned(),
            base_url: source.base_url,
            api_key,
            models,
        });
    }
    found
}

async fn discover_cached(kind: Kind, endpoint: &Endpoint, root: &str, api_key: &Option<String>) -> Vec<LocalModelSpec> {
    if let Some(entry) = fresh(root, api_key) {
        return clone_specs(&entry);
    }
    let lock = endpoint_lock(root);
    let _guard = lock.lock().await;
    if let Some(entry) = fresh(root, api_key) {
        return clone_specs(&entry);
    }
    let client = Client::new(api_key.clone());
    let models = run_discovery(kind, endpoint, &client).await.unwrap_or_default();
    {
        let mut guard = cache().lock().expect("local discovery cache poisoned");
        guard.insert(
            root.to_owned(),
            CacheEntry { checked: Instant::now(), api_key: api_key.clone(), models: clone_specs(&models) },
        );
    }
    models
}

fn fresh(root: &str, api_key: &Option<String>) -> Option<Vec<LocalModelSpec>> {
    let guard = cache().lock().expect("local discovery cache poisoned");
    let entry = guard.get(root)?;
    if entry.api_key == *api_key && entry.checked.elapsed() < CACHE_TTL {
        Some(clone_specs(&entry.models))
    } else {
        None
    }
}

fn clone_specs(specs: &[LocalModelSpec]) -> Vec<LocalModelSpec> {
    specs
        .iter()
        .map(|spec| LocalModelSpec {
            id: spec.id.clone(),
            name: spec.name.clone(),
            family: spec.family.clone(),
            tools: spec.tools,
            vision: spec.vision,
            context: spec.context,
            decision: spec.decision,
        })
        .collect()
}

async fn run_discovery(kind: Kind, endpoint: &Endpoint, client: &Client) -> Result<Vec<LocalModelSpec>, String> {
    match kind {
        Kind::Ollama => discover_ollama(endpoint, client).await,
        Kind::LmStudio => discover_lmstudio(endpoint, client).await,
        Kind::Vllm => discover_vllm(endpoint, client).await,
    }
}

/// TS `configured()` folded settings for one provider.
struct Source {
    base_url: String,
    api_key: Option<String>,
}

impl Source {
    fn endpoint(&self, kind: Kind) -> Option<Endpoint> {
        // TS: unparseable or non-http(s) baseURL yields no endpoint (and the
        // provider never appears); the suffix strip picks the API root.
        let url = url::Url::parse(&self.base_url).ok()?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return None;
        }
        let prefix = strip_prefix(url.path(), kind);
        Some(Endpoint { url, prefix })
    }
}

struct Endpoint {
    url: url::Url,
    prefix: String,
}

impl Endpoint {
    fn root(&self) -> String {
        let mut next = self.url.clone();
        next.set_path(&self.prefix);
        next.set_query(None);
        next.set_fragment(None);
        next.to_string()
    }

    fn at(&self, path: &str) -> String {
        let mut next = self.url.clone();
        next.set_path(&format!("{}{path}", self.prefix));
        next.set_query(None);
        next.set_fragment(None);
        next.to_string()
    }
}

fn configured(entries: &[ConfigEntry], plugin: &Plugin) -> Source {
    // `foldSettings`: every document's `providers[id].settings` merged in load
    // order (later keys win). Absent a configured baseURL the plugin's default
    // origin + `/v1` applies; trailing slashes trimmed like TS.
    let mut base_url: Option<String> = None;
    let mut api_key: Option<String> = None;
    for doc in documents(entries) {
        let Some(item) = doc.providers.as_ref().and_then(|providers| providers.get(plugin.id)) else {
            continue;
        };
        let Some(settings) = &item.settings else {
            continue;
        };
        if let Some(value) = settings.extra.get("baseURL").and_then(|value| value.as_ref()).and_then(|v| v.as_str()) {
            base_url = Some(value.to_owned());
        }
        if let Some(value) = settings.extra.get("apiKey").and_then(|value| value.as_ref()).and_then(|v| v.as_str()) {
            api_key = Some(value.to_owned());
        }
    }
    let base_url = match base_url {
        Some(value) => value.trim_end_matches('/').to_owned(),
        None => format!("{}/v1", plugin.origin.trim_end_matches('/')),
    };
    Source { base_url, api_key }
}

fn strip_prefix(pathname: &str, kind: Kind) -> String {
    let trimmed = pathname.trim_end_matches('/');
    let stripped = match kind {
        // ollama `/\/(?:v1|api)$/`
        Kind::Ollama => trimmed
            .strip_suffix("/v1")
            .filter(|_| trimmed.ends_with("/v1"))
            .or_else(|| trimmed.strip_suffix("/api").filter(|_| trimmed.ends_with("/api")))
            .unwrap_or(trimmed),
        // lmstudio `/\/(?:api\/)?v1$/`
        Kind::LmStudio => {
            if trimmed.ends_with("/api/v1") {
                trimmed.strip_suffix("/api/v1").unwrap_or(trimmed)
            } else if trimmed.ends_with("/v1") {
                trimmed.strip_suffix("/v1").unwrap_or(trimmed)
            } else {
                trimmed
            }
        }
        // default `/v1$/`
        Kind::Vllm => {
            if trimmed.ends_with("/v1") {
                trimmed.strip_suffix("/v1").unwrap_or(trimmed)
            } else {
                trimmed
            }
        }
    };
    stripped.to_owned()
}

struct Client {
    api_key: Option<String>,
}

impl Client {
    fn new(api_key: Option<String>) -> Self {
        Self { api_key }
    }

    async fn get(&self, url: &str) -> Result<(u16, Vec<u8>), String> {
        self.request("GET", url, None).await
    }

    async fn get_json(&self, url: &str) -> Result<serde_json::Value, String> {
        let (status, body) = self.get(url).await?;
        if status >= 400 {
            return Err(format!("status {status}"));
        }
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    }

    async fn post_json(&self, url: &str, payload: &serde_json::Value) -> Result<serde_json::Value, String> {
        let body = serde_json::to_string(payload).map_err(|e| e.to_string())?;
        let (status, bytes) = self.request("POST", url, Some(body)).await?;
        if status >= 400 {
            return Err(format!("status {status}"));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    async fn request(&self, method: &str, url: &str, body: Option<String>) -> Result<(u16, Vec<u8>), String> {
        use opencode_ai::transport::Transport as _;
        let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("accept".to_owned(), "application/json".to_owned());
        if let Some(key) = &self.api_key {
            headers.insert("authorization".to_owned(), format!("Bearer {key}"));
        }
        if body.is_some() {
            headers.insert("content-type".to_owned(), "application/json".to_owned());
        }
        let request = opencode_ai::transport::HttpRequest {
            method: method.to_owned(),
            url: url.to_owned(),
            headers,
            body: body.map(Bytes::from),
        };
        let future = async {
            let response = transport.send(request).await.map_err(|e| e.to_string())?;
            let status = response.status;
            let mut bytes = Vec::new();
            let mut stream = response.body;
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
            }
            Ok::<(u16, Vec<u8>), String>((status, bytes))
        };
        match tokio::time::timeout(REQUEST_TIMEOUT, future).await {
            Ok(result) => result,
            Err(_) => Err("timeout".to_owned()),
        }
    }
}

fn spec(id: &str) -> LocalModelSpec {
    LocalModelSpec {
        id: id.to_owned(),
        name: None,
        family: None,
        tools: None,
        vision: None,
        context: None,
        decision: false,
    }
}

fn as_str<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(|item| item.as_str())
}

fn as_bool(value: &serde_json::Value, key: &str) -> Option<bool> {
    value.get(key).and_then(|item| item.as_bool())
}

fn has_capability(show: &serde_json::Value, capability: &str) -> Option<bool> {
    show.get("capabilities")
        .and_then(|items| items.as_array())
        .map(|items| items.iter().any(|item| item.as_str() == Some(capability)))
}

fn sort_key(value: &serde_json::Value, key: &str) -> String {
    // TS sorts with `localeCompare`; the preview uses a case-insensitive byte
    // order, which agrees on the ASCII ids these APIs return.
    as_str(value, key).unwrap_or("").to_lowercase()
}

async fn discover_ollama(endpoint: &Endpoint, client: &Client) -> Result<Vec<LocalModelSpec>, String> {
    let tags = client.get_json(&endpoint.at("/api/tags")).await?;
    let mut summaries: Vec<serde_json::Value> = tags
        .get("models")
        .and_then(|models| models.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|model| as_str(model, "model").is_some_and(|id| !id.is_empty()))
        .collect();
    summaries.sort_by(|a, b| sort_key(a, "model").cmp(&sort_key(b, "model")));
    let mut models = Vec::new();
    for summary in &summaries {
        let id = as_str(summary, "model").unwrap_or_default().to_owned();
        let show = match client.post_json(&endpoint.at("/api/show"), &serde_json::json!({ "model": id })).await {
            Ok(show) => show,
            Err(_) => continue,
        };
        if !has_capability(&show, "completion").unwrap_or(false) {
            continue;
        }
        let mut item = spec(&id);
        item.name = Some(
            as_str(summary, "name").filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| id.clone()),
        );
        let family = show
            .get("details")
            .and_then(|details| details.get("family"))
            .and_then(|family| family.as_str())
            .filter(|family| !family.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                summary
                    .get("details")
                    .and_then(|details| details.get("family"))
                    .and_then(|family| family.as_str())
                    .map(str::to_owned)
            });
        item.family = family;
        item.tools = has_capability(&show, "tools");
        item.vision = has_capability(&show, "vision");
        if let Some(info) = show.get("model_info").and_then(|info| info.as_object()) {
            for (key, value) in info {
                if key.ends_with(".context_length")
                    && let Some(context) = value.as_i64()
                    && context > 0
                {
                    item.context = Some(context);
                    break;
                }
            }
        }
        models.push(item);
    }
    Ok(models)
}

async fn discover_lmstudio(endpoint: &Endpoint, client: &Client) -> Result<Vec<LocalModelSpec>, String> {
    let response = client.get_json(&endpoint.at("/api/v1/models")).await?;
    let mut rows: Vec<serde_json::Value> = response
        .get("models")
        .and_then(|models| models.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|model| {
            matches!(as_str(model, "type"), Some("llm") | Some("decision"))
                && as_str(model, "key").is_some_and(|key| !key.is_empty())
        })
        .collect();
    rows.sort_by(|a, b| sort_key(a, "key").cmp(&sort_key(b, "key")));
    let mut models = Vec::new();
    for row in &rows {
        let id = as_str(row, "key").unwrap_or_default().to_owned();
        let mut item = spec(&id);
        item.name = Some(
            as_str(row, "display_name")
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| id.clone()),
        );
        item.family = as_str(row, "architecture").map(str::to_owned);
        item.decision = as_str(row, "type") == Some("decision");
        let caps = row.get("capabilities");
        item.tools = caps.and_then(|caps| as_bool(caps, "trained_for_tool_use"));
        item.vision = caps.and_then(|caps| as_bool(caps, "vision")).or_else(|| as_bool(row, "has_vision_adapter"));
        let instances = row.get("loaded_instances").and_then(|items| items.as_array());
        item.context = match instances {
            Some(items) if !items.is_empty() => items
                .iter()
                .filter_map(|instance| {
                    instance
                        .get("config")
                        .and_then(|config| config.get("context_length"))
                        .and_then(|value| value.as_i64())
                })
                .min(),
            _ => row.get("max_context_length").and_then(|value| value.as_i64()),
        };
        models.push(item);
    }
    Ok(models)
}

async fn discover_vllm(endpoint: &Endpoint, client: &Client) -> Result<Vec<LocalModelSpec>, String> {
    let (status, _) = client.get(&endpoint.at("/health")).await?;
    if status >= 400 {
        return Err(format!("status {status}"));
    }
    let response = client.get_json(&endpoint.at("/v1/models")).await?;
    let mut rows: Vec<serde_json::Value> = response
        .get("data")
        .and_then(|data| data.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|model| {
            as_str(model, "owned_by") == Some("vllm") && as_str(model, "id").is_some_and(|id| !id.is_empty())
        })
        .collect();
    rows.sort_by(|a, b| sort_key(a, "id").cmp(&sort_key(b, "id")));
    let mut models = Vec::new();
    for row in &rows {
        let id = as_str(row, "id").unwrap_or_default().to_owned();
        let mut item = spec(&id);
        item.context = row.get("max_model_len").and_then(|value| value.as_i64());
        models.push(item);
    }
    Ok(models)
}
