//! MCP server routes (`Mcp` service subset): servers spawned over stdio and
//! reached over Streamable HTTP, with `auto` era negotiation (a bounded
//! `server/discover` probe, modern 2026-07-28 without `initialize` on overlap,
//! legacy fallback otherwise — mirroring the TS SDK classifier), connection
//! status in `mcp.list`, resources/prompts catalogs, per-server
//! connect/disconnect/remove, and app routes.

use std::collections::HashMap;
use std::sync::Arc;

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use indexmap::IndexMap;
use opencode_api_types::{ForbiddenError, McpServerNotFoundError, TaggedError};
use opencode_util::error;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::Mutex;

use super::session_store::Store;
use super::{json, location};

pub(super) mod oauth;

fn not_found(server: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        McpServerNotFoundError {
            tag: McpServerNotFoundError::TAG.into(),
            server: server.to_owned(),
            message: format!("MCP server not found: {server}"),
        },
    )
}

fn forbidden(message: String) -> error::Result<(StatusCode, Bytes)> {
    json(StatusCode::FORBIDDEN, ForbiddenError { tag: ForbiddenError::TAG.into(), message })
}

/// Pending replies of a client-WS transport, keyed by JSON-RPC id.
pub(crate) type ClientInbox = Arc<
    tokio::sync::Mutex<std::collections::HashMap<i64, tokio::sync::oneshot::Sender<Result<serde_json::Value, String>>>>,
>;

/// A live connection transport: a stdio child or a remote Streamable HTTP session.
#[derive(Clone)]
enum Transport {
    Local {
        child: Arc<Mutex<tokio::process::Child>>,
        writer: Arc<Mutex<tokio::process::ChildStdin>>,
        reader: Arc<Mutex<BufReader<tokio::process::ChildStdout>>>,
    },
    Remote {
        http: RemoteHttp,
    },
    /// Client-hosted MCP over WS (`/api/experimental/client-mcp`): the
    /// socket is owned by `ws::serve_mcp_client`; requests from the session
    /// runner arrive as JSON text to write, replies land in `inbox`.
    ClientWs {
        outbox: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedSender<String>>>,
        inbox: ClientInbox,
        next_id: Arc<tokio::sync::Mutex<i64>>,
    },
}

/// A remote Streamable HTTP session (`Mcp-Session-Id` + protocol version).
#[derive(Clone)]
struct RemoteHttp {
    url: String,
    headers: Vec<(String, String)>,
    session_id: Option<String>,
    protocol_version: String,
    next_id: i64,
}

#[derive(Clone)]
struct ServerEntry {
    name: String,
    status: String,
    error: Option<String>,
    title: Option<String>,
    /// Server `instructions` from initialize/discover, when present.
    instructions: Option<String>,
    tools: Vec<serde_json::Value>,
    resources: Vec<serde_json::Value>,
    templates: Vec<serde_json::Value>,
    prompts: Vec<serde_json::Value>,
    /// Validated `events/list` types (2026-07-28 + events extension only).
    events: Vec<serde_json::Value>,
    /// Validated `skills/list` entries (skills extension only).
    skills: Vec<serde_json::Value>,
    /// Server capabilities from the handshake/discover result (extensions advertised).
    capabilities: serde_json::Value,
    transport: Option<Transport>,
    protocol_version: Option<String>,
    /// Pool key when this entry holds a shared (modern) connection.
    pool_key: Option<String>,
    next_id: i64,
    disabled: bool,
    /// Client-hosted attach (TS `AttachedEntry`): internal, never listed.
    client_ws: bool,
}

static SERVERS: std::sync::OnceLock<Arc<Mutex<IndexMap<String, ServerEntry>>>> = std::sync::OnceLock::new();

fn servers() -> &'static Arc<Mutex<IndexMap<String, ServerEntry>>> {
    SERVERS.get_or_init(|| Arc::new(Mutex::new(IndexMap::new())))
}

// ---------------------------------------------------------------------------
// Connection pool (modern connections only, like TS `McpPool`)
// ---------------------------------------------------------------------------

/// A shared slot: one physical connection for every server name whose config
/// keys identically, held alive by its holders' refcount.
struct PoolSlot {
    transport: Option<Transport>,
    protocol_version: Option<String>,
    title: Option<String>,
    holders: usize,
}

static POOL: std::sync::OnceLock<Arc<Mutex<HashMap<String, PoolSlot>>>> = std::sync::OnceLock::new();
/// Keys whose server negotiated legacy or refused the pooled handshake: kept
/// for the process life, later starts go straight to a private connection.
static UNPOOLABLE: std::sync::OnceLock<Arc<Mutex<HashMap<String, &'static str>>>> = std::sync::OnceLock::new();

fn pool() -> &'static Arc<Mutex<HashMap<String, PoolSlot>>> {
    POOL.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

fn unpoolable() -> &'static Arc<Mutex<HashMap<String, &'static str>>> {
    UNPOOLABLE.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

/// Fingerprints a secret the way TS `SharedCache.fingerprint` does (opaque, stable).
fn fingerprint(value: Option<&str>) -> Option<String> {
    value.map(|secret| {
        let hashed = ring::digest::digest(&ring::digest::SHA256, secret.as_bytes());
        hashed.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>()[..16].to_owned()
    })
}

fn fingerprint_map(map: &Option<std::collections::HashMap<String, String>>) -> Option<String> {
    match map {
        Some(map) if !map.is_empty() => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let joined = keys.iter().map(|k| format!("{k}={}", map[*k])).collect::<Vec<_>>().join("\n");
            fingerprint(Some(&joined))
        }
        _ => None,
    }
}

/// The canonical pool key for a remote config (TS `McpPool.key` remote branch):
/// everything that could make two connections behave differently, minus the
/// server name; secrets appear only as fingerprints.
fn remote_pool_key(config: &RemoteConfig, credential_id: Option<&str>) -> String {
    let timeout = config.timeout.clone().unwrap_or_default();
    let oauth = &config.oauth;
    let oauth_part = match oauth {
        Some(serde_json::Value::Bool(false)) => "false".to_owned(),
        Some(value) => serde_json::json!({
            "client_id": value.get("client_id").cloned().unwrap_or(serde_json::Value::Null),
            "client_secret": fingerprint(value.get("client_secret").and_then(serde_json::Value::as_str)),
            "scope": value.get("scope").cloned().unwrap_or(serde_json::Value::Null),
            "callback_port": value.get("callback_port").cloned().unwrap_or(serde_json::Value::Null),
            "redirect_uri": value.get("redirect_uri").cloned().unwrap_or(serde_json::Value::Null),
            "auth_server_metadata_url": value.get("auth_server_metadata_url").cloned().unwrap_or(serde_json::Value::Null),
        })
        .to_string(),
        None => "null".to_owned(),
    };
    let key = serde_json::json!({
        "type": "remote",
        "url": config.url,
        "headers": fingerprint_map(&config.headers),
        "oauth": oauth_part,
        "credential": credential_id,
        "codemode": config.codemode != Some(false),
        "timeout": { "startup": timeout.startup, "catalog": timeout.catalog, "execution": timeout.execution },
        "protocol": config.protocol.as_deref().unwrap_or("auto"),
        "disabled": null,
        "pool": null,
    });
    key.to_string()
}

/// The canonical pool key for a local config (TS local branch): command, resolved
/// cwd, fingerprinted environment; no cwd means the location differs, so unpoolable.
fn local_pool_key(config: &LocalConfig, cwd: &str) -> Option<String> {
    if config.cwd.as_deref().is_none_or(|value| value.is_empty()) {
        return None;
    }
    let timeout = config.timeout.clone().unwrap_or_default();
    let key = serde_json::json!({
        "type": "local",
        "command": config.command,
        "cwd": cwd,
        "environment": fingerprint_map(&config.environment),
        "timeout": { "startup": timeout.startup, "catalog": timeout.catalog, "execution": timeout.execution },
        "protocol": config.protocol.as_deref().unwrap_or("auto"),
        "disabled": null,
        "pool": null,
        "plane": "host",
        "codemode": null,
    });
    Some(key.to_string())
}

fn is_modern(version: Option<&str>) -> bool {
    version.is_some_and(|v| v >= "2026-07-28")
}

/// Tries to join (or open) the shared slot for `key`. Returns the shared entry
/// clone on success; `None` when the key is unpoolable or sharing is off.
async fn pool_join(key: &str) -> Option<ServerEntry> {
    if unpoolable().lock().await.contains_key(key) {
        return None;
    }
    let guard = pool().lock().await;
    let slot = guard.get(key)?;
    let title = slot.title.clone();
    let version = slot.protocol_version.clone();
    let transport = slot.transport.clone();
    drop(guard);
    transport.map(|transport| {
        let mut entry = empty_entry("", false);
        entry.transport = Some(transport);
        entry.protocol_version = version;
        entry.title = title;
        entry.status = "connected".into();
        entry
    })
}

async fn pool_retain(key: &str, entry: &ServerEntry) {
    let mut guard = pool().lock().await;
    let slot = guard.entry(key.to_owned()).or_insert(PoolSlot {
        transport: entry.transport.clone(),
        protocol_version: entry.protocol_version.clone(),
        title: entry.title.clone(),
        holders: 0,
    });
    slot.holders += 1;
    if slot.transport.is_none() {
        slot.transport = entry.transport.clone();
        slot.protocol_version = entry.protocol_version.clone();
        slot.title = entry.title.clone();
    }
}

/// Releases one holder; the last release stops the shared transport.
async fn pool_release(key: &str) {
    let transport = {
        let mut guard = pool().lock().await;
        let Some(slot) = guard.get_mut(key) else { return };
        slot.holders = slot.holders.saturating_sub(1);
        if slot.holders > 0 {
            return;
        }
        guard.remove(key).and_then(|slot| slot.transport)
    };
    stop_transport(&transport).await;
}

async fn pool_mark_unpoolable(key: &str, why: &'static str) {
    unpoolable().lock().await.insert(key.to_owned(), why);
}

async fn located(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<Result<(opencode_api_types::LocationPublicRef, String), (StatusCode, Bytes)>> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return Ok(Err(location::lookup_error("mcp lookup", location_ref, error)?));
    }
    let _ = super::startup::resolve_and_persist_best_effort(store, &root).await;
    Ok(Ok((location_ref, root)))
}

fn entry_value(entry: &ServerEntry) -> serde_json::Value {
    let status = if entry.disabled {
        serde_json::json!({ "status": "disabled" })
    } else if entry.status == "failed" {
        serde_json::json!({ "status": "failed", "error": entry.error.clone().unwrap_or_default() })
    } else {
        serde_json::json!({ "status": entry.status })
    };
    let mut value = serde_json::json!({ "name": entry.name, "status": status });
    if let Some(title) = &entry.title {
        value["title"] = serde_json::json!(title);
    }
    value
}

/// Listed server snapshots for the plugin host's `mcp.list` (same rows
/// as `GET /api/mcp`, client attaches excluded).
pub(super) async fn listed_servers() -> Vec<serde_json::Value> {
    let guard = servers().lock().await;
    guard.values().filter(|entry| !entry.client_ws).map(entry_value).collect()
}

/// `GET /api/mcp` (client attaches are internal: never listed, like TS).
pub(super) async fn list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let guard = servers().lock().await;
            let data: Vec<serde_json::Value> =
                guard.values().filter(|entry| !entry.client_ws).map(entry_value).collect();
            json(
                StatusCode::OK,
                serde_json::json!({ "location": { "directory": location_ref.directory }, "data": data }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/mcp/resource`: merged catalog across connected servers.
pub(super) async fn resource_catalog(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let names: Vec<String> = {
                let guard = servers().lock().await;
                guard.keys().cloned().collect()
            };
            let mut resources: Vec<serde_json::Value> = Vec::new();
            let mut templates: Vec<serde_json::Value> = Vec::new();
            let mut sorted_names = names;
            sorted_names.sort();
            for name in &sorted_names {
                // Live catalog read (TS `catalog()`), falling back to the connect-time cache.
                let live_resources = request(name, "resources/list", serde_json::json!({})).await.ok();
                let live_templates = request(name, "resources/templates/list", serde_json::json!({})).await.ok();
                let guard = servers().lock().await;
                let Some(entry) = guard.get(name) else { continue };
                if entry.status != "connected" || entry.disabled {
                    continue;
                }
                let current_resources: Vec<serde_json::Value> = live_resources
                    .as_ref()
                    .and_then(|r| r.get("resources").and_then(serde_json::Value::as_array).cloned())
                    .unwrap_or_else(|| entry.resources.clone());
                let current_templates: Vec<serde_json::Value> = live_templates
                    .as_ref()
                    .and_then(|r| r.get("resourceTemplates").and_then(serde_json::Value::as_array).cloned())
                    .unwrap_or_else(|| entry.templates.clone());
                for resource in &current_resources {
                    resources.push(catalog_resource(&entry.name, resource));
                }
                for template in &current_templates {
                    templates.push(catalog_template(&entry.name, template));
                }
            }
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": { "resources": resources, "templates": templates },
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

fn catalog_resource(server: &str, resource: &serde_json::Value) -> serde_json::Value {
    let mut out = serde_json::json!({
        "server": server,
        "name": resource.get("name").and_then(serde_json::Value::as_str).unwrap_or(""),
        "uri": resource.get("uri").and_then(serde_json::Value::as_str).unwrap_or(""),
    });
    if let Some(description) = resource.get("description").and_then(serde_json::Value::as_str) {
        out["description"] = serde_json::json!(description);
    }
    if let Some(mime) = resource.get("mimeType").and_then(serde_json::Value::as_str) {
        out["mimeType"] = serde_json::json!(mime);
    }
    out
}

fn catalog_template(server: &str, template: &serde_json::Value) -> serde_json::Value {
    let mut out = serde_json::json!({
        "server": server,
        "name": template.get("name").and_then(serde_json::Value::as_str).unwrap_or(""),
        "uriTemplate": template.get("uriTemplate").and_then(serde_json::Value::as_str).unwrap_or(""),
    });
    if let Some(description) = template.get("description").and_then(serde_json::Value::as_str) {
        out["description"] = serde_json::json!(description);
    }
    if let Some(mime) = template.get("mimeType").and_then(serde_json::Value::as_str) {
        out["mimeType"] = serde_json::json!(mime);
    }
    out
}

/// Snapshot of prompts across connected servers (`{server, name, description?, arguments?}` sorted).
#[allow(dead_code)]
pub(super) fn prompts_snapshot() -> Vec<serde_json::Value> {
    Vec::new()
}

/// `Mcp.TimeoutConfig` (`{startup, catalog, execution}` in ms).
#[derive(Clone, Default, serde::Serialize, Deserialize)]
struct TimeoutConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    startup: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catalog: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution: Option<u64>,
}

#[derive(Deserialize, Default)]
struct LocalConfig {
    #[serde(rename = "type")]
    #[allow(dead_code)]
    kind: Option<String>,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    environment: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    timeout: Option<TimeoutConfig>,
    /// Read only through the pool key (TS keys local `codemode` as null on purpose).
    #[allow(dead_code)]
    #[serde(default)]
    codemode: Option<bool>,
    #[serde(default)]
    pool: Option<bool>,
}

#[derive(Deserialize, Default, Clone)]
struct RemoteConfig {
    #[serde(rename = "type")]
    #[allow(dead_code)]
    kind: Option<String>,
    #[serde(default)]
    url: String,
    #[serde(default)]
    headers: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    disabled: Option<bool>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    timeout: Option<TimeoutConfig>,
    #[serde(default)]
    codemode: Option<bool>,
    #[serde(default)]
    pool: Option<bool>,
    #[serde(default)]
    identity: Option<String>,
    /// OAuth is `false` (disable) or an object; the preview sends configured headers
    /// and runs the browser login when the server refuses a request with 401/403.
    #[serde(default)]
    #[allow(dead_code)]
    oauth: Option<serde_json::Value>,
}

/// `timeout` in the v2 config shape (`{startup, catalog, execution}` ms) → ms.
fn timeout_ms(value: Option<&serde_json::Value>, key: &str, default: u64) -> u64 {
    value.and_then(|t| t.get(key)).and_then(serde_json::Value::as_u64).filter(|ms| *ms > 0).unwrap_or(default)
}

/// Modern revisions this client offers in the `server/discover` probe (SDK `SUPPORTED_MODERN_PROTOCOL_VERSIONS`).
const MODERN_VERSIONS: [&str; 1] = ["2026-07-28"];
/// Probe budget (TS `ProbeTimeout` default, capped by the startup timeout).
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The negotiated era for one connection.
enum Era {
    /// Legacy `initialize` handshake.
    Legacy,
    /// Modern (2026-07-28): no `initialize`; lists run directly.
    Modern { version: String, discover: serde_json::Value },
}

/// What `protocol` in the server config selects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Negotiation {
    Legacy,
    Auto,
    PinModern,
}

fn negotiation_of(value: Option<&str>) -> Negotiation {
    match value {
        Some("legacy") => Negotiation::Legacy,
        Some("2026-07-28") => Negotiation::PinModern,
        _ => Negotiation::Auto,
    }
}

/// MCP extension ids declared in client capabilities (TS `EVENTS`/`SKILLS_EXTENSION_ID`/`Mcp.APP_EXTENSION`).
const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";
const SKILLS_EXTENSION: &str = "io.modelcontextprotocol/skills";
const APPS_EXTENSION: &str = "io.modelcontextprotocol/ui";
const APP_MIME: &str = "text/html;profile=mcp-app";

/// Client capabilities extensions block (events/skills/apps always declared,
/// as the preview serves all three natively).
fn extensions_capabilities() -> serde_json::Value {
    serde_json::json!({
        EVENTS_EXTENSION: {},
        SKILLS_EXTENSION: {},
        APPS_EXTENSION: { "mimeTypes": [APP_MIME] },
    })
}

/// Whether the server advertised an extension in its capabilities.
fn advertises(capabilities: &serde_json::Value, extension: &str) -> bool {
    capabilities.get("extensions").and_then(|ext| ext.get(extension)).is_some_and(|value| !value.is_null())
}

/// Validates one `events/list` entry like TS `decodeEventType`.
fn decode_event_type(raw: &serde_json::Value) -> Option<serde_json::Value> {
    let name = raw.get("name")?.as_str()?;
    let delivery = raw.get("delivery")?.as_array()?;
    if delivery.is_empty() || !delivery.iter().all(|d| d.as_str().is_some_and(|s| !s.is_empty())) {
        return None;
    }
    let input = raw.get("inputSchema")?.as_object()?;
    let payload = raw.get("payloadSchema")?.as_object()?;
    let mut out = serde_json::json!({
        "name": name,
        "delivery": delivery,
        "inputSchema": input.clone(),
        "payloadSchema": payload.clone(),
    });
    if let Some(description) = raw.get("description").and_then(serde_json::Value::as_str) {
        out["description"] = serde_json::json!(description);
    }
    Some(out)
}

/// Validates one `skills/list` entry like the SDK `SkillSchema` + `validateSkillEntry`
/// (TS `decodeSkills`): `/SKILL.md` URI in a named directory, frontmatter name matching
/// the root's last segment (lowercase/digits/hyphens, ≤64), description 1–1024 chars,
/// listed resources with `sha256:<64 hex>` digests inside the root including SKILL.md.
fn decode_skill(raw: &serde_json::Value) -> Option<serde_json::Value> {
    let uri = raw.get("uri")?.as_str()?;
    let root = uri.strip_suffix("/SKILL.md")?;
    if root.ends_with('/') {
        return None;
    }
    let last_segment = root.rsplit('/').next().unwrap_or(root);
    let frontmatter = raw.get("frontmatter")?.as_object()?;
    let name = frontmatter.get("name")?.as_str()?;
    let description = frontmatter.get("description")?.as_str()?;
    let name_ok = !name.is_empty()
        && name.chars().count() <= 64
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--");
    if !name_ok || name != last_segment {
        return None;
    }
    if description.is_empty() || description.chars().count() > 1024 {
        return None;
    }
    let resources = raw.get("resources")?;
    if resources.as_str() != Some("dynamic") {
        let items = resources.as_array()?;
        let mut has_self = false;
        for item in items {
            let item_uri = item.get("uri")?.as_str()?;
            let digest = item.get("digest")?.as_str()?;
            let hex = digest.strip_prefix("sha256:")?;
            if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return None;
            }
            item.get("size").and_then(serde_json::Value::as_u64)?;
            if item_uri == uri {
                has_self = true;
            } else if !item_uri.starts_with(&format!("{root}/")) {
                return None;
            }
        }
        if !has_self {
            return None;
        }
    }
    Some(raw.clone().with_uri(uri))
}

trait WithUri {
    fn with_uri(self, uri: &str) -> Self;
}

impl WithUri for serde_json::Value {
    fn with_uri(mut self, uri: &str) -> Self {
        self["uri"] = serde_json::json!(uri);
        self
    }
}

/// TS `appView(tool)`: the view URI (only `ui://`) and who may call the tool.
fn app_view(tool: &serde_json::Value) -> (Option<String>, Vec<String>) {
    let meta = tool.get("_meta").and_then(serde_json::Value::as_object);
    let ui = meta.and_then(|m| m.get("ui")).and_then(serde_json::Value::as_object);
    let uri = ui
        .and_then(|u| u.get("resourceUri"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| meta.and_then(|m| m.get("ui/resourceUri")).and_then(serde_json::Value::as_str))
        .filter(|uri| uri.starts_with("ui://"))
        .map(ToOwned::to_owned);
    let visibility = ui
        .and_then(|u| u.get("visibility"))
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
        .unwrap_or_else(|| vec!["model".into(), "app".into()]);
    (uri, visibility)
}

/// The `server/discover` probe request (SDK `buildProbeRequest`): modern
/// envelope in `_meta`, no legacy `initialize` fields.
fn discover_params(version: &str) -> serde_json::Value {
    serde_json::json!({
        "_meta": {
            "protocolVersion": version,
            "clientInfo": { "name": "opencode", "version": "unknown" },
            "clientCapabilities": { "roots": {}, "extensions": extensions_capabilities() },
        }
    })
}

/// A structured JSON-RPC error reply (code/message/data), as `send_rpc` returns it.
#[derive(Clone, Debug)]
struct RpcError {
    code: i64,
    message: String,
    data: Option<serde_json::Value>,
}

/// `send_rpc` failures: a server RPC error, or a transport failure as text.
#[derive(Clone, Debug)]
enum RpcFailure {
    Rpc(RpcError),
    Text(String),
}

impl std::fmt::Display for RpcFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcFailure::Rpc(error) => write!(f, "{}", error.message),
            RpcFailure::Text(text) => write!(f, "{text}"),
        }
    }
}

/// The `-32022` corrective verdict (SDK `classifyRpcError`): when the server
/// rejects the probe with UnsupportedProtocolVersion and its `data.supported`
/// overlaps a modern version we offer, re-probe once asking for that version.
enum ProbeVerdict {
    Modern(String),
    Legacy,
    Fail(String),
}

fn corrective_version(error: &RpcError, mode: Negotiation) -> ProbeVerdict {
    if error.code != -32022 {
        return ProbeVerdict::Legacy;
    }
    let supported = error
        .data
        .as_ref()
        .and_then(|data| data.get("supported"))
        .and_then(serde_json::Value::as_array)
        .filter(|items| !items.is_empty() && items.iter().all(|v| v.is_string()));
    let Some(supported) = supported else { return ProbeVerdict::Legacy };
    let versions: Vec<&str> = supported.iter().filter_map(serde_json::Value::as_str).collect();
    if let Some(version) = MODERN_VERSIONS.iter().find(|v| versions.contains(v)) {
        return ProbeVerdict::Modern((*version).to_owned());
    }
    // Modern versions exist but none mutual: hard error (pin/autor).
    let _ = mode;
    ProbeVerdict::Fail(format!(
        "{}; the server supports {}. Set \"protocol\" for this server to one of those or to \"legacy\".",
        error.message,
        versions.join(", ")
    ))
}

/// Classifies a probe `result` like the SDK `classifyResult`: modern on
/// overlap with `2026-07-28`, legacy when the reply is unusable or offers no
/// overlap (with fallback available), error in pin mode without overlap.
fn classify_discover(result: &serde_json::Value, mode: Negotiation) -> Result<Era, String> {
    let supported = result.get("supportedVersions").and_then(serde_json::Value::as_array);
    let Some(supported) = supported else { return Ok(Era::Legacy) };
    let versions: Vec<&str> = supported.iter().filter_map(serde_json::Value::as_str).collect();
    if versions.iter().any(|v| MODERN_VERSIONS.contains(v)) {
        return Ok(Era::Modern { version: "2026-07-28".into(), discover: result.clone() });
    }
    match mode {
        Negotiation::PinModern => Err(
            "Version negotiation failed: the server did not offer pinned protocol version 2026-07-28 via server/discover (no fallback in pin mode)".into(),
        ),
        _ => Ok(Era::Legacy),
    }
}

async fn send_rpc(
    writer: &Arc<Mutex<tokio::process::ChildStdin>>,
    next_id: &mut i64,
    method: &str,
    params: serde_json::Value,
    reader: &mut tokio::io::BufReader<tokio::process::ChildStdout>,
    timeout: std::time::Duration,
) -> Result<serde_json::Value, RpcFailure> {
    *next_id += 1;
    let id = *next_id;
    let message = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    {
        let mut guard = writer.lock().await;
        let line =
            format!("{}\n", serde_json::to_string(&message).map_err(|error| RpcFailure::Text(error.to_string()))?);
        guard.write_all(line.as_bytes()).await.map_err(|error| RpcFailure::Text(error.to_string()))?;
        guard.flush().await.map_err(|error| RpcFailure::Text(error.to_string()))?;
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(RpcFailure::Text(format!("Timed out waiting for {method} response")));
        }
        let mut line = String::new();
        match tokio::time::timeout(remaining, reader.read_line(&mut line)).await {
            Ok(Ok(0)) => return Err(RpcFailure::Text("Connection closed".into())),
            Ok(Ok(_)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let value: serde_json::Value = match serde_json::from_str(trimmed) {
                    Ok(value) => value,
                    Err(_) => continue,
                };
                if value.get("id").and_then(serde_json::Value::as_i64) == Some(id) {
                    if let Some(error) = value.get("error") {
                        return Err(RpcFailure::Rpc(RpcError {
                            code: error.get("code").and_then(serde_json::Value::as_i64).unwrap_or(0),
                            message: error
                                .get("message")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("MCP error")
                                .to_owned(),
                            data: error.get("data").cloned(),
                        }));
                    }
                    return Ok(value.get("result").cloned().unwrap_or(serde_json::Value::Null));
                }
                // Notifications/other ids: keep waiting within the deadline.
            }
            Ok(Err(error)) => return Err(RpcFailure::Text(error.to_string())),
            Err(_) => return Err(RpcFailure::Text(format!("Timed out waiting for {method} response"))),
        }
    }
}

fn empty_entry(name: &str, disabled: bool) -> ServerEntry {
    ServerEntry {
        client_ws: false,
        name: name.to_owned(),
        status: "pending".into(),
        error: None,
        title: None,
        instructions: None,
        tools: Vec::new(),
        resources: Vec::new(),
        templates: Vec::new(),
        prompts: Vec::new(),
        events: Vec::new(),
        skills: Vec::new(),
        capabilities: serde_json::Value::Null,
        transport: None,
        protocol_version: None,
        pool_key: None,
        next_id: 0,
        disabled,
    }
}

async fn connect_local(name: &str, config: &LocalConfig, root: &str) -> ServerEntry {
    let mut entry = empty_entry(name, config.disabled.unwrap_or(false));
    if entry.disabled {
        return entry;
    }
    if config.command.is_empty() {
        entry.status = "failed".into();
        entry.error = Some("MCP local config requires a command".into());
        return entry;
    }
    let (mut child_arc, mut writer, mut reader) = match spawn_local(config, root).await {
        Ok(spawned) => spawned,
        Err(error) => {
            entry.status = "failed".into();
            entry.error = Some(error);
            return entry;
        }
    };
    let startup = std::time::Duration::from_secs(10);
    // Era negotiation: `auto` probes `server/discover` first (5s budget); a
    // modern overlap skips `initialize`, anything else falls back to legacy.
    // A legacy server that exits on the unknown probe is respawned (TS stdio
    // sibling-probe behaviour, simplified to one in-place probe + respawn).
    let mode = negotiation_of(config.protocol.as_deref());
    let era: Result<Era, String> = match mode {
        Negotiation::Legacy => Ok(Era::Legacy),
        _ => {
            let probe = send_rpc(
                &writer,
                &mut entry.next_id,
                "server/discover",
                discover_params("2026-07-28"),
                &mut reader,
                PROBE_TIMEOUT.min(startup),
            )
            .await;
            match probe {
                Ok(result) => classify_discover(&result, mode),
                Err(RpcFailure::Rpc(error)) => match corrective_version(&error, mode) {
                    ProbeVerdict::Modern(version) => {
                        // One corrective re-probe asking for the mutual version.
                        match send_rpc(
                            &writer,
                            &mut entry.next_id,
                            "server/discover",
                            discover_params(&version),
                            &mut reader,
                            PROBE_TIMEOUT.min(startup),
                        )
                        .await
                        {
                            Ok(result) => classify_discover(&result, mode),
                            Err(_) => Ok(Era::Legacy),
                        }
                    }
                    ProbeVerdict::Legacy => Ok(Era::Legacy),
                    ProbeVerdict::Fail(message) => Err(message),
                },
                Err(RpcFailure::Text(error)) => {
                    if error.starts_with("Timed out waiting for server/discover") {
                        // Unanswered probe on stdio reads as legacy (SDK classifier).
                        Ok(Era::Legacy)
                    } else if error.starts_with("Connection closed") {
                        // The child died on the unknown method: respawn for legacy
                        // (TS probes on a disposable sibling; one in-place respawn
                        // keeps the same observable outcome for legacy servers).
                        match spawn_local(config, root).await {
                            Ok((fresh_child, fresh_writer, fresh_reader)) => {
                                child_arc = fresh_child;
                                writer = fresh_writer;
                                reader = fresh_reader;
                                Ok(Era::Legacy)
                            }
                            Err(_) => Ok(Era::Legacy),
                        }
                    } else {
                        Ok(Era::Legacy)
                    }
                }
            }
        }
    };
    let (modern, negotiated_version, discover) = match era {
        Ok(Era::Modern { version, discover }) => (true, version, Some(discover)),
        Ok(Era::Legacy) => (false, "2025-06-18".to_owned(), None),
        Err(error) => {
            entry.status = "failed".into();
            entry.error = Some(error);
            entry.transport = Some(Transport::Local { child: child_arc, writer, reader: Arc::new(Mutex::new(reader)) });
            return entry;
        }
    };
    let initialize: Result<serde_json::Value, RpcFailure> = if modern {
        Ok(discover.unwrap_or_default())
    } else {
        send_rpc(
            &writer,
            &mut entry.next_id,
            "initialize",
            serde_json::json!({
                "protocolVersion": "2025-06-18",
                "capabilities": { "roots": {}, "extensions": extensions_capabilities() },
                "clientInfo": { "name": "opencode", "version": "unknown" },
            }),
            &mut reader,
            startup,
        )
        .await
    };
    match initialize {
        Ok(result) => {
            // Title only from a legacy `initialize` result (TS `getServerVersion`);
            // a modern discover result carries no displayed title.
            entry.title = if modern {
                None
            } else {
                result
                    .get("serverInfo")
                    .and_then(|info| info.get("title"))
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
            };
            entry.capabilities = result.get("capabilities").cloned().unwrap_or(serde_json::Value::Null);
            entry.instructions = result.get("instructions").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            if !modern {
                // notifications/initialized (no id)
                let message = serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
                let mut guard = writer.lock().await;
                let _ = guard.write_all(format!("{}\n", message).as_bytes()).await;
                let _ = guard.flush().await;
            }
            match send_rpc(&writer, &mut entry.next_id, "tools/list", serde_json::json!({}), &mut reader, startup).await
            {
                Ok(tools_result) => {
                    entry.tools =
                        tools_result.get("tools").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                    entry.status = "connected".into();
                    entry.protocol_version = Some(negotiated_version);
                    // Lists at connect time are capability-gated like TS `advertised`:
                    // tools always; prompts/skills when announced; events/list is not
                    // fetched at connect (only via an explicit stream/list request).
                    if entry.capabilities.get("prompts").is_some_and(|v| !v.is_null()) {
                        entry.prompts =
                            list_all(&writer, &mut entry.next_id, "prompts/list", "prompts", &mut reader, startup)
                                .await;
                    }
                    if advertises(&entry.capabilities, SKILLS_EXTENSION)
                        && entry.capabilities.get("resources").is_some_and(|v| !v.is_null())
                    {
                        let raw =
                            list_all(&writer, &mut entry.next_id, "skills/list", "skills", &mut reader, startup).await;
                        entry.skills = raw.iter().filter_map(decode_skill).collect();
                    }
                    // events/list is not fetched at connect (TS fetches it through an
                    // explicit stream/list request); keep the snapshot empty here.
                }
                Err(error) => {
                    entry.status = "failed".into();
                    entry.error = Some(error.to_string());
                }
            }
        }
        Err(error) => {
            entry.status = "failed".into();
            entry.error = Some(format!("Connection closed: {error}"));
        }
    }
    entry.transport = Some(Transport::Local { child: child_arc, writer, reader: Arc::new(Mutex::new(reader)) });
    entry
}

/// Spawns a fresh stdio child for `config` (used to respawn after a probe death).
async fn spawn_local(
    config: &LocalConfig,
    root: &str,
) -> Result<
    (Arc<Mutex<tokio::process::Child>>, Arc<Mutex<tokio::process::ChildStdin>>, BufReader<tokio::process::ChildStdout>),
    String,
> {
    let cwd = config.cwd.clone().filter(|value| !value.is_empty()).unwrap_or_else(|| root.to_owned());
    let mut child = tokio::process::Command::new(&config.command[0])
        .args(&config.command[1..])
        .current_dir(&cwd)
        .envs(config.environment.clone().unwrap_or_default())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| error.to_string())?;
    let reader = BufReader::new(child.stdout.take().expect("piped stdout"));
    let writer = Arc::new(Mutex::new(child.stdin.take().expect("piped stdin")));
    Ok((Arc::new(Mutex::new(child)), writer, reader))
}

/// Paginated list helper for stdio servers (`tools/list` shape, cursor-following).
async fn list_all(
    writer: &Arc<Mutex<tokio::process::ChildStdin>>,
    next_id: &mut i64,
    method: &str,
    field: &str,
    reader: &mut BufReader<tokio::process::ChildStdout>,
    timeout: std::time::Duration,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut params = serde_json::json!({});
        if let Some(cursor) = &cursor {
            params["cursor"] = serde_json::json!(cursor);
        }
        match send_rpc(writer, next_id, method, params, reader, timeout).await {
            Ok(result) => {
                if let Some(items) = result.get(field).and_then(serde_json::Value::as_array) {
                    out.extend(items.iter().cloned());
                }
                cursor = result.get("nextCursor").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Remote (Streamable HTTP) transport
// ---------------------------------------------------------------------------

/// Sends one JSON-RPC request over Streamable HTTP and returns its `result`.
/// Handles both `application/json` replies and `text/event-stream` (SSE) replies.
async fn http_rpc(
    http: &mut RemoteHttp,
    method: &str,
    params: serde_json::Value,
    timeout: std::time::Duration,
) -> Result<serde_json::Value, RpcFailure> {
    http.next_id += 1;
    let id = http.next_id;
    let message = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let client = opencode_api::transport::http_client();
    let mut request = client
        .post(&http.url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("MCP-Protocol-Version", http.protocol_version.clone())
        .header("User-Agent", "opencode/native");
    if let Some(session) = &http.session_id {
        request = request.header("Mcp-Session-Id", session);
    }
    for (name, value) in &http.headers {
        request = request.header(name, value);
    }
    let response = tokio::time::timeout(timeout, opencode_api::transport::fetch(request.json(&message)))
        .await
        .map_err(|_| RpcFailure::Text(format!("Timed out waiting for {method} response")))?
        .map_err(|error| RpcFailure::Text(error.to_string()))?;
    if let Some(session) = response.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        http.session_id = Some(session.to_owned());
    }
    let status = response.status().as_u16();
    let text = response.text().await.map_err(|error| RpcFailure::Text(error.to_string()))?;
    if status == 401 || status == 403 {
        return Err(RpcFailure::Text(format!("HTTP {status}")));
    }
    // SSE replies carry one JSON-RPC message per `data:` line; pick ours by id.
    if let Some(result) = rpc_from_body(&text, id) {
        return Ok(result);
    }
    if let Some(error) = rpc_error_from_body(&text, id) {
        return Err(RpcFailure::Rpc(error));
    }
    // A 202 Accepted (notifications) has no body.
    if status == 202 {
        return Ok(serde_json::Value::Null);
    }
    if !(200..300).contains(&status) {
        return Err(RpcFailure::Text(format!("HTTP {status}")));
    }
    Err(RpcFailure::Text("MCP error".into()))
}

fn rpc_error_from_body(text: &str, id: i64) -> Option<RpcError> {
    for line in text.lines() {
        let data = line.strip_prefix("data:").unwrap_or(line).trim();
        if data.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(data.as_bytes()) else { continue };
        if value.get("id").and_then(serde_json::Value::as_i64) == Some(id)
            && let Some(error) = value.get("error")
        {
            return Some(RpcError {
                code: error.get("code").and_then(serde_json::Value::as_i64).unwrap_or(0),
                message: error.get("message").and_then(serde_json::Value::as_str).unwrap_or("MCP error").to_owned(),
                data: error.get("data").cloned(),
            });
        }
    }
    None
}

fn rpc_from_body(text: &str, id: i64) -> Option<serde_json::Value> {
    for line in text.lines() {
        let data = line.strip_prefix("data:").unwrap_or(line).trim();
        if data.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(data.as_bytes()) else { continue };
        if value.get("id").and_then(serde_json::Value::as_i64) == Some(id) {
            return value.get("result").cloned();
        }
    }
    None
}

async fn http_notify(http: &mut RemoteHttp, method: &str) {
    let message = serde_json::json!({ "jsonrpc": "2.0", "method": method });
    let client = opencode_api::transport::http_client();
    let mut request = client
        .post(&http.url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .header("MCP-Protocol-Version", http.protocol_version.clone());
    if let Some(session) = &http.session_id {
        request = request.header("Mcp-Session-Id", session);
    }
    for (name, value) in &http.headers {
        request = request.header(name, value);
    }
    let _ = opencode_api::transport::fetch(request.json(&message)).await;
}

async fn http_list_all(
    http: &mut RemoteHttp,
    method: &str,
    field: &str,
    timeout: std::time::Duration,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut params = serde_json::json!({});
        if let Some(cursor) = &cursor {
            params["cursor"] = serde_json::json!(cursor);
        }
        match http_rpc(http, method, params, timeout).await {
            Ok(result) => {
                if let Some(items) = result.get(field).and_then(serde_json::Value::as_array) {
                    out.extend(items.iter().cloned());
                }
                cursor = result.get("nextCursor").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                if cursor.is_none() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    out
}

async fn connect_remote(
    name: &str,
    config: &RemoteConfig,
    timeout_value: Option<&serde_json::Value>,
    store: Option<&Store>,
) -> ServerEntry {
    let mut entry = empty_entry(name, config.disabled.unwrap_or(false));
    if entry.disabled {
        return entry;
    }
    if config.url.trim().is_empty() {
        entry.status = "failed".into();
        entry.error = Some("MCP remote config requires a url".into());
        return entry;
    }
    let startup = std::time::Duration::from_millis(timeout_ms(timeout_value, "startup", 30_000));
    let catalog = std::time::Duration::from_millis(timeout_ms(timeout_value, "catalog", 30_000));
    let mut headers: Vec<(String, String)> = config.headers.clone().unwrap_or_default().into_iter().collect();
    // OAuth: a persisted credential for this server rides as Bearer (refreshed ahead
    // of expiry like TS `connectProvider`); without one the login below runs.
    let oauth_disabled = matches!(config.oauth, Some(serde_json::Value::Bool(false)));
    let tokens = match (store, oauth_disabled) {
        (Some(store), false) => {
            let loaded = oauth::load_credential(store, name, &config.url)
                .await
                .and_then(|(_, value)| oauth::credential_tokens(&value));
            // Refresh-ahead (TS `connectProvider.token`): a token expiring within
            // 30s is refreshed with the saved discovery; a rejected refresh keeps
            // the current token for the 401 decision instead of failing here.
            match loaded {
                Some(current)
                    if oauth::expiring_within(&current, opencode_util::time::now_ms() as i64)
                        && !current.refresh_token.is_empty() =>
                {
                    let saved = oauth::load_credential(store, name, &config.url).await;
                    let discovery = saved.as_ref().and_then(|(_, value)| {
                        value.get("metadata").and_then(|m| m.get("discovery")).and_then(|d| {
                            let server = d.get("authorizationServer")?.as_str()?.to_owned();
                            let resource = d.get("resource").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                            Some(oauth::Discovery {
                                authorization_server: server.clone(),
                                metadata: serde_json::json!({ "issuer": server }),
                                resource,
                            })
                        })
                    });
                    let client = saved.as_ref().and_then(|(_, value)| {
                        value.get("metadata").and_then(|m| m.get("client")).and_then(|c| {
                            let raw = c.clone();
                            Some(oauth::ClientInfo {
                                client_id: raw.get("client_id")?.as_str()?.to_owned(),
                                client_secret: raw
                                    .get("client_secret")
                                    .and_then(serde_json::Value::as_str)
                                    .map(ToOwned::to_owned),
                                redirect_uris: raw.get("redirect_uris").and_then(serde_json::Value::as_array).map(
                                    |items| {
                                        items
                                            .iter()
                                            .filter_map(serde_json::Value::as_str)
                                            .map(ToOwned::to_owned)
                                            .collect()
                                    },
                                ),
                                raw,
                            })
                        })
                    });
                    let refreshed = match (&discovery, &client) {
                        (Some(discovery), Some(client)) => match oauth::refresh_tokens(
                            discovery,
                            client,
                            &current,
                            current.scope.as_deref(),
                            discovery.resource.as_deref(),
                        )
                        .await
                        {
                            Ok(fresh) => Some(fresh),
                            Err(error) if oauth::refresh_rejected(&error) => {
                                log::debug!(
                                    "mcp oauth refresh rejected ahead of expiry; keeping current token: {error}"
                                );
                                None
                            }
                            Err(_) => None,
                        },
                        _ => None,
                    };
                    match refreshed {
                        Some(fresh) => {
                            let _ = oauth::save_credential(
                                store,
                                name,
                                &config.url,
                                &fresh,
                                client.as_ref(),
                                discovery.as_ref(),
                                current.scope.as_deref(),
                            )
                            .await;
                            Some(fresh)
                        }
                        None => Some(current),
                    }
                }
                other => other,
            }
        }
        _ => None,
    };
    if let Some(tokens) = &tokens
        && !tokens.access_token.is_empty()
    {
        headers.push(("Authorization".into(), format!("Bearer {}", tokens.access_token)));
    }
    let mut http = RemoteHttp {
        url: config.url.clone(),
        headers,
        session_id: None,
        protocol_version: "2025-06-18".into(),
        next_id: 0,
    };
    // Era negotiation over HTTP: probe `server/discover` first in `auto`/`pin`
    // modes; a modern overlap skips `initialize` entirely.
    let mode = negotiation_of(config.protocol.as_deref());
    let era: Result<Era, String> = match mode {
        Negotiation::Legacy => Ok(Era::Legacy),
        _ => {
            let probe =
                http_rpc(&mut http, "server/discover", discover_params("2026-07-28"), PROBE_TIMEOUT.min(startup)).await;
            match probe {
                Ok(result) => classify_discover(&result, mode),
                Err(RpcFailure::Rpc(error)) => match corrective_version(&error, mode) {
                    ProbeVerdict::Modern(version) => {
                        // One corrective re-probe asking for the mutual version.
                        match http_rpc(
                            &mut http,
                            "server/discover",
                            discover_params(&version),
                            PROBE_TIMEOUT.min(startup),
                        )
                        .await
                        {
                            Ok(result) => classify_discover(&result, mode),
                            Err(_) => Ok(Era::Legacy),
                        }
                    }
                    ProbeVerdict::Legacy => Ok(Era::Legacy),
                    ProbeVerdict::Fail(message) => Err(message),
                },
                // 401/403 at the probe is an auth failure, not legacy (SDK classifier).
                Err(RpcFailure::Text(error)) if error.starts_with("HTTP 401") || error.starts_with("HTTP 403") => {
                    Err(error)
                }
                Err(RpcFailure::Text(error)) if error.starts_with("Timed out waiting for server/discover") => {
                    if mode == Negotiation::PinModern { Err(error) } else { Ok(Era::Legacy) }
                }
                Err(_) => {
                    if mode == Negotiation::PinModern {
                        Err("Version negotiation failed: the server did not offer pinned protocol version 2026-07-28 via server/discover (no fallback in pin mode)".into())
                    } else {
                        Ok(Era::Legacy)
                    }
                }
            }
        }
    };
    let (modern, negotiated_version, discover_result) = match era {
        Ok(Era::Modern { version, discover }) => (true, version, Some(discover)),
        Ok(Era::Legacy) => (false, "2025-06-18".to_owned(), None),
        Err(error) => {
            entry.status = if error.starts_with("HTTP 401") || error.starts_with("HTTP 403") {
                "needs_auth".into()
            } else {
                "failed".into()
            };
            entry.error = Some(error);
            return entry;
        }
    };
    let initialize: Result<serde_json::Value, RpcFailure> = if modern {
        Ok(discover_result.clone().unwrap_or_default())
    } else {
        http_rpc(
            &mut http,
            "initialize",
            serde_json::json!({
                "protocolVersion": "2025-06-18",
                "capabilities": { "roots": {}, "extensions": extensions_capabilities() },
                "clientInfo": { "name": "opencode", "version": "unknown" },
            }),
            startup,
        )
        .await
    };
    match initialize {
        Ok(result) => {
            // Title only from a legacy `initialize` result (TS `getServerVersion`);
            // a modern discover result carries no displayed title.
            entry.title = if modern {
                None
            } else {
                result
                    .get("serverInfo")
                    .and_then(|info| info.get("title"))
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
            };
            entry.capabilities = result.get("capabilities").cloned().unwrap_or(serde_json::Value::Null);
            entry.instructions = result.get("instructions").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            entry.protocol_version = Some(negotiated_version.clone());
            http.protocol_version = negotiated_version;
            if !modern {
                http_notify(&mut http, "notifications/initialized").await;
            }
            entry.tools = http_list_all(&mut http, "tools/list", "tools", catalog).await;
            if entry.capabilities.get("prompts").is_some_and(|v| !v.is_null()) {
                entry.prompts = http_list_all(&mut http, "prompts/list", "prompts", catalog).await;
            }
            if advertises(&entry.capabilities, SKILLS_EXTENSION)
                && entry.capabilities.get("resources").is_some_and(|v| !v.is_null())
            {
                let raw = http_list_all(&mut http, "skills/list", "skills", catalog).await;
                entry.skills = raw.iter().filter_map(decode_skill).collect();
            }
            // events/list is not fetched at connect (see stdio path).
            entry.next_id = http.next_id;
            entry.transport = Some(Transport::Remote { http });
            entry.status = "connected".into();
        }
        Err(error) => {
            let text = error.to_string();
            // No usable credential (or the server refused it): run the browser login
            // once, persist the tokens, and retry with the new bearer.
            let needs_login =
                (text.starts_with("HTTP 401") || text.starts_with("HTTP 403")) && !oauth_disabled && store.is_some();
            if needs_login {
                match authorize_remote(name, config, store.unwrap()).await {
                    Ok(fresh) => {
                        let mut retry_config = config.clone();
                        retry_config.headers = Some(
                            config
                                .headers
                                .clone()
                                .unwrap_or_default()
                                .into_iter()
                                .chain([("Authorization".into(), format!("Bearer {}", fresh.access_token))])
                                .collect(),
                        );
                        // One retry without re-entering the login (oauth now present in store).
                        let mut retried = Box::pin(connect_remote(name, &retry_config, timeout_value, None)).await;
                        retried.name = entry.name.clone();
                        return retried;
                    }
                    Err(login_error) => {
                        entry.status = "needs_auth".into();
                        entry.error = Some(login_error);
                    }
                }
            } else {
                entry.status = if text.starts_with("HTTP 401") || text.starts_with("HTTP 403") {
                    "needs_auth".into()
                } else {
                    "failed".into()
                };
                entry.error = Some(text);
            }
        }
    }
    entry
}

/// Runs the browser OAuth login for one remote server (TS `McpOAuth.authorize` subset):
/// challenge → discovery → DCR/CIMD → loopback callback → code exchange → persist.
async fn authorize_remote(name: &str, config: &RemoteConfig, store: &Store) -> Result<oauth::Tokens, String> {
    use std::collections::HashMap as Map;
    let headers: Map<String, String> = config.headers.clone().unwrap_or_default();
    let (resource_metadata_url, challenge_scope) = oauth::probe_challenge(&config.url, &headers).await;
    let metadata_url = config
        .oauth
        .as_ref()
        .and_then(|oauth| oauth.get("auth_server_metadata_url"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned);
    let discovery = oauth::discover(&config.url, metadata_url.as_deref(), resource_metadata_url.as_deref()).await?;
    let scope = config
        .oauth
        .as_ref()
        .and_then(|oauth| oauth.get("scope"))
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .or(challenge_scope);
    let static_client = config.oauth.as_ref().and_then(|oauth| {
        oauth.get("client_id").and_then(serde_json::Value::as_str).map(|client_id| oauth::ClientInfo {
            client_id: client_id.to_owned(),
            client_secret: oauth.get("client_secret").and_then(serde_json::Value::as_str).map(ToOwned::to_owned),
            redirect_uris: None,
            raw: oauth.clone(),
        })
    });
    // Loopback listener (ephemeral port unless redirect_uri pins one).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect_path = config
        .oauth
        .as_ref()
        .and_then(|oauth| oauth.get("redirect_uri"))
        .and_then(serde_json::Value::as_str)
        .and_then(|uri| opencode_api_types::js::parse_url(uri).ok())
        .map(|url| url.path().to_owned())
        .unwrap_or_else(|| "/callback".into());
    let registered =
        vec![format!("http://127.0.0.1:{port}{redirect_path}"), format!("http://localhost:{port}{redirect_path}")];
    let client = oauth::register_client(&discovery, &registered, scope.as_deref(), static_client.as_ref()).await?;
    let state = oauth::random_state();
    let (verifier, challenge) = oauth::pkce_pair();
    let auth_url = oauth::authorization_url(
        &discovery,
        &client.client_id,
        &registered[0],
        &state,
        &challenge,
        scope.as_deref(),
        discovery.resource.as_deref(),
    )?;
    eprintln!("Authorize {name} in your browser. This window will close automatically.");
    eprintln!("{auth_url}");
    let receipt = oauth::wait_for_callback(&listener, &redirect_path, &state).await;
    match receipt {
        Ok(mut receipt) => {
            let exchange = oauth::exchange_code(
                &discovery,
                &client,
                &receipt.code,
                &registered[0],
                &verifier,
                discovery.resource.as_deref(),
            )
            .await;
            match exchange {
                Ok(tokens) => {
                    oauth::answer_callback(&mut receipt.socket, None).await;
                    oauth::save_credential(
                        store,
                        name,
                        &config.url,
                        &tokens,
                        Some(&client),
                        Some(&discovery),
                        scope.as_deref(),
                    )
                    .await?;
                    Ok(tokens)
                }
                Err(error) => {
                    oauth::answer_callback(&mut receipt.socket, Some(&error)).await;
                    Err(error)
                }
            }
        }
        Err(error) => Err(error),
    }
}

/// `PUT /api/experimental/mcp/:server`
pub(super) async fn add(
    server: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                opencode_api_types::InvalidRequestError {
                    tag: opencode_api_types::InvalidRequestError::TAG.into(),
                    message: error.to_string(),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match located(query, directory, store).await? {
        Ok((_, root)) => {
            let Some(config_value) = value.get("config") else {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidRequestError {
                        tag: opencode_api_types::InvalidRequestError::TAG.into(),
                        message: "Missing required field: config".into(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            };
            let kind = config_value.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
            // Stop any previous incarnation first (shared slots release by refcount).
            {
                let previous = servers().lock().await.shift_remove(server);
                if let Some(previous) = previous {
                    release_entry(&previous).await;
                }
            }
            let bad = |message: String| {
                json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidRequestError {
                        tag: opencode_api_types::InvalidRequestError::TAG.into(),
                        message,
                        kind: Some("Payload".into()),
                        field: None,
                    },
                )
            };
            let mut entry = match kind {
                "local" => {
                    let config: LocalConfig = match serde_json::from_value(config_value.clone()) {
                        Ok(config) => config,
                        Err(error) => return bad(error.to_string()),
                    };
                    // Pool: join an identical modern connection when one exists.
                    let cwd = config.cwd.clone().filter(|v| !v.is_empty()).unwrap_or_else(|| root.clone());
                    let key = if config.pool == Some(false) || config.disabled == Some(true) {
                        None
                    } else {
                        local_pool_key(&config, &cwd)
                    };
                    if let Some(key) = &key
                        && let Some(mut joined) = pool_join(key).await
                    {
                        joined.name = server.to_owned();
                        joined.pool_key = Some(key.clone());
                        // Retain under this name too (holders +1).
                        let mut guard = pool().lock().await;
                        if let Some(slot) = guard.get_mut(key) {
                            slot.holders += 1;
                        }
                        drop(guard);
                        joined
                    } else if key.is_some() && unpoolable().lock().await.contains_key(key.as_ref().unwrap()) {
                        connect_local(server, &config, &root).await
                    } else {
                        let connected = connect_local(server, &config, &root).await;
                        if let Some(key) = &key
                            && connected.status == "connected"
                            && is_modern(connected.protocol_version.as_deref())
                        {
                            pool_retain(key, &connected).await;
                            let mut connected = connected;
                            connected.pool_key = Some(key.clone());
                            connected
                        } else {
                            if let Some(key) = &key
                                && connected.status == "connected"
                            {
                                // Legacy negotiated: never shared from now on.
                                pool_mark_unpoolable(key, "legacy").await;
                            }
                            connected
                        }
                    }
                }
                "remote" => {
                    let config: RemoteConfig = match serde_json::from_value(config_value.clone()) {
                        Ok(config) => config,
                        Err(error) => return bad(error.to_string()),
                    };
                    // Identity servers are never pooled (TS leaves identity out of the key
                    // precisely because they must not share); `pool: false` opts out.
                    let poolable =
                        config.identity.is_none() && config.pool != Some(false) && config.disabled != Some(true);
                    let credential_id = if poolable {
                        oauth::load_credential(store, server, &config.url).await.map(|(id, _)| id)
                    } else {
                        None
                    };
                    let key = poolable.then(|| remote_pool_key(&config, credential_id.as_deref()));
                    if let Some(key) = &key
                        && let Some(mut joined) = pool_join(key).await
                    {
                        joined.name = server.to_owned();
                        joined.pool_key = Some(key.clone());
                        let mut guard = pool().lock().await;
                        if let Some(slot) = guard.get_mut(key) {
                            slot.holders += 1;
                        }
                        drop(guard);
                        joined
                    } else {
                        let connected = connect_remote(server, &config, config_value.get("timeout"), Some(store)).await;
                        if let Some(key) = &key
                            && connected.status == "connected"
                            && is_modern(connected.protocol_version.as_deref())
                        {
                            pool_retain(key, &connected).await;
                            let mut connected = connected;
                            connected.pool_key = Some(key.clone());
                            connected
                        } else {
                            if let Some(key) = &key
                                && connected.status == "connected"
                            {
                                pool_mark_unpoolable(key, "legacy").await;
                            }
                            connected
                        }
                    }
                }
                _ => return bad(format!("Unknown MCP server type: {kind}")),
            };
            entry.name = server.to_owned();
            servers().lock().await.insert(server.to_owned(), entry);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

/// Releases an entry's connection: shared slots decrement (stopping only at
/// zero holders), private transports stop immediately.
async fn release_entry(entry: &ServerEntry) {
    if let Some(key) = &entry.pool_key {
        pool_release(key).await;
    } else {
        stop_transport(&entry.transport).await;
    }
}

/// `DELETE /api/experimental/mcp/:server`
pub(super) async fn remove(
    server: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok(_) => {
            let guard = servers().lock().await;
            let Some(entry) = guard.get(server) else { return not_found(server) };
            let snapshot = entry.clone();
            drop(guard);
            release_entry(&snapshot).await;
            servers().lock().await.shift_remove(server);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/mcp/:server/connect`
pub(super) async fn connect(
    server: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok(_) => {
            if !servers().lock().await.contains_key(server) {
                return not_found(server);
            }
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/mcp/:server/disconnect`
pub(super) async fn disconnect(
    server: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok(_) => {
            let mut guard = servers().lock().await;
            let Some(entry) = guard.get_mut(server) else { return not_found(server) };
            let transport = entry.transport.take();
            let pool_key = entry.pool_key.take();
            entry.disabled = true;
            entry.status = "disabled".into();
            drop(guard);
            match pool_key {
                Some(key) => pool_release(&key).await,
                None => stop_transport(&transport).await,
            }
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/mcp/:server/app/resource`
pub(super) async fn app_resource(
    server: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                opencode_api_types::InvalidRequestError {
                    tag: opencode_api_types::InvalidRequestError::TAG.into(),
                    message: error.to_string(),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let session_id = value.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("");
            if store.get(session_id).await?.is_none() {
                return super::permission::missing_session_reply(session_id);
            }
            if !servers().lock().await.contains_key(server) {
                return not_found(server);
            }
            let uri = value.get("uri").and_then(serde_json::Value::as_str).unwrap_or("");
            match read_resource(server, uri).await {
                Ok(result) => {
                    // TS shapes each part as `{type, uri, text|blob, mimeType?, _meta?}`.
                    let raw = result.get("contents").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                    let contents: Vec<serde_json::Value> = raw
                        .iter()
                        .map(|part| {
                            let mut out = serde_json::json!({ "type": if part.get("text").is_some() { "text" } else { "blob" }, "uri": part.get("uri").cloned().unwrap_or_default() });
                            if let Some(text) = part.get("text") {
                                out["text"] = text.clone();
                            } else if let Some(blob) = part.get("blob") {
                                out["blob"] = blob.clone();
                            }
                            if let Some(mime) = part.get("mimeType") {
                                out["mimeType"] = mime.clone();
                            }
                            out
                        })
                        .collect();
                    json(
                        StatusCode::OK,
                        serde_json::json!({
                            "location": { "directory": location_ref.directory },
                            "data": { "server": server, "uri": uri, "contents": contents },
                        }),
                    )
                }
                Err(error) => forbidden(error),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/mcp/:server/app/call` (TS `McpTool.appCall`):
/// flag gate, app-visible tool resolution, permission ask, then `tools/call`
/// returning `{isError, content, structuredContent?, _meta?}`; a failed call
/// is a result with `isError`, never an HTTP error.
pub(super) async fn app_call(
    server: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    config: &serde_json::Value,
) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                opencode_api_types::InvalidRequestError {
                    tag: opencode_api_types::InvalidRequestError::TAG.into(),
                    message: error.to_string(),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            if !super::flag::mcp_apps_enabled(&root).await {
                return forbidden("MCP Apps are not enabled".into());
            }
            let name = value.get("name").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let args = value.get("arguments").cloned().unwrap_or_else(|| serde_json::json!({}));
            let session_id = value.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            // Resolve the tool on this server first (TS order: refuse before session).
            let found = {
                let guard = servers().lock().await;
                guard
                    .get(server)
                    .and_then(|entry| {
                        entry
                            .tools
                            .iter()
                            .find(|tool| tool.get("name").and_then(serde_json::Value::as_str) == Some(name.as_str()))
                    })
                    .cloned()
            };
            let Some(tool) = found else {
                return forbidden(format!("MCP server \"{server}\" has no tool \"{name}\" its app can call"));
            };
            let (_, visibility) = app_view(&tool);
            if !visibility.iter().any(|v| v == "app") {
                return forbidden(format!("MCP server \"{server}\" has no tool \"{name}\" its app can call"));
            }
            let Some(session) = store.get(&session_id).await? else {
                return super::permission::missing_session_reply(&session_id);
            };
            // Permission (TS `ask`): the view acts for the user; deny/decline refuse back to it.
            let agent = session.agent.clone().map(|agent| agent.0).unwrap_or_else(|| "build".to_owned());
            let ruleset = super::runner::ruleset_for(config, agent.as_str(), session.permissions.as_ref());
            if let Err(message) =
                super::permission::app_permission_refusal(&ruleset, &normalized_name(&format!("{server}_{name}")))
            {
                return forbidden(message);
            }
            let result = call_tool(server, &name, args).await;
            let data = match result {
                Ok(result) => {
                    let is_error = result.get("isError").and_then(serde_json::Value::as_bool).unwrap_or(false);
                    let mut out = serde_json::json!({
                        "isError": is_error,
                        "content": result.get("content").cloned().unwrap_or_else(|| serde_json::json!([])),
                    });
                    if let Some(structured) = result.get("structuredContent") {
                        out["structuredContent"] = structured.clone();
                    }
                    if let Some(meta) = result.get("_meta") {
                        out["_meta"] = meta.clone();
                    }
                    out
                }
                Err(message) => serde_json::json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": message }],
                }),
            };
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": data,
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/client-mcp/token`
pub(super) async fn client_token(
    query: Option<&str>,
    directory: Option<&str>,
    headers: &hyper::HeaderMap,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let header_ok =
        headers.get("x-opencode-ticket").and_then(|value| value.to_str().ok()).is_some_and(|value| value == "1");
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            if !header_ok {
                return forbidden("Invalid client MCP connect token request".into());
            }
            let name = query
                .and_then(|raw| url::form_urlencoded::parse(raw.as_bytes()).find(|(key, _)| key == "name"))
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            let (ticket, expires_in) = super::tickets::issue(&format!("mcp:{name}"), Some(&root));
            json(
                StatusCode::OK,
                serde_json::json!({
                    "location": { "directory": location_ref.directory },
                    "data": { "ticket": ticket, "expires_in": expires_in },
                }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

async fn stop_transport(transport: &Option<Transport>) {
    match transport {
        Some(Transport::Local { child, .. }) => {
            let mut lock = child.lock().await;
            let _ = lock.kill().await;
        }
        Some(Transport::Remote { http }) if http.session_id.is_some() => {
            let client = opencode_api::transport::http_client();
            let mut request = client.delete(&http.url).header("MCP-Protocol-Version", http.protocol_version.clone());
            if let Some(session) = &http.session_id {
                request = request.header("Mcp-Session-Id", session);
            }
            for (name, value) in &http.headers {
                request = request.header(name, value);
            }
            let _ = opencode_api::transport::fetch(request).await;
        }
        Some(Transport::Remote { .. }) | Some(Transport::ClientWs { .. }) => {}
        None => {}
    }
}

/// One JSON-RPC request against a connected server, over whichever transport it uses.
async fn request(server: &str, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
    let transport = {
        let guard = servers().lock().await;
        let entry = guard.get(server).ok_or_else(|| format!("MCP server not found: {server}"))?;
        entry.transport.clone().ok_or_else(|| format!("MCP server not connected: {server}"))?
    };
    match &transport {
        Transport::Local { writer, reader, .. } => {
            let mut next_id = {
                let guard = servers().lock().await;
                guard.get(server).map(|entry| entry.next_id).unwrap_or(0)
            };
            let mut reader_guard = reader.lock().await;
            let result =
                send_rpc(writer, &mut next_id, method, params, &mut reader_guard, std::time::Duration::from_secs(30))
                    .await
                    .map_err(|error| error.to_string());
            {
                let mut guard = servers().lock().await;
                if let Some(entry) = guard.get_mut(server) {
                    entry.next_id = next_id;
                }
            }
            result
        }
        Transport::Remote { http } => {
            let mut http = http.clone();
            let result = http_rpc(&mut http, method, params, std::time::Duration::from_secs(30))
                .await
                .map_err(|error| error.to_string());
            let mut guard = servers().lock().await;
            if let Some(entry) = guard.get_mut(server)
                && let Some(Transport::Remote { http: stored }) = &mut entry.transport
            {
                *stored = http;
            }
            result
        }
        Transport::ClientWs { outbox, inbox, next_id } => {
            let id = {
                let mut guard = next_id.lock().await;
                *guard += 1;
                *guard
            };
            let (sender, receiver) = tokio::sync::oneshot::channel();
            inbox.lock().await.insert(id, sender);
            let message = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            if outbox.lock().await.send(message.to_string()).is_err() {
                inbox.lock().await.remove(&id);
                return Err(format!("MCP server not connected: {server}"));
            }
            match tokio::time::timeout(std::time::Duration::from_secs(30), receiver).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(format!("MCP server not connected: {server}")),
                Err(_) => {
                    inbox.lock().await.remove(&id);
                    Err(format!("MCP request timed out: {server}"))
                }
            }
        }
    }
}

/// Registers a client-hosted MCP server attached over WS: connected entry
/// whose transport routes session-runner requests through the socket channels.
pub(super) async fn register_client(
    name: &str,
    outbox: Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedSender<String>>>,
    inbox: ClientInbox,
    next_id: Arc<tokio::sync::Mutex<i64>>,
) {
    let mut guard = servers().lock().await;
    guard.insert(
        name.to_owned(),
        ServerEntry {
            name: name.to_owned(),
            status: "connected".into(),
            error: None,
            title: None,
            instructions: None,
            tools: Vec::new(),
            resources: Vec::new(),
            templates: Vec::new(),
            prompts: Vec::new(),
            events: Vec::new(),
            skills: Vec::new(),
            capabilities: serde_json::json!({ "tools": {} }),
            transport: Some(Transport::ClientWs { outbox, inbox, next_id }),
            protocol_version: None,
            next_id: 0,
            disabled: false,
            pool_key: None,
            client_ws: true,
        },
    );
}

/// Removes a client-hosted server (socket closed); pending replies fail.
pub(super) async fn unregister_client(name: &str) {
    let removed = {
        let mut guard = servers().lock().await;
        guard.shift_remove(name)
    };
    let _ = removed;
}

/// Refreshes a client server's tool list after its `tools/list` reply.
pub(super) async fn set_client_tools(name: &str, tools: Vec<serde_json::Value>) {
    let mut guard = servers().lock().await;
    if let Some(entry) = guard.get_mut(name) {
        entry.tools = tools;
    }
}

/// Client capabilities extensions (TS `extensions_capabilities` mirror for WS).
pub(super) fn extensions_capabilities_pub() -> serde_json::Value {
    extensions_capabilities()
}

/// Routes one JSON reply from a client socket back to its waiter (by `id`).
pub(super) async fn client_reply(inbox: &ClientInbox, id: i64, result: Result<serde_json::Value, String>) {
    if let Some(sender) = inbox.lock().await.remove(&id) {
        let _ = sender.send(result);
    }
}

/// Call a tool on a connected server (`tools/call`).
pub(super) async fn call_tool(server: &str, tool: &str, args: serde_json::Value) -> Result<serde_json::Value, String> {
    request(server, "tools/call", serde_json::json!({ "name": tool, "arguments": args })).await
}

/// Read a resource (`resources/read`) returning its contents.
pub(super) async fn read_resource(server: &str, uri: &str) -> Result<serde_json::Value, String> {
    request(server, "resources/read", serde_json::json!({ "uri": uri })).await
}

/// Get a prompt (`prompts/get`). Used by the prompt catalog route later.
#[allow(dead_code)]
pub(super) async fn get_prompt(
    server: &str,
    name: &str,
    arguments: serde_json::Value,
) -> Result<serde_json::Value, String> {
    request(server, "prompts/get", serde_json::json!({ "name": name, "arguments": arguments })).await
}

/// Connected servers' validated skills (`{server, entry}`), TS `MCP.skills()` shape.
pub(super) fn skills_snapshot() -> Option<Vec<(String, serde_json::Value)>> {
    let guard = servers().try_lock().ok()?;
    let mut out = Vec::new();
    for entry in guard.values() {
        if entry.status != "connected" || entry.disabled {
            continue;
        }
        for skill in &entry.skills {
            out.push((entry.name.clone(), skill.clone()));
        }
    }
    Some(out)
}

/// Live `events/list` for one connected server (TS `Connection.events.list`):
/// modern era + events extension only, validated per entry, cached in the
/// entry so `events_snapshot` and later checks reuse it without refetching at
/// connect (TS fetches on demand like this, not at connect).
pub(super) async fn event_types(server: &str) -> Result<Vec<serde_json::Value>, String> {
    let (modern, advertises_events, cached) = {
        let guard = servers().lock().await;
        let Some(entry) = guard.get(server) else {
            return Err(format!("MCP server not found: {server}"));
        };
        if entry.status != "connected" || entry.disabled {
            return Err(format!("MCP server {server} is not connected or offers no events"));
        }
        (
            entry.protocol_version.as_deref() == Some("2026-07-28"),
            advertises(&entry.capabilities, EVENTS_EXTENSION),
            entry.events.clone(),
        )
    };
    if !modern || !advertises_events {
        return Err(format!("MCP server {server} is not connected or offers no events"));
    }
    if !cached.is_empty() {
        return Ok(cached);
    }
    // Fetch live over the entry's transport and cache the validated list.
    let transport = {
        let guard = servers().lock().await;
        guard.get(server).and_then(|entry| entry.transport.clone())
    };
    let raw = match &transport {
        Some(Transport::Remote { http }) => {
            // Remote list via the generic request path (session/headers preserved).
            let mut http = http.clone();
            let mut out = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..100 {
                let mut params = serde_json::json!({});
                if let Some(cursor) = &cursor {
                    params["cursor"] = serde_json::json!(cursor);
                }
                match http_rpc(&mut http, "events/list", params, std::time::Duration::from_secs(30)).await {
                    Ok(result) => {
                        if let Some(items) = result.get("events").and_then(serde_json::Value::as_array) {
                            out.extend(items.iter().cloned());
                        }
                        cursor = result.get("nextCursor").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                        if cursor.is_none() {
                            break;
                        }
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
            out
        }
        Some(Transport::Local { .. }) => {
            let result = request(server, "events/list", serde_json::json!({})).await?;
            result.get("events").and_then(serde_json::Value::as_array).cloned().unwrap_or_default()
        }
        Some(Transport::ClientWs { .. }) => Vec::new(),
        None => return Err(format!("MCP server {server} is not connected or offers no events")),
    };
    let events: Vec<serde_json::Value> = raw.iter().filter_map(decode_event_type).collect();
    {
        let mut guard = servers().lock().await;
        if let Some(entry) = guard.get_mut(server) {
            entry.events = events.clone();
        }
    }
    Ok(events)
}

/// Cached validated event types across connected servers (TS `Connection.events`
/// mirrors). Populated lazily by `event_types` on first live read, never at connect.
pub(super) fn events_snapshot() -> Option<Vec<(String, serde_json::Value)>> {
    let guard = servers().try_lock().ok()?;
    let mut out = Vec::new();
    for entry in guard.values() {
        if entry.status != "connected" || entry.disabled {
            continue;
        }
        for event in &entry.events {
            out.push((entry.name.clone(), event.clone()));
        }
    }
    Some(out)
}

/// Whether a cached snapshot already holds a push type for `server` (used by
/// automation validation before forcing a fresh live read).
#[allow(dead_code)]
pub(super) fn has_cached_push(server: &str, event_name: &str) -> bool {
    events_snapshot().is_some_and(|snapshot| {
        snapshot.iter().any(|(name, event)| {
            name == server
                && event.get("name").and_then(serde_json::Value::as_str) == Some(event_name)
                && event
                    .get("delivery")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|delivery| delivery.iter().any(|item| item.as_str() == Some("push")))
        })
    })
}

/// Resolves a skill id to `(server, entry)`: a listed `<server>:<name>` from the
/// connect-time snapshot, or `<server>:<SKILL.md uri>` confirmed via `skills/get`
/// (TS `McpSkillPlugin.resolve`).
pub(super) async fn resolve_skill(skill_id: &str) -> Option<(String, serde_json::Value)> {
    if let Some(skill) = skills_snapshot()
        && let Some((found_server, found_entry)) = skill.iter().find(|(found_server, entry)| {
            let name =
                entry.get("frontmatter").and_then(|f| f.get("name")).and_then(serde_json::Value::as_str).unwrap_or("");
            let label = found_server.replace('/', "%2F").replace('\\', "%5C");
            skill_id == format!("{label}:{name}")
        })
    {
        return Some((found_server.clone(), found_entry.clone()));
    }
    // `<server>:<uri ending /SKILL.md>`
    let colon = skill_id.find(':')?;
    if colon == 0 {
        return None;
    }
    let (server, uri) = skill_id.split_at(colon);
    let uri = &uri[1..];
    if !uri.ends_with("/SKILL.md") {
        return None;
    }
    let entry = get_skill(server, uri).await.ok()?;
    Some((server.to_owned(), entry))
}

/// One skill by URI (`skills/get`), validated like the SDK.
pub(super) async fn get_skill(server: &str, uri: &str) -> Result<serde_json::Value, String> {
    let result = request(server, "skills/get", serde_json::json!({ "uri": uri })).await?;
    let skill = result.get("skill").cloned().ok_or_else(|| format!("skills/get returned no skill for {uri}"))?;
    decode_skill(&skill).ok_or_else(|| format!("skills/get returned an invalid entry for {uri}"))
}

/// Reads one file of a skill (`resources/read`) verifying size/digest/frontmatter
/// for listed files, like the SDK `SkillsClient.read`.
pub(super) async fn read_skill_file(
    server: &str,
    entry: &serde_json::Value,
    r#ref: Option<&str>,
) -> Result<serde_json::Value, String> {
    let skill_uri = entry.get("uri").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let root = skill_uri.trim_end_matches("/SKILL.md").to_owned();
    let (target_uri, listed) = match r#ref {
        None => (skill_uri.clone(), None),
        Some(reference) => {
            let uri =
                if reference.starts_with("http://") || reference.starts_with("https://") || reference.contains("://") {
                    reference.to_owned()
                } else {
                    format!("{root}/{}", reference.trim_start_matches('/'))
                };
            let listed = entry.get("resources").and_then(serde_json::Value::as_array).and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("uri").and_then(serde_json::Value::as_str) == Some(uri.as_str()))
                    .cloned()
            });
            (uri, listed)
        }
    };
    let result = request(server, "resources/read", serde_json::json!({ "uri": target_uri })).await?;
    let contents = result.get("contents").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let content = contents
        .iter()
        .find(|part| part.get("uri").and_then(serde_json::Value::as_str) == Some(target_uri.as_str()))
        .or_else(|| contents.first())
        .ok_or_else(|| format!("resources/read returned no contents for {target_uri}"))?;
    let bytes: Vec<u8> = match (
        content.get("text").and_then(serde_json::Value::as_str),
        content.get("blob").and_then(serde_json::Value::as_str),
    ) {
        (Some(text), _) => text.as_bytes().to_vec(),
        (None, Some(blob)) => {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, blob).map_err(|e| e.to_string())?
        }
        _ => Vec::new(),
    };
    if let Some(listed) = &listed {
        if let Some(size) = listed.get("size").and_then(serde_json::Value::as_u64)
            && bytes.len() as u64 != size
        {
            return Err(format!("{target_uri} is {} bytes; the skill entry lists {size}", bytes.len()));
        }
        if let Some(expected) = listed.get("digest").and_then(serde_json::Value::as_str) {
            let actual = format!("sha256:{}", hex_digest(&bytes));
            if actual != expected {
                return Err(format!("{target_uri} digest mismatch"));
            }
        }
    }
    let mut out = serde_json::json!({ "uri": target_uri, "bytes": bytes.len(), "verified": listed.is_some() });
    if let Some(text) = content.get("text").and_then(serde_json::Value::as_str) {
        out["text"] = serde_json::json!(text);
    }
    if let Some(mime) = content.get("mimeType").and_then(serde_json::Value::as_str) {
        out["mimeType"] = serde_json::json!(mime);
    }
    Ok(out)
}

fn hex_digest(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn normalized_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// MCP guidance summaries for system selection (TS `Mcp.instructions` subset):
/// only connected, non-disabled servers with instructions and ≥1 tool.
pub(super) fn instructions_snapshot() -> Vec<(String, String)> {
    let Ok(guard) = servers().try_lock() else { return Vec::new() };
    let mut out: Vec<(String, String)> = guard
        .values()
        .filter(|entry| entry.status == "connected" && !entry.disabled && !entry.tools.is_empty())
        .filter_map(|entry| entry.instructions.as_ref().map(|text| (entry.name.clone(), text.clone())))
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Synchronous snapshot of connected tools for tool construction
/// (`(effective, server, tool, description, schema)`); empty when contended.
#[allow(clippy::type_complexity)]
pub(super) fn servers_try_lock() -> Option<Vec<(String, String, String, String, serde_json::Value)>> {
    let guard = servers().try_lock().ok()?;
    let mut out = Vec::new();
    for entry in guard.values() {
        if entry.status != "connected" || entry.disabled {
            continue;
        }
        for tool in &entry.tools {
            let name = tool.get("name").and_then(serde_json::Value::as_str).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            out.push((
                format!("{}_{}", normalized_name(&entry.name.replace('.', "_")), normalized_name(name)),
                entry.name.clone(),
                name.to_owned(),
                tool.get("description").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
                tool.get("inputSchema").cloned().unwrap_or_else(|| serde_json::json!({ "type": "object" })),
            ));
        }
    }
    Some(out)
}
