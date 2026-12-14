//! Real execution of local third-party server plugins in psychoscript.
//!
//! TS loads a local plugin's server entrypoint, decodes its default export
//! (`{id, effect}` or `{id, setup}`) and runs the setup against the plugin
//! host. The preview now does the same for the host surface it implements:
//! the module is compiled and executed in a confined psychoscript VM with a
//! loader scoped to the plugin's own files, the default export is validated
//! exactly like TS `PluginModule.loadServer`, and `setup`/`effect` runs
//! against a host whose tool/command/storage/event registrations land in
//! Rust state. Registered tools stay callable: each activation keeps a
//! psychoscript session whose top level returns `callTool(name, input)`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use psychoscript::{Data, HostFunction, HostValue, Runtime};
use psychoscript_std::modules::{LoadedModule, ModuleLoader, Modules};

pub(super) const LOAD_ERROR: &str =
    "Plugin must export a default definition with an id and an effect or setup function.";

/// Live host services for plugin effects (`session.prompt`): the preview
/// process's store/coordinator/bus, installed by the HTTP dispatch so a
/// plugin activation can prompt outside any drain.
pub(super) struct HostServices {
    pub(super) store: super::session_store::Store,
    pub(super) coordinator: super::coordinator::Coordinator,
    pub(super) bus: super::event_bus::EventBus,
    pub(super) ai_client: opencode_ai::Client,
    pub(super) config: Arc<serde_json::Value>,
}

static HOST_SERVICES: OnceLock<Mutex<Option<Arc<HostServices>>>> = OnceLock::new();

pub(super) fn set_host_services(services: HostServices) {
    let slot = HOST_SERVICES.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(Arc::new(services));
    }
}

pub(super) fn host_services() -> Option<Arc<HostServices>> {
    HOST_SERVICES.get().and_then(|slot| slot.lock().ok()).and_then(|g| g.clone())
}

const ENTRY_MODULE: &str = "opencode:entry";
const MAX_FILES: usize = 256;
const MAX_FILE_BYTES: usize = 1 << 20;

/// A tool a plugin registered during setup.
#[derive(Debug, Clone)]
pub(super) struct RegisteredTool {
    pub(super) id: String,
    pub(super) description: String,
    pub(super) input_schema: serde_json::Value,
}

/// A command a plugin registered during setup (`ctx.command.transform`).
#[derive(Debug, Clone)]
pub(super) struct RegisteredCommand {
    pub(super) name: String,
    pub(super) description: Option<String>,
}

/// A successfully executed local plugin.
#[allow(dead_code)]
pub(super) struct LoadedPlugin {
    pub(super) id: String,
    pub(super) tools: Vec<RegisteredTool>,
    /// Hook names the plugin subscribed to (`tool.hook("execute.before", …)`).
    pub(super) hooks: Vec<String>,
    /// Commands the plugin registered (`ctx.command.transform`).
    pub(super) commands: Vec<RegisteredCommand>,
    /// The live session (shared with tool calls below).
    session: Arc<Mutex<psychoscript::Session>>,
    runtime: Runtime,
}

impl LoadedPlugin {
    /// Fires one hook (`execute.before`/`execute.after`) through the
    /// plugin's session and returns the (possibly mutated) payload.
    pub(super) async fn call_hook(&self, name: &str, payload: serde_json::Value) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&payload)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callHook", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Executes one registered command through the plugin's own session
    /// with the TS invocation shape `{sessionID, prompt, delivery}`.
    pub(super) async fn call_command(
        &self,
        name: &str,
        invocation: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&invocation)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callCommand", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Invokes one RPC handler this plugin registered, through its own
    /// session (`callRpcHandler(name, input)`). Declared errors raised via
    /// `ctx.error(type, message, data)` come back tagged `__rpc_error`.
    pub(super) async fn call_rpc_handler(
        &self,
        method: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(method)), Data::from_json(&input)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callRpcHandler", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Executes one registered web-search provider through its own session.
    pub(super) async fn call_websearch_execute(&self, query: &str) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(query))];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callWebSearchProvider", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Invokes one worktree strategy operation (`create`/`remove`/`list`)
    /// this plugin registered, through its own session.
    pub(super) async fn call_worktree_strategy(
        &self,
        op: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(op)), Data::from_json(&input)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callWorktreeStrategy", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Runs one registered tool through the plugin's own session.
    pub(super) async fn call_tool(&self, name: &str, input: serde_json::Value) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&input)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callTool", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }
}

struct Loader {
    open: Mutex<Option<Vec<(String, String)>>>,
}

fn join(dir: &str, rest: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in rest.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

impl ModuleLoader for Loader {
    fn load(&self, referrer: Option<&str>, specifier: &str) -> Result<Option<LoadedModule>, String> {
        let open = self.open.lock().map_err(|_| "plugin loader poisoned".to_string())?;
        let Some(files) = open.as_ref() else {
            return Err(format!("{specifier} cannot load after the plugin is built"));
        };
        let from = referrer.and_then(|at| at.rsplit_once('/')).map_or("", |(dir, _)| dir);
        let path = specifier
            .strip_prefix("./")
            .or_else(|| specifier.starts_with("../").then_some(specifier))
            .and_then(|rest| join(from, rest));
        let found = path.and_then(|p| files.iter().find(|(file, _)| file == &p));
        let Some((id, code)) = found else {
            return Err(format!("{specifier} is not one of the plugin's files"));
        };
        Ok(Some(LoadedModule::Source { id: id.clone(), code: code.clone(), typescript: false }))
    }
}

fn is_source(name: &str) -> bool {
    name.ends_with(".js") || name.ends_with(".mjs") || name.ends_with(".cjs") || name.ends_with(".json")
}

/// Reads `target` (file or package directory) into loader files keyed by
/// POSIX-relative path. Returns (files, entry relative path).
async fn read_tree(target: &Path) -> Result<(Vec<(String, String)>, String), String> {
    let root = if target.is_dir() {
        target.to_path_buf()
    } else {
        target.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
    };
    let entry_name = entry_relative(target).await;
    let mut files: Vec<(String, String)> = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<PathBuf> = Vec::new();
        let mut read = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
        while let Ok(Some(entry)) = read.next_entry().await {
            entries.push(entry.path());
        }
        entries.sort();
        // Keep the walk shallow and bounded: plugin dirs are small.
        if files.len() >= MAX_FILES {
            break;
        }
        for path in entries {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if name == "node_modules" || name.starts_with('.') {
                continue;
            }
            let meta = tokio::fs::metadata(&path).await.ok();
            match meta {
                Some(m) if m.is_dir() => stack.push(path),
                Some(m) if m.is_file() && m.len() <= MAX_FILE_BYTES as u64 && is_source(&name) => {
                    let rel = path
                        .strip_prefix(&root)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| name.clone());
                    let text = tokio::fs::read_to_string(&path).await.map_err(|e| e.to_string())?;
                    files.push((rel, text));
                }
                _ => continue,
            }
        }
    }
    // The entry must be present under its relative id.
    if !files.iter().any(|(id, _)| *id == entry_name) {
        return Err("Plugin entrypoint not found".to_owned());
    }
    Ok((files, entry_name))
}

/// The entrypoint's path relative to the plugin root (TS `Host.resolve`
/// subset: package.json exports/main, else index/server files).
async fn entry_relative(target: &Path) -> String {
    if target.is_file() {
        return target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let package = target.join("package.json");
    if let Ok(text) = tokio::fs::read_to_string(&package).await
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
    {
        let main = value
            .pointer("/exports/./")
            .or_else(|| value.pointer("/exports/."))
            .and_then(serde_json::Value::as_str)
            .or_else(|| value.get("main").and_then(serde_json::Value::as_str))
            .or_else(|| value.get("module").and_then(serde_json::Value::as_str));
        if let Some(rel) = main {
            let rel = rel.strip_prefix("./").unwrap_or(rel).to_owned();
            if target.join(&rel).is_file() {
                return rel;
            }
        }
    }
    for name in ["index.js", "index.mjs", "index.cjs", "server.js", "server.mjs"] {
        if target.join(name).is_file() {
            return name.to_owned();
        }
    }
    "server.js".to_owned()
}

/// Runs deep tokio work on a blocking thread with its own runtime and
/// returns its result over a oneshot. Spawning onto the ambient runtime
/// from inside the VM's driver does not progress (the driver parks the
/// worker), so `session.generate/move/context` go through here — the
/// same isolation the script carrier's pump uses.
async fn run_deep<F, Fut, T>(work: F) -> Result<T, String>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
        let value = match runtime {
            Ok(runtime) => Ok(runtime.block_on(work())),
            Err(error) => Err(error.to_string()),
        };
        let _ = tx.send(value);
    });
    rx.await.map_err(|_| "host task ended".to_owned())?
}

fn host_err(message: String) -> psychoscript::HostValue {
    psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(message)))
}

/// Plugin RPC registry (TS `Rpc.register`): rpc id → owning activation +
/// method names. Handlers themselves stay in the owner's JS session
/// (`callRpcHandler` export); the registry carries only data.
pub(super) struct RpcRegistryEntry {
    pub(super) owner: Arc<LoadedPlugin>,
    pub(super) methods: Vec<String>,
}

static RPC_REGISTRY: OnceLock<Mutex<indexmap::IndexMap<String, RpcRegistryEntry>>> = OnceLock::new();

fn rpc_registry() -> &'static Mutex<indexmap::IndexMap<String, RpcRegistryEntry>> {
    RPC_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new()))
}

pub(super) fn register_rpc(id: String, owner: Arc<LoadedPlugin>, methods: Vec<String>) {
    if let Ok(mut guard) = rpc_registry().lock() {
        guard.insert(id, RpcRegistryEntry { owner, methods });
    }
}

/// Web-search provider registry (TS `WebSearch`): id → owning activation.
/// `execute` stays in the owner's JS session (`callWebSearchProvider`).
pub(super) struct WebSearchRegistryEntry {
    pub(super) owner: Arc<LoadedPlugin>,
    pub(super) name: String,
}

static WEBSEARCH_REGISTRY: OnceLock<Mutex<indexmap::IndexMap<String, WebSearchRegistryEntry>>> = OnceLock::new();

fn websearch_registry() -> &'static Mutex<indexmap::IndexMap<String, WebSearchRegistryEntry>> {
    WEBSEARCH_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new()))
}

pub(super) fn register_websearch_provider(id: String, owner: Arc<LoadedPlugin>, name: String) {
    if let Ok(mut guard) = websearch_registry().lock() {
        guard.insert(id, WebSearchRegistryEntry { owner, name });
    }
}

/// Listed providers sorted by name (TS `providers()`), for the HTTP route
/// and the plugin host.
pub(super) fn websearch_providers() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = websearch_registry()
        .lock()
        .map(|guard| guard.iter().map(|(id, entry)| (id.clone(), entry.name.clone())).collect())
        .unwrap_or_default();
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// Runs one provider's execute (TS `WebSearch.query` provider execution):
/// `Ok(results)` or the typed failure kind + message.
pub(super) async fn call_websearch_provider(provider_id: &str, query: &str) -> Result<serde_json::Value, String> {
    let owner = websearch_registry().lock().ok().and_then(|guard| guard.get(provider_id).map(|e| e.owner.clone()));
    let Some(owner) = owner else {
        return Err(format!("__provider_not_found__:{provider_id}"));
    };
    owner.call_websearch_execute(query).await
}

/// Worktree strategy registry (TS `WorktreeStrategies`): strategy id →
/// owning activation. The last registered strategy wins for create;
/// remove/list dispatch by the recorded strategy id. Implementations
/// stay in the owner's JS session (`callWorktreeStrategy`).
pub(super) struct WorktreeRegistryEntry {
    pub(super) owner: Arc<LoadedPlugin>,
}

static WORKTREE_REGISTRY: OnceLock<Mutex<indexmap::IndexMap<String, WorktreeRegistryEntry>>> = OnceLock::new();

fn worktree_registry() -> &'static Mutex<indexmap::IndexMap<String, WorktreeRegistryEntry>> {
    WORKTREE_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new()))
}

pub(super) fn register_worktree_strategy(id: String, owner: Arc<LoadedPlugin>) {
    if let Ok(mut guard) = worktree_registry().lock() {
        guard.insert(id, WorktreeRegistryEntry { owner });
    }
}

/// The active (most recently registered) worktree strategy, if any.
pub(super) fn active_worktree_strategy() -> Option<(String, Arc<LoadedPlugin>)> {
    worktree_registry()
        .lock()
        .ok()
        .and_then(|mut guard| guard.last_entry().map(|e| (e.key().clone(), e.get().owner.clone())))
}

pub(super) fn worktree_strategy_owner(id: &str) -> Option<Arc<LoadedPlugin>> {
    worktree_registry().lock().ok().and_then(|guard| guard.get(id).map(|e| e.owner.clone()))
}

/// Dispatches one RPC call (TS `Rpc.call`): unavailable / method-not-found
/// / handler result-or-declared-error mapping.
pub(super) async fn call_rpc(
    rpc_id: &str,
    method: &str,
    input: serde_json::Value,
) -> Result<serde_json::Value, (String, String, Option<serde_json::Value>)> {
    let entry = rpc_registry().lock().ok().and_then(|g| g.get(rpc_id).map(|e| (e.owner.clone(), e.methods.clone())));
    let Some((owner, methods)) = entry else {
        return Err(("rpc.unavailable".to_owned(), format!("RPC is unavailable: {rpc_id}"), None));
    };
    if !methods.iter().any(|m| m == method) {
        return Err(("rpc.method_not_found".to_owned(), format!("Unknown RPC method: {rpc_id}.{method}"), None));
    }
    match owner.call_rpc_handler(method, input).await {
        Ok(value) => {
            if let Some(declared) = value.get("__rpc_error") {
                let ty = declared.get("type").and_then(serde_json::Value::as_str).unwrap_or("rpc.internal").to_owned();
                let message =
                    declared.get("message").and_then(serde_json::Value::as_str).unwrap_or("RPC call failed").to_owned();
                let data = declared.get("data").cloned();
                Err((ty, message, data))
            } else {
                Ok(value)
            }
        }
        Err(message) => Err(("rpc.internal".to_owned(), message, None)),
    }
}

struct Capture {
    tools: Vec<RegisteredTool>,
    hooks: Vec<String>,
    commands: Vec<RegisteredCommand>,
    /// RPC definitions registered during setup: (rpc id, method names).
    rpcs: Vec<(String, Vec<String>)>,
    /// Web-search providers registered during setup: (id, name).
    websearch_providers: Vec<(String, String)>,
    /// Worktree strategy ids registered during setup, in registration order.
    worktree_strategies: Vec<String>,
    storage: HashMap<String, serde_json::Value>,
    plugin_id: String,
    /// Location root the plugin was loaded for (catalog-backed host reads).
    root: String,
}

/// Builds the host object handed to `setup(ctx)`: only the domains the
/// preview implements record into `capture`; everything else is an inert
/// callable namespace so a typical setup body runs to completion.
fn host_value(capture: &Arc<Mutex<Capture>>) -> HostValue {
    let cap_tool = capture.clone();
    let tool_register = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(tool) = args.first() {
            let name = tool.get("id").and_then(|v| v.get("name")).and_then(|v| v.as_str()).unwrap_or("");
            let id = if name.is_empty() {
                tool.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned()
            } else {
                name.to_owned()
            };
            let description = tool.get("description").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            let input_schema = tool.get("input").and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let mut guard = cap_tool.lock().unwrap();
            if !id.is_empty() && !guard.tools.iter().any(|t| t.id == id) {
                guard.tools.push(RegisteredTool { id, description, input_schema });
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_hook = capture.clone();
    let tool_hook = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(name) = args.first().and_then(|v| v.as_str()) {
            cap_hook.lock().unwrap().hooks.push(name.to_owned());
        }
        Ok(HostValue::Undefined)
    });
    let cap_command = capture.clone();
    let command_register = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(command) = args.first() {
            let name = command.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            if !name.is_empty() {
                let description = command.get("description").and_then(|v| v.as_str()).map(ToOwned::to_owned);
                let mut guard = cap_command.lock().unwrap();
                if !guard.commands.iter().any(|c| c.name == name) {
                    guard.commands.push(RegisteredCommand { name, description });
                }
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_get = capture.clone();
    let storage_get = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let key = args.first().and_then(|v| v.as_str()).unwrap_or("");
        let guard = cap_get.lock().unwrap();
        Ok(match guard.storage.get(key) {
            Some(value) => HostValue::from_json(&psychoscript::Json::from(value.clone())),
            None => HostValue::Null,
        })
    });
    let cap_set = capture.clone();
    let storage_set = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let key = args.first().and_then(|v| v.as_str()).unwrap_or("").to_owned();
        let value = args.get(1).and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        cap_set.lock().unwrap().storage.insert(key, value);
        Ok(HostValue::Undefined)
    });
    let cap_del = capture.clone();
    let storage_remove = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let key = args.first().and_then(|v| v.as_str()).unwrap_or("");
        cap_del.lock().unwrap().storage.remove(key);
        Ok(HostValue::Undefined)
    });
    let cap_rpc = capture.clone();
    let rpc_register = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(definition) = args.first() {
            let id = definition.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            let methods: Vec<String> = definition
                .get("methods")
                .and_then(|v| v.to_json())
                .and_then(|v| v.as_object().map(|obj| obj.keys().cloned().collect()))
                .unwrap_or_default();
            if !id.is_empty() {
                let mut guard = cap_rpc.lock().unwrap();
                if !guard.rpcs.iter().any(|(existing, _)| *existing == id) {
                    guard.rpcs.push((id, methods));
                }
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_websearch = capture.clone();
    let websearch_register = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(definition) = args.first() {
            let id = definition.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            let name = definition.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            if !id.is_empty() {
                let mut guard = cap_websearch.lock().unwrap();
                if !guard.websearch_providers.iter().any(|(existing, _)| *existing == id) {
                    guard.websearch_providers.push((id, name));
                }
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_worktree = capture.clone();
    let worktree_register = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(definition) = args.first() {
            let id = definition.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            if !id.is_empty() {
                let mut guard = cap_worktree.lock().unwrap();
                if !guard.worktree_strategies.iter().any(|existing| *existing == id) {
                    guard.worktree_strategies.push(id);
                }
            }
        }
        Ok(HostValue::Undefined)
    });
    // `worktree.record`: persist a strategy-created/removed directory
    // (bridge-side strategy execution notifies Rust here).
    let worktree_record = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let project_id = input.get("projectID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let directory = input.get("directory").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let strategy = input.get("strategy").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let removed = input.get("removed").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let Some(services) = host_services() else {
            return Ok(psychoscript::HostValue::Undefined);
        };
        let store = services.store.clone();
        let bus = services.bus.clone();
        let _ = run_deep(move || async move {
            if removed {
                let _ = store.worktree_delete(&project_id, &directory).await;
            } else {
                let _ = store.worktree_record(&project_id, &directory, strategy.as_deref(), true).await;
            }
            super::event_bus::publish_worktree_updated(&bus, &project_id);
            Ok::<(), String>(())
        })
        .await;
        Ok(psychoscript::HostValue::Undefined)
    });
    let cap_finish = capture.clone();
    let finish = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(id) = args.first().and_then(|v| v.as_str()) {
            cap_finish.lock().unwrap().plugin_id = id.to_owned();
        }
        Ok(HostValue::Undefined)
    });
    // `session.prompt`: admit a user prompt through the preview's own
    // durable admission (same path as `POST /api/session/:id/prompt`).
    let session_prompt = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let prompt_obj = input.get("prompt").cloned().unwrap_or_else(|| input.clone());
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let text = prompt_obj.get("text").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let delivery = match input.get("delivery").and_then(serde_json::Value::as_str) {
            Some("queue") => opencode_api_types::SessionInboxDelivery::Queue,
            _ => opencode_api_types::SessionInboxDelivery::Steer,
        };
        let metadata = prompt_obj
            .get("metadata")
            .and_then(serde_json::Value::as_object)
            .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<indexmap::IndexMap<_, _>>());
        let services = host_services();
        let store = match (&services, super::runner::active_store_for_synthetic()) {
            (Some(svc), _) => svc.store.clone(),
            (None, Some(store)) => store,
            (None, None) => {
                return Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(
                    "no active session store",
                ))));
            }
        };
        let id = format!("msg_{}", opencode_api::id::ascending());
        let item = opencode_api_types::SessionInboxUser {
            id: id.clone().into(),
            session_id: session_id.clone().into(),
            time: Default::default(),
            r#type: Default::default(),
            payload: opencode_api_types::SessionInboxUserPayload {
                text,
                files: None,
                agents: None,
                skills: None,
                metadata,
            },
            delivery: delivery.clone(),
        };
        match store.admit(item).await {
            Ok(Ok(admitted)) => {
                let bus = services
                    .as_ref()
                    .map(|svc| svc.bus.clone())
                    .or_else(|| super::runner::active_ask_pub().map(|(_, _, bus)| bus));
                if let Some(bus) = &bus {
                    super::event_bus::publish_inbox_enqueued(
                        bus,
                        &session_id,
                        &admitted.id.0,
                        super::event_bus::user_inbox_item(admitted.payload.clone(), admitted.delivery.clone()),
                    );
                }
                let coordinator =
                    services.as_ref().map(|svc| svc.coordinator.clone()).or_else(super::runner::active_coordinator);
                if let Some(coordinator) = &coordinator {
                    let scope = match delivery {
                        opencode_api_types::SessionInboxDelivery::Queue => super::coordinator::Promotable::Input,
                        _ => super::coordinator::Promotable::Steer,
                    };
                    coordinator.wake(&session_id, scope).await;
                }
                Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&admitted).unwrap_or(serde_json::Value::Null),
                )))
            }
            Ok(Err(_)) => {
                Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new("prompt admission rejected"))))
            }
            Err(error) => {
                Err(psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(error.to_string()))))
            }
        }
    });
    // `session.create/get/switchAgent/switchModel`: the same store paths
    // as the HTTP routes, over the installed host services.
    let session_create = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let create: super::session::Create = match serde_json::from_value(input) {
            Ok(create) => create,
            Err(error) => return Err(host_err(error.to_string())),
        };
        match super::session::create_from_input(create, &services.store).await {
            Ok(session) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&session).unwrap_or(serde_json::Value::Null),
            ))),
            Err(reply) => Err(host_err(format!(
                "session create failed: {}",
                reply.map(|(_, body)| String::from_utf8_lossy(&body).trim().to_owned()).unwrap_or_default()
            ))),
        }
    });
    let session_get = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("");
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        match services.store.get(session_id).await {
            Ok(Some(session)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&session).unwrap_or(serde_json::Value::Null),
            ))),
            Ok(None) => Err(host_err(format!("Session not found: {session_id}"))),
            Err(error) => Err(host_err(error.to_string())),
        }
    });
    let session_switch_agent = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let agent_name = input.get("agent").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = &services.store;
        let Some(session) = (match store.get(&session_id).await {
            Ok(found) => found,
            Err(error) => return Err(host_err(error.to_string())),
        }) else {
            return Err(host_err(format!("Session not found: {session_id}")));
        };
        let current = match &session.agent {
            Some(agent) => Some(agent.clone()),
            None => match store.last_assistant_agent(&session_id).await {
                Ok(Some(Some(agent))) => Some(agent),
                _ => None,
            },
        };
        let agent_id: opencode_api_types::AgentID = agent_name.clone().into();
        if current.as_ref() == Some(&agent_id) {
            return Ok(psychoscript::HostValue::Undefined);
        }
        let previous = session.agent.clone();
        match store
            .update_session(
                &session_id,
                super::session_store::SessionPatch { agent: Some(agent_id.clone()), ..Default::default() },
            )
            .await
        {
            Ok(Some(_)) => {
                super::event_bus::publish_agent_selected(&services.bus, &session_id, agent_id, previous);
                Ok(psychoscript::HostValue::Undefined)
            }
            Ok(None) => Err(host_err(format!("Session not found: {session_id}"))),
            Err(error) => Err(host_err(error.to_string())),
        }
    });
    let session_switch_model = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let model: opencode_api_types::ModelRef =
            match input.get("model").cloned().and_then(|v| serde_json::from_value(v).ok()) {
                Some(model) => model,
                None => return Err(host_err("switchModel requires a model".to_owned())),
            };
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = &services.store;
        let Some(session) = (match store.get(&session_id).await {
            Ok(found) => found,
            Err(error) => return Err(host_err(error.to_string())),
        }) else {
            return Err(host_err(format!("Session not found: {session_id}")));
        };
        fn variant_of(model: &opencode_api_types::ModelRef) -> &str {
            model.variant.as_deref().filter(|v| !v.is_empty()).unwrap_or("default")
        }
        if let Some(current) = &session.model
            && current.provider_id == model.provider_id
            && current.id == model.id
            && variant_of(current) == variant_of(&model)
        {
            return Ok(psychoscript::HostValue::Undefined);
        }
        let previous = session.model.clone();
        match store
            .update_session(
                &session_id,
                super::session_store::SessionPatch { model: Some(model.clone()), ..Default::default() },
            )
            .await
        {
            Ok(Some(_)) => {
                super::event_bus::publish_model_selected(&services.bus, &session_id, model, previous);
                Ok(psychoscript::HostValue::Undefined)
            }
            Ok(None) => Err(host_err(format!("Session not found: {session_id}"))),
            Err(error) => Err(host_err(error.to_string())),
        }
    });
    // `session.list/remove/interrupt/update/synthetic`: Store/coordinator
    // paths mirroring the HTTP routes (including their events).
    let session_list = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let limit = input.get("limit").and_then(serde_json::Value::as_u64).unwrap_or(50).max(1) as usize;
        let parent_id = match input.get("parentID") {
            Some(serde_json::Value::Null) => Some(None),
            Some(value) => value.as_str().map(|text| Some(text.to_owned())),
            None => None,
        };
        match services
            .store
            .list_sessions(
                limit,
                input.get("order").and_then(serde_json::Value::as_str),
                input.get("search").and_then(serde_json::Value::as_str),
                parent_id.as_ref().map(|v| v.as_deref()),
                input.get("archived").and_then(serde_json::Value::as_bool),
                input.get("directory").and_then(serde_json::Value::as_str),
                input.get("project").and_then(serde_json::Value::as_str),
                input.get("subpath").and_then(serde_json::Value::as_str),
                None,
            )
            .await
        {
            Ok(rows) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&rows).unwrap_or(serde_json::Value::Null),
            ))),
            Err(error) => Err(host_err(error.to_string())),
        }
    });
    let session_remove = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        services.coordinator.interrupt(&session_id, false).await;
        services.coordinator.await_idle(&session_id).await;
        super::permission::settle_session(&session_id, &services.bus).await;
        match services.store.remove_session(&session_id).await {
            Ok(true) => {
                super::event_bus::publish_deleted(&services.bus, &session_id);
                Ok(psychoscript::HostValue::Undefined)
            }
            Ok(false) => Err(host_err(format!("Session not found: {session_id}"))),
            Err(error) => Err(host_err(error.to_string())),
        }
    });
    let session_interrupt = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let resume = input.get("resume").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        if services.store.get(&session_id).await.map_err(|e| host_err(e.to_string()))?.is_none() {
            return Err(host_err(format!("Session not found: {session_id}")));
        }
        let interrupted = services.coordinator.interrupt(&session_id, resume).await;
        Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
            serde_json::json!({ "interrupted": interrupted }),
        )))
    });
    let session_update = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = &services.store;
        let bus = &services.bus;
        if store.get(&session_id).await.map_err(|e| host_err(e.to_string()))?.is_none() {
            return Err(host_err(format!("Session not found: {session_id}")));
        }
        if let Some(title) = input.get("title").and_then(serde_json::Value::as_str) {
            if title.is_empty() {
                // Empty title regenerates (best-effort like the HTTP route);
                // the ai client/config are not in host services, so skip.
            } else {
                match store
                    .update_session(
                        &session_id,
                        super::session_store::SessionPatch { title: Some(title.to_owned()), ..Default::default() },
                    )
                    .await
                {
                    Ok(Some(_)) => super::event_bus::publish_renamed(bus, &session_id, title),
                    Ok(None) => return Err(host_err(format!("Session not found: {session_id}"))),
                    Err(error) => return Err(host_err(error.to_string())),
                }
            }
        }
        if let Some(metadata) = input.get("metadata").cloned() {
            let metadata: Option<opencode_api_types::SessionMetadata> = serde_json::from_value(metadata).ok();
            if let Some(metadata) = metadata {
                match store
                    .update_session(
                        &session_id,
                        super::session_store::SessionPatch { metadata: Some(metadata.clone()), ..Default::default() },
                    )
                    .await
                {
                    Ok(Some(_)) => super::event_bus::publish_metadata_updated(bus, &session_id, metadata),
                    Ok(None) => return Err(host_err(format!("Session not found: {session_id}"))),
                    Err(error) => return Err(host_err(error.to_string())),
                }
            }
        }
        if let Some(permissions) = input.get("permissions").cloned() {
            let permissions: Option<opencode_api_types::PermissionRuleset> = serde_json::from_value(permissions).ok();
            if let Some(permissions) = permissions {
                match store
                    .update_session(
                        &session_id,
                        super::session_store::SessionPatch {
                            permissions: Some(permissions.clone()),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    Ok(Some(_)) => super::event_bus::publish_permissions_updated(bus, &session_id, permissions),
                    Ok(None) => return Err(host_err(format!("Session not found: {session_id}"))),
                    Err(error) => return Err(host_err(error.to_string())),
                }
            }
        }
        if let Some(archived) = input.get("archived").and_then(serde_json::Value::as_bool) {
            let current = store.get(&session_id).await.map_err(|e| host_err(e.to_string()))?;
            let already = current.as_ref().is_some_and(|session| session.time.archived.is_some());
            if already != archived {
                match store
                    .update_session(
                        &session_id,
                        super::session_store::SessionPatch { archived: Some(archived), ..Default::default() },
                    )
                    .await
                {
                    Ok(Some(_)) => super::event_bus::publish_archived(bus, &session_id, archived),
                    Ok(None) => return Err(host_err(format!("Session not found: {session_id}"))),
                    Err(error) => return Err(host_err(error.to_string())),
                }
            }
        }
        Ok(psychoscript::HostValue::Undefined)
    });
    let session_synthetic = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let text = input.get("text").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let description = input.get("description").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let delivery = match input.get("delivery").and_then(serde_json::Value::as_str) {
            Some("queue") => opencode_api_types::SessionInboxDelivery::Queue,
            _ => opencode_api_types::SessionInboxDelivery::Steer,
        };
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let Some(session) = (match services.store.get(&session_id).await {
            Ok(found) => found,
            Err(error) => return Err(host_err(error.to_string())),
        }) else {
            return Err(host_err(format!("Session not found: {session_id}")));
        };
        let metadata = input
            .get("metadata")
            .and_then(serde_json::Value::as_object)
            .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<indexmap::IndexMap<_, _>>());
        let item_id = input
            .get("id")
            .and_then(serde_json::Value::as_str)
            .filter(|id| id.starts_with("msg_"))
            .map(|id| id.to_owned())
            .unwrap_or_else(|| format!("msg_{}", opencode_api::id::ascending()));
        let item = opencode_api_types::SessionInboxSynthetic {
            id: item_id.clone().into(),
            session_id: session.id.clone(),
            time: Default::default(),
            r#type: Default::default(),
            payload: opencode_api_types::SessionInboxSyntheticPayload { text, description, metadata },
            delivery: delivery.clone(),
        };
        match services.store.admit_synthetic(item).await {
            Ok(Ok(admitted)) => {
                super::event_bus::publish_inbox_enqueued(
                    &services.bus,
                    &session_id,
                    &admitted.id.0,
                    opencode_api_types::SessionInboxItem::Synthetic(opencode_api_types::SessionInboxItemSynthetic {
                        r#type: Default::default(),
                        payload: admitted.payload.clone(),
                        delivery: admitted.delivery.clone(),
                    }),
                );
                let resume = input.get("resume").and_then(serde_json::Value::as_bool).unwrap_or(true);
                if resume && session.revert.is_none() {
                    let scope = match admitted.delivery {
                        opencode_api_types::SessionInboxDelivery::Queue => super::coordinator::Promotable::Input,
                        _ => super::coordinator::Promotable::Steer,
                    };
                    services.coordinator.wake(&session_id, scope).await;
                }
                Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&admitted).unwrap_or(serde_json::Value::Null),
                )))
            }
            Ok(Err(_)) => {
                Err(host_err(format!("Synthetic input ID conflicts with an existing durable record: {item_id}")))
            }
            Err(error) => Err(host_err(error.to_string())),
        }
    });
    // `agent.list/get`: the preview's effective agent catalog for the
    // plugin's location (deep work, via `run_deep` like the other
    // catalog-backed effects). `get` mirrors the TS host: the catalog
    // entry by id, or `undefined`.
    let agent_root = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let agent_list = HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = agent_root.clone();
        async move {
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::Array(Vec::new()));
            };
            let store = services.store.clone();
            let result = run_deep(move || async move { super::catalogs::agents_for_root(&root, &store).await }).await;
            match result {
                Ok(agents) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&agents).unwrap_or(serde_json::Value::Null),
                ))),
                Err(_) => Ok(psychoscript::HostValue::Array(Vec::new())),
            }
        }
    });
    let agent_root_get = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let agent_get = HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = agent_root_get.clone();
        async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let agent_id = input
                .get("agentID")
                .or_else(|| input.get("id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::Undefined);
            };
            let store = services.store.clone();
            let result = run_deep(move || async move { super::catalogs::agents_for_root(&root, &store).await }).await;
            match result {
                Ok(agents) => {
                    let found = agents.iter().find(|a| a.id.as_str() == agent_id);
                    match found {
                        Some(agent) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                            serde_json::to_value(agent).unwrap_or(serde_json::Value::Null),
                        ))),
                        // The TS host's `agent.get` throws `Agent not found`
                        // for an unknown id (unlike the editor's `get`).
                        None => Err(host_err(format!("Agent not found: {agent_id}"))),
                    }
                }
                Err(_) => Ok(psychoscript::HostValue::Undefined),
            }
        }
    });
    // `model.list/default`: the preview's effective model catalog for the
    // plugin's location (deep work via `run_deep`).
    let model_root_list = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let model_list = HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = model_root_list.clone();
        async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let types: Option<Vec<String>> = input
                .get("types")
                .and_then(serde_json::Value::as_array)
                .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect());
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::Array(Vec::new()));
            };
            let store = services.store.clone();
            let result =
                run_deep(
                    move || async move { super::catalogs::models_for_root(&root, &store, types.as_deref()).await },
                )
                .await;
            match result {
                Ok(models) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": models })).unwrap_or(serde_json::Value::Null),
                ))),
                Err(_) => {
                    Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
                }
            }
        }
    });
    let model_root_default = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let model_default = HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = model_root_default.clone();
        async move {
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::Undefined);
            };
            let store = services.store.clone();
            let result =
                run_deep(move || async move { super::catalogs::default_model_for_root(&root, &store).await }).await;
            match result {
                Ok(Some(model)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": model })).unwrap_or(serde_json::Value::Null),
                ))),
                _ => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::json!({ "data": null }),
                ))),
            }
        }
    });
    // `provider.list/get`: the preview's effective provider catalog for
    // the plugin's location. `list` mirrors TS `Provider.available`;
    // `get` throws `Provider not found: <id>` for an unknown id, like
    // the TS host.
    let provider_root_list = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let provider_list = HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = provider_root_list.clone();
        async move {
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::json!({ "data": [] }),
                )));
            };
            let store = services.store.clone();
            let result =
                run_deep(move || async move { super::catalogs::available_providers_for_root(&root, &store).await })
                    .await;
            match result {
                Ok(providers) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": providers })).unwrap_or(serde_json::Value::Null),
                ))),
                Err(_) => {
                    Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
                }
            }
        }
    });
    let provider_root_get = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let provider_get = HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = provider_root_get.clone();
        async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let provider_id = input
                .get("providerID")
                .or_else(|| input.get("id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            let Some(services) = host_services() else {
                return Err(host_err(format!("Provider not found: {provider_id}")));
            };
            let store = services.store.clone();
            let task_provider_id = provider_id.clone();
            let result =
                run_deep(
                    move || async move { super::catalogs::provider_for_root(&root, &store, &task_provider_id).await },
                )
                .await;
            match result {
                Ok(Some(provider)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": provider })).unwrap_or(serde_json::Value::Null),
                ))),
                _ => Err(host_err(format!("Provider not found: {provider_id}"))),
            }
        }
    });
    // `vcs.status/branches/base/diff`: the preview's git cores for the
    // plugin's location (`{data}` envelope like the TS client). `base`
    // mirrors the HTTP route's cold rule (unbooted location → null).
    let vcs_root = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let vcs_status = {
        let root = vcs_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let result = run_deep(move || async move { super::startup::vcs_status_rows(&root).await }).await;
                match result {
                    Ok(rows) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": rows })).unwrap_or(serde_json::Value::Null),
                    ))),
                    Err(_) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::json!({ "data": [] }),
                    ))),
                }
            }
        })
    };
    let vcs_branch_list = {
        let root = vcs_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let search = input.get("search").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let limit = input.get("limit").and_then(serde_json::Value::as_u64).unwrap_or(50).clamp(1, 100) as usize;
                let result =
                    run_deep(
                        move || async move { super::startup::vcs_branch_names(&root, search.as_deref(), limit).await },
                    )
                    .await;
                match result {
                    Ok(names) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": names })).unwrap_or(serde_json::Value::Null),
                    ))),
                    Err(_) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::json!({ "data": [] }),
                    ))),
                }
            }
        })
    };
    let vcs_get = {
        let root = vcs_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let result = run_deep(move || async move { super::startup::vcs_info_for(&root).await }).await;
                match result {
                    Ok(Some(info)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": info })).unwrap_or(serde_json::Value::Null),
                    ))),
                    _ => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::json!({ "data": { "branch": {} } }),
                    ))),
                }
            }
        })
    };
    let vcs_base_host = {
        let root = vcs_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                // Cold rule like the HTTP route: unbooted location → null.
                if !super::location::is_booted(&root) {
                    return Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::json!({ "data": null }),
                    )));
                }
                let result = run_deep(move || async move { super::startup::vcs_base_for(&root).await }).await;
                match result {
                    Ok(Ok(Some(base))) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": base })).unwrap_or(serde_json::Value::Null),
                    ))),
                    Ok(Ok(None)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::json!({ "data": null }),
                    ))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let vcs_diff_host = {
        let root = vcs_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let mode = match input.get("mode").and_then(serde_json::Value::as_str) {
                    Some("branch") => opencode_api_types::VcsMode::Branch,
                    Some("committed") => opencode_api_types::VcsMode::Committed,
                    _ => opencode_api_types::VcsMode::Working,
                };
                let base = input.get("base").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let context_lines = input.get("context").and_then(serde_json::Value::as_i64).unwrap_or(0);
                let result = run_deep(move || async move {
                    super::startup::vcs_diff_rows(
                        &root,
                        &mode,
                        base.as_deref(),
                        context_lines,
                        &opencode_api_types::VcsUntracked::Files,
                    )
                    .await
                })
                .await;
                match result {
                    Ok(Ok(rows)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": rows })).unwrap_or(serde_json::Value::Null),
                    ))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    // `skill.list`: the preview's effective skill catalog for the
    // plugin's location (the client API exposes only `list`; `get`
    // lives on the transform editor, still inert).
    let skill_root_list = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let skill_list = HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = skill_root_list.clone();
        async move {
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::json!({ "data": [] }),
                )));
            };
            let store = services.store.clone();
            let result = run_deep(move || async move { super::catalogs::skills_for_root(&root, &store).await }).await;
            match result {
                Ok(skills) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": skills })).unwrap_or(serde_json::Value::Null),
                ))),
                Err(_) => {
                    Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
                }
            }
        }
    });
    // `reference.list`: the preview's effective reference catalog for
    // the plugin's location (client API exposes only `list`).
    let reference_root_list = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let reference_list = HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = reference_root_list.clone();
        async move {
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::json!({ "data": [] }),
                )));
            };
            let store = services.store.clone();
            let result =
                run_deep(move || async move { super::catalogs::references_for_root(&root, &store).await }).await;
            match result {
                Ok(references) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": references })).unwrap_or(serde_json::Value::Null),
                ))),
                Err(_) => {
                    Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
                }
            }
        }
    });
    // `integration.list/get`: the preview registers no plugin
    // integrations yet, so the catalog is empty and `get` throws
    // `Integration not found: <id>` like the TS host.
    let integration_list = HostFunction::new(|_args: Vec<HostValue>, _call: &psychoscript::Call| {
        Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
    });
    let integration_get = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let integration_id = input
            .get("integrationID")
            .or_else(|| input.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        Err(host_err(format!("Integration not found: {integration_id}")))
    });
    // `permission.list/get/reply/assert`: the preview's pending-request
    // registry and evaluation path (`permission::ask`/`reply`), with the
    // same decisions/errors as the HTTP routes. `assert` resolves when
    // allowed and rejects with the Tool.Error-style message otherwise.
    let permission_list = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let result = run_deep(move || async move {
            match &session_id {
                Some(id) => super::permission::list_for_session(id).await,
                None => super::permission::list_all().await,
            }
        })
        .await;
        match result {
            Ok(rows) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&rows).unwrap_or(serde_json::Value::Null),
            ))),
            Err(_) => Ok(psychoscript::HostValue::Array(Vec::new())),
        }
    });
    let permission_get = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let request_id = input
            .get("requestID")
            .or_else(|| input.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let task_request_id = request_id.clone();
        let result =
            run_deep(move || async move { super::permission::get_owned(&session_id, &task_request_id).await }).await;
        match result {
            Ok(Some(request)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&request).unwrap_or(serde_json::Value::Null),
            ))),
            _ => Err(host_err(format!("Permission request not found: {request_id}"))),
        }
    });
    let permission_reply = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let request_id = input.get("requestID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let decision = input.get("decision").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let config = services.config.clone();
        let bus = services.bus.clone();
        let root = {
            let sid = session_id.clone();
            let store = store.clone();
            run_deep(
                move || async move { store.get(&sid).await.ok().flatten().map(|s| s.location.directory.0.clone()) },
            )
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
        };
        let result = run_deep(move || async move {
            super::permission::reply(&session_id, &request_id, &decision, &store, &config, &root, &bus).await
        })
        .await;
        match result {
            Ok(Ok(None)) => Ok(psychoscript::HostValue::Undefined),
            Ok(Ok(Some((_, body)))) => Err(host_err(String::from_utf8_lossy(&body).trim().to_owned())),
            Ok(Err(error)) => Err(host_err(error.to_string())),
            Err(message) => Err(host_err(message)),
        }
    });
    let permission_assert =
        HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let action = input.get("action").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let resources: Vec<String> = input
                .get("resources")
                .and_then(serde_json::Value::as_array)
                .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
                .unwrap_or_default();
            let Some(services) = host_services() else {
                return Err(host_err("no active session store".to_owned()));
            };
            let store = services.store.clone();
            let config = services.config.clone();
            let bus = services.bus.clone();
            let root = {
                let sid = session_id.clone();
                let store = store.clone();
                run_deep(
                    move || async move { store.get(&sid).await.ok().flatten().map(|s| s.location.directory.0.clone()) },
                )
                .await
                .ok()
                .flatten()
                .unwrap_or_default()
            };
            let agent = input.get("agent").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            let save = input.get("save").and_then(serde_json::Value::as_array).map(|items| {
                items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect::<Vec<_>>()
            });
            let metadata = input
                .get("metadata")
                .and_then(serde_json::Value::as_object)
                .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<indexmap::IndexMap<_, _>>());
            let ask_input = super::permission::AskInput {
                id: None,
                action: action.clone(),
                resources: resources.clone(),
                save,
                metadata,
                source: None,
                agent: agent.map(Some),
            };
            let sid2 = session_id.clone();
            let asked = run_deep(move || async move {
                super::permission::ask(&sid2, &ask_input, &store, &config, &root, &bus).await
            })
            .await;
            let (request_id, effect) = match asked {
                Ok(Ok(Ok(pair))) => pair,
                Ok(Ok(Err((_, body)))) => {
                    return Err(host_err(String::from_utf8_lossy(&body).trim().to_owned()));
                }
                Ok(Err(error)) => return Err(host_err(error.to_string())),
                Err(message) => return Err(host_err(message)),
            };
            match effect {
                opencode_api_types::PermissionEffect::Allow => Ok(psychoscript::HostValue::Undefined),
                opencode_api_types::PermissionEffect::Deny => Err(host_err(format!("Permission denied: {action}"))),
                _ => {
                    // Ask: wait for the reply through the interactive path when
                    // a drain context exists; otherwise settle as declined like
                    // the runner's tool gate without a responder.
                    let interrupted = match super::runner::active_ask_pub() {
                        Some((_, interrupted, _)) => interrupted,
                        None => {
                            return Err(host_err("The user declined the request".to_owned()));
                        }
                    };
                    let mut interrupted = interrupted;
                    match super::permission::await_decision(&request_id, &mut interrupted).await.as_deref() {
                        Some("once") | Some("always") => Ok(psychoscript::HostValue::Undefined),
                        _ => Err(host_err("The user declined the request".to_owned())),
                    }
                }
            }
        });
    // `mcp.list`: the preview's listed server snapshots (client attaches
    // excluded), same rows as `GET /api/mcp`, wrapped as `{data}`.
    let mcp_list = HostFunction::new_async(|_args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let result = run_deep(move || async move { super::mcp::listed_servers().await }).await;
        match result {
            Ok(rows) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&serde_json::json!({ "data": rows })).unwrap_or(serde_json::Value::Null),
            ))),
            Err(_) => {
                Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
            }
        }
    });
    // `websearch.providers/query`: the registry above, with TS selection
    // (explicit provider required when none is named and none registered
    // as default through the editor).
    let websearch_providers_host = HostFunction::new(|_args: Vec<HostValue>, _call: &psychoscript::Call| {
        let rows: Vec<serde_json::Value> =
            websearch_providers().into_iter().map(|(id, name)| serde_json::json!({ "id": id, "name": name })).collect();
        Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
            serde_json::to_value(&serde_json::json!({ "data": rows })).unwrap_or(serde_json::Value::Null),
        )))
    });
    let websearch_query = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let query = input.get("query").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let provider_id = input.get("providerID").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let provider = match &provider_id {
            Some(id) => id.clone(),
            None => {
                let available = websearch_providers();
                match available.first() {
                    Some((id, _)) => id.clone(),
                    None => {
                        return Err(host_err(
                            "Web search provider is required (kind: websearch_provider_required)".to_owned(),
                        ));
                    }
                }
            }
        };
        match call_websearch_provider(&provider, &query).await {
            Ok(results) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&serde_json::json!({ "data": { "providerID": provider, "results": results } }))
                    .unwrap_or(serde_json::Value::Null),
            ))),
            Err(message) if message.starts_with("__provider_not_found__:") => {
                Err(host_err(message.trim_start_matches("__provider_not_found__:").to_owned()))
            }
            Err(message) => Err(host_err(message)),
        }
    });
    // `worktree.list/create/remove/refresh`: with a registered plugin
    // strategy the operation goes to its session; otherwise it delegates
    // to the preview's git strategy cores (project resolution included).
    let worktree_list = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let project_id = input.get("projectID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::json!({ "data": [] }),
            )));
        };
        let store = services.store.clone();
        let result =
            run_deep(move || async move { super::worktree::list_for_project(&store, &project_id).await }).await;
        match result {
            Ok(Ok(rows)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&rows).unwrap_or(serde_json::Value::Null),
            ))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let worktree_create = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let project_id = input.get("projectID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let from = input.get("from").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let branch = input.get("branch").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let directory = input.get("directory").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let name = input.get("name").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        // Strategy dispatch happens in the bridge (in-session); reaching
        // here means no strategy is registered, so git creates below.
        let _ = (&from, &branch, &directory, &name);
        let store = services.store.clone();
        let bus = services.bus.clone();
        let result = run_deep(move || async move {
            super::worktree::create_for_host(
                &store,
                &bus,
                &project_id,
                from.as_deref(),
                branch.as_deref(),
                directory.as_deref(),
                name.as_deref(),
            )
            .await
        })
        .await;
        match result {
            Ok(Ok(directory)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&serde_json::json!({ "directory": directory })).unwrap_or(serde_json::Value::Null),
            ))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let worktree_remove = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let project_id = input.get("projectID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let directory = input.get("directory").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let force = input.get("force").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        // Strategy removal happens in the bridge (in-session); reaching
        // here means the recorded strategy is the git default.
        let store = services.store.clone();
        let bus = services.bus.clone();
        let result = run_deep(move || async move {
            super::worktree::remove_for_host(&store, &bus, &project_id, &directory, force).await
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let worktree_refresh = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let project_id = input.get("projectID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let bus = services.bus.clone();
        let result =
            run_deep(move || async move { super::worktree::refresh_for_host(&store, &bus, &project_id).await }).await;
        match result {
            Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // Deep host effects run on the main tokio runtime via `spawn` +
    // oneshot: the VM's async driver only awaits the notification, never
    // the catalog/model work itself (which would stall inside the VM).
    // `session.generate`: one transient model call over the session's
    // context (TS `Session.generate`), no history mutation.
    let session_generate = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let prompt = input.get("prompt").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let client = services.ai_client.clone();
        let config = services.config.clone();
        let bus = services.bus.clone();
        let work_session = session_id.clone();
        let work_prompt = prompt.clone();
        let result = run_deep(move || async move {
            super::runner::generate(&store, &client, &config, &work_session, &work_prompt, &bus).await
        })
        .await;
        match result {
            Ok(Ok((text, tokens, cost))) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::json!({ "text": text, "tokens": tokens, "cost": cost }),
            ))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // `session.move`: relocate the session (idle applies directly; active
    // admits a move inbox item), like `POST /api/session/:id/move`.
    let session_move = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let directory = input.get("directory").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let delivery = match input.get("delivery").and_then(serde_json::Value::as_str) {
            Some("queue") => Some(opencode_api_types::SessionInboxDelivery::Queue),
            Some("steer") => Some(opencode_api_types::SessionInboxDelivery::Steer),
            _ => None,
        };
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let move_input = super::session::MoveInput { directory, workspace_id: None, delivery };
        let store = services.store.clone();
        let coordinator = services.coordinator.clone();
        let bus = services.bus.clone();
        let result = run_deep(move || async move {
            match super::session::move_session_input(session_id, move_input, &store, &coordinator, &bus).await {
                Ok((status, _)) if status.is_success() => Ok(()),
                Ok((status, body)) => {
                    Err(format!("session move failed ({status}): {}", String::from_utf8_lossy(&body)))
                }
                Err(error) => Err(error.to_string()),
            }
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // `session.context`: context-usage attribution for the session.
    let session_context = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let include_text = input.get("includeText").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let top_items = input.get("topItems").and_then(serde_json::Value::as_u64).unwrap_or(12).clamp(1, 50) as usize;
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let config = services.config.clone();
        let task_session_id = session_id.clone();
        let result = run_deep(move || async move {
            match super::session::context_usage_info(&task_session_id, include_text, top_items, &store, &config).await {
                Ok(Some(info)) => Ok(info),
                Ok(None) => Err(format!("Session not found: {task_session_id}")),
                Err(error) => Err(error.to_string()),
            }
        })
        .await;
        match result {
            Ok(Ok(info)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&info).unwrap_or(serde_json::Value::Null),
            ))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let inert = HostFunction::new(|_args: Vec<HostValue>, _call: &psychoscript::Call| Ok(HostValue::Undefined));
    let inert_list =
        HostFunction::new(|_args: Vec<HostValue>, _call: &psychoscript::Call| Ok(HostValue::Array(Vec::new())));
    HostValue::object([
        (
            "tool",
            HostValue::object([
                ("register", HostValue::from(tool_register.clone())),
                ("add", HostValue::from(tool_register)),
                ("hook", HostValue::from(tool_hook)),
                ("list", HostValue::from(inert_list.clone())),
                ("reload", HostValue::from(inert.clone())),
                ("transform", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "storage",
            HostValue::object([
                ("get", HostValue::from(storage_get)),
                ("set", HostValue::from(storage_set)),
                ("remove", HostValue::from(storage_remove)),
                ("scan", HostValue::from(inert_list.clone())),
            ]),
        ),
        (
            "command",
            HostValue::object([
                ("register", HostValue::from(command_register)),
                ("list", HostValue::from(inert_list.clone())),
                ("add", HostValue::from(inert.clone())),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "event",
            HostValue::object([
                ("subscribe", HostValue::from(inert.clone())),
                ("publish", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "session",
            HostValue::object([
                ("prompt", HostValue::from(session_prompt)),
                ("list", HostValue::from(session_list)),
                ("get", HostValue::from(session_get)),
                ("create", HostValue::from(session_create)),
                ("remove", HostValue::from(session_remove)),
                ("switchAgent", HostValue::from(session_switch_agent)),
                ("switchModel", HostValue::from(session_switch_model)),
                ("command", HostValue::from(inert.clone())),
                ("generate", HostValue::from(session_generate)),
                ("synthetic", HostValue::from(session_synthetic)),
                ("interrupt", HostValue::from(session_interrupt)),
                ("update", HostValue::from(session_update)),
                ("move", HostValue::from(session_move)),
                ("context", HostValue::from(session_context)),
                ("hook", HostValue::from(inert.clone())),
            ]),
        ),
        ("finish", HostValue::from(finish)),
        ("log", HostValue::from(inert.clone())),
        ("app", HostValue::object([("version", HostValue::from("local"))])),
        (
            "agent",
            HostValue::object([
                ("list", HostValue::from(agent_list)),
                ("get", HostValue::from(agent_get)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "model",
            HostValue::object([
                ("list", HostValue::from(model_list)),
                ("default", HostValue::from(model_default)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "provider",
            HostValue::object([
                ("list", HostValue::from(provider_list)),
                ("get", HostValue::from(provider_get)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "vcs",
            HostValue::object([
                ("get", HostValue::from(vcs_get)),
                ("status", HostValue::from(vcs_status)),
                ("branch", HostValue::object([("list", HostValue::from(vcs_branch_list))])),
                ("base", HostValue::from(vcs_base_host)),
                ("diff", HostValue::from(vcs_diff_host)),
                ("init", HostValue::from(inert.clone())),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "skill",
            HostValue::object([
                ("list", HostValue::from(skill_list)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "reference",
            HostValue::object([
                ("list", HostValue::from(reference_list)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "integration",
            HostValue::object([
                ("list", HostValue::from(integration_list)),
                ("get", HostValue::from(integration_get)),
                (
                    "connect",
                    HostValue::object([
                        ("key", HostValue::from(inert.clone())),
                        ("external", HostValue::from(inert.clone())),
                    ]),
                ),
                (
                    "oauth",
                    HostValue::object([
                        ("connect", HostValue::from(inert.clone())),
                        ("status", HostValue::from(inert.clone())),
                        ("complete", HostValue::from(inert.clone())),
                        ("cancel", HostValue::from(inert.clone())),
                    ]),
                ),
                (
                    "command",
                    HostValue::object([
                        ("connect", HostValue::from(inert.clone())),
                        ("status", HostValue::from(inert.clone())),
                        ("cancel", HostValue::from(inert.clone())),
                    ]),
                ),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "permission",
            HostValue::object([
                ("list", HostValue::from(permission_list)),
                ("get", HostValue::from(permission_get)),
                ("reply", HostValue::from(permission_reply)),
                ("assert", HostValue::from(permission_assert)),
                ("hook", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "mcp",
            HostValue::object([
                ("list", HostValue::from(mcp_list)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "websearch",
            HostValue::object([
                ("register", HostValue::from(websearch_register)),
                ("providers", HostValue::from(websearch_providers_host)),
                ("query", HostValue::from(websearch_query)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "worktree",
            HostValue::object([
                ("register", HostValue::from(worktree_register)),
                ("record", HostValue::from(worktree_record)),
                ("list", HostValue::from(worktree_list)),
                ("create", HostValue::from(worktree_create)),
                ("remove", HostValue::from(worktree_remove)),
                ("refresh", HostValue::from(worktree_refresh)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "rpc",
            HostValue::object([
                ("register", HostValue::from(rpc_register)),
                ("call", HostValue::from(inert.clone())),
                ("client", HostValue::from(inert.clone())),
            ]),
        ),
        ("location", HostValue::object([("directory", HostValue::from(capture.lock().unwrap().root.clone()))])),
        ("options", HostValue::object(Vec::<(&str, HostValue)>::new())),
    ])
}

/// Executes a local plugin target. `Err` carries the TS-shaped failure
/// message (`LOAD_ERROR` for a bad default export, otherwise the load
/// failure text the supervisor records).
pub(super) async fn load_local(target: &Path) -> Result<Arc<LoadedPlugin>, String> {
    let (files, entry_name) = read_tree(target).await?;
    let capture = Arc::new(Mutex::new(Capture {
        tools: Vec::new(),
        hooks: Vec::new(),
        commands: Vec::new(),
        rpcs: Vec::new(),
        websearch_providers: Vec::new(),
        worktree_strategies: Vec::new(),
        storage: HashMap::new(),
        plugin_id: String::new(),
        root: target.parent().map(|parent| parent.to_path_buf()).unwrap_or_default().to_string_lossy().into_owned(),
    }));
    let host = host_value(&capture);
    let globals = vec![("__host".to_string(), host)];
    let loader = Arc::new(Loader { open: Mutex::new(Some(files)) });
    let system = Modules::from_arc(loader.clone());
    let runtime = Runtime::make().offload(false).extension(system.clone()).globals(move |_run| globals.clone());
    let entry_code = format!(
        "import def from \"./{entry_name}\";\n\
         const __tools = {{}};\n\
         const __hooks = {{}};\n\
         const __commands = {{}};\n\
         const __rpc_handlers = {{}};\n\
         const __websearch_providers = {{}};
\
         const __worktree_strategies = {{}};
\
         const __worktree_editor = {{ add: (d) => {{ __worktree_strategies[d.id] = d; __host.worktree.register({{ id: d.id }}); }} }};\n\
         const __websearch_editor = {{ add: (d) => {{ __websearch_providers[d.id] = d; const {{ execute: _ignored, ...rest }} = d; __host.websearch.register(rest); }} }};\n\
         const __rpc_ctx_for = (definition) => ({{ signal: {{ aborted: false, onabort: null, addEventListener: () => {{}}, removeEventListener: () => {{}}, throwIfAborted: () => {{}} }}, error: (type, message, data) => {{ const e = new Error(message); e.__rpc_declared = {{ type, message, ...(data === undefined ? {{}} : {{ data }}) }}; return e; }} }});\n\
         const __command_editor = {{ add: (d) => {{ __commands[d.name] = d; const {{ execute: _ignored, ...rest }} = d; __host.command.register(rest); }} }};\n\
         const __editor = {{ add: (t) => {{ __tools[t.id ?? t.name] = t; const {{ execute: _ignored, ...rest }} = t; __host.tool.register(rest); }}, update: () => {{}}, remove: () => {{}}, list: () => [], get: () => undefined, namespace: () => {{}} }};\n\
         const __ctx = {{\n\
           tool: {{ transform: (cb) => {{ const r = cb(__editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, hook: async (n, f) => {{ (__hooks[n] ??= []).push(f); __host.tool.hook(n); return {{ dispose: async () => {{}} }}; }}, list: async () => [], reload: async () => {{}} }},\n\
           storage: __host.storage,\n\
           command: {{ transform: (cb) => {{ const r = cb(__command_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, list: async () => __host.command.list(), reload: async () => __host.command.reload() }},\n\
           session: __host.session,\n\
           agent: __host.agent,\n\
           model: __host.model,\n\
           provider: __host.provider,\n\
           vcs: __host.vcs,\n\
           skill: __host.skill,\n\
           reference: __host.reference,\n\
           integration: __host.integration,\n\
           permission: __host.permission,\n\
           mcp: __host.mcp,\n\
           worktree: {{ transform: (cb) => {{ const r = cb(__worktree_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, list: async (input) => __host.worktree.list(input), create: async (input) => {{ const entries = Object.values(__worktree_strategies); const d = entries[entries.length - 1]; if (!d) return __host.worktree.create(input); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; const created = await d.create({{ sourceDirectory: input.from, directory: input.directory, branch: input.branch }}, {{ signal }}); await __host.worktree.record({{ projectID: input.projectID, directory: created.directory, strategy: d.id }}); return created; }}, remove: async (input) => {{ const entries = Object.values(__worktree_strategies); const d = entries[entries.length - 1]; if (!d) return __host.worktree.remove(input); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; await d.remove(input, {{ signal }}); await __host.worktree.record({{ projectID: input.projectID, directory: input.directory, removed: true }}); }}, refresh: async (input) => __host.worktree.refresh(input), reload: async () => __host.worktree.reload() }},\
           websearch: {{ transform: (cb) => {{ const r = cb(__websearch_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, providers: async () => __host.websearch.providers(), query: async (input) => {{ const d = __websearch_providers[input.providerID] ?? Object.values(__websearch_providers)[0]; if (!d) throw new Error(\"Web search provider is required\"); const results = await d.execute({{ query: input.query }}, {{ signal: {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }} }}); return {{ data: {{ providerID: d.id, results }} }}; }}, reload: async () => __host.websearch.reload() }},\n\
           rpc: Object.assign((definition) => {{ const client = {{}}; for (const name of Object.keys(definition.methods ?? {{}})) {{ client[name] = async (input) => {{ const handlers = __rpc_handlers[definition.id]; const h = handlers && handlers[name]; if (!h) throw Object.assign(new Error(\"RPC is unavailable: \" + definition.id), {{ __rpc_declared: {{ type: \"rpc.unavailable\", message: \"RPC is unavailable: \" + definition.id }} }}); return h(input, __rpc_ctx_for(definition)); }}; }} client.events = {{ subscribe: async function* () {{}} }}; return client; }}, {{ register: async (definition, handlers) => {{ __rpc_handlers[definition.id] = handlers; __host.rpc.register({{ id: definition.id, methods: definition.methods ?? {{}} }}); return {{ dispose: async () => {{ delete __rpc_handlers[definition.id]; }}, events: {{ emit: async () => {{}} }} }}; }} }}),\n\
           event: __host.event,\n\
           app: __host.app,\n\
           location: __host.location,\n\
           options: __host.options,\n\
         }};\n\
         const __fn = typeof def?.setup === \"function\" ? def.setup : (typeof def?.effect === \"function\" ? def.effect : undefined);\n\
         if (typeof def?.id !== \"string\" || !def.id || !__fn) throw new Error(\"__LOAD_SHAPE__\");\n\
         const __maybe = __fn(__ctx);\n\
         if (__maybe && typeof __maybe.then === \"function\") await __maybe;\n\
         export const __plugin_id = def.id;\n\
         export const callTool = async (name, input) => {{ const t = __tools[name]; if (!t) throw new Error(\"Unknown tool: \" + name); const r = await t.execute(input, {{ sessionID: \"\", agent: \"\", messageID: \"\", id: \"\", progress: async () => {{}} }}); return r?.output ?? r?.content ?? r ?? null; }};\n\
         export const callHook = async (name, payload) => {{ for (const cb of __hooks[name] ?? []) {{ const r = cb(payload); if (r && typeof r.then === \"function\") await r; }} return payload; }};\n\
         export const callCommand = async (name, invocation) => {{ const d = __commands[name]; if (!d) throw new Error(\"Unknown command: \" + name); await d.execute(invocation); return null; }};\n\
         export const callRpcHandler = async (method, input) => {{ const handlers = Object.values(__rpc_handlers)[0]; const h = handlers && handlers[method]; if (!h) throw new Error(\"Unknown RPC method: \" + method); try {{ return await h(input, __rpc_ctx_for(null)); }} catch (e) {{ if (e && e.__rpc_declared) return {{ __rpc_error: e.__rpc_declared }}; throw e; }} }};\n\
         export const callWorktreeStrategy = async (op, input) => {{ const entries = Object.values(__worktree_strategies); const d = entries[entries.length - 1]; if (!d) throw new Error(\"Unknown worktree strategy operation: \" + op); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; if (op === \"create\") return await d.create(input, {{ signal }}); if (op === \"remove\") {{ await d.remove(input, {{ signal }}); return null; }} if (op === \"list\") return await d.list(input && input.sourceDirectory, {{ signal }}); throw new Error(\"Unknown worktree strategy operation: \" + op); }};\n\
\
         export const callWebSearchProvider = async (query) => {{ const ids = Object.keys(__websearch_providers); const d = __websearch_providers[ids[0]]; if (!d) throw new Error(\"Unknown web search provider\"); return await d.execute({{ query }}, {{ signal: {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }} }}); }};\n\
         __host.finish(def.id);\n"
    );
    let prepared = system
        .prepare_entry_with(&runtime, &entry_code, ENTRY_MODULE, false)
        .map_err(|e| format!("Plugin failed to load: {e}"))?;
    let compiled =
        prepared.compile(&runtime).map_err(|d| format!("Plugin failed to load: {}", d.message.to_string_lossy()))?;
    if let Ok(mut open) = loader.open.lock() {
        *open = None;
    }
    let (session, outcome) =
        runtime.session(psychoscript::Code::Compiled(&compiled), &psychoscript::ProgramOptions::default());
    match outcome.result {
        Ok(_data) => {
            let (id, tools, hooks, commands, rpcs, websearch_providers) = {
                let mut guard = capture.lock().unwrap();
                (
                    std::mem::take(&mut guard.plugin_id),
                    std::mem::take(&mut guard.tools),
                    std::mem::take(&mut guard.hooks),
                    std::mem::take(&mut guard.commands),
                    std::mem::take(&mut guard.rpcs),
                    std::mem::take(&mut guard.websearch_providers),
                )
            };
            if id.is_empty() {
                return Err(LOAD_ERROR.to_owned());
            }
            let loaded =
                Arc::new(LoadedPlugin { id, tools, hooks, commands, session: Arc::new(Mutex::new(session)), runtime });
            for (rpc_id, methods) in rpcs {
                register_rpc(rpc_id, loaded.clone(), methods);
            }
            for (provider_id, provider_name) in websearch_providers {
                register_websearch_provider(provider_id, loaded.clone(), provider_name);
            }
            for strategy_id in std::mem::take(&mut capture.lock().unwrap().worktree_strategies) {
                register_worktree_strategy(strategy_id, loaded.clone());
            }
            Ok(loaded)
        }
        Err(diag) => {
            let message = diag.message.to_string_lossy();
            if message.contains("__LOAD_SHAPE__") {
                Err(LOAD_ERROR.to_owned())
            } else {
                Err(format!("Plugin failed to load: {message}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn loads_echo_plugin_and_calls_its_tool() {
        let dir = std::env::temp_dir().join(format!("opencode-pluginexec-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("server.js"),
            "export default { id: \"fixture.echo\", async setup(ctx) { await ctx.tool.transform((editor) => { \
             editor.add({ id: \"echo_probe\", name: \"echo_probe\", description: \"Echo\", \
             input: { type: \"object\", properties: { text: { type: \"string\" } }, required: [\"text\"] }, \
             execute: async ({ text }) => ({ content: String(text) }) }) }); \
             await ctx.tool.hook(\"execute.before\", () => {}) } }\n",
        )
        .unwrap();
        let loaded = super::load_local(&dir).await.expect("load");
        assert_eq!(loaded.id, "fixture.echo");
        assert_eq!(loaded.tools.len(), 1);
        assert_eq!(loaded.tools[0].id, "echo_probe");
        let out = loaded.call_tool("echo_probe", serde_json::json!({ "text": "hola" })).await.expect("call");
        // `content` results surface as the tool's model-visible value.
        assert!(out.to_string().contains("hola"), "out: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

type CacheKey = (String, i64, u64);

fn cache() -> &'static Mutex<HashMap<CacheKey, Arc<LoadedPlugin>>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Arc<LoadedPlugin>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn fingerprint(target: &Path) -> CacheKey {
    let meta = tokio::fs::metadata(target).await.ok();
    let (mtime, len) = match &meta {
        Some(m) => {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (mtime, m.len())
        }
        None => (0, 0),
    };
    (target.to_string_lossy().into_owned(), mtime, len)
}

/// Cached load: the same target+stamp reuses its activation (and tools).
pub(super) async fn load_local_cached(target: &Path) -> Result<Arc<LoadedPlugin>, String> {
    let key = fingerprint(target).await;
    if let Ok(guard) = cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        return Ok(hit.clone());
    }
    let loaded = load_local(target).await?;
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, loaded.clone());
    }
    Ok(loaded)
}
