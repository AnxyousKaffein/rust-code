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

/// Live `event.subscribe` streams by id (bridge async-iterator support).
fn event_streams() -> &'static Mutex<HashMap<u64, std::sync::mpsc::Receiver<serde_json::Value>>> {
    static STREAMS: OnceLock<Mutex<HashMap<u64, std::sync::mpsc::Receiver<serde_json::Value>>>> = OnceLock::new();
    STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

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

/// Metadata an executed plugin registered for an artifact provider
/// (`ctx.experimental.artifact.transform` editor `add`). Only data
/// crosses to Rust; the provider's `create`/`update`/`read`/`delete`
/// functions stay in the plugin session behind the bridge editor.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(super) struct ArtifactProvider {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) capabilities: Vec<String>,
    pub(super) audiences: Vec<String>,
    pub(super) default_audience: String,
    pub(super) prompt: String,
}

/// One integration-editor operation captured from a plugin during setup
/// (TS `IntegrationEditor` mutations). Serialized method payloads only.
#[derive(Debug, Clone)]
pub(super) enum IntegrationOp {
    /// `method.update({integrationID, method, authorize?})`.
    Method {
        integration_id: String,
        method: serde_json::Value,
        has_authorize: bool,
        has_refresh: bool,
        has_revoke: bool,
    },
    /// `update(id, fn)` settled name.
    Update { id: String, name: String },
    /// `remove(id)`.
    Remove { id: String },
    /// `method.remove(integrationID, method)`.
    MethodRemove { integration_id: String, method: serde_json::Value },
}

#[derive(Clone)]
pub(super) enum SkillTransformOp {
    Set(opencode_api_types::SkillInfo),
    Remove(String),
    MoveToEnd(String),
}

#[derive(Clone)]
pub(super) enum ReferenceTransformOp {
    Set { name: String, source: serde_json::Value },
    Remove(String),
    MoveToEnd(String),
}

struct CatalogTransform<T> {
    id: String,
    root: String,
    activation: String,
    owner: Option<Arc<LoadedPlugin>>,
    active: bool,
    ops: Vec<T>,
}

static SKILL_TRANSFORMS: OnceLock<Mutex<Vec<CatalogTransform<SkillTransformOp>>>> = OnceLock::new();
static REFERENCE_TRANSFORMS: OnceLock<Mutex<Vec<CatalogTransform<ReferenceTransformOp>>>> = OnceLock::new();
static ACTIVATION_OWNERS: OnceLock<Mutex<HashMap<String, Arc<LoadedPlugin>>>> = OnceLock::new();
static DEAD_ACTIVATIONS: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();

#[derive(Clone)]
pub(super) struct ActivationFailure {
    pub(super) id: String,
    pub(super) error: String,
    pub(super) ref_id: String,
}

static ACTIVATION_FAILURES: OnceLock<Mutex<HashMap<String, ActivationFailure>>> = OnceLock::new();

fn activation_failures() -> &'static Mutex<HashMap<String, ActivationFailure>> {
    ACTIVATION_FAILURES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn activation_failure_info(activation: &str) -> Option<ActivationFailure> {
    activation_failures().lock().ok()?.get(activation).cloned()
}

fn activation_owner(activation: &str) -> Option<Arc<LoadedPlugin>> {
    ACTIVATION_OWNERS.get_or_init(|| Mutex::new(HashMap::new())).lock().ok()?.get(activation).cloned()
}

fn activation_is_dead(activation: &str) -> bool {
    DEAD_ACTIVATIONS
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
        .lock()
        .map(|guard| guard.contains(activation))
        .unwrap_or(false)
}

pub(super) fn skill_transforms_for_root(root: &str) -> Vec<SkillTransformOp> {
    SKILL_TRANSFORMS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map(|guard| {
            guard
                .iter()
                .filter(|entry| entry.active && entry.root == root)
                .flat_map(|entry| entry.ops.iter().cloned())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn reference_transforms_for_root(root: &str) -> Vec<ReferenceTransformOp> {
    REFERENCE_TRANSFORMS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map(|guard| {
            guard
                .iter()
                .filter(|entry| entry.active && entry.root == root)
                .flat_map(|entry| entry.ops.iter().cloned())
                .collect()
        })
        .unwrap_or_default()
}

pub(super) type CatalogTransformPlan = (String, String, Option<Arc<LoadedPlugin>>);

pub(super) fn skill_transform_plan(root: &str) -> Vec<CatalogTransformPlan> {
    SKILL_TRANSFORMS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map(|guard| {
            guard
                .iter()
                .filter(|entry| entry.active && entry.root == root)
                .map(|entry| (entry.id.clone(), entry.activation.clone(), entry.owner.clone()))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn reference_transform_plan(root: &str) -> Vec<CatalogTransformPlan> {
    REFERENCE_TRANSFORMS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map(|guard| {
            guard
                .iter()
                .filter(|entry| entry.active && entry.root == root)
                .map(|entry| (entry.id.clone(), entry.activation.clone(), entry.owner.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn attach_catalog_owners_to<T>(
    registry: &Mutex<Vec<CatalogTransform<T>>>,
    activation: &str,
    owner: &Arc<LoadedPlugin>,
) {
    for entry in registry.lock().unwrap().iter_mut().filter(|entry| entry.activation == activation) {
        entry.owner = Some(owner.clone());
        entry.active = true;
    }
}

fn deactivate_catalog_transforms_to<T>(registry: &Mutex<Vec<CatalogTransform<T>>>, activation: &str) {
    for entry in registry.lock().unwrap().iter_mut().filter(|entry| entry.activation == activation && entry.active) {
        entry.active = false;
        entry.owner = None;
    }
}

fn attach_catalog_owners(activation: &str, owner: &Arc<LoadedPlugin>) {
    ACTIVATION_OWNERS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
        .insert(activation.to_owned(), owner.clone());
    attach_catalog_owners_to(SKILL_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())), activation, owner);
    attach_catalog_owners_to(REFERENCE_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())), activation, owner);
}

/// Disables a plugin's entire registration group after a transform failure
/// (TS `State.disable(group)`): every registration owned by the activation is
/// detached synchronously and the activation is recorded as failed with a
/// stable error/ref for inventory listings.
fn disable_activation_group(activation: &str, domain: &str) -> bool {
    if activation_is_dead(activation) {
        return false;
    }
    let owner = activation_owner(activation);
    let id = owner.as_ref().map(|plugin| plugin.id.clone()).unwrap_or_default();
    let error = format!("Plugin disabled after {domain}.transform failed. Check server logs for details.");
    let ref_id = format!("err_{}", opencode_api::id::descending());
    activation_failures().lock().unwrap().entry(activation.to_owned()).or_insert(ActivationFailure {
        id,
        error,
        ref_id,
    });
    deactivate_catalog_transforms(activation);
    true
}

fn deactivate_catalog_transforms(activation: &str) {
    deactivate_catalog_transforms_to(SKILL_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())), activation);
    deactivate_catalog_transforms_to(REFERENCE_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())), activation);
    if let Ok(mut guard) = PUSH_REGISTRY.get_or_init(|| Mutex::new(Vec::new())).lock() {
        guard.retain(|entry| entry.owner.activation != activation);
    }
    if let Ok(mut guard) = RPC_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new())).lock() {
        guard.retain(|_, entry| entry.owner.activation != activation);
    }
    if let Ok(mut guard) = WEBSEARCH_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new())).lock() {
        guard.retain(|_, entry| entry.owner.activation != activation);
    }
    if let Ok(mut guard) = WORKTREE_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new())).lock() {
        guard.retain(|_, entry| entry.owner.activation != activation);
    }
    if let Ok(mut guard) = INTEGRATION_IMPL_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new())).lock() {
        guard.retain(|_, entry| entry.owner.activation != activation);
    }
    ACTIVATION_OWNERS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap().remove(activation);
    DEAD_ACTIVATIONS
        .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
        .lock()
        .unwrap()
        .insert(activation.to_owned());
}

fn parse_skill_transform_ops(input: &serde_json::Value) -> Result<Vec<SkillTransformOp>, String> {
    let mut ops = Vec::new();
    for op in input.get("ops").and_then(serde_json::Value::as_array).cloned().unwrap_or_default() {
        match op.get("op").and_then(serde_json::Value::as_str) {
            Some("set") => {
                let pair = op.get("value").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                let value = pair.get(1).cloned().unwrap_or(serde_json::Value::Null);
                let skill = serde_json::from_value(value).map_err(|error| error.to_string())?;
                ops.push(SkillTransformOp::Set(skill));
            }
            Some("remove") => {
                let id = op.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                ops.push(SkillTransformOp::Remove(id));
            }
            Some("move") => {
                let id = op.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                ops.push(SkillTransformOp::MoveToEnd(id));
            }
            _ => return Err("Unknown skill editor operation".to_owned()),
        }
    }
    Ok(ops)
}

fn parse_reference_transform_ops(input: &serde_json::Value) -> Result<Vec<ReferenceTransformOp>, String> {
    let mut ops = Vec::new();
    for op in input.get("ops").and_then(serde_json::Value::as_array).cloned().unwrap_or_default() {
        match op.get("op").and_then(serde_json::Value::as_str) {
            Some("set") => {
                let pair = op.get("value").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                let name = pair.first().and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let source = pair.get(1).cloned().unwrap_or(serde_json::Value::Null);
                let kind = source.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
                let valid = match kind {
                    "local" => source
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|path| std::path::Path::new(path).is_absolute()),
                    "git" => source.get("repository").and_then(serde_json::Value::as_str).is_some(),
                    _ => false,
                } && source.get("description").is_none_or(|value| value.is_string())
                    && source.get("hidden").is_none_or(|value| value.is_boolean());
                if !valid {
                    return Err("Invalid reference source".to_owned());
                }
                ops.push(ReferenceTransformOp::Set { name, source });
            }
            Some("remove") => {
                let name = op.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                ops.push(ReferenceTransformOp::Remove(name));
            }
            Some("move") => {
                let name = op.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                ops.push(ReferenceTransformOp::MoveToEnd(name));
            }
            _ => return Err("Unknown reference editor operation".to_owned()),
        }
    }
    Ok(ops)
}

/// A successfully executed local plugin.
#[allow(dead_code)]
pub(super) struct LoadedPlugin {
    pub(super) id: String,
    pub(super) activation: String,
    pub(super) tools: Vec<RegisteredTool>,
    /// Hook names the plugin subscribed to (`tool.hook("execute.before", …)`).
    pub(super) hooks: Vec<String>,
    /// Commands the plugin registered (`ctx.command.transform`).
    pub(super) commands: Vec<RegisteredCommand>,
    /// AISDK hook names this plugin subscribed to, in registration order.
    pub(super) aisdk_hooks: Vec<String>,
    /// Permission hook names this plugin subscribed to (`evaluate`).
    pub(super) permission_hooks: Vec<String>,
    /// Shell hook names this plugin subscribed to (`create.before`).
    pub(super) shell_hooks: Vec<String>,
    /// Session hook names this plugin subscribed to (`ctx.session.hook`).
    pub(super) session_hooks: Vec<String>,
    /// Artifact providers this plugin registered, in registration order.
    pub(super) artifact_providers: Vec<ArtifactProvider>,
    /// Default artifact provider this plugin selected, if any.
    pub(super) artifact_default: Option<String>,
    /// Push hook names this plugin subscribed to, in registration order.
    pub(super) push_hooks: Vec<String>,
    /// Integration editor operations this plugin performed during setup
    /// (`ctx.integration.transform`), in order. Method payloads are wire
    /// data only; `authorize` functions stay in the plugin's JS session.
    pub(super) integration_ops: Vec<IntegrationOp>,
    /// The live session (shared with tool calls below).
    session: Arc<Mutex<psychoscript::Session>>,
    runtime: Runtime,
}

impl LoadedPlugin {
    /// Calls a session export without blocking an async worker while another
    /// command holds the plugin session lock.
    async fn call_session_blocking(&self, export: &'static str, args: Vec<Data>) -> Result<serde_json::Value, String> {
        let session = self.session.clone();
        tokio::task::spawn_blocking(move || {
            let mut session = session.lock().map_err(|_| "plugin session poisoned".to_string())?;
            let outcome = session.call(export, &args);
            match outcome.result {
                Ok(data) => Ok(data.to_json()),
                Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
            }
        })
        .await
        .map_err(|error| error.to_string())?
    }

    /// Replays one retained skill editor callback against a fresh snapshot.
    pub(super) async fn call_skill_transform(
        &self,
        id: &str,
        snapshot: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(id)), Data::from_json(&snapshot)];
        self.call_session_blocking("replaySkillTransform", args).await
    }

    /// Replays one retained reference editor callback against a fresh snapshot.
    pub(super) async fn call_reference_transform(
        &self,
        id: &str,
        snapshot: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(id)), Data::from_json(&snapshot)];
        self.call_session_blocking("replayReferenceTransform", args).await
    }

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

    /// Whether this plugin registered `name` locally (bridge-local dispatch
    /// for `session.command` without re-entering the session from Rust).
    pub(super) async fn has_local_command(&self, name: &str) -> bool {
        let args = vec![Data::from_json(&serde_json::json!(name))];
        let mut session = match self.session.lock() {
            Ok(session) => session,
            Err(_) => return false,
        };
        matches!(session.call("hasLocalCommand", &args).result, Ok(data) if data.to_json() == serde_json::Value::Bool(true))
    }

    /// Runs a locally registered command in-session (`callLocalCommand`):
    /// `Ok(true)` when it ran here, `Ok(false)` when not local.
    pub(super) async fn call_local_command(&self, name: &str, invocation: serde_json::Value) -> Result<bool, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&invocation)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callLocalCommand", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json() == serde_json::Value::Bool(true)),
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

    /// Fires one AISDK hook (`sdk`/`language`) through the plugin's
    /// session and returns the (possibly mutated) event payload.
    pub(super) async fn call_aisdk_hook(
        &self,
        name: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&payload)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callAISDKHook", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Fires one permission `evaluate` hook through the plugin's session
    /// and returns the (possibly mutated) evaluation event. The bridge
    /// `callPermissionHook` runs only this plugin's `evaluate` callbacks
    /// over the shared event object (TS `hooks.trigger("permission",
    /// "evaluate", event)`), so mutations chain across plugins.
    pub(super) async fn call_permission_hook(&self, payload: serde_json::Value) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&payload)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callPermissionHook", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Fires one shell `create.before` hook through the plugin's session
    /// (TS `hooks.trigger("shell", "create.before", invocation)`); the
    /// mutated invocation comes back.
    pub(super) async fn call_shell_hook(
        &self,
        name: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&payload)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callShellHook", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Fires one push `send` hook through the plugin's session and
    /// returns the (possibly mutated) event payload (TS
    /// `Hooks.trigger("push", "send", …)`).
    pub(super) async fn call_push_hook(
        &self,
        name: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(name)), Data::from_json(&payload)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callPushHook", &args);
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

    /// Invokes one artifact-provider operation (`destination`/`create`/
    /// `update`/`read`/`delete`) this plugin registered, through its
    /// own session (TS `ProviderImplementation` calls).
    pub(super) async fn call_artifact_provider(
        &self,
        provider_id: &str,
        op: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![
            Data::from_json(&serde_json::json!(provider_id)),
            Data::from_json(&serde_json::json!(op)),
            Data::from_json(&input),
        ];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callArtifactProvider", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Runs a plugin oauth `authorize(answer)` through its session; the
    /// returned authorization object (with live callback) stays in-session
    /// under `key` (TS `implementations.get(methodID).authorize(answer)`).
    pub(super) async fn call_integration_authorize(
        &self,
        key: &str,
        answer: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(key)), Data::from_json(&answer)];
        self.call_session_blocking("callIntegrationAuthorize", args).await
    }

    /// Polls a started auto authorization without blocking the session
    /// (TS runs `authorization.callback` as a concurrent fiber; a later
    /// `submit` call must be able to enter the same session). Returns the
    /// watch object `{settled, value, error}`.
    pub(super) async fn call_integration_poll(&self, key: &str) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(key))];
        self.call_session_blocking("callIntegrationPoll", args).await
    }

    /// Invokes a code-mode authorization callback with the pasted code
    /// (TS `Integration.oauth.complete` -> `callback(code)`).
    pub(super) async fn call_integration_code_callback(
        &self,
        key: &str,
        code: &str,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(key)), Data::from_json(&serde_json::json!(code))];
        self.call_session_blocking("callIntegrationCodeCallback", args).await
    }

    /// The `label(credential)` an oauth implementation derives for a
    /// settled credential, if it defines one (TS `settle` label step).
    pub(super) async fn call_integration_label(
        &self,
        key: &str,
        credential: serde_json::Value,
    ) -> Result<Option<String>, String> {
        let args = vec![Data::from_json(&serde_json::json!(key)), Data::from_json(&credential)];
        let value = self.call_session_blocking("callIntegrationLabel", args).await?;
        Ok(value.as_str().map(ToOwned::to_owned))
    }

    /// Releases a settled, cancelled, or expired authorization from the
    /// plugin session so its callback and credential are not retained.
    pub(super) async fn call_integration_release(&self, key: &str) -> Result<(), String> {
        let args = vec![Data::from_json(&serde_json::json!(key))];
        self.call_session_blocking("callIntegrationRelease", args).await.map(|_| ())
    }

    /// Pastes a redirect/code into a started auto authorization
    /// (TS `authorize(submit(code))` in `Integration.oauth.complete`).
    pub(super) async fn call_integration_submit(&self, key: &str, code: &str) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(key)), Data::from_json(&serde_json::json!(code))];
        self.call_session_blocking("callIntegrationSubmit", args).await
    }

    /// Refreshes an oauth credential through the implementation's
    /// `refresh` (TS `Integration.connection.resolve` when expiring).
    pub(super) async fn call_integration_refresh(
        &self,
        key: &str,
        credential: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(key)), Data::from_json(&credential)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callIntegrationRefresh", &args);
        match outcome.result {
            Ok(data) => Ok(data.to_json()),
            Err(diag) => Err(diag.message.to_string_lossy().into_owned()),
        }
    }

    /// Revokes an oauth credential remotely before removal when the
    /// implementation defines `revoke` (TS `connection.remove`).
    pub(super) async fn call_integration_revoke(
        &self,
        key: &str,
        credential: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let args = vec![Data::from_json(&serde_json::json!(key)), Data::from_json(&credential)];
        let mut session = self.session.lock().map_err(|_| "plugin session poisoned".to_string())?;
        let outcome = session.call("callIntegrationRevoke", &args);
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

/// Builds an AI client with its own connection pool for work inside a
/// `run_deep` runtime. The process-wide `reqwest::Client` behind
/// `Client::default_http()` binds its pool to the runtime that first
/// used it, so a connection warmed on the main runtime never wakes on
/// the deep runtime (observed headers stall). Call inside the deep
/// closure; falls back to `fallback` if the build fails.
fn fresh_ai_client(fallback: &opencode_ai::Client) -> opencode_ai::Client {
    opencode_ai::Client::builder()
        .transport(std::sync::Arc::new(opencode_ai::ReqwestTransport::new(
            opencode_ai::ReqwestTransport::fresh_client(),
        )))
        .build()
        .unwrap_or_else(|_| fallback.clone())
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

/// Long-lived runtime for host network work and attempt tasks. It is
/// independent of both the VM driver and `run_deep`'s temporary runtime.
pub(super) fn host_runtime() -> Result<tokio::runtime::Handle, String> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    match RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|error| error.to_string())
    }) {
        Ok(runtime) => Ok(runtime.handle().clone()),
        Err(message) => Err(message.clone()),
    }
}

/// Runs host work on the long-lived runtime. OAuth loopback servers and
/// background attempt polls must outlive the host call itself.
async fn run_server<F, Fut, T>(work: F) -> Result<T, String>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    host_runtime()?.spawn(work()).await.map_err(|error| error.to_string())
}

fn host_err(message: String) -> psychoscript::HostValue {
    psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(message)))
}

/// Typed host failure carrying `{type, message, data?}` as a JS object
/// (TS `Rpc.Failure`): in-process `rpc.client` callers read the fields
/// and re-throw as an `Error` with the same text shape.
fn host_err_object(ty: String, message: String, data: Option<serde_json::Value>) -> psychoscript::HostValue {
    let mut payload = serde_json::json!({ "type": ty, "message": message });
    if let Some(data) = data {
        payload["data"] = data;
    }
    psychoscript::HostValue::Error(Box::new(psychoscript::HostError::new(payload.to_string())))
}

/// Push hook registry (TS `Hooks.register("push", …)`): hook name →
/// owning activations. Callbacks stay in each owner's JS session
/// (`callPushHook` export); the registry carries only data. The
/// preview has no phone sender yet, so `send` stops after the hook
/// pipeline (see `push_send`).
pub(super) struct PushRegistryEntry {
    pub(super) owner: Arc<LoadedPlugin>,
    pub(super) name: String,
}

static PUSH_REGISTRY: OnceLock<Mutex<Vec<PushRegistryEntry>>> = OnceLock::new();

fn push_registry() -> &'static Mutex<Vec<PushRegistryEntry>> {
    PUSH_REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

pub(super) fn register_push_hook(name: String, owner: Arc<LoadedPlugin>) {
    if let Ok(mut guard) = push_registry().lock() {
        if !guard.iter().any(|entry| entry.name == name && Arc::ptr_eq(&entry.owner, &owner)) {
            guard.push(PushRegistryEntry { owner, name });
        }
    }
}

/// Plugins that subscribed to a push hook, in registration order.
pub(super) fn push_hook_owners(name: &str) -> Vec<Arc<LoadedPlugin>> {
    push_registry()
        .lock()
        .map(|guard| guard.iter().filter(|entry| entry.name == name).map(|entry| entry.owner.clone()).collect())
        .unwrap_or_default()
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

/// Owning activation for one artifact provider id at a root (the last
/// registration of the id wins, like `artifact_providers_for_root`).
/// `None` for `local` (server-owned, never invoked through a plugin).
pub(super) async fn artifact_provider_owner(root: &str, provider_id: &str) -> Option<Arc<LoadedPlugin>> {
    if provider_id == "local" {
        return None;
    }
    let loaded = super::plugin::loaded_locals(root).await;
    loaded.into_iter().rev().find(|plugin| plugin.artifact_providers.iter().any(|provider| provider.id == provider_id))
}

/// Plugin-registered artifact providers for one location root (TS
/// `Artifact.providers` data minus the server's local provider):
/// de-duplicated by id (last registration wins), plus the selected
/// default id (`local` when no plugin selected a live provider).
pub(super) async fn artifact_providers_for_root(root: &str) -> (Vec<ArtifactProvider>, String) {
    aggregate_artifact_providers(super::plugin::loaded_locals(root).await)
}

/// Same aggregation over already-activated locals only: listing providers
/// must not execute a plugin that this location's instance has not run yet
/// (TS serves the location-scoped `Artifact` state, which starts `local`-only).
pub(super) async fn artifact_providers_for_root_cached(root: &str) -> (Vec<ArtifactProvider>, String) {
    aggregate_artifact_providers(super::plugin::loaded_locals_cached(root).await)
}

fn aggregate_artifact_providers(loaded: Vec<std::sync::Arc<LoadedPlugin>>) -> (Vec<ArtifactProvider>, String) {
    let mut providers: indexmap::IndexMap<String, ArtifactProvider> = indexmap::IndexMap::new();
    let mut selected: Option<String> = None;
    for plugin in &loaded {
        for provider in &plugin.artifact_providers {
            if provider.id == "local" {
                continue;
            }
            providers.insert(provider.id.clone(), provider.clone());
        }
        if let Some(id) = &plugin.artifact_default {
            selected = Some(id.clone());
        }
    }
    let selected =
        selected.filter(|id| id == "local" || providers.contains_key(id)).unwrap_or_else(|| "local".to_owned());
    (providers.into_values().collect(), selected)
}

/// Integration editor operations from local plugins at a root, in
/// activation order (TS activates local plugins at location boot and
/// applies their transforms over the builtin catalog, so integration
/// reads observe them).
pub(super) async fn integration_ops_for_root(root: &str) -> Vec<IntegrationOp> {
    super::plugin::loaded_locals(root).await.iter().flat_map(|plugin| plugin.integration_ops.iter().cloned()).collect()
}

/// Owning activation for one plugin-registered oauth implementation
/// (`integrationID` + oauth `methodID` with an `authorize`): the last
/// registration wins, like the catalog merge.
pub(super) async fn integration_authorize_owner(
    root: &str,
    integration_id: &str,
    method_id: &str,
) -> Option<Arc<LoadedPlugin>> {
    integration_impl_owner(root, integration_id, method_id, "authorize").await
}

struct IntegrationImplEntry {
    owner: Arc<LoadedPlugin>,
    authorize: bool,
    refresh: bool,
    revoke: bool,
    /// Location root the plugin was activated for (revoke scope: TS resolves
    /// implementations in the location providing the service).
    root: String,
}

static INTEGRATION_IMPL_REGISTRY: OnceLock<Mutex<indexmap::IndexMap<String, IntegrationImplEntry>>> = OnceLock::new();

fn integration_impl_registry() -> &'static Mutex<indexmap::IndexMap<String, IntegrationImplEntry>> {
    INTEGRATION_IMPL_REGISTRY.get_or_init(|| Mutex::new(indexmap::IndexMap::new()))
}

/// Derives a plugin's location root from its target parent
/// (`<loc>/.opencode/plugin|plugins` -> `<loc>`; anything else unchanged).
fn location_root_of(parent: &str) -> String {
    let path = std::path::Path::new(parent);
    for dir in ["plugin", "plugins"] {
        if path.ends_with(dir)
            && let Some(opencode) = path.parent()
            && opencode.file_name().is_some_and(|name| name == ".opencode")
            && let Some(location) = opencode.parent()
        {
            return location.to_string_lossy().into_owned();
        }
    }
    parent.to_owned()
}

/// Registers a loaded plugin's oauth implementations process-wide (keyed by
/// `integrationID:methodID`), last registration wins — the lookup used by
/// credential resolve/revoke, which have no location root.
fn register_integration_impls(plugin: &Arc<LoadedPlugin>, root: &str) {
    let mut guard = integration_impl_registry().lock().expect("integration impl registry poisoned");
    for op in &plugin.integration_ops {
        if let IntegrationOp::Method { integration_id, method, has_authorize, has_refresh, has_revoke } = op
            && method.get("type").and_then(|v| v.as_str()) == Some("oauth")
            && let Some(method_id) = method.get("id").and_then(|v| v.as_str())
        {
            guard.insert(
                format!("{integration_id}:{method_id}"),
                IntegrationImplEntry {
                    owner: plugin.clone(),
                    authorize: *has_authorize,
                    refresh: *has_refresh,
                    revoke: *has_revoke,
                    root: root.to_owned(),
                },
            );
        }
    }
}

/// Process-wide owner for one oauth implementation capability, for the
/// root-less paths (credential resolve/remove).
pub(super) fn integration_impl_owner_global(
    integration_id: &str,
    method_id: &str,
    capability: &str,
    root_scope: Option<&str>,
) -> Option<Arc<LoadedPlugin>> {
    let guard = integration_impl_registry().lock().ok()?;
    let entry = guard.get(&format!("{integration_id}:{method_id}"))?;
    let capable = match capability {
        "refresh" => entry.refresh,
        "revoke" => entry.revoke,
        _ => entry.authorize,
    };
    // TS resolves implementations in the location providing the service:
    // credential removal runs on the global-config location, so only
    // implementations activated there can revoke (project plugins cannot).
    let scoped = root_scope.is_none_or(|root| entry.root == root);
    (capable && scoped).then(|| entry.owner.clone())
}

/// Owning activation for one plugin oauth implementation capability
/// (`authorize`/`refresh`/`revoke`): last registration wins.
pub(super) async fn integration_impl_owner(
    root: &str,
    integration_id: &str,
    method_id: &str,
    capability: &str,
) -> Option<Arc<LoadedPlugin>> {
    super::plugin::loaded_locals(root).await.into_iter().rev().find(|plugin| {
        plugin.integration_ops.iter().any(|op| match op {
            IntegrationOp::Method { integration_id: owner_id, method, has_authorize, has_refresh, has_revoke } => {
                let capable = match capability {
                    "refresh" => *has_refresh,
                    "revoke" => *has_revoke,
                    _ => *has_authorize,
                };
                capable
                    && owner_id == integration_id
                    && method.get("type").and_then(|v| v.as_str()) == Some("oauth")
                    && method.get("id").and_then(|v| v.as_str()) == Some(method_id)
            }
            _ => false,
        })
    })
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
    /// AISDK hook names subscribed during setup (`sdk`/`language`).
    aisdk_hooks: Vec<String>,
    /// Permission hook names subscribed during setup (`evaluate`).
    permission_hooks: Vec<String>,
    /// Shell hook names subscribed during setup (`create.before`).
    shell_hooks: Vec<String>,
    /// Session hook names subscribed during setup (`ctx.session.hook`).
    session_hooks: Vec<String>,
    /// Artifact providers registered during setup (`experimental.artifact.transform`).
    artifact_providers: Vec<ArtifactProvider>,
    /// Default artifact provider selected during setup, if any.
    artifact_default: Option<String>,
    /// Push hook names subscribed during setup (`experimental.push.hook`).
    push_hooks: Vec<String>,
    /// Integration editor operations during setup, in order.
    integration_ops: Vec<IntegrationOp>,
    storage: HashMap<String, serde_json::Value>,
    plugin_id: String,
    activation: String,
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
    // `command.list` (TS `CommandApi.list`): the effective command catalog
    // for the plugin's location, wrapped as `{data}` like the client.
    // The catalog core (`commands_for`) also fuses this plugin's own
    // registered commands via `loaded_locals`, which would re-load the
    // plugin and block on its busy session from inside a command; merge
    // the live capture here instead (same data, no re-entry).
    let command_root = {
        let root = capture.lock().unwrap().root.clone();
        root
    };
    let cap_commands = capture.clone();
    let command_list = HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
        let root = command_root.clone();
        let cap_commands = cap_commands.clone();
        async move {
            let Some(services) = host_services() else {
                return Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::json!({ "data": [] }),
                )));
            };
            let store = services.store.clone();
            let result = run_deep(move || async move {
                let mut commands = super::catalogs::commands_for_root(&root, &store).await;
                let own: Vec<(String, Option<String>)> = {
                    let guard = cap_commands.lock().unwrap();
                    guard.commands.iter().map(|c| (c.name.clone(), c.description.clone())).collect()
                };
                for (name, description) in own {
                    if !commands.iter().any(|c| c.name == name) {
                        commands.push(opencode_api_types::CommandInfo { name, description });
                    }
                }
                commands
            })
            .await;
            match result {
                Ok(commands) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&serde_json::json!({ "data": commands })).unwrap_or(serde_json::Value::Null),
                ))),
                Err(_) => {
                    Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "data": [] }))))
                }
            }
        }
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
            None => HostValue::Undefined,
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
    // TS `KV.scan` pagination over the plugin's namespaced keys: entries in
    // key order under `prefix`, strictly after `after`, capped at `limit`
    // (default 100, clamped 1..=1000); `next` is the last key returned when
    // more remain. The host adapter strips the namespace, so keys here are
    // already un-namespaced.
    let cap_scan = capture.clone();
    let storage_scan = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let options = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let prefix = options.get("prefix").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        let after = options.get("after").and_then(|v| v.as_str()).map(ToOwned::to_owned);
        let raw_limit = options.get("limit").and_then(|v| v.as_f64());
        let limit = match raw_limit {
            Some(value) if value.is_nan() => 100usize,
            Some(value) => (value.floor() as i64).clamp(1, 1000) as usize,
            None => 100,
        };
        let guard = cap_scan.lock().unwrap();
        let mut keys: Vec<&String> = guard
            .storage
            .keys()
            .filter(|key| key.starts_with(&prefix))
            .filter(|key| after.as_deref().is_none_or(|after| key.as_str() > after))
            .collect();
        keys.sort();
        let page: Vec<&String> = keys.iter().take(limit).copied().collect();
        let has_more = keys.len() > page.len();
        let entries: Vec<serde_json::Value> = page
            .iter()
            .map(|key| serde_json::json!({ "key": key.as_str(), "value": guard.storage.get(*key).cloned().unwrap_or(serde_json::Value::Null) }))
            .collect();
        let mut result = serde_json::json!({ "entries": entries });
        if has_more && let Some(last) = page.last() {
            result["next"] = serde_json::Value::String((*last).clone());
        }
        Ok(HostValue::from_json(&psychoscript::Json::from(result)))
    });
    // TS `Tool.list`: currently registered tools — the whole registry
    // snapshot (builtins + plugin tools), keyed by effective name. The
    // preview's builtin registry is `runner::preview_tools_raw` for the
    // plugin's location root; plugin-registered tools come from the live
    // capture. Effective name = normalized name with the namespace prefix
    // when set; preview tools carry no namespace at capture time.
    let cap_tools = capture.clone();
    let tool_list = HostFunction::new(move |_args: Vec<HostValue>, _call: &psychoscript::Call| {
        let mut out: Vec<serde_json::Value> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        {
            let root = cap_tools.lock().unwrap().root.clone();
            for tool in super::runner::preview_tools_raw(&root) {
                let definition = tool.definition().clone();
                let id = definition.name.clone();
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id.clone());
                out.push(serde_json::json!({
                    "id": id,
                    "name": definition.name,
                    "description": definition.description,
                    "input": definition.input_schema,
                }));
            }
        }
        {
            let guard = cap_tools.lock().unwrap();
            for tool in &guard.tools {
                if seen.contains(&tool.id) {
                    continue;
                }
                seen.push(tool.id.clone());
                out.push(serde_json::json!({
                    "id": tool.id,
                    "name": tool.id,
                    "description": tool.description,
                    "input": tool.input_schema,
                }));
            }
        }
        Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::Value::Array(out))))
    });
    // `rpc.validate` (TS `Rpc.call` guards): unavailable / method-not-found
    // over the process registry (owner + declared methods). The bridge
    // client validates here, then dispatches in-session (re-entering the
    // busy session lock from Rust deadlocks, the websearch constraint).
    let rpc_validate = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let rpc_id = input.get("rpcID").and_then(serde_json::Value::as_str).unwrap_or("");
        let method = input.get("method").and_then(serde_json::Value::as_str).unwrap_or("");
        let entry = rpc_registry().lock().ok().and_then(|g| g.get(rpc_id).map(|e| e.methods.clone()));
        match entry {
            None => Err(host_err_object("rpc.unavailable".to_owned(), format!("RPC is unavailable: {rpc_id}"), None)),
            Some(methods) if !methods.iter().any(|m| m == method) => Err(host_err_object(
                "rpc.method_not_found".to_owned(),
                format!("Unknown RPC method: {rpc_id}.{method}"),
                None,
            )),
            Some(_) => Ok(HostValue::Undefined),
        }
    });
    let rpc_call_host = HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let rpc_id = input.get("rpcID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let method = input.get("method").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let call_input = input.get("input").cloned().unwrap_or(serde_json::Value::Null);
        let outcome =
            run_deep(move || async move { super::pluginexec::call_rpc(&rpc_id, &method, call_input).await }).await;
        match outcome {
            Ok(Ok(output)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({
                "output": output,
            })))),
            Ok(Err((ty, message, data))) => Err(host_err_object(ty, message, data)),
            Err(message) => Err(host_err(message)),
        }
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
    let cap_session_hook = capture.clone();
    let session_hook = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(name) = args.first().and_then(|v| v.as_str()) {
            let mut guard = cap_session_hook.lock().unwrap();
            if !guard.session_hooks.iter().any(|h| h == name) {
                guard.session_hooks.push(name.to_owned());
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_shell = capture.clone();
    let shell_hook = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(name) = args.first().and_then(|v| v.as_str()) {
            let mut guard = cap_shell.lock().unwrap();
            if !guard.shell_hooks.iter().any(|h| h == name) {
                guard.shell_hooks.push(name.to_owned());
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_aisdk = capture.clone();
    let aisdk_hook = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(name) = args.first().and_then(|v| v.as_str()) {
            let mut guard = cap_aisdk.lock().unwrap();
            if !guard.aisdk_hooks.iter().any(|h| h == name) {
                guard.aisdk_hooks.push(name.to_owned());
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_permission_hook = capture.clone();
    let permission_hook_register = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(name) = args.first().and_then(|v| v.as_str()) {
            let mut guard = cap_permission_hook.lock().unwrap();
            if !guard.permission_hooks.iter().any(|h| h == name) {
                guard.permission_hooks.push(name.to_owned());
            }
        }
        Ok(HostValue::Undefined)
    });
    // Integration editor upcalls: data only (TS `IntegrationEditor`); method
    // functions (`authorize`/`refresh`/`revoke`/`label`) stay in the bridge
    // session — only their presence crosses (`hasAuthorize`).
    let cap_int_method = capture.clone();
    let integration_method = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(input) = args.first().and_then(|v| v.to_json()) {
            let integration_id = input.get("integrationID").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            if !integration_id.is_empty() {
                let method = input.get("method").cloned().unwrap_or(serde_json::Value::Null);
                let has_authorize = input.get("hasAuthorize").and_then(|v| v.as_bool()).unwrap_or(false);
                let has_refresh = input.get("hasRefresh").and_then(|v| v.as_bool()).unwrap_or(false);
                let has_revoke = input.get("hasRevoke").and_then(|v| v.as_bool()).unwrap_or(false);
                cap_int_method.lock().unwrap().integration_ops.push(IntegrationOp::Method {
                    integration_id,
                    method,
                    has_authorize,
                    has_refresh,
                    has_revoke,
                });
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_int_update = capture.clone();
    let integration_update = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(input) = args.first().and_then(|v| v.to_json()) {
            let id = input.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            let name = input.get("name").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            if !id.is_empty() {
                cap_int_update.lock().unwrap().integration_ops.push(IntegrationOp::Update { id, name });
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_int_remove = capture.clone();
    let integration_remove = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(id) = args.first().and_then(|v| v.as_str()) {
            cap_int_remove.lock().unwrap().integration_ops.push(IntegrationOp::Remove { id: id.to_owned() });
        }
        Ok(HostValue::Undefined)
    });
    let cap_int_method_remove = capture.clone();
    let integration_method_remove = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(input) = args.first().and_then(|v| v.to_json()) {
            let integration_id = input.get("integrationID").and_then(|v| v.as_str()).unwrap_or("").to_owned();
            if !integration_id.is_empty() {
                let method = input.get("method").cloned().unwrap_or(serde_json::Value::Null);
                cap_int_method_remove
                    .lock()
                    .unwrap()
                    .integration_ops
                    .push(IntegrationOp::MethodRemove { integration_id, method });
            }
        }
        Ok(HostValue::Undefined)
    });
    // `experimental.push` (TS `Push` hooks + send): hook subscriptions
    // capture here; `send` runs the full pipeline from Rust (session
    // lookup, device gate, hook trigger) and stops before the phone
    // sender, which the preview does not implement yet.
    let cap_push_hook = capture.clone();
    let push_hook = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(name) = args.first().and_then(|v| v.as_str()) {
            let mut guard = cap_push_hook.lock().unwrap();
            if !guard.push_hooks.iter().any(|h| h == name) {
                guard.push_hooks.push(name.to_owned());
            }
        }
        Ok(HostValue::Undefined)
    });
    // `experimental.push.send` split (TS `PushSender.send`):
    // `prepare` resolves the session, applies the device gate and
    // builds the base event; the bridge then fires this plugin's
    // `send` hooks in-session (re-entering the session lock from Rust
    // deadlocks, the websearch/worktree constraint); `deliver` sends
    // with only title/body/attention/data taken from the mutated event.
    let push_prepare = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let notification_id = input.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let title_in = input.get("title").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let body = input.get("body").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let attention = input.get("attention").and_then(serde_json::Value::as_bool).unwrap_or(false);
        let lookup_id = session_id.clone();
        let store = services.store.clone();
        let session =
            match run_deep(move || async move { store.get(&lookup_id).await.map_err(|e| e.to_string()) }).await {
                Ok(Ok(Some(session))) => session,
                Ok(Ok(None)) => {
                    return Err(host_err(format!("Session not found: {session_id}")));
                }
                Ok(Err(message)) => return Err(host_err(message)),
                Err(message) => return Err(host_err(message)),
            };
        if !super::push::has_devices().await {
            return Ok(psychoscript::HostValue::Null);
        }
        let title = title_in.unwrap_or_else(|| {
            let session_title = session.title.clone().unwrap_or_default();
            if session_title.is_empty() { "OpenCode".to_owned() } else { session_title }
        });
        let event = serde_json::json!({
            "id": notification_id,
            "type": "plugin",
            "sessionID": session.id.0,
            "directory": session.location.directory.0,
            "time": opencode_util::time::now_ms() as i64,
            "title": title,
            "body": body,
            "data": {},
            "attention": attention,
            "skip": false,
        });
        Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(event)))
    });
    let push_deliver = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let event = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        if event.get("skip").and_then(serde_json::Value::as_bool).unwrap_or(false) {
            return Ok(psychoscript::HostValue::Undefined);
        }
        let notification = super::push::Notification {
            id: event.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            ntype: "plugin".to_owned(),
            session_id: event.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            directory: event.get("directory").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            time: event
                .get("time")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_else(|| opencode_util::time::now_ms() as i64),
            title: event.get("title").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            body: event.get("body").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
            data: event.get("data").cloned().unwrap_or(serde_json::json!({})),
            attention: event.get("attention").and_then(serde_json::Value::as_bool).unwrap_or(false),
        };
        let _ = run_deep(move || async move { super::push::send_notification(notification).await }).await;
        Ok(psychoscript::HostValue::Undefined)
    });
    let push_clear = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let ids: Vec<String> = input
            .as_array()
            .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
            .unwrap_or_default();
        if ids.is_empty() {
            return Ok(psychoscript::HostValue::Undefined);
        }
        let time = opencode_util::time::now_ms() as i64;
        let _ = run_deep(move || async move { super::push::clear_notifications(&ids, time).await }).await;
        Ok(psychoscript::HostValue::Undefined)
    });
    // `credential.activate` (TS `Integration.connection.activate` →
    // `Credential.activate`): switch the integration's active credential
    // and publish `credential.switched`. Unknown ids are a silent no-op
    // in TS (`activate` returns without publishing), and so are they here.
    let credential_activate = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let credential_id = input.get("credentialID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        if credential_id.is_empty() {
            return Ok(psychoscript::HostValue::Undefined);
        }
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let bus = services.bus.clone();
        let lookup = credential_id.clone();
        let outcome = run_deep(move || async move {
            let integration_id = store.credential_activate(&lookup).await.map_err(|e| e.to_string())?;
            if let Some(integration) = &integration_id {
                super::event_bus::publish_credential_switched(&bus, integration, Some(&lookup));
            }
            Ok::<(), String>(())
        })
        .await;
        match outcome {
            Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // `experimental.automation` (TS `Automation` service via the host):
    // create/list/delete over the same cores as the HTTP routes. Create
    // validation failures reject with the route's message (TS
    // `Automation.InvalidError.reason`); `delete` of an unknown id
    // rejects like the route's 404 message.
    let automation_create = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        // TS host adapter schema (`Automation.Request.name` isMinLength(1)):
        // an empty/missing name rejects with the schema text before the service runs.
        let name_len = input.get("name").and_then(serde_json::Value::as_str).map(str::len);
        if name_len.is_none_or(|len| len == 0) {
            return Err(host_err("Expected a value with a length of at least 1\n  at [\"name\"]".to_owned()));
        }
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let config = services.config.clone();
        let outcome =
            run_deep(move || async move { super::automation::create_for_host(input, &store, &config).await }).await;
        match outcome {
            Ok(Ok(info)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(info))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let automation_list = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let directory = input.get("directory").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let outcome = run_deep(move || async move {
            super::automation::list_for_host(session_id.as_deref(), directory.as_deref(), &store).await
        })
        .await;
        match outcome {
            Ok(Ok(rows)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(rows))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let automation_delete = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let automation_id = input.get("automationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        if automation_id.is_empty() {
            return Err(host_err("Automation not found: ".to_owned()));
        }
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let lookup_id = automation_id.clone();
        let outcome =
            run_deep(move || async move { super::automation::remove_for_host(&lookup_id, &store).await }).await;
        match outcome {
            Ok(Ok(true)) => Ok(psychoscript::HostValue::Undefined),
            Ok(Ok(false)) => Err(host_err(format!("Automation not found: {automation_id}"))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // `experimental.terminal.read` (TS `PersistentPty.read`): the
    // session's current terminal screen render, or null. `lines`
    // validates like the TS service before the lookup.
    let terminal_read = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let lines = input.get("lines").and_then(serde_json::Value::as_i64);
        // TS host adapter schema (`PersistentPty.ReadLines` = PositiveInt
        // capped at 65535): rejects with the schema text before the service.
        if let Some(lines) = lines {
            if lines <= 0 {
                return Err(host_err("Expected a value greater than 0\n  at [\"lines\"]".to_owned()));
            }
            if lines > 65535 {
                return Err(host_err("Expected a value less than or equal to 65535\n  at [\"lines\"]".to_owned()));
            }
        }
        let outcome =
            run_deep(move || async move { super::pty::persistent_read_typed(&session_id, lines).await }).await;
        match outcome {
            Ok(Ok(Some(result))) => {
                let value = serde_json::to_value(&result).unwrap_or(serde_json::Value::Null);
                Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(value)))
            }
            Ok(Ok(None)) => Ok(psychoscript::HostValue::Null),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // `experimental.generate` (TS `Generate` service via the host):
    // stateless one-shot generation over the same cores as the HTTP
    // routes. `text` resolves like TS `Generate.text` (explicit model
    // or the configured default) and returns `{ text }`.
    let generate_text_host = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let prompt = input.get("prompt").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let model_ref = input
            .get("model")
            .and_then(|value| serde_json::from_value::<opencode_api_types::ModelRef>(value.clone()).ok());
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let client = services.ai_client.clone();
        let config = services.config.clone();
        let bus = services.bus.clone();
        let work_prompt = prompt.clone();
        let outcome = run_deep(move || async move {
            let fresh = fresh_ai_client(&client);
            super::runner::generate_text(&fresh, &config, model_ref.as_ref(), &work_prompt, &bus).await
        })
        .await;
        match outcome {
            Ok(Ok(text)) => {
                Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "text": text }))))
            }
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let generate_image_host = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let root = super::global_config_root("");
        let outcome =
            run_deep(move || async move { super::generate::image_for_host(input, &store, &root).await }).await;
        match outcome {
            Ok(Ok(data)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(data))),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    let generate_transcription_host =
        HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let Some(services) = host_services() else {
                return Err(host_err("no active session store".to_owned()));
            };
            let store = services.store.clone();
            let root = super::global_config_root("");
            let outcome =
                run_deep(move || async move { super::generate::transcription_for_host(input, &store, &root).await })
                    .await;
            match outcome {
                Ok(Ok(data)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(data))),
                Ok(Err(message)) => Err(host_err(message)),
                Err(message) => Err(host_err(message)),
            }
        });
    let generate_decisions_host =
        HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let Some(services) = host_services() else {
                return Err(host_err("no active session store".to_owned()));
            };
            let store = services.store.clone();
            let root = super::global_config_root("");
            let outcome =
                run_deep(move || async move { super::generate::decisions_for_host(input, &store, &root).await }).await;
            match outcome {
                Ok(Ok(data)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(data))),
                Ok(Err(message)) => Err(host_err(message)),
                Err(message) => Err(host_err(message)),
            }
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
    // `experimental.artifact` editor upcalls (TS `Artifact` editor):
    // data only — the provider functions stay in the bridge.
    let cap_artifact_add = capture.clone();
    let artifact_add = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(definition) = args.first().and_then(|v| v.to_json()) {
            let id = definition.get("id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            if !id.is_empty() && id != "local" {
                let provider = ArtifactProvider {
                    id: id.clone(),
                    name: definition.get("name").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
                    capabilities: definition
                        .get("capabilities")
                        .and_then(serde_json::Value::as_array)
                        .map(|items| {
                            items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect()
                        })
                        .unwrap_or_default(),
                    audiences: definition
                        .get("audiences")
                        .and_then(serde_json::Value::as_array)
                        .map(|items| {
                            items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect()
                        })
                        .unwrap_or_default(),
                    default_audience: definition
                        .get("defaultAudience")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    prompt: definition.get("prompt").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
                };
                {
                    let mut guard = cap_artifact_add.lock().unwrap();
                    if let Some(existing) = guard.artifact_providers.iter_mut().find(|p| p.id == id) {
                        *existing = provider.clone();
                    } else {
                        guard.artifact_providers.push(provider.clone());
                    }
                }
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_artifact_remove = capture.clone();
    let artifact_remove = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        if let Some(id) = args.first().and_then(|v| v.as_str()) {
            if id != "local" {
                let mut guard = cap_artifact_remove.lock().unwrap();
                guard.artifact_providers.retain(|p| p.id != id);
                if guard.artifact_default.as_deref() == Some(id) {
                    guard.artifact_default = None;
                }
                drop(guard);
            }
        }
        Ok(HostValue::Undefined)
    });
    let cap_artifact_set = capture.clone();
    let artifact_set_default = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let id = args.first().and_then(|v| v.as_str()).map(ToOwned::to_owned);
        {
            let mut guard = cap_artifact_set.lock().unwrap();
            guard.artifact_default.clone_from(&id);
        }
        Ok(HostValue::Undefined)
    });
    let cap_artifact_get = capture.clone();
    let artifact_get_default = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let selected = {
            let guard = cap_artifact_get.lock().unwrap();
            guard.artifact_default.clone()
        };
        match selected {
            Some(id) => Ok(HostValue::from(id)),
            None => Ok(HostValue::Undefined),
        }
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
    // `session.command` (TS `sessions.command`): run a named command on a
    // session (template expansion/switch/subagent, or a plugin execute).
    // Deep work via `run_deep` like `generate`/`move`/`context`.
    let session_command = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let name = input.get("name").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let text = input.get("text").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let delivery = match input.get("delivery").and_then(serde_json::Value::as_str) {
            Some("queue") => Some(opencode_api_types::SessionInboxDelivery::Queue),
            Some("steer") => Some(opencode_api_types::SessionInboxDelivery::Steer),
            _ => None,
        };
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let store = services.store.clone();
        let coordinator = services.coordinator.clone();
        let bus = services.bus.clone();
        let result = run_deep(move || async move {
            super::session::command_for_host(&session_id, &name, &text, delivery, &store, &coordinator, &bus).await
        })
        .await;
        match result {
            Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
            Ok(Err(message)) => Err(host_err(message)),
            Err(message) => Err(host_err(message)),
        }
    });
    // `session.compact` (TS `sessions.compact`): admit a compaction control
    // idempotently and wake execution; returns the admitted inbox item.
    let session_compact = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let explicit_id = input.get("id").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let delivery = match input.get("delivery").and_then(serde_json::Value::as_str) {
            Some("queue") => opencode_api_types::SessionInboxDelivery::Queue,
            _ => opencode_api_types::SessionInboxDelivery::Steer,
        };
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        if services.store.get(&session_id).await.map_err(|e| host_err(e.to_string()))?.is_none() {
            return Err(host_err("Session.NotFoundError".to_owned()));
        }
        let item_id = explicit_id.unwrap_or_else(|| format!("msg_{}", opencode_api::id::ascending()));
        let item_id_for_error = item_id.clone();
        let store = services.store.clone();
        let bus = services.bus.clone();
        let coordinator = services.coordinator.clone();
        let sid = session_id.clone();
        let delivery_for_scope = delivery.clone();
        let result = run_deep(move || async move {
            match store.admit_compaction(&item_id, &sid, delivery).await {
                Ok(Ok(item)) => {
                    super::event_bus::publish_compaction_enqueued(&bus, &sid, item.clone());
                    let scope = match delivery_for_scope {
                        opencode_api_types::SessionInboxDelivery::Queue => super::coordinator::Promotable::Input,
                        _ => super::coordinator::Promotable::Steer,
                    };
                    coordinator.wake(&sid, scope).await;
                    Ok(item)
                }
                Ok(Err(super::session_store::Rejection::Missing)) => Err("session".to_owned()),
                Ok(Err(super::session_store::Rejection::Conflict)) => Err("conflict".to_owned()),
                Err(error) => Err(error.to_string()),
            }
        })
        .await;
        match result {
            Ok(Ok(item)) => Ok(HostValue::from_json(&psychoscript::Json::from(
                serde_json::to_value(&item).unwrap_or(serde_json::Value::Null),
            ))),
            Ok(Err(kind)) if kind == "conflict" => Err(host_err(format!(
                "Compaction input ID conflicts with an existing durable record: {item_id_for_error}"
            ))),
            Ok(Err(_)) => Err(host_err("Session.NotFoundError".to_owned())),
            Err(message) => Err(host_err(message)),
        }
    });
    // `integration.connect.key/external` (TS `integration.connection.key`):
    // create and persist a credential for an existing integration.
    let integration_root_connect = location_root_of(&capture.lock().unwrap().root.clone());
    let integration_connect_key = {
        let root = integration_root_connect.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let key = input.get("key").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let answer = input.get("answer").cloned();
                let label = input.get("label").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let bus = services.bus.clone();
                let result = run_deep(move || async move {
                    super::integration::connect_key_typed(&id, &root, key, answer, label, &store, &bus).await
                })
                .await;
                match result {
                    Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let integration_connect_external = {
        let root = integration_root_connect.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let method_id = input.get("methodID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let answer = input.get("answer").cloned();
                let label = input.get("label").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let bus = services.bus.clone();
                let result = run_deep(move || async move {
                    super::integration::connect_external_typed(&id, &root, &method_id, answer, label, &store, &bus)
                        .await
                })
                .await;
                match result {
                    Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    // `integration.oauth.status/cancel` + `integration.command.status/cancel`
    // (TS `integration.oauth`/`command`): typed cores shared with HTTP.
    let integration_root_attempts = location_root_of(&capture.lock().unwrap().root.clone());
    let integration_oauth_status = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let attempt_id = input.get("attemptID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let result = run_deep(move || async move {
                    super::integration::oauth_status_typed(&id, &attempt_id, &root, &store).await
                })
                .await;
                match result {
                    Ok(Ok(status)) => Ok(HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": status })).unwrap_or(serde_json::Value::Null),
                    ))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let integration_oauth_cancel = HostFunction::new(|args: Vec<HostValue>, _call: &psychoscript::Call| {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("");
        let attempt_id = input.get("attemptID").and_then(serde_json::Value::as_str).unwrap_or("");
        super::integration::oauth_cancel_typed(id, attempt_id);
        Ok(HostValue::Undefined)
    });
    let integration_command_status = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let attempt_id = input.get("attemptID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let result = run_deep(move || async move {
                    super::integration::command_status_typed(&id, &attempt_id, &root, &store).await
                })
                .await;
                match result {
                    Ok(Ok(status)) => Ok(HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&serde_json::json!({ "data": status })).unwrap_or(serde_json::Value::Null),
                    ))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let integration_command_cancel = HostFunction::new(|args: Vec<HostValue>, _call: &psychoscript::Call| {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("");
        let attempt_id = input.get("attemptID").and_then(serde_json::Value::as_str).unwrap_or("");
        super::integration::command_cancel_typed(id, attempt_id);
        Ok(HostValue::Undefined)
    });
    // `integration.command.connect` (TS `integration.command.connect`):
    // spawn the method command and settle the attempt in the background.
    let integration_command_connect = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let method_id = input.get("methodID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let label = input.get("label").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let bus = services.bus.clone();
                let result = run_deep(move || async move {
                    super::integration::command_connect_typed(&id, &root, &method_id, label, &store, &bus).await
                })
                .await;
                match result {
                    Ok(Ok(attempt_id)) => Ok(HostValue::from_json(&psychoscript::Json::from(
                        serde_json::json!({ "attemptID": attempt_id }),
                    ))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    // `integration.oauth.connect`: the general host path authorizes through
    // the owning plugin. Same-plugin commands use the two data-only halves
    // below so `authorize` itself stays in their current JS session.
    let integration_oauth_connect = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let method_id = input.get("methodID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let answer = input.get("answer").cloned();
                let label = input.get("label").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let bus = services.bus.clone();
                let location = root.clone();
                let result = run_server(move || async move {
                    super::integration::oauth_connect_plugin_typed(&id, &method_id, answer, label, &root, &store, &bus)
                        .await
                })
                .await;
                match result {
                    Ok(Ok(attempt)) => Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({
                        "location": { "directory": location },
                        "data": attempt,
                    })))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let integration_oauth_validate = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let method_id = input.get("methodID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let answer = input.get("answer").cloned();
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let result = run_deep(move || async move {
                    super::integration::validate_plugin_oauth(&id, &method_id, answer, &root, &store).await?;
                    let owner = super::pluginexec::integration_authorize_owner(&root, &id, &method_id)
                        .await
                        .map(|plugin| plugin.id.clone());
                    Ok(owner)
                })
                .await;
                match result {
                    Ok(Ok(owner)) => {
                        Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "owner": owner }))))
                    }
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let integration_oauth_authorized = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let method_id = input.get("methodID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let authorization = input.get("authorization").cloned().unwrap_or(serde_json::Value::Null);
                let label = input.get("label").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let bus = services.bus.clone();
                let location = root.clone();
                let result = run_server(move || async move {
                    let Some(owner) = super::pluginexec::integration_authorize_owner(&root, &id, &method_id).await
                    else {
                        return Err(format!("OAuth method not found: {id}/{method_id}"));
                    };
                    super::integration::oauth_connect_plugin_authorized(
                        &id,
                        &method_id,
                        &root,
                        &owner,
                        authorization,
                        label,
                        &store,
                        &bus,
                    )
                    .await
                })
                .await;
                match result {
                    Ok(Ok(attempt)) => Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({
                        "location": { "directory": location },
                        "data": attempt,
                    })))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    // `integration.oauth.complete` (TS `integration.oauth.complete`):
    // submit a pasted redirect/code for a pending attempt.
    let integration_oauth_complete = {
        let root = integration_root_attempts.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let id = input.get("integrationID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let attempt_id = input.get("attemptID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                let code = input.get("code").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let bus = services.bus.clone();
                let result = run_server(move || async move {
                    super::integration::oauth_complete_typed(&id, &attempt_id, code, &root, &store, &bus).await
                })
                .await;
                match result {
                    Ok(Ok(())) => Ok(psychoscript::HostValue::Undefined),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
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
                let _ = super::location::note_vcs_read(&root);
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
                let _ = super::location::note_vcs_read(&root);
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
                // Cold rule like the HTTP route: first scoped reads → null.
                let _ = super::location::note_vcs_read(&root);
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
                let _ = super::location::note_vcs_read(&root);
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
    let skill_root_list = location_root_of(&capture.lock().unwrap().root.clone());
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
    let reference_root_list = location_root_of(&capture.lock().unwrap().root.clone());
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
    // `integration.list/get`: the builtin catalog (same composition as the
    // HTTP routes); `get` of an unknown id rejects like the TS host.
    let host_root = {
        // `Capture.root` is the plugin target's parent; for local plugins
        // under `<location>/.opencode/plugin|plugins/<name>` the location
        // root is three levels up (what `local_targets` started from).
        let raw = capture.lock().unwrap().root.clone();
        let path = std::path::Path::new(&raw);
        let mut derived = raw.clone();
        for dir in ["plugin", "plugins"] {
            if path.ends_with(dir)
                && let Some(opencode) = path.parent()
                && opencode.file_name().is_some_and(|name| name == ".opencode")
                && let Some(location) = opencode.parent()
            {
                derived = location.to_string_lossy().into_owned();
            }
        }
        derived
    };
    let plugin_list = {
        let root = host_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let data = super::plugin::inventory(&root).await;
                Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({
                    "location": { "directory": root },
                    "data": data,
                }))))
            }
        })
    };
    let skill_snapshot = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let base = args
                    .first()
                    .and_then(|value| value.get("base"))
                    .and_then(|value| value.to_json())
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let skills = run_deep(move || async move {
                    if base {
                        super::catalogs::skill_base_for_root(&root, &store).await
                    } else {
                        super::catalogs::skill_external_for_root(&root, &store).await
                    }
                })
                .await
                .unwrap_or_default();
                Ok(HostValue::from_json(&psychoscript::Json::from(
                    serde_json::to_value(&skills).unwrap_or(serde_json::Value::Null),
                )))
            }
        })
    };
    let skill_register = {
        let root = host_root.clone();
        let activation = capture.lock().unwrap().activation.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
            if activation_is_dead(&activation) {
                return Err(host_err("Plugin activation is not active".to_owned()));
            }
            let input = args.first().and_then(|value| value.to_json()).unwrap_or(serde_json::Value::Null);
            let ops = match parse_skill_transform_ops(&input) {
                Ok(ops) => ops,
                Err(message) => return Err(host_err(message)),
            };
            let id = format!("cat_{}", opencode_api::id::ascending());
            let owner = activation_owner(&activation);
            SKILL_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap().push(CatalogTransform {
                id: id.clone(),
                root: root.clone(),
                activation: activation.clone(),
                owner,
                active: true,
                ops,
            });
            Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "id": id }))))
        })
    };
    let skill_dispose = {
        let root = host_root.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
            let id = args.first().and_then(|value| value.as_str()).unwrap_or("");
            let mut guard = SKILL_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap();
            guard.retain(|entry| !(entry.id == id && entry.root == root));
            Ok(HostValue::Undefined)
        })
    };
    let skill_reload = {
        let root = host_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                catalog_notify(&root, true, false).await;
                Ok(HostValue::Undefined)
            }
        })
    };
    let skill_plan = {
        let root = host_root.clone();
        HostFunction::new(move |_args: Vec<HostValue>, _call: &psychoscript::Call| {
            let plan: Vec<serde_json::Value> = skill_transform_plan(&root)
                .into_iter()
                .map(|(id, activation, _)| serde_json::json!({ "id": id, "activation": activation }))
                .collect();
            Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::Value::Array(plan))))
        })
    };
    let skill_replay_one = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let id = args.first().and_then(|value| value.as_str()).unwrap_or("").to_owned();
                let snapshot = args.get(1).and_then(|value| value.to_json()).unwrap_or(serde_json::Value::Null);
                let owner = skill_transform_plan(&root)
                    .into_iter()
                    .find(|(entry, _, _)| *entry == id)
                    .and_then(|entry| entry.2);
                let Some(owner) = owner else {
                    return Err(host_err("Skill transform is not active".to_owned()));
                };
                run_deep(move || async move { owner.call_skill_transform(&id, snapshot).await })
                    .await
                    .map_err(host_err)?
                    .map(|ops| HostValue::from_json(&psychoscript::Json::from(ops)))
                    .map_err(host_err)
            }
        })
    };
    let skill_record = {
        let root = host_root.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
            let id = args.first().and_then(|value| value.as_str()).unwrap_or("");
            let ops_input = serde_json::json!({ "ops": args.get(1).and_then(|value| value.to_json()).unwrap_or(serde_json::Value::Null) });
            let ops = match parse_skill_transform_ops(&ops_input) {
                Ok(ops) => ops,
                Err(message) => return Err(host_err(message)),
            };
            let mut guard = SKILL_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap();
            let Some(entry) = guard.iter_mut().find(|entry| entry.active && entry.id == id && entry.root == root)
            else {
                return Err(host_err("Skill transform is not active".to_owned()));
            };
            entry.ops = ops;
            Ok(HostValue::Undefined)
        })
    };
    let catalog_replay_begin =
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| async move {
            let gate = CATALOG_REPLAY_GATE.get_or_init(|| std::sync::Arc::new(tokio::sync::Mutex::new(()))).clone();
            let guard = gate.lock_owned().await;
            let id = format!("replay_{}", opencode_api::id::ascending());
            catalog_replay_locks()
                .lock()
                .map_err(|_| host_err("replay locks poisoned".to_owned()))?
                .insert(id.clone(), guard);
            Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "id": id }))))
        });
    let catalog_replay_end = HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
        let id = args.first().and_then(|value| value.get("id")).and_then(|value| value.as_str()).unwrap_or("");
        if let Ok(mut guard) = catalog_replay_locks().lock() {
            guard.remove(id);
        }
        Ok(HostValue::Undefined)
    });
    let skill_kill_activation = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let activation = args.first().and_then(|value| value.as_str()).unwrap_or("").to_owned();
                if disable_activation_group(&activation, "skill") {
                    publish_activation_failure(&root).await;
                }
                Ok(HostValue::Undefined)
            }
        })
    };
    let skill_changed = {
        let root = host_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                catalog_notify(&root, true, false).await;
                Ok(HostValue::Undefined)
            }
        })
    };
    let reference_snapshot = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let base = args
                    .first()
                    .and_then(|value| value.get("base"))
                    .and_then(|value| value.to_json())
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let Some(services) = host_services() else {
                    return Err(host_err("no active session store".to_owned()));
                };
                let store = services.store.clone();
                let references = run_deep(move || async move {
                    if base {
                        super::catalogs::reference_base_for_root(&root, &store).await
                    } else {
                        super::catalogs::reference_external_for_root(&root, &store).await
                    }
                })
                .await
                .unwrap_or_default();
                let snapshot: Vec<serde_json::Value> = references
                    .into_iter()
                    .map(|info| {
                        let mut source = serde_json::to_value(&info.source).unwrap_or(serde_json::Value::Null);
                        if let Some(description) = info.description {
                            source["description"] = serde_json::Value::String(description);
                        }
                        if let Some(hidden) = info.hidden {
                            source["hidden"] = serde_json::Value::Bool(hidden);
                        }
                        serde_json::json!([info.name.as_str(), source])
                    })
                    .collect();
                Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::Value::Array(snapshot))))
            }
        })
    };
    let reference_register = {
        let root = host_root.clone();
        let activation = capture.lock().unwrap().activation.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
            if activation_is_dead(&activation) {
                return Err(host_err("Plugin activation is not active".to_owned()));
            }
            let input = args.first().and_then(|value| value.to_json()).unwrap_or(serde_json::Value::Null);
            let ops = match parse_reference_transform_ops(&input) {
                Ok(ops) => ops,
                Err(message) => return Err(host_err(message)),
            };
            let id = format!("cat_{}", opencode_api::id::ascending());
            let owner = activation_owner(&activation);
            REFERENCE_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap().push(CatalogTransform {
                id: id.clone(),
                root: root.clone(),
                activation: activation.clone(),
                owner,
                active: true,
                ops,
            });
            Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "id": id }))))
        })
    };
    let reference_dispose = {
        let root = host_root.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
            let id = args.first().and_then(|value| value.as_str()).unwrap_or("");
            let mut guard = REFERENCE_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap();
            guard.retain(|entry| !(entry.id == id && entry.root == root));
            Ok(HostValue::Undefined)
        })
    };
    let reference_reload = {
        let root = host_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                catalog_notify(&root, false, true).await;
                Ok(HostValue::Undefined)
            }
        })
    };
    let reference_plan = {
        let root = host_root.clone();
        HostFunction::new(move |_args: Vec<HostValue>, _call: &psychoscript::Call| {
            let plan: Vec<serde_json::Value> = reference_transform_plan(&root)
                .into_iter()
                .map(|(id, activation, _)| serde_json::json!({ "id": id, "activation": activation }))
                .collect();
            Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::Value::Array(plan))))
        })
    };
    let reference_replay_one = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let id = args.first().and_then(|value| value.as_str()).unwrap_or("").to_owned();
                let snapshot = args.get(1).and_then(|value| value.to_json()).unwrap_or(serde_json::Value::Null);
                let owner = reference_transform_plan(&root)
                    .into_iter()
                    .find(|(entry, _, _)| *entry == id)
                    .and_then(|entry| entry.2);
                let Some(owner) = owner else {
                    return Err(host_err("Reference transform is not active".to_owned()));
                };
                run_deep(move || async move { owner.call_reference_transform(&id, snapshot).await })
                    .await
                    .map_err(host_err)?
                    .map(|ops| HostValue::from_json(&psychoscript::Json::from(ops)))
                    .map_err(host_err)
            }
        })
    };
    let reference_record = {
        let root = host_root.clone();
        HostFunction::new(move |args: Vec<HostValue>, _call: &psychoscript::Call| {
            let id = args.first().and_then(|value| value.as_str()).unwrap_or("");
            let ops_input = serde_json::json!({ "ops": args.get(1).and_then(|value| value.to_json()).unwrap_or(serde_json::Value::Null) });
            let ops = match parse_reference_transform_ops(&ops_input) {
                Ok(ops) => ops,
                Err(message) => return Err(host_err(message)),
            };
            let mut guard = REFERENCE_TRANSFORMS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap();
            let Some(entry) = guard.iter_mut().find(|entry| entry.active && entry.id == id && entry.root == root)
            else {
                return Err(host_err("Reference transform is not active".to_owned()));
            };
            entry.ops = ops;
            Ok(HostValue::Undefined)
        })
    };
    let reference_kill_activation = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let activation = args.first().and_then(|value| value.as_str()).unwrap_or("").to_owned();
                if disable_activation_group(&activation, "reference") {
                    publish_activation_failure(&root).await;
                }
                Ok(HostValue::Undefined)
            }
        })
    };
    let reference_changed = {
        let root = host_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                catalog_notify(&root, false, true).await;
                Ok(HostValue::Undefined)
            }
        })
    };
    let integration_list = {
        let root = host_root.clone();
        HostFunction::new_async(move |_args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let rows = match host_services() {
                    Some(services) => {
                        let store = services.store.clone();
                        run_deep(move || async move {
                            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
                            super::integration::catalog(&store, &entries, &root).await
                        })
                        .await
                        .unwrap_or_default()
                    }
                    None => Vec::new(),
                };
                Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                    serde_json::json!({ "data": serde_json::to_value(&rows).unwrap_or(serde_json::Value::Null) }),
                )))
            }
        })
    };
    let integration_get = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let integration_id = input
                    .get("integrationID")
                    .or_else(|| input.get("id"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let found = match host_services() {
                    Some(services) => {
                        let store = services.store.clone();
                        let wanted = integration_id.clone();
                        run_deep(move || async move {
                            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
                            super::integration::catalog(&store, &entries, &root)
                                .await
                                .into_iter()
                                .find(|item| item.id.as_str() == wanted)
                        })
                        .await
                        .unwrap_or_default()
                    }
                    None => None,
                };
                match found {
                    Some(item) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&item).unwrap_or(serde_json::Value::Null),
                    ))),
                    None => Err(host_err(format!("Integration not found: {integration_id}"))),
                }
            }
        })
    };
    // `integration.connection.{active,resolve,status}` (TS
    // `Integration.connection`): active projects the first connection;
    // resolve returns the credential value, refreshing oauth credentials
    // through the owning plugin's `refresh` when expiring (5-minute
    // margin, persisted when unchanged meanwhile); status records a
    // per-connection status and publishes `integration.updated` on change.
    let connection_active = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let integration_id = args
                    .first()
                    .and_then(|v| v.to_json())
                    .and_then(|input| match &input {
                        serde_json::Value::String(text) => Some(text.clone()),
                        _ => input
                            .get("integrationID")
                            .or_else(|| input.get("id"))
                            .and_then(serde_json::Value::as_str)
                            .map(ToOwned::to_owned),
                    })
                    .unwrap_or_default();
                let found = match host_services() {
                    Some(services) => {
                        let store = services.store.clone();
                        let wanted = integration_id.clone();
                        run_deep(move || async move {
                            let entries = super::startup::entries_for(&root).await.unwrap_or_default();
                            super::integration::catalog(&store, &entries, &root)
                                .await
                                .into_iter()
                                .find(|item| item.id.as_str() == wanted)
                                .and_then(|item| item.connections.into_iter().next())
                        })
                        .await
                        .unwrap_or_default()
                    }
                    None => None,
                };
                match found {
                    Some(connection) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                        serde_json::to_value(&connection).unwrap_or(serde_json::Value::Null),
                    ))),
                    None => Ok(psychoscript::HostValue::Undefined),
                }
            }
        })
    };
    // `connection.stored/persist/env`: data-only halves of TS
    // `connection.resolve`. The refresh itself runs in-session in the
    // bridge (the owning plugin's `refresh`): re-entering the session via
    // `session.call` from inside a command deadlocks on the session lock.
    let connection_stored = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let credential_id = args.first().and_then(|v| v.as_str()).unwrap_or("").to_owned();
        let stored = match host_services() {
            Some(services) => {
                let store = services.store.clone();
                let lookup = credential_id.clone();
                run_deep(move || async move { store.credential_get(&lookup).await.ok().flatten() })
                    .await
                    .unwrap_or_default()
            }
            None => None,
        };
        match stored {
            Some(entry) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(serde_json::json!({
                "integrationID": entry.integration_id.as_str(),
                "value": serde_json::to_value(&entry.value).unwrap_or(serde_json::Value::Null),
            })))),
            None => Ok(psychoscript::HostValue::Undefined),
        }
    });
    let connection_persist = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let credential_id = input.get("id").and_then(|v| v.as_str()).unwrap_or("").to_owned();
        let expected = input.get("expected").cloned().unwrap_or(serde_json::Value::Null);
        let value = input.get("value").cloned().unwrap_or(serde_json::Value::Null);
        let result = match host_services() {
            Some(services) => {
                let store = services.store.clone();
                let bus = services.bus.clone();
                run_deep(move || async move {
                    let current = store.credential_get(&credential_id).await.ok().flatten();
                    let Some(current) = current else { return None };
                    let current_value = serde_json::to_value(&current.value).unwrap_or_default();
                    if current_value != expected {
                        return Some(current_value);
                    }
                    match store.credential_update_value(&credential_id, &value).await {
                        Ok(Some(updated)) => {
                            super::event_bus::publish_credential_updated(
                                &bus,
                                updated.integration_id.as_str(),
                                &credential_id,
                            );
                            Some(serde_json::to_value(&updated.value).unwrap_or_default())
                        }
                        _ => Some(value),
                    }
                })
                .await
                .unwrap_or_default()
            }
            None => None,
        };
        match result {
            Some(value) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(value))),
            None => Ok(psychoscript::HostValue::Undefined),
        }
    });
    // Builtin oauth refresh (TS registers builtin implementations in
    // the same registry plugins override): runs the builtin exchange /
    // expiry check in Rust so `connection.resolve` can persist the
    // result via the compare-and-set half above.
    let connection_builtin_refresh = {
        let root = host_root.clone();
        HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| {
            let root = root.clone();
            async move {
                let integration_id = args.first().and_then(|v| v.as_str()).unwrap_or("").to_owned();
                let method_id = args.get(1).and_then(|v| v.as_str()).unwrap_or("").to_owned();
                let stored = args.get(2).and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
                let result = run_deep(move || async move {
                    super::integration::builtin_refresh_value(&integration_id, &method_id, &stored, &root).await
                })
                .await;
                match result {
                    Ok(Ok(value)) => Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(value))),
                    Ok(Err(message)) => Err(host_err(message)),
                    Err(message) => Err(host_err(message)),
                }
            }
        })
    };
    let connection_env = HostFunction::new(|args: Vec<HostValue>, _call: &psychoscript::Call| {
        let name = args.first().and_then(|v| v.as_str()).unwrap_or("");
        Ok(match std::env::var(name) {
            Ok(value) if !value.is_empty() => HostValue::from(value),
            _ => HostValue::Undefined,
        })
    });
    let connection_status = HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        if let Some(services) = host_services() {
            let bus = services.bus.clone();
            let changed = super::integration::set_connection_status(&input);
            if changed {
                super::event_bus::publish_integration_updated(&bus);
            }
        }
        Ok(psychoscript::HostValue::Undefined)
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
    // Phase split (psychoscript driver): `ask` (store + disk config) runs
    // synchronously on the host-call thread via `run_deep`'s runtime, before
    // any wait; only the reply wait runs as a cooperative `Returned::Block`
    // future on the driving poll, where tokio timers/locks never wake but a
    // plain `poll_fn` over the registered item's retained decision does
    // (the HTTP reply handler records into that same cell).
    // `evaluatePre`: hook-free core evaluation for the bridge's in-session
    // `permission.evaluate` dispatch (the host `assert` runs inside a JS
    // session call, so re-entering that session from Rust to fire hooks
    // would deadlock on the session lock — same constraint as oauth
    // refresh). Returns `{effect}` before any plugin mutation.
    let permission_evaluate_pre =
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
                metadata: metadata.clone(),
                source: None,
                agent: agent.map(Some),
            };
            let sid2 = session_id.clone();
            let asked = run_deep(move || async move {
                super::permission::ask_pre_hook(&sid2, &ask_input, &store, &config, &root, &bus).await
            })
            .await;
            let (_request_id, effect, _message) = match asked {
                Ok(Ok(Ok(pair))) => pair,
                Ok(Ok(Err((_, body)))) => {
                    return Err(host_err(String::from_utf8_lossy(&body).trim().to_owned()));
                }
                Ok(Err(error)) => return Err(host_err(error.to_string())),
                Err(message) => return Err(host_err(message)),
            };
            let effect_name = match effect {
                opencode_api_types::PermissionEffect::Allow => "allow",
                opencode_api_types::PermissionEffect::Deny => "deny",
                _ => "ask",
            };
            Ok(psychoscript::HostValue::from_json(&psychoscript::Json::from(
                serde_json::json!({ "effect": effect_name }),
            )))
        });
    // `assertEvaluated`: the bridge already fired this plugin's
    // `permission.evaluate` callbacks in-session and mutated the event;
    // Rust applies the final effect/message (register + wait on ask).
    let permission_assert_evaluated =
        HostFunction::new_async(|args: Vec<HostValue>, _call: psychoscript::Call| async move {
            let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
            let session_id = input.get("sessionID").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let action = input.get("action").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let resources: Vec<String> = input
                .get("resources")
                .and_then(serde_json::Value::as_array)
                .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
                .unwrap_or_default();
            let effect = match input.get("effect").and_then(serde_json::Value::as_str) {
                Some("allow") => opencode_api_types::PermissionEffect::Allow,
                Some("deny") => opencode_api_types::PermissionEffect::Deny,
                _ => opencode_api_types::PermissionEffect::Ask,
            };
            let message = input.get("message").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            let Some(services) = host_services() else {
                return Err(host_err("no active session store".to_owned()));
            };
            let store = services.store.clone();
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
            let msg2 = message.clone();
            let asked = run_deep(move || async move {
                super::permission::ask_with_event(&sid2, &ask_input, effect.clone(), msg2, false, &store, &root, &bus)
                    .await
            })
            .await;
            let (request_id, effect, message) = match asked {
                Ok(Ok(Ok(pair))) => pair,
                Ok(Ok(Err((_, body)))) => {
                    return Err(host_err(String::from_utf8_lossy(&body).trim().to_owned()));
                }
                Ok(Err(error)) => return Err(host_err(error.to_string())),
                Err(message) => return Err(host_err(message)),
            };
            match effect {
                opencode_api_types::PermissionEffect::Allow => Ok(psychoscript::HostValue::Undefined),
                opencode_api_types::PermissionEffect::Deny => {
                    Err(host_err(message.unwrap_or_else(|| format!("Permission denied: {action}"))))
                }
                _ => {
                    let outcome = super::permission::await_decision_standalone(&request_id).await;
                    match outcome.as_deref() {
                        Some("once") | Some("always") => Ok(psychoscript::HostValue::Undefined),
                        _ => Err(host_err("The user declined the request".to_owned())),
                    }
                }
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
            let (request_id, effect, message) = match asked {
                Ok(Ok(Ok(pair))) => pair,
                Ok(Ok(Err((_, body)))) => {
                    return Err(host_err(String::from_utf8_lossy(&body).trim().to_owned()));
                }
                Ok(Err(error)) => return Err(host_err(error.to_string())),
                Err(message) => return Err(host_err(message)),
            };
            match effect {
                opencode_api_types::PermissionEffect::Allow => Ok(psychoscript::HostValue::Undefined),
                // TS `Permission.BlockedError.message`: the ManagedPolicy
                // statement message when the deny came from policy, else the
                // plain permission denial.
                opencode_api_types::PermissionEffect::Deny => {
                    Err(host_err(message.unwrap_or_else(|| format!("Permission denied: {action}"))))
                }
                _ => {
                    // Wait on the registered item itself (TS `Deferred` retains
                    // a reply that already landed), on a plain poll loop: this
                    // async host future is driven by the session driver, where
                    // tokio timers never fire.
                    let outcome = super::permission::await_decision_standalone(&request_id).await;
                    match outcome.as_deref() {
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
            let fresh = fresh_ai_client(&client);
            super::runner::generate(&store, &fresh, &config, &work_session, &work_prompt, &bus).await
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
    // `event.subscribe({types?})` (TS `EventDomain.subscribe`): subscribe
    // to the server bus filtered by event type. Returns a stream id; the
    // bridge iterator awaits `event.next(id)` per item (a real await, so
    // the VM driver parks until the next matching event or a timeout
    // synthesized by the caller). TS filters to public events; the
    // preview bus carries live SSE payloads keyed by `type`.
    let event_subscribe = HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let input = args.first().and_then(|v| v.to_json()).unwrap_or(serde_json::Value::Null);
        let types: Vec<String> = input
            .get("types")
            .and_then(serde_json::Value::as_array)
            .map(|items| items.iter().filter_map(|v| v.as_str().map(ToOwned::to_owned)).collect())
            .unwrap_or_default();
        let Some(services) = host_services() else {
            return Err(host_err("no active session store".to_owned()));
        };
        let mut receiver = services.bus.subscribe();
        let (tx, rx) = std::sync::mpsc::sync_channel::<serde_json::Value>(64);
        // Blocking thread, not `tokio::spawn`: this runs inside the VM
        // driver, where ambient spawns never progress (run_deep rule).
        let _ = std::thread::Builder::new().name("opencode-event-pump".into()).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            let Ok(runtime) = runtime else { return };
            runtime.block_on(async move {
                loop {
                    match receiver.recv().await {
                        Ok(payload) => {
                            let Ok(value) = serde_json::from_str::<serde_json::Value>(&payload) else { continue };
                            let event_type =
                                value.get("type").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                            if !types.is_empty() && !types.contains(&event_type) {
                                continue;
                            }
                            if tx.send(value).is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        });
        static EVENT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = EVENT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        event_streams().lock().unwrap().insert(id, rx);
        Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "__event_stream": id }))))
    });
    let event_next = HostFunction::new_async(move |args: Vec<HostValue>, _call: psychoscript::Call| async move {
        let id = args
            .first()
            .and_then(|v| v.to_json())
            .and_then(|v| v.get("__event_stream").and_then(serde_json::Value::as_u64))
            .unwrap_or(0);
        let rx_opt = {
            let mut streams = event_streams().lock().unwrap();
            streams.remove(&id)
        };
        let Some(rx) = rx_opt else {
            return Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "done": true }))));
        };
        // Blocking recv on the driver thread would starve the pump thread's
        // sender only if the channel filled; 64 slots absorb the burst.
        // Await via spawn_blocking so other host work still progresses.
        let (item, rx) = tokio::task::spawn_blocking(move || {
            let value = rx.recv();
            (value, rx)
        })
        .await
        .map_err(|_| "event stream task ended".to_owned())?;
        event_streams().lock().unwrap().insert(id, rx);
        let item = item.ok();
        match item {
            Some(value) => Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({
                "done": false,
                "value": value,
            })))),
            None => Ok(HostValue::from_json(&psychoscript::Json::from(serde_json::json!({ "done": true })))),
        }
    });
    let inert = HostFunction::new(|_args: Vec<HostValue>, _call: &psychoscript::Call| Ok(HostValue::Undefined));
    let inert_list =
        HostFunction::new(|_args: Vec<HostValue>, _call: &psychoscript::Call| Ok(HostValue::Array(Vec::new())));
    let host_activation = capture.lock().unwrap().activation.clone();
    HostValue::object([
        (
            "tool",
            HostValue::object([
                ("register", HostValue::from(tool_register.clone())),
                ("add", HostValue::from(tool_register)),
                ("hook", HostValue::from(tool_hook)),
                ("list", HostValue::from(tool_list)),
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
                ("scan", HostValue::from(storage_scan)),
            ]),
        ),
        (
            "command",
            HostValue::object([
                ("register", HostValue::from(command_register)),
                ("list", HostValue::from(command_list)),
                ("add", HostValue::from(inert.clone())),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "event",
            HostValue::object([
                ("subscribe", HostValue::from(event_subscribe)),
                ("next", HostValue::from(event_next)),
                // No `publish`: TS `EventDomain` exposes only `subscribe`.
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
                ("command", HostValue::from(session_command)),
                ("generate", HostValue::from(session_generate)),
                ("synthetic", HostValue::from(session_synthetic)),
                ("interrupt", HostValue::from(session_interrupt)),
                ("update", HostValue::from(session_update)),
                ("move", HostValue::from(session_move)),
                ("compact", HostValue::from(session_compact)),
                ("context", HostValue::from(session_context)),
                ("hook", HostValue::from(session_hook)),
            ]),
        ),
        ("activation", HostValue::from(host_activation)),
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
                // No `init` entry: TS `VcsDomain` omits it
                // (`Omit<VcsApi, "init">`), so `ctx.vcs.init` is undefined
                // there (verified against TS). The typed core
                // (`startup::vcs_init_typed`) stays for the HTTP route.
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
            ]),
        ),
        (
            "skill",
            HostValue::object([
                ("list", HostValue::from(skill_list)),
                ("snapshot", HostValue::from(skill_snapshot)),
                ("register", HostValue::from(skill_register)),
                ("dispose", HostValue::from(skill_dispose)),
                ("plan", HostValue::from(skill_plan)),
                ("replayOne", HostValue::from(skill_replay_one)),
                ("record", HostValue::from(skill_record)),
                ("replayBegin", HostValue::from(catalog_replay_begin.clone())),
                ("replayEnd", HostValue::from(catalog_replay_end.clone())),
                ("killActivation", HostValue::from(skill_kill_activation)),
                ("changed", HostValue::from(skill_changed)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(skill_reload)),
            ]),
        ),
        (
            "reference",
            HostValue::object([
                ("list", HostValue::from(reference_list)),
                ("snapshot", HostValue::from(reference_snapshot)),
                ("register", HostValue::from(reference_register)),
                ("dispose", HostValue::from(reference_dispose)),
                ("plan", HostValue::from(reference_plan)),
                ("replayOne", HostValue::from(reference_replay_one)),
                ("record", HostValue::from(reference_record)),
                ("replayBegin", HostValue::from(catalog_replay_begin)),
                ("replayEnd", HostValue::from(catalog_replay_end)),
                ("killActivation", HostValue::from(reference_kill_activation)),
                ("changed", HostValue::from(reference_changed)),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(reference_reload)),
            ]),
        ),
        ("plugin", HostValue::object([("list", HostValue::from(plugin_list))])),
        ("credential", HostValue::object([("activate", HostValue::from(credential_activate))])),
        (
            "integration",
            HostValue::object([
                ("list", HostValue::from(integration_list)),
                ("get", HostValue::from(integration_get)),
                (
                    "connect",
                    HostValue::object([
                        ("key", HostValue::from(integration_connect_key)),
                        ("external", HostValue::from(integration_connect_external)),
                    ]),
                ),
                (
                    "oauth",
                    HostValue::object([
                        ("connect", HostValue::from(integration_oauth_connect)),
                        ("validate", HostValue::from(integration_oauth_validate)),
                        ("authorized", HostValue::from(integration_oauth_authorized)),
                        ("status", HostValue::from(integration_oauth_status)),
                        ("complete", HostValue::from(integration_oauth_complete)),
                        ("cancel", HostValue::from(integration_oauth_cancel)),
                    ]),
                ),
                (
                    "command",
                    HostValue::object([
                        ("connect", HostValue::from(integration_command_connect)),
                        ("status", HostValue::from(integration_command_status)),
                        ("cancel", HostValue::from(integration_command_cancel)),
                    ]),
                ),
                ("transform", HostValue::from(inert.clone())),
                ("reload", HostValue::from(inert.clone())),
                (
                    "editor",
                    HostValue::object([
                        ("method", HostValue::from(integration_method)),
                        ("update", HostValue::from(integration_update)),
                        ("remove", HostValue::from(integration_remove)),
                        ("methodRemove", HostValue::from(integration_method_remove)),
                    ]),
                ),
                (
                    "connection",
                    HostValue::object([
                        ("active", HostValue::from(connection_active)),
                        ("stored", HostValue::from(connection_stored)),
                        ("persist", HostValue::from(connection_persist)),
                        ("builtinRefresh", HostValue::from(connection_builtin_refresh)),
                        ("env", HostValue::from(connection_env)),
                        ("status", HostValue::from(connection_status)),
                    ]),
                ),
            ]),
        ),
        (
            "permission",
            HostValue::object([
                ("list", HostValue::from(permission_list)),
                ("get", HostValue::from(permission_get)),
                ("reply", HostValue::from(permission_reply)),
                ("assert", HostValue::from(permission_assert)),
                ("evaluatePre", HostValue::from(permission_evaluate_pre)),
                ("assertEvaluated", HostValue::from(permission_assert_evaluated)),
                ("hook", HostValue::from(permission_hook_register)),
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
        ("aisdk", HostValue::object([("hook", HostValue::from(aisdk_hook))])),
        ("shell", HostValue::object([("hook", HostValue::from(shell_hook))])),
        (
            "experimental",
            HostValue::object([
                (
                    "artifact",
                    HostValue::object([
                        ("add", HostValue::from(artifact_add)),
                        ("remove", HostValue::from(artifact_remove)),
                        ("setDefault", HostValue::from(artifact_set_default)),
                        ("getDefault", HostValue::from(artifact_get_default)),
                        ("reload", HostValue::from(inert.clone())),
                    ]),
                ),
                (
                    "push",
                    HostValue::object([
                        ("hook", HostValue::from(push_hook)),
                        ("prepare", HostValue::from(push_prepare)),
                        ("deliver", HostValue::from(push_deliver)),
                        ("clear", HostValue::from(push_clear)),
                    ]),
                ),
                (
                    "automation",
                    HostValue::object([
                        ("create", HostValue::from(automation_create)),
                        ("list", HostValue::from(automation_list)),
                        ("delete", HostValue::from(automation_delete)),
                    ]),
                ),
                ("terminal", HostValue::object([("read", HostValue::from(terminal_read))])),
                (
                    "generate",
                    HostValue::object([
                        ("text", HostValue::from(generate_text_host)),
                        ("image", HostValue::from(generate_image_host)),
                        ("decisions", HostValue::from(generate_decisions_host)),
                        ("transcription", HostValue::from(generate_transcription_host)),
                    ]),
                ),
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
                ("call", HostValue::from(rpc_call_host)),
                ("validate", HostValue::from(rpc_validate)),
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
    let root = target.parent().map(|parent| parent.to_path_buf()).unwrap_or_default().to_string_lossy().into_owned();
    load_local_at(target, &root).await
}

/// Executes a plugin target for `location_root`; npm package targets use the
/// declaring project root, not their npm cache parent.
pub(super) async fn load_local_at(target: &Path, location_root: &str) -> Result<Arc<LoadedPlugin>, String> {
    catalog_batch_begin(location_root);
    let result = load_local_at_inner(target, location_root).await;
    catalog_batch_end(location_root).await;
    result
}

async fn load_local_at_inner(target: &Path, location_root: &str) -> Result<Arc<LoadedPlugin>, String> {
    let (files, entry_name) = read_tree(target).await?;
    let capture = Arc::new(Mutex::new(Capture {
        tools: Vec::new(),
        hooks: Vec::new(),
        commands: Vec::new(),
        rpcs: Vec::new(),
        websearch_providers: Vec::new(),
        worktree_strategies: Vec::new(),
        aisdk_hooks: Vec::new(),
        permission_hooks: Vec::new(),
        shell_hooks: Vec::new(),
        session_hooks: Vec::new(),
        artifact_providers: Vec::new(),
        artifact_default: None,
        push_hooks: Vec::new(),
        integration_ops: Vec::new(),
        storage: HashMap::new(),
        plugin_id: String::new(),
        activation: format!("pluginactivation_{}", opencode_api::id::ascending()),
        root: location_root.to_owned(),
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
         const __aisdk_hooks = {{}};
           const __permission_hooks = {{}};\n\
          const __integrations = {{}};\n\
          const __integration_impls = {{}};\n\
          const __integration_editor = {{ list: () => Object.values(__integrations).map((i) => ({{ id: i.id, name: i.name }})), get: (id) => __integrations[id] ? {{ id, name: __integrations[id].name }} : undefined, update: (id, fn) => {{ const cur = (__integrations[id] ??= {{ id, name: id, methods: [] }}); const draft = {{ id: cur.id, name: cur.name }}; fn(draft); cur.id = id; cur.name = draft.name; __host.integration.editor.update({{ id, name: cur.name }}); }}, remove: (id) => {{ delete __integrations[id]; __host.integration.editor.remove(id); }}, method: {{ list: (integrationID) => (__integrations[integrationID]?.methods ?? []).slice(), update: (input) => {{ const cur = (__integrations[input.integrationID] ??= {{ id: input.integrationID, name: input.integrationID, methods: [] }}); const m = input.method; const idx = cur.methods.findIndex((x) => x.type === m.type && (x.id === undefined || m.id === undefined || x.id === m.id)); const stored = {{ ...m }}; if (idx === -1) cur.methods.push(stored); else cur.methods[idx] = stored; if (input.authorize) __integration_impls[input.integrationID + \":\" + m.id] = input; __host.integration.editor.method({{ integrationID: input.integrationID, method: stored, hasAuthorize: !!input.authorize, hasRefresh: !!input.refresh, hasRevoke: !!input.revoke }}); }}, remove: (integrationID, method) => {{ const cur = __integrations[integrationID]; if (cur) cur.methods = cur.methods.filter((x) => !(x.type === method.type && (x.id === undefined || method.id === undefined || x.id === method.id))); __host.integration.editor.methodRemove({{ integrationID, method }}); }} }} }};\n\
          const __push_hooks = {{}};\n\
          const __shell_hooks = {{}};\n\
          const __artifact_providers = {{}};\n\
          const __artifact_default = {{ value: undefined }};\n\
          const __artifact_editor = {{ add: (d) => {{ __artifact_providers[d.id] = d; const {{ create: _c, update: _u, read: _r, delete: _del, destination: _dst, ...rest }} = d; __host.experimental.artifact.add(rest); }}, remove: (id) => {{ delete __artifact_providers[id]; __host.experimental.artifact.remove(id); }}, default: {{ get: () => __artifact_default.value, set: (providerID) => {{ __artifact_default.value = providerID; __host.experimental.artifact.setDefault(providerID); }} }} }};\n\
         const __rpc_ctx_for = (definition) => ({{ signal: {{ aborted: false, onabort: null, addEventListener: () => {{}}, removeEventListener: () => {{}}, throwIfAborted: () => {{}} }}, error: (type, message, data) => {{ const e = new Error(message); e.__rpc_declared = {{ type, message, ...(data === undefined ? {{}} : {{ data }}) }}; return e; }} }});\n\
         const __catalog_changes = (before, after) => {{ const ops = []; for (const entry of after) {{ const previousIndex = before.findIndex((candidate) => candidate[0] === entry[0]); if (previousIndex === -1 || JSON.stringify(before[previousIndex][1]) !== JSON.stringify(entry[1])) ops.push({{ op: \"set\", value: entry }}); else if (previousIndex !== after.findIndex((candidate) => candidate[0] === entry[0])) ops.push({{ op: \"move\", id: entry[0] }}); }} for (const previous of before) {{ if (!after.some((entry) => entry[0] === previous[0])) ops.push({{ op: \"remove\", id: previous[0] }}); }} return ops; }};\n\
         const __skill_transforms = {{}}; const __reference_transforms = {{}};\n\
         const __apply_catalog_ops = (snapshot, ops) => {{ const entries = snapshot.map((entry) => [entry[0], entry[1]]); for (const op of ops) {{ const index = entries.findIndex((entry) => entry[0] === op.value?.[0] || entry[0] === op.id); if (op.op === \"set\") {{ if (index === -1) entries.push(op.value); else entries[index][1] = op.value[1]; }} else if (op.op === \"move\") {{ if (index !== -1) {{ const moved = entries.splice(index, 1)[0]; entries.push(moved); }} }} else if (index !== -1) entries.splice(index, 1); }} return entries; }};\n\
         const __replay_skill_transform = async (id, snapshot) => {{ const cb = __skill_transforms[id]; if (!cb) return []; const before = JSON.parse(JSON.stringify(snapshot)); const entries = snapshot.map((skill) => [skill[0], {{ ...skill[1] }}]); const editor = {{ list: () => entries.map((entry) => entry[1]), get: (id) => entries.find((entry) => entry[0] === id)?.[1], add: (skill) => {{ const index = entries.findIndex((entry) => entry[0] === skill.id); if (index === -1) entries.push([skill.id, {{ ...skill }}]); else entries[index][1] = {{ ...skill }}; }}, update: (id, update) => {{ const entry = entries.find((candidate) => candidate[0] === id); if (!entry) return; update(entry[1]); entry[1].id = id; }}, remove: (id) => {{ const index = entries.findIndex((entry) => entry[0] === id); if (index !== -1) entries.splice(index, 1); }} }}; const result = cb(editor); if (result && typeof result.then === \"function\") await result; return __catalog_changes(before, entries); }};\n\
         const __replay_reference_transform = async (id, snapshot) => {{ const cb = __reference_transforms[id]; if (!cb) return []; const before = JSON.parse(JSON.stringify(snapshot)); const entries = snapshot.map(([name, source]) => [name, {{ ...source }}]); const editor = {{ list: () => entries, get: (name) => entries.find((entry) => entry[0] === name)?.[1], add: (name, source) => {{ const index = entries.findIndex((entry) => entry[0] === name); if (index === -1) entries.push([name, {{ ...source }}]); else entries[index][1] = {{ ...source }}; }}, remove: (name) => {{ const index = entries.findIndex((entry) => entry[0] === name); if (index !== -1) entries.splice(index, 1); }} }}; const result = cb(editor); if (result && typeof result.then === \"function\") await result; return __catalog_changes(before, entries); }};\n\
         const __replay_catalog = async (domain, previous) => {{ const host = __host[domain]; const lock = await host.replayBegin(); try {{ const before = previous ?? (await host.list()).data; for (;;) {{ let snapshot = await host.snapshot({{ base: true }}); if (domain === \"skill\") snapshot = snapshot.map((skill) => [skill.id, skill]); const plan = await host.plan(); let failed = false; for (const entry of plan) {{ try {{ const local = entry.activation === __host.activation; const ops = local ? await (domain === \"skill\" ? __replay_skill_transform(entry.id, snapshot) : __replay_reference_transform(entry.id, snapshot)) : await host.replayOne(entry.id, snapshot); await host.record(entry.id, ops); snapshot = __apply_catalog_ops(snapshot, ops); }} catch (error) {{ await host.killActivation(entry.activation); for (const killed of plan) {{ if (killed.activation === entry.activation) {{ delete (domain === \"skill\" ? __skill_transforms : __reference_transforms)[killed.id]; }} }} failed = true; break; }} }} if (!failed) {{ await host.changed(before); return; }} }} }} finally {{ await host.replayEnd(lock); }} }};\n\
         const __command_editor = {{ add: (d) => {{ __commands[d.name] = d; const {{ execute: _ignored, ...rest }} = d; __host.command.register(rest); }} }};\n\
         const __editor = {{ add: (t) => {{ __tools[t.id ?? t.name] = t; const {{ execute: _ignored, ...rest }} = t; __host.tool.register(rest); }}, update: () => {{}}, remove: () => {{}}, list: () => [], get: () => undefined, namespace: () => {{}} }};\n\
         const __ctx = {{\n\
           tool: {{ transform: (cb) => {{ const r = cb(__editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, hook: async (n, f) => {{ (__hooks[n] ??= []).push(f); __host.tool.hook(n); return {{ dispose: async () => {{}} }}; }}, list: async () => __host.tool.list(), reload: async () => __host.tool.reload() }},\n\
           storage: __host.storage,\n\
           command: {{ transform: (cb) => {{ const r = cb(__command_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, list: async () => __host.command.list(), reload: async () => __host.command.reload() }},\n\
           session: Object.assign({{}}, __host.session, {{ hook: async (n, f, options) => {{ (__hooks[n] ??= []).push(f); __host.session.hook(n); return {{ dispose: async () => {{}} }}; }}, command: async (input) => {{ const d = __commands[input.name]; if (d) {{ await d.execute({{ sessionID: input.sessionID, prompt: {{ text: input.text ?? \"\", files: input.files, agents: input.agents, skills: input.skills }}, delivery: input.delivery ?? \"steer\" }}); return; }} return __host.session.command(input); }} }}),\n\
           agent: __host.agent,\n\
           model: __host.model,\n\
           provider: __host.provider,\n\
           vcs: __host.vcs,\n\
           skill: Object.assign({{}}, __host.skill, {{ transform: async (cb) => {{ const registration = await __host.skill.register({{ ops: [] }}); __skill_transforms[registration.id] = cb; await __replay_catalog(\"skill\"); return {{ dispose: async () => {{ if (!__skill_transforms[registration.id]) return; const before = (await __host.skill.list()).data; delete __skill_transforms[registration.id]; await __host.skill.dispose(registration.id); await __replay_catalog(\"skill\", before); }} }}; }}, reload: async () => __replay_catalog(\"skill\") }}),\n\
           reference: Object.assign({{}}, __host.reference, {{ transform: async (cb) => {{ const registration = await __host.reference.register({{ ops: [] }}); __reference_transforms[registration.id] = cb; await __replay_catalog(\"reference\"); return {{ dispose: async () => {{ if (!__reference_transforms[registration.id]) return; const before = (await __host.reference.list()).data; delete __reference_transforms[registration.id]; await __host.reference.dispose(registration.id); await __replay_catalog(\"reference\", before); }} }}; }}, reload: async () => __replay_catalog(\"reference\") }}),\n\
           integration: Object.assign({{}}, __host.integration, {{ transform: (cb) => {{ const r = cb(__integration_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, oauth: Object.assign({{}}, __host.integration.oauth, {{ connect: async (input) => {{ const key = input.integrationID + \":\" + input.methodID; if (!__integration_impls[key]) return __host.integration.oauth.connect(input); const validation = await __host.integration.oauth.validate(input); if (validation.owner !== def.id) return __host.integration.oauth.connect(input); const authorization = await callIntegrationAuthorize(key, input.answer ?? {{}}); return __host.integration.oauth.authorized({{ ...input, authorization }}); }} }}), connection: Object.assign({{}}, __host.integration.connection, {{ resolve: async (connection) => {{ if (!connection) return undefined; if (connection.type === \"env\") {{ const key = await __host.integration.connection.env(connection.name); return key === undefined ? undefined : {{ type: \"key\", key }}; }} if (connection.type !== \"credential\") return undefined; const found = await __host.integration.connection.stored(connection.id); if (found === undefined) return undefined; const stored = found.value; if (stored.type !== \"oauth\") return stored; const impl = __integration_impls[found.integrationID + \":\" + stored.methodID] ?? Object.values(__integration_impls).find((i) => i.method && i.method.id === stored.methodID); const expiring = stored.expires !== 0 && stored.expires <= Date.now() + 300000; if (!expiring) return stored; if (!impl || !impl.refresh) {{ if (\"xai:device poe:browser snowflake-cortex:browser litellm:browser gitlab:pkce google-ai-plan:google openai:chatgpt-token-sharing openai:chatgpt-browser openai:chatgpt-headless\".split(\" \").includes(found.integrationID + \":\" + stored.methodID)) {{ const refreshed = await __host.integration.connection.builtinRefresh(found.integrationID, stored.methodID, stored); return await __host.integration.connection.persist({{ id: connection.id, expected: stored, value: refreshed }}); }} return stored; }} const refreshed = await impl.refresh(stored); return await __host.integration.connection.persist({{ id: connection.id, expected: stored, value: refreshed }}); }} }}) }}),\n\
            credential: {{ activate: async (input) => __host.credential.activate(input) }},\n\
           permission: Object.assign({{}}, __host.permission, {{ hook: async (n, f) => {{ (__permission_hooks[n] ??= []).push(f); __host.permission.hook(n); return {{ dispose: async () => {{}} }}; }}, assert: async (input) => {{ const event = {{ sessionID: input.sessionID, agent: input.agent, action: input.action, resources: input.resources, metadata: input.metadata, source: input.source, effect: \"ask\" }}; const pre = await __host.permission.evaluatePre(input); event.effect = pre.effect; for (const cb of __permission_hooks.evaluate ?? []) {{ const r = cb(event); if (r && typeof r.then === \"function\") await r; }} return await __host.permission.assertEvaluated({{ ...input, effect: event.effect, message: event.message }}); }} }}),\n\
           mcp: __host.mcp,\n\
           plugin: __host.plugin,\n\
           worktree: {{ transform: (cb) => {{ const r = cb(__worktree_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, list: async (input) => __host.worktree.list(input), create: async (input) => {{ const entries = Object.values(__worktree_strategies); const d = entries[entries.length - 1]; if (!d) return __host.worktree.create(input); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; const created = await d.create({{ sourceDirectory: input.from, directory: input.directory, branch: input.branch }}, {{ signal }}); await __host.worktree.record({{ projectID: input.projectID, directory: created.directory, strategy: d.id }}); return created; }}, remove: async (input) => {{ const entries = Object.values(__worktree_strategies); const d = entries[entries.length - 1]; if (!d) return __host.worktree.remove(input); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; await d.remove(input, {{ signal }}); await __host.worktree.record({{ projectID: input.projectID, directory: input.directory, removed: true }}); }}, refresh: async (input) => __host.worktree.refresh(input), reload: async () => __host.worktree.reload() }},\
           aisdk: {{ hook: async (name, cb, options) => {{ (__aisdk_hooks[name] ??= []).push({{ cb, providerID: options && options.providerID }}); __host.aisdk.hook(name); return {{ dispose: async () => {{}} }}; }} }},
           shell: {{ hook: async (name, cb) => {{ (__shell_hooks[name] ??= []).push(cb); __host.shell.hook(name); return {{ dispose: async () => {{}} }}; }} }},
            experimental: {{ push: {{ hook: async (name, cb) => {{ (__push_hooks[name] ??= []).push(cb); __host.experimental.push.hook(name); return {{ dispose: async () => {{}} }}; }}, send: async (input) => {{ const event = await __host.experimental.push.prepare(input); if (!event) return; for (const cb of __push_hooks.send ?? []) {{ const r = cb(event); if (r && typeof r.then === \"function\") await r; if (event.skip) return; }} await __host.experimental.push.deliver(event); }}, clear: async (ids) => __host.experimental.push.clear(ids) }},\n\
            automation: {{ create: async (input) => __host.experimental.automation.create(input), list: async (input) => __host.experimental.automation.list(input), delete: async (input) => __host.experimental.automation.delete(input) }},\n\
            terminal: {{ read: async (input) => __host.experimental.terminal.read(input) }},\n\
            generate: {{ text: async (input) => __host.experimental.generate.text(input), image: async (input) => __host.experimental.generate.image(input), decisions: async (input) => __host.experimental.generate.decisions(input), transcription: async (input) => __host.experimental.generate.transcription(input) }},\n\
            artifact: {{ transform: (cb) => {{ const r = cb(__artifact_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, reload: async () => __host.experimental.artifact.reload() }} }},\n\
           websearch: {{ transform: (cb) => {{ const r = cb(__websearch_editor); return r && typeof r.then === \"function\" ? r.then(() => ({{ dispose: async () => {{}} }})) : {{ dispose: async () => {{}} }}; }}, providers: async () => __host.websearch.providers(), query: async (input) => {{ const d = __websearch_providers[input.providerID] ?? Object.values(__websearch_providers)[0]; if (!d) throw new Error(\"Web search provider is required\"); const results = await d.execute({{ query: input.query }}, {{ signal: {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }} }}); return {{ data: {{ providerID: d.id, results }} }}; }}, reload: async () => __host.websearch.reload() }},\n\
           rpc: Object.assign((definition) => {{ const client = {{}}; for (const name of Object.keys(definition.methods ?? {{}})) {{ client[name] = async (input) => {{ let f = null; try {{ __host.rpc.validate({{ rpcID: definition.id, method: name }}); }} catch (e) {{ try {{ f = JSON.parse(String(e && e.message || e)); }} catch {{ f = null; }} }} if (f && f.type) {{ throw Object.assign(new Error(f.message), {{ __rpc_declared: f }}); }} const handlers = __rpc_handlers[definition.id]; const h = handlers && handlers[name]; if (!h) {{ const g = {{ type: \"rpc.unavailable\", message: \"RPC is unavailable: \" + definition.id }}; throw Object.assign(new Error(g.message), {{ __rpc_declared: g }}); }} try {{ return await h(input, __rpc_ctx_for(definition)); }} catch (e) {{ const declared = definition.methods[name] && definition.methods[name].errors; if (e && e.__rpc_declared && declared && Object.hasOwn(declared, e.__rpc_declared.type)) throw e; throw Object.assign(new Error(\"RPC call failed\"), {{ __rpc_declared: {{ type: \"rpc.internal\", message: \"RPC call failed\" }} }}); }} }}; }} client.events = {{ subscribe: async function* () {{}} }}; return client; }}, {{ register: async (definition, handlers) => {{ __rpc_handlers[definition.id] = handlers; __host.rpc.register({{ id: definition.id, methods: definition.methods ?? {{}} }}); return {{ dispose: async () => {{ delete __rpc_handlers[definition.id]; }}, events: {{ emit: async () => {{}} }} }}; }} }}),\n\
           event: {{ subscribe: async (input) => {{ const id = await __host.event.subscribe(input ?? {{}}); const iterator = {{ next: async () => __host.event.next(id), [Symbol.asyncIterator]() {{ return this; }} }}; return iterator; }} }},\n\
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
         export const callHook = async (name, payload) => {{ for (const cb of __hooks[name] ?? []) {{ const r = cb(payload); if (r && typeof r.then === \"function\") await r; }} return payload; }};
          export const callPermissionHook = async (payload) => {{ for (const cb of __permission_hooks.evaluate ?? []) {{ const r = cb(payload); if (r && typeof r.then === \"function\") await r; }} return payload; }};\n\
         export const callCommand = async (name, invocation) => {{ const d = __commands[name]; if (!d) throw new Error(\"Unknown command: \" + name); await d.execute(invocation); return null; }};
         export const hasLocalCommand = (name) => !!__commands[name];
         export const callLocalCommand = async (name, invocation) => {{ const d = __commands[name]; if (!d) return false; await d.execute(invocation); return true; }};\n\
         export const replaySkillTransform = async (id, snapshot) => __replay_skill_transform(id, snapshot);\n\
         export const replayReferenceTransform = async (id, snapshot) => __replay_reference_transform(id, snapshot);\n\
         export const callRpcHandler = async (method, input) => {{ const handlers = Object.values(__rpc_handlers)[0]; const h = handlers && handlers[method]; if (!h) throw new Error(\"Unknown RPC method: \" + method); try {{ return await h(input, __rpc_ctx_for(null)); }} catch (e) {{ if (e && e.__rpc_declared) return {{ __rpc_error: e.__rpc_declared }}; throw e; }} }};\n\
         export const callWorktreeStrategy = async (op, input) => {{ const entries = Object.values(__worktree_strategies); const d = entries[entries.length - 1]; if (!d) throw new Error(\"Unknown worktree strategy operation: \" + op); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; if (op === \"create\") return await d.create(input, {{ signal }}); if (op === \"remove\") {{ await d.remove(input, {{ signal }}); return null; }} if (op === \"list\") return await d.list(input && input.sourceDirectory, {{ signal }}); throw new Error(\"Unknown worktree strategy operation: \" + op); }};\n\
          const __integration_auths = {{}}; let __integration_auth_seq = 0;
          export const callIntegrationAuthorize = async (key, answer) => {{ const impl = __integration_impls[key]; if (!impl) throw new Error(\"Unknown integration implementation: \" + key); const auth = await impl.authorize(answer ?? {{}}); const authorizationKey = key + \":\" + (++__integration_auth_seq); auth.__implementationKey = key; __integration_auths[authorizationKey] = auth; return {{ authorizationKey, url: auth.url, instructions: auth.instructions, notice: auth.notice ?? null, expiresAt: auth.expiresAt ?? null, mode: auth.mode, hasSubmit: !!auth.submit }}; }};
          export const callIntegrationCallback = async (key) => {{ const auth = __integration_auths[key]; if (!auth) throw new Error(\"Unknown integration authorization: \" + key); return await auth.callback; }};
          export const callIntegrationPoll = async (key) => {{ const auth = __integration_auths[key]; if (!auth) throw new Error(\"Unknown integration authorization: \" + key); if (!auth.__watch) {{ auth.__watch = {{ settled: false, value: null, error: null }}; Promise.resolve(auth.callback).then((v) => {{ auth.__watch.settled = true; auth.__watch.value = v; }}, (e) => {{ auth.__watch.settled = true; auth.__watch.error = String(e && e.message || e); }}); }} return auth.__watch; }};
          export const callIntegrationCodeCallback = async (key, code) => {{ const auth = __integration_auths[key]; if (!auth) throw new Error(\"Unknown integration authorization: \" + key); auth.__code = code; return await auth.callback(code); }};
          export const callIntegrationLabel = async (key, credential) => {{ const auth = __integration_auths[key]; const impl = __integration_impls[auth?.__implementationKey ?? key]; if (!impl || !impl.label) return null; const label = impl.label(credential); return label ?? null; }};
          export const callIntegrationRelease = async (key) => {{ const auth = __integration_auths[key]; if (!auth) return null; delete __integration_auths[key]; if (auth.__watch) {{ auth.__watch.value = null; auth.__watch.error = null; }} auth.__code = undefined; return null; }};
          export const callIntegrationSubmit = async (key, code) => {{ const auth = __integration_auths[key]; if (!auth || !auth.submit) throw new Error(\"Unknown integration authorization: \" + key); await auth.submit(code); return null; }};
          export const callIntegrationRefresh = async (key, credential) => {{ const impl = __integration_impls[key]; if (!impl || !impl.refresh) throw new Error(\"Unknown integration implementation: \" + key); return await impl.refresh(credential); }};
          export const callIntegrationRevoke = async (key, credential) => {{ const impl = __integration_impls[key]; if (!impl || !impl.revoke) return null; await impl.revoke(credential); return null; }};\n\
\
         export const callWebSearchProvider = async (query) => {{ const ids = Object.keys(__websearch_providers); const d = __websearch_providers[ids[0]]; if (!d) throw new Error(\"Unknown web search provider\"); return await d.execute({{ query }}, {{ signal: {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }} }}); }};\n\
         export const callAISDKHook = async (name, payload) => {{ for (const entry of __aisdk_hooks[name] ?? []) {{ if (entry.providerID !== undefined && payload.model && entry.providerID !== payload.model.providerID) continue; const out = {{ model: payload.model, package: payload.package, options: payload.options, sdk: payload.sdk, language: payload.language }}; const r = entry.cb(out); if (r && typeof r.then === \"function\") await r; payload.options = out.options; if (name === \"sdk\") payload.sdk = out.sdk; else if (name === \"language\") payload.language = out.language; }} return payload; }};\n\
          export const callPushHook = async (name, payload) => {{ for (const cb of __push_hooks[name] ?? []) {{ const r = cb(payload); if (r && typeof r.then === \"function\") await r; }} return payload; }};
          export const callShellHook = async (name, payload) => {{ for (const cb of __shell_hooks[name] ?? []) {{ const r = cb(payload); if (r && typeof r.then === \"function\") await r; }} return payload; }};\n\
          export const callArtifactProvider = async (providerID, op, input) => {{ const d = __artifact_providers[providerID]; if (!d) throw new Error(\"Unknown artifact provider: \" + providerID); const signal = {{ aborted: false, addEventListener: () => {{}}, removeEventListener: () => {{}} }}; if (op === \"destination\") return await d.destination(input, {{ signal }}); if (op === \"create\") return await d.create(input, {{ signal }}); if (op === \"update\") return await d.update(input.id, input, {{ signal }}); if (op === \"read\") {{ if (!d.read) return null; const live = await d.read(input.id, input.receipt ?? undefined, {{ signal }}); const out = {{}}; for (const [path, bytes] of Object.entries(live)) {{ out[path] = btoa(String.fromCharCode(...bytes)); }} return out; }} if (op === \"delete\") {{ await d.delete(input.id, input.receipt ?? undefined, {{ signal }}); return null; }} throw new Error(\"Unknown artifact provider operation: \" + op); }};\n\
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
            let (
                id,
                tools,
                hooks,
                commands,
                rpcs,
                websearch_providers,
                aisdk_hooks,
                permission_hooks,
                shell_hooks,
                session_hooks,
                artifact_providers,
                artifact_default,
                push_hooks,
                integration_ops,
            ) = {
                let mut guard = capture.lock().unwrap();
                (
                    std::mem::take(&mut guard.plugin_id),
                    // Clone (not take): `ctx.tool.list()` reads the live
                    // capture after setup, like TS's registry snapshot.
                    guard.tools.clone(),
                    std::mem::take(&mut guard.hooks),
                    // Clone (not take): `ctx.command.list()` reads the live
                    // capture after setup, like TS's command registry.
                    guard.commands.clone(),
                    std::mem::take(&mut guard.rpcs),
                    std::mem::take(&mut guard.websearch_providers),
                    std::mem::take(&mut guard.aisdk_hooks),
                    std::mem::take(&mut guard.permission_hooks),
                    std::mem::take(&mut guard.shell_hooks),
                    std::mem::take(&mut guard.session_hooks),
                    std::mem::take(&mut guard.artifact_providers),
                    std::mem::take(&mut guard.artifact_default),
                    std::mem::take(&mut guard.push_hooks),
                    std::mem::take(&mut guard.integration_ops),
                )
            };
            if id.is_empty() {
                deactivate_catalog_transforms(&capture.lock().unwrap().activation.clone());
                return Err(LOAD_ERROR.to_owned());
            }
            let activation = capture.lock().unwrap().activation.clone();
            let loaded = Arc::new(LoadedPlugin {
                id,
                activation,
                tools,
                hooks,
                commands,
                aisdk_hooks,
                permission_hooks,
                shell_hooks,
                session_hooks,
                artifact_providers,
                artifact_default,
                push_hooks,
                integration_ops,
                session: Arc::new(Mutex::new(session)),
                runtime,
            });
            for (rpc_id, methods) in rpcs {
                register_rpc(rpc_id, loaded.clone(), methods);
            }
            for (provider_id, provider_name) in websearch_providers {
                register_websearch_provider(provider_id, loaded.clone(), provider_name);
            }
            for strategy_id in std::mem::take(&mut capture.lock().unwrap().worktree_strategies) {
                register_worktree_strategy(strategy_id, loaded.clone());
            }
            for hook_name in &loaded.push_hooks {
                register_push_hook(hook_name.clone(), loaded.clone());
            }
            register_integration_impls(&loaded, &location_root_of(&capture.lock().unwrap().root.clone()));
            attach_catalog_owners(&loaded.activation, &loaded);
            Ok(loaded)
        }
        Err(diag) => {
            deactivate_catalog_transforms(&capture.lock().unwrap().activation.clone());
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

/// Global activation gate: TS serializes every plugin activation, so
/// transform plans never observe a half-registered peer generation.
fn activation_gate() -> &'static tokio::sync::Mutex<()> {
    static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
}

static CATALOG_REPLAY_GATE: OnceLock<std::sync::Arc<tokio::sync::Mutex<()>>> = OnceLock::new();
static CATALOG_REPLAY_LOCKS: OnceLock<Mutex<HashMap<String, tokio::sync::OwnedMutexGuard<()>>>> = OnceLock::new();

fn catalog_replay_locks() -> &'static Mutex<HashMap<String, tokio::sync::OwnedMutexGuard<()>>> {
    CATALOG_REPLAY_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogDomain {
    Skill,
    Reference,
    Command,
}

#[derive(Default)]
struct CatalogNotificationBatch {
    depth: usize,
    order: Vec<CatalogDomain>,
}

/// One deferred effective-change notification per domain during a plugin
/// activation, matching TS `State.batch`. Nested begin/end pairs span an
/// entire activation while individual plugin loads may also bracket
/// themselves. Domains publish in first-touch order, like TS's notification
/// set.
static CATALOG_NOTIFICATION_BATCH: OnceLock<Mutex<HashMap<String, CatalogNotificationBatch>>> = OnceLock::new();

fn catalog_notifications() -> &'static Mutex<HashMap<String, CatalogNotificationBatch>> {
    CATALOG_NOTIFICATION_BATCH.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn catalog_batch_begin(root: &str) {
    let mut guard = catalog_notifications().lock().unwrap();
    guard.entry(root.to_owned()).or_default().depth += 1;
}

fn catalog_batch_touch(root: &str, domains: &[CatalogDomain]) -> bool {
    let mut guard = catalog_notifications().lock().unwrap();
    let Some(batch) = guard.get_mut(root) else {
        return false;
    };
    for domain in domains {
        if !batch.order.contains(domain) {
            batch.order.push(*domain);
        }
    }
    true
}

fn catalog_batch_finish(root: &str) -> Option<Vec<CatalogDomain>> {
    let mut guard = catalog_notifications().lock().unwrap();
    let batch = guard.get_mut(root)?;
    if batch.depth > 1 {
        batch.depth -= 1;
        return None;
    }
    let order = guard.remove(root)?.order;
    Some(order)
}

/// Defers a catalog state notification until the enclosing batch ends, or
/// publishes the final effective catalog immediately when no batch is active.
async fn catalog_notify(root: &str, skill: bool, reference: bool) {
    let domains: Vec<CatalogDomain> = [(skill, CatalogDomain::Skill), (reference, CatalogDomain::Reference)]
        .into_iter()
        .filter_map(|(touched, domain)| touched.then_some(domain))
        .collect();
    if catalog_batch_touch(root, &domains) {
        return;
    }
    let Some(services) = host_services() else {
        return;
    };
    publish_catalogs(root, &services, &domains).await;
}

pub(super) async fn catalog_batch_end(root: &str) {
    let Some(domains) = catalog_batch_finish(root) else {
        return;
    };
    if domains.is_empty() {
        return;
    }
    let Some(services) = host_services() else {
        return;
    };
    publish_catalogs(root, &services, &domains).await;
}

async fn publish_activation_failure(root: &str) {
    let Some(services) = host_services() else {
        return;
    };
    publish_catalogs(root, &services, &[CatalogDomain::Skill, CatalogDomain::Reference, CatalogDomain::Command]).await;
    let location = opencode_api_types::LocationRef { directory: root.into(), workspace_id: None };
    super::event_bus::publish_plugin_updated(&services.bus, &location);
}

/// Computes the final effective projections and publishes only those whose
/// serialized value differs from the last published one (TS `State.changes`).
/// Intermediate values inside a batch are never recorded as published.
async fn publish_catalogs(root: &str, services: &HostServices, domains: &[CatalogDomain]) {
    for domain in domains {
        match domain {
            CatalogDomain::Skill => {
                let store = services.store.clone();
                let lookup_root = root.to_owned();
                let after = run_deep(move || async move {
                    let skills = super::catalogs::skills_for_root(&lookup_root, &store).await;
                    serde_json::to_string(&skills).unwrap_or_default()
                })
                .await;
                if let Ok(after) = after {
                    let publish = catalog_should_publish(root, *domain, after);
                    if publish {
                        super::event_bus::publish_skill_updated(&services.bus, root);
                    }
                }
            }
            CatalogDomain::Reference => {
                let store = services.store.clone();
                let compute_store = store.clone();
                let lookup_root = root.to_owned();
                let after = run_deep(move || async move {
                    let references = super::catalogs::references_for_root(&lookup_root, &compute_store).await;
                    let json = serde_json::to_string(&references).unwrap_or_default();
                    (json, references)
                })
                .await;
                if let Ok((after, references)) = after {
                    let publish = catalog_should_publish(root, *domain, after);
                    if publish {
                        super::event_bus::publish_reference_updated(&services.bus, root);
                        let reconcile_root = root.to_owned();
                        let reconcile_store = store.clone();
                        run_deep(move || async move {
                            super::reference_cache::reconcile(&reconcile_root, &reconcile_store, &references).await;
                        })
                        .await
                        .ok();
                    }
                }
            }
            CatalogDomain::Command => {
                let store = services.store.clone();
                let lookup_root = root.to_owned();
                let after = run_deep(move || async move {
                    let commands = super::catalogs::commands_for_root_cached(&lookup_root, &store).await;
                    serde_json::to_string(&commands).unwrap_or_default()
                })
                .await;
                if let Ok(after) = after {
                    let publish = catalog_should_publish(root, *domain, after);
                    if publish {
                        super::event_bus::publish_command_updated(&services.bus, root);
                    }
                }
            }
        }
    }
}

/// Last effectively published catalog JSON per root, matching TS
/// `State.changes`: an unchanged projection never notifies again.
#[derive(Default)]
struct CatalogPublished {
    skill: Option<String>,
    reference: Option<String>,
    command: Option<String>,
}

static CATALOG_PUBLISHED: OnceLock<Mutex<HashMap<String, CatalogPublished>>> = OnceLock::new();

fn catalog_published() -> &'static Mutex<HashMap<String, CatalogPublished>> {
    CATALOG_PUBLISHED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn catalog_should_publish(root: &str, domain: CatalogDomain, next: String) -> bool {
    let mut guard = catalog_published().lock().unwrap();
    let entry = guard.entry(root.to_owned()).or_default();
    let slot = match domain {
        CatalogDomain::Skill => &mut entry.skill,
        CatalogDomain::Reference => &mut entry.reference,
        CatalogDomain::Command => &mut entry.command,
    };
    if slot.as_ref() == Some(&next) {
        return false;
    }
    *slot = Some(next);
    true
}

async fn fingerprint(target: &Path) -> CacheKey {
    // A directory target's own metadata does not change when its source files
    // do, so package/local directories hash their source tree.
    if target.is_dir()
        && let Ok((files, _)) = read_tree(target).await
    {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        files.hash(&mut hasher);
        (target.to_string_lossy().into_owned(), 0, hasher.finish())
    } else {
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
}

/// Cached activation for a target whose current stamp is already loaded,
/// without forcing a fresh execution. TS serves a location's artifact
/// providers from that location's own service instance, whose state only
/// contains plugins already activated there; a cold read must not execute
/// the plugin just to list it.
pub(super) async fn load_local_peek(target: &Path) -> Option<Arc<LoadedPlugin>> {
    let key = fingerprint(target).await;
    cache()
        .lock()
        .ok()
        .and_then(|guard| guard.get(&key).cloned())
        .filter(|plugin| !activation_is_dead(&plugin.activation))
}

/// Stable failure info for a cached activation that a transform failure
/// disabled, used by inventory rows across repeated reads.
pub(super) async fn failure_for_target(target: &Path) -> Option<ActivationFailure> {
    let key = fingerprint(target).await;
    let (activation, id) = {
        let guard = cache().lock().ok()?;
        let plugin = guard.get(&key)?;
        (plugin.activation.clone(), plugin.id.clone())
    };
    if !activation_is_dead(&activation) {
        return None;
    }
    activation_failure_info(&activation).map(|mut failure| {
        if failure.id.is_empty() {
            failure.id = id;
        }
        failure
    })
}

/// Cached load: the same target+stamp reuses its activation (and tools).
pub(super) async fn load_local_cached(target: &Path) -> Result<Arc<LoadedPlugin>, String> {
    let root = location_root_of(target.parent().unwrap_or(Path::new("")).to_string_lossy().as_ref());
    load_local_cached_at(target, &root).await
}

/// Cached package activation attributed to the project location.
pub(super) async fn load_local_cached_at(target: &Path, location_root: &str) -> Result<Arc<LoadedPlugin>, String> {
    let _activation_guard = activation_gate().lock().await;
    catalog_batch_begin(location_root);
    let result = load_local_cached_locked(target, location_root).await;
    catalog_batch_end(location_root).await;
    result
}

async fn load_local_cached_locked(target: &Path, location_root: &str) -> Result<Arc<LoadedPlugin>, String> {
    let key = fingerprint(target).await;
    if let Ok(mut guard) = cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        if activation_is_dead(&hit.activation) {
            // A transform failure disabled this group; report it as failed
            // instead of exposing its registrations as active.
            let error = activation_failure_info(&hit.activation).map(|failure| failure.error).unwrap_or_else(|| {
                "Plugin disabled after skill.transform failed. Check server logs for details.".to_owned()
            });
            return Err(error);
        }
        return Ok(hit.clone());
    }
    // A changed activation closes its plugin and every later local plugin at
    // this location, matching TS's changed suffix reload. `loaded_locals`
    // reloads those later targets in order after this one succeeds.
    let location = location_root.to_owned();
    let suffix: std::collections::HashSet<String> = super::plugin::local_targets(&location)
        .await
        .into_iter()
        .skip_while(|candidate| candidate != target)
        .map(|candidate| candidate.to_string_lossy().into_owned())
        .collect();
    let stale = if let Ok(mut guard) = cache().lock() {
        let mut stale = Vec::new();
        guard.retain(|(target, _, _), plugin| {
            if suffix.contains(target) {
                stale.push(plugin.clone());
                false
            } else {
                true
            }
        });
        stale
    } else {
        Vec::new()
    };
    for plugin in &stale {
        deactivate_catalog_transforms(&plugin.activation);
    }
    let loaded = match load_local_at(target, location_root).await {
        Ok(loaded) => loaded,
        Err(error) => {
            // An ordinary setup failure restores the previous healthy
            // generation instead of leaving the location without it.
            for plugin in stale {
                if !activation_is_dead(&plugin.activation) {
                    continue;
                }
                attach_catalog_owners(&plugin.activation, &plugin);
                DEAD_ACTIVATIONS
                    .get_or_init(|| Mutex::new(std::collections::HashSet::new()))
                    .lock()
                    .unwrap()
                    .remove(&plugin.activation);
            }
            return Err(error);
        }
    };
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, loaded.clone());
    }
    Ok(loaded)
}
