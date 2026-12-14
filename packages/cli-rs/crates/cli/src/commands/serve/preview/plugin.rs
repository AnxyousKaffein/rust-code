//! Plugin routes (`Plugin` service subset): the inventory mirrors TS
//! activation — the built-in plugins (all `active`) plus local plugins
//! discovered under `.opencode/plugin|plugins` (directories and `.ts`/`.js`
//! files, symlinks followed). Third-party JS is never executed by the
//! preview: a local entry that does not syntactically export a default
//! definition is reported `failed` exactly like TS load validation (with an
//! `err_` ref), and `gui` serves a local package's `./gui-experimental`
//! bundle text when present. `form.list` (location-wide pending forms)
//! lives here too since it shares the location response envelope.

use std::path::{Path, PathBuf};

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    InvalidRequestError, PluginFeatures, PluginGuiBundle, PluginInfo, PluginNotFoundError, PluginSource,
    PluginSourceBuiltin, PluginSourceLocal, PluginState, PluginStateActive, PluginStateFailed, TaggedError,
};
use opencode_util::error;
use serde::Deserialize;

use super::session_store::Store;
use super::{json, location};

async fn located(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<Result<(opencode_api_types::LocationPublicRef, String), (StatusCode, Bytes)>> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return Ok(Err(location::lookup_error("plugin lookup", location_ref, error)?));
    }
    let _ = super::startup::resolve_and_persist_best_effort(store, &root).await;
    Ok(Ok((location_ref, root)))
}

/// Built-in plugin ids in TS activation order (`plugin/internal.ts` `pre` list
/// plus the node-group registrations after it), verified against the TS server.
const BUILTIN_IDS: &[&str] = &[
    "opencode.tool.input.repair",
    "opencode.config.worktree",
    "opencode.config.mcp",
    "opencode.mcp.codemode.defaults",
    "opencode.wellknown",
    "opencode.vcs.git",
    "opencode.agent",
    "opencode.fork-notice",
    "opencode.home-memory",
    "opencode.plan",
    "opencode.command",
    "opencode.goal",
    "opencode.skill",
    "opencode.vcs.hg",
    "opencode.models.dev",
    "opencode.provider.amazon.bedrock",
    "opencode.provider.azure",
    "opencode.provider.cerebras",
    "opencode.provider.chatgpt",
    "opencode.provider.cloudflare.ai.gateway",
    "opencode.provider.cloudflare.workers.ai",
    "opencode.provider.databricks",
    "opencode.provider.digitalocean",
    "opencode.provider.github.copilot",
    "opencode.provider.gitlab",
    "opencode.provider.google-ai-plan",
    "opencode.provider.google.vertex",
    "opencode.provider.kilo",
    "opencode.provider.kong",
    "opencode.provider.litellm",
    "opencode.provider.llmgateway",
    "opencode.provider.lmstudio",
    "opencode.provider.modal",
    "opencode.provider.neon",
    "opencode.provider.nvidia",
    "opencode.provider.ollama",
    "opencode.provider.opencode",
    "opencode.provider.snowflake.cortex",
    "opencode.provider.openai",
    "opencode.provider.openai-context-caps",
    "opencode.provider.openrouter",
    "opencode.provider.poe",
    "opencode.provider.portkey",
    "opencode.provider.prompt-cache-key",
    "opencode.provider.sap.ai.core",
    "opencode.provider.vllm",
    "opencode.provider.xai",
    "opencode.provider.zenmux",
    "opencode.provider.claude-agent",
    "opencode.websearch.exa",
    "opencode.websearch.firecrawl",
    "opencode.websearch.parallel",
    "opencode.websearch.tavily",
    "opencode.websearch.tinyfish",
    "opencode.tool.patch",
    "opencode.prompt.openai",
    "opencode.prompt.anthropic",
    "opencode.prompt.arcee",
    "opencode.prompt.meta",
    "opencode.prompt.verbosity",
    "opencode.prompt.identity",
    "opencode.tool.edit",
    "opencode.tool.env-secret",
    "opencode.tool.glob",
    "opencode.tool.grep",
    "opencode.tool.image-generate",
    "opencode.tool.video-generate",
    "opencode.tool.classify",
    "opencode.tools",
    "opencode.tools.mcp-events",
    "opencode.tools.mcp-resources",
    "opencode.tool.question",
    "opencode.tool.read",
    "opencode.tool.artifact",
    "opencode.tool.automation",
    "opencode.tool.cancel",
    "opencode.tool.cd",
    "opencode.tool.machine",
    "opencode.tool.cross-session",
    "opencode.tool.session-interrupt",
    "opencode.tool.session-search",
    "opencode.tool.shell",
    "opencode.tool.skill",
    "opencode.tool.subagent",
    "opencode.tool.codemode-agents",
    "opencode.tool.todo",
    "opencode.tool.webfetch",
    "opencode.tool.websearch",
    "opencode.tool.write",
    "opencode.warming",
    "opencode.config.instruction",
    "opencode.config.reference",
    "opencode.config.agent",
    "opencode.browser",
    "opencode.config.command",
    "opencode.config.compaction",
    "opencode.config.formatter",
    "opencode.config.image",
    "opencode.config.location-watcher",
    "opencode.config.shell",
    "opencode.config.session-search",
    "opencode.config.snapshot",
    "opencode.config.tool-output",
    "opencode.config.compatibility",
    "opencode.config.skill",
    "opencode.mcp.skill",
    "opencode.config.identity",
    "opencode.config.provider",
    "opencode.provider.dynamic",
    "opencode.config.websearch",
    "opencode.config.policy",
];

fn builtin_info(id: &str) -> PluginInfo {
    PluginInfo {
        id: Some(id.into()),
        source: PluginSource::Builtin(PluginSourceBuiltin::default()),
        features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
        state: PluginState::Active(PluginStateActive::default()),
    }
}

/// Local plugin targets under `<root>/.opencode/plugin|plugins` (TS
/// `PluginSourceDirectory.discover`): files ending `.ts`/`.js` and
/// directories, symlinks followed, sorted by target path.
async fn local_targets(root: &str) -> Vec<PathBuf> {
    let mut targets = Vec::new();
    for name in ["plugin", "plugins"] {
        let dir = Path::new(root).join(".opencode").join(name);
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { continue };
        let mut children: Vec<PathBuf> = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            children.push(entry.path());
        }
        children.sort();
        for target in children {
            let is_source_file = target.extension().is_some_and(|ext| ext == "ts" || ext == "js");
            let metadata = tokio::fs::metadata(&target).await;
            let keep = match metadata {
                Ok(meta) if meta.is_dir() => true,
                Ok(meta) if meta.is_file() => is_source_file,
                _ => false,
            };
            if keep {
                targets.push(target);
            }
        }
    }
    targets.sort();
    targets
}

/// One local plugin's inventory row. The plugin executes for real
/// (psychoscript): a successful load carries its declared `id`; a bad
/// default export fails shape validation (`LOAD_ERROR`, TS), a missing or
/// uncompilable target fails as `Plugin failed to load` (TS supervisor).
async fn local_info(target: &Path) -> PluginInfo {
    let exists = tokio::fs::metadata(target).await.is_ok();
    let failed = |error: &str| {
        PluginState::Failed(PluginStateFailed {
            status: Default::default(),
            error: error.to_owned(),
            r#ref: Some(format!("err_{}", opencode_api::id::descending())),
        })
    };
    let source = PluginSource::Local(PluginSourceLocal {
        r#type: Default::default(),
        path: target.to_string_lossy().into_owned().into(),
    });
    if !exists {
        return PluginInfo {
            id: None,
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: failed("Plugin failed to load"),
        };
    }
    match super::pluginexec::load_local_cached(target).await {
        Ok(loaded) => PluginInfo {
            id: Some(loaded.id.clone().into()),
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: PluginState::Active(PluginStateActive::default()),
        },
        Err(error) if error == super::pluginexec::LOAD_ERROR => PluginInfo {
            id: None,
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: failed(super::pluginexec::LOAD_ERROR),
        },
        Err(error) => PluginInfo {
            id: None,
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: failed(&error),
        },
    }
}

/// Executed local plugins for a location root (cached activations), in
/// discovery order. Failed loads are skipped (the inventory reports them).
pub(super) async fn loaded_locals(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    let mut out = Vec::new();
    for target in local_targets(root).await {
        if let Ok(loaded) = super::pluginexec::load_local_cached(&target).await {
            out.push(loaded);
        }
    }
    out
}

/// Executed npm packages declared in config for a location root
/// (resolved against the npm cache; pending specs are skipped).
pub(super) async fn loaded_packages(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    let mut out = Vec::new();
    for operation in configured_operations(root).await {
        if let Configured::Add(AddTarget::PackageName(spec)) = operation
            && let Some((dir, _name, _version)) = resolve_npm_package(&spec).await
            && let Ok(loaded) = super::pluginexec::load_local_cached(&dir).await
        {
            out.push(loaded);
        }
    }
    out
}

/// Inventory row for an installed npm package: executes its entrypoint
/// like a local (cached), with the source as `package` + installed
/// version (TS `PluginModule.source(target, installed.version)`).
async fn package_info(spec: &str, version: Option<String>, dir: &Path) -> PluginInfo {
    let source = PluginSource::Package(opencode_api_types::PluginSourcePackage {
        r#type: Default::default(),
        target: spec.to_owned(),
        version,
        outdated: None,
        updating: None,
    });
    let failed = |error: &str| {
        PluginState::Failed(PluginStateFailed {
            status: Default::default(),
            error: error.to_owned(),
            r#ref: Some(format!("err_{}", opencode_api::id::descending())),
        })
    };
    match super::pluginexec::load_local_cached(dir).await {
        Ok(loaded) => PluginInfo {
            id: Some(loaded.id.clone().into()),
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: PluginState::Active(PluginStateActive::default()),
        },
        Err(error) if error == super::pluginexec::LOAD_ERROR => PluginInfo {
            id: None,
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: failed(super::pluginexec::LOAD_ERROR),
        },
        Err(error) => PluginInfo {
            id: None,
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: failed(&error),
        },
    }
}

/// Builtins a remove operation can never switch off (TS
/// `PluginInternal.guarded`): the Console connection and policy enforcement.
const GUARDED: &[&str] = &["opencode.provider.opencode", "opencode.config.policy"];

/// TS `matches` (PluginSupervisor.resolve): `*`, `prefix.*`, or exact.
fn supervisor_matches(selector: &str, target: &str) -> bool {
    selector == "*"
        || selector.ends_with(".*") && target.starts_with(&selector[..selector.len() - 1])
        || selector == target
}

/// Full inventory for a location, mirroring TS `PluginSupervisor.resolve`:
/// discovered locals are `add` operations first, config applies last; the
/// listing is enabled pre builtins, then loaded packages (locals here —
/// third-party JS is never executed, so a local's `id` stays unset), then
/// enabled post builtins. Removes only disable (guarded builtins and, for
/// `-*`, recorded failures aside); an add naming a selected plugin id
/// re-enables it instead of loading.
async fn inventory(root: &str) -> Vec<PluginInfo> {
    let cut = BUILTIN_IDS.iter().position(|id| *id == "opencode.config.instruction").unwrap_or(BUILTIN_IDS.len());
    let mut enabled: std::collections::HashSet<String> = BUILTIN_IDS.iter().map(|id| (*id).to_owned()).collect();
    // Loaded package-shaped rows keyed by load target, insertion-ordered.
    let mut packages: indexmap::IndexMap<String, PluginInfo> = indexmap::IndexMap::new();
    let mut failures: indexmap::IndexMap<String, PluginInfo> = indexmap::IndexMap::new();
    let mut operations: Vec<Configured> = local_targets(root)
        .await
        .into_iter()
        .map(|path| Configured::Add(AddTarget::Local(path.to_string_lossy().into_owned())))
        .collect();
    operations.extend(configured_operations(root).await);
    for operation in operations {
        match operation {
            Configured::Remove(selector) => {
                if selector == "*" {
                    failures.clear();
                }
                for id in BUILTIN_IDS {
                    if supervisor_matches(&selector, id) && !GUARDED.contains(id) {
                        enabled.remove(*id);
                    }
                }
                // Locals carry no loaded id in the preview; match by path
                // (the only identity the inventory exposes for them).
                packages.retain(|key, _| !supervisor_matches(&selector, key));
            }
            Configured::Add(add) => {
                let target = add.spec();
                let matched: Vec<&str> =
                    BUILTIN_IDS.iter().copied().filter(|id| supervisor_matches(target, id)).collect();
                let selects_plugins =
                    !matched.is_empty() || target == "*" || target.ends_with(".*") || target.starts_with("opencode.");
                if selects_plugins {
                    enabled.extend(matched.iter().map(|id| (*id).to_owned()));
                    continue;
                }
                match add {
                    AddTarget::Local(path) => {
                        let path = PathBuf::from(&path);
                        let info = local_info(&path).await;
                        if matches!(info.state, PluginState::Failed(_)) {
                            failures.insert(path.to_string_lossy().into_owned(), info);
                        } else {
                            failures.shift_remove(path.to_string_lossy().as_ref());
                            packages.insert(path.to_string_lossy().into_owned(), info);
                        }
                    }
                    AddTarget::PackageName(spec) => {
                        // Bare specs resolve against the npm cache (TS
                        // `Npm.resolve`): an installed package executes and
                        // lists as `package`; without an install the op
                        // stays pending and never enters the inventory.
                        if let Some((dir, _name, version)) = resolve_npm_package(&spec).await {
                            let info = package_info(&spec, version, &dir).await;
                            let key = spec.clone();
                            if matches!(info.state, PluginState::Failed(_)) {
                                failures.insert(key, info);
                            } else {
                                failures.shift_remove(&key);
                                packages.insert(key, info);
                            }
                        }
                    }
                }
            }
        }
    }
    let mut items: Vec<PluginInfo> = Vec::new();
    for id in &BUILTIN_IDS[..cut] {
        if enabled.contains(*id) {
            items.push(builtin_info(id));
        }
    }
    items.extend(packages.into_values());
    for id in &BUILTIN_IDS[cut..] {
        if enabled.contains(*id) {
            items.push(builtin_info(id));
        }
    }
    items.extend(failures.into_values());
    items
}

enum Configured {
    Remove(String),
    Add(AddTarget),
}

/// An `add` operation's load target. `Local` keeps the resolved absolute
/// path text (also the `spec` the supervisor selector test reads); a
/// `PackageName` is a bare npm spec.
enum AddTarget {
    Local(String),
    PackageName(String),
}

// ---------------------------------------------------------------------------
// npm cache resolution (TS `Npm.resolve` subset, offline): a registry
// spec resolves to `<cache>/npm/<key>/<generation>/node_modules/<name>`
// when that installation exists; otherwise the op stays pending.

/// Parsed registry spec: package name + cache-key spec text (TS `parse`).
fn parse_registry_spec(spec: &str) -> Option<(String, String)> {
    // Alias form `name@npm:<inner>` resolves to the real package.
    let inner = if let Some(idx) = spec.find("@npm:") { &spec[idx + 5..] } else { spec };
    // Git/URL/file specs are not registry installs here.
    if inner.starts_with("git+") || inner.contains("://") || inner.starts_with("github:") {
        return None;
    }
    let (name, raw_spec) = match inner.rfind('@') {
        Some(0) | None => {
            if inner.is_empty() || inner.starts_with('.') || inner.starts_with('/') {
                return None;
            }
            (inner.to_owned(), "latest".to_owned())
        }
        Some(idx) => {
            let (name, version) = inner.split_at(idx);
            if name.is_empty() {
                return None;
            }
            (name.to_owned(), version[1..].to_owned())
        }
    };
    if name.is_empty() || name.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    Some((name, raw_spec))
}

fn npm_cache_key(spec: &str, name: &str, raw_spec: &str) -> String {
    let _ = spec;
    format!("{name}@{raw_spec}")
}

/// Resolves a bare spec to its installed directory under the npm cache,
/// mirroring TS `Npm.resolve` (current generation only, no install).
async fn resolve_npm_package(spec: &str) -> Option<(PathBuf, String, Option<String>)> {
    let (name, raw_spec) = parse_registry_spec(spec)?;
    let paths = opencode_local::paths::Paths::from_env().ok()?;
    let dir = paths.cache.join("npm").join(npm_cache_key(spec, &name, &raw_spec));
    // Current generation: largest numeric entry without a `.rejected` twin.
    let mut entries: Vec<String> = Vec::new();
    let mut read = tokio::fs::read_dir(&dir).await.ok()?;
    while let Ok(Some(entry)) = read.next_entry().await {
        entries.push(entry.file_name().to_string_lossy().into_owned());
    }
    let current = entries
        .iter()
        .filter(|e| e.parse::<u64>().is_ok() && !entries.iter().any(|other| other == &format!("{e}.rejected")))
        .max_by_key(|e| e.parse::<u64>().unwrap_or(0))
        .cloned()?;
    let installed = dir.join(&current).join("node_modules").join(&name);
    if !installed.is_dir() {
        return None;
    }
    let version = tokio::fs::read_to_string(installed.join("package.json"))
        .await
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("version").and_then(serde_json::Value::as_str).map(ToOwned::to_owned));
    Some((installed, name, version))
}

impl AddTarget {
    fn spec(&self) -> &str {
        match self {
            AddTarget::Local(path) => path,
            AddTarget::PackageName(name) => name,
        }
    }
}

/// Config `plugins` operations in TS `scan` order (documents in entry order;
/// `-target` is a remove, objects use their `package`).
async fn configured_operations(root: &str) -> Vec<Configured> {
    let entries = match super::startup::entries_for(root).await {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut operations = Vec::new();
    for entry in &entries {
        let opencode_api_types::ConfigEntry::Document(document) = entry else { continue };
        let Some(items) = &document.info.plugins else { continue };
        let base_dir = document
            .path
            .as_ref()
            .and_then(|path| Path::new(path.as_str()).parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from(root));
        for item in items {
            let raw = match item {
                opencode_api_types::ConfigEntryDocumentInfoPluginsItem::String(name) => name.clone(),
                opencode_api_types::ConfigEntryDocumentInfoPluginsItem::Object(object) => object.package.clone(),
                opencode_api_types::ConfigEntryDocumentInfoPluginsItem::Unknown(_) => continue,
            };
            if let Some(rest) = raw.strip_prefix('-') {
                if !rest.is_empty() {
                    operations.push(Configured::Remove(rest.to_owned()));
                }
                continue;
            }
            let target = raw.strip_prefix("file://").unwrap_or(&raw).to_owned();
            if Path::new(&target).is_absolute() {
                let path = PathBuf::from(&target);
                // TS drops configured absolute *files* with a warning.
                if path.is_dir() {
                    operations.push(Configured::Add(AddTarget::Local(target)));
                }
            } else if target.starts_with("./") || target.starts_with("../") {
                operations
                    .push(Configured::Add(AddTarget::Local(base_dir.join(&target).to_string_lossy().into_owned())));
            } else {
                operations.push(Configured::Add(AddTarget::PackageName(target)));
            }
        }
    }
    operations
}

/// `GET /api/plugin`
pub(super) async fn list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            let data = inventory(&root).await;
            json(
                StatusCode::OK,
                serde_json::json!({ "location": { "directory": location_ref.directory }, "data": data }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/plugin/gui?id=...`
pub(super) async fn gui(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let id = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .find(|(key, _)| key == "id")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            // A local package's `./gui-experimental` file, only when the plugin
            // is active in the inventory (matched by directory name or package
            // name); TS answers 404 for failed plugins even with a bundle file.
            let mut bundle: Option<PluginGuiBundle> = None;
            for target in local_targets(&root).await {
                if matches!(local_info(&target).await.state, PluginState::Failed(_)) {
                    continue;
                }
                let package_name = if target.is_dir() {
                    tokio::fs::read_to_string(target.join("package.json"))
                        .await
                        .ok()
                        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                        .and_then(|value| value.get("name").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
                } else {
                    None
                };
                let dir_name = target.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                if id != dir_name && package_name.as_deref() != Some(id.as_str()) {
                    continue;
                }
                let gui_file = ["gui-experimental.js", "gui-experimental.mjs", "gui-experimental.cjs"]
                    .iter()
                    .map(|name| target.join(name))
                    .find(|path| path.is_file());
                if let Some(file) = gui_file
                    && let Ok(code) = tokio::fs::read_to_string(&file).await
                {
                    let revision = format!("{:x}", {
                        use std::hash::{Hash, Hasher};
                        let mut hasher = std::collections::hash_map::DefaultHasher::new();
                        code.hash(&mut hasher);
                        hasher.finish()
                    });
                    let mut options = indexmap::IndexMap::new();
                    options.insert("id".to_owned(), serde_json::Value::String(id.clone()));
                    bundle = Some(PluginGuiBundle { code, revision, options });
                }
                break;
            }
            match bundle {
                Some(bundle) => json(
                    StatusCode::OK,
                    serde_json::json!({ "location": { "directory": location_ref.directory }, "data": bundle }),
                ),
                None => json(
                    StatusCode::NOT_FOUND,
                    PluginNotFoundError {
                        tag: PluginNotFoundError::TAG.into(),
                        plugin_id: id.clone(),
                        message: format!("No active plugin with a ./gui-experimental bundle: {id}"),
                    },
                ),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/plugin/check`
pub(super) async fn check(
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize, Default)]
    struct Input {
        #[serde(default)]
        target: Option<String>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let input: Input = if bytes.is_empty() {
        Input::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(error) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: error.to_string(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            }
        }
    };
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            let data = inventory(&root).await;
            let targets: Vec<String> = data
                .iter()
                .filter_map(|plugin| match &plugin.source {
                    PluginSource::Package(source) => Some(source.target.clone()),
                    _ => None,
                })
                .collect();
            if let Some(target) = &input.target
                && !targets.iter().any(|known| known == target)
            {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!("Plugin package is not in the current server inventory: {target}"),
                        kind: None,
                        field: Some("target".into()),
                    },
                );
            }
            json(
                StatusCode::OK,
                serde_json::json!({ "location": { "directory": location_ref.directory }, "data": data }),
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/plugin/update`
pub(super) async fn update(
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize, Default)]
    struct Input {
        #[serde(default)]
        targets: Vec<String>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let input: Input = if bytes.is_empty() {
        Input::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(error) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: error.to_string(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            }
        }
    };
    match located(query, directory, store).await? {
        Ok((_, root)) => {
            let data = inventory(&root).await;
            let known: Vec<String> = data
                .iter()
                .filter_map(|plugin| match &plugin.source {
                    PluginSource::Package(source) => Some(source.target.clone()),
                    _ => None,
                })
                .collect();
            let unknown: Vec<&String> = input.targets.iter().filter(|target| !known.contains(target)).collect();
            if !unknown.is_empty() {
                let joined = unknown.iter().map(|target| target.as_str()).collect::<Vec<_>>().join(", ");
                json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!("Plugin packages are not in the current server inventory: {joined}"),
                        kind: None,
                        field: Some("targets".into()),
                    },
                )
            } else {
                // Known package targets cannot occur without package plugins;
                // kept for shape parity with the empty-targets 204.
                Ok((StatusCode::NO_CONTENT, Bytes::new()))
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/form`: all pending forms for the location (all sessions).
pub(super) async fn form_list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let data = super::form::pending_all().await;
            json(
                StatusCode::OK,
                serde_json::json!({ "location": { "directory": location_ref.directory }, "data": data }),
            )
        }
        Err(reply) => Ok(reply),
    }
}
