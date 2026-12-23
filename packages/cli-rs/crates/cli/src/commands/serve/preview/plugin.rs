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
pub(super) async fn local_targets(root: &str) -> Vec<PathBuf> {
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
fn failed_state(error: &str, ref_id: Option<String>) -> PluginState {
    PluginState::Failed(PluginStateFailed {
        status: Default::default(),
        error: error.to_owned(),
        r#ref: Some(ref_id.unwrap_or_else(|| format!("err_{}", opencode_api::id::descending()))),
    })
}

async fn local_info(target: &Path) -> PluginInfo {
    let exists = tokio::fs::metadata(target).await.is_ok();
    let source = PluginSource::Local(PluginSourceLocal {
        r#type: Default::default(),
        path: target.to_string_lossy().into_owned().into(),
    });
    if !exists {
        return PluginInfo {
            id: None,
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: failed_state("Plugin failed to load", None),
        };
    }
    match super::pluginexec::load_local_cached(target).await {
        Ok(loaded) => PluginInfo {
            id: Some(loaded.id.clone().into()),
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: PluginState::Active(PluginStateActive::default()),
        },
        Err(error) => {
            let failure = super::pluginexec::failure_for_target(target).await;
            let id = failure.as_ref().filter(|failure| !failure.id.is_empty()).map(|failure| failure.id.clone().into());
            let (error, ref_id) = match failure {
                Some(failure) => (failure.error, Some(failure.ref_id)),
                None => (error, None),
            };
            PluginInfo {
                id,
                source,
                features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
                state: failed_state(&error, ref_id),
            }
        }
    }
}

/// Executed local plugins for a location root (cached activations), in
/// discovery order. Failed loads are skipped (the inventory reports them).
pub(super) async fn loaded_locals(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    super::pluginexec::catalog_batch_begin(root);
    let mut out = Vec::new();
    for target in local_targets(root).await {
        if let Ok(loaded) = super::pluginexec::load_local_cached(&target).await {
            out.push(loaded);
        }
    }
    super::pluginexec::catalog_batch_end(root).await;
    out
}

/// Local and package plugins for a location root in TS activation order
/// (`local` targets, then configured packages), batched as one activation
/// diff so catalog notifications coalesce at the end.
pub(super) async fn loaded_all(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    super::pluginexec::catalog_batch_begin(root);
    let mut out = loaded_locals(root).await;
    out.extend(loaded_packages(root).await);
    super::pluginexec::catalog_batch_end(root).await;
    out
}

/// Local plugins for a location root whose current stamp is already
/// activated in this process, without executing anything new. Cold reads
/// (TS serves a location's own service instance) must not activate a
/// plugin just to observe it.
pub(super) async fn loaded_locals_cached(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    let mut out = Vec::new();
    for target in local_targets(root).await {
        if let Some(loaded) = super::pluginexec::load_local_peek(&target).await {
            out.push(loaded);
        }
    }
    out
}

/// Executed npm packages declared in config for a location root
/// (resolved against the npm cache; pending specs are skipped).
pub(super) async fn loaded_packages(root: &str) -> Vec<std::sync::Arc<super::pluginexec::LoadedPlugin>> {
    super::pluginexec::catalog_batch_begin(root);
    let mut out = Vec::new();
    for operation in configured_operations(root).await {
        if let Configured::Add(AddTarget::PackageName(spec)) = operation {
            if resolve_npm_package(&spec).await.is_none() {
                let _ = ensure_installed(&spec).await;
            }
            if let Some((dir, _name, _version)) = resolve_npm_package(&spec).await
                && let Ok(loaded) = super::pluginexec::load_local_cached_at(&dir, root).await
            {
                out.push(loaded);
            }
        }
    }
    super::pluginexec::catalog_batch_end(root).await;
    out
}

/// Inventory row for an installed npm package: executes its entrypoint
/// like a local (cached), with the source as `package` + installed
/// version (TS `PluginModule.source(target, installed.version)`).
async fn package_info(spec: &str, version: Option<String>, dir: &Path, root: &str) -> PluginInfo {
    let outdated = match npm_check_cache().lock() {
        Ok(cache) => cache.get(spec).copied(),
        Err(_) => None,
    };
    let outdated = match outdated {
        Some(value) => Some(value),
        None => match npm_check(spec).await {
            Ok(value) => {
                if let Ok(mut cache) = npm_check_cache().lock() {
                    cache.insert(spec.to_owned(), value);
                }
                // TS auto-update: only specs that follow the remote
                // (`@latest` as written, or a range) update on their own.
                let follows = if let Some(git) = parse_git_spec(spec) {
                    git.follows()
                } else {
                    parse_registry_spec(spec)
                        .map(|(name, raw)| {
                            let _ = name;
                            let written = spec.rfind('@').is_some_and(|idx| idx > 0);
                            spec_follows(&raw, written)
                        })
                        .unwrap_or(false)
                };
                if value && follows {
                    let _ = force_reinstall(spec).await;
                    if let Ok(mut cache) = npm_check_cache().lock() {
                        cache.insert(spec.to_owned(), false);
                    }
                    Some(false)
                } else {
                    Some(value)
                }
            }
            Err(_) => None,
        },
    };
    let source = PluginSource::Package(opencode_api_types::PluginSourcePackage {
        r#type: Default::default(),
        target: spec.to_owned(),
        version,
        outdated,
        updating: None,
    });
    match super::pluginexec::load_local_cached_at(dir, root).await {
        Ok(loaded) => PluginInfo {
            id: Some(loaded.id.clone().into()),
            source,
            features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
            state: PluginState::Active(PluginStateActive::default()),
        },
        Err(error) => {
            let failure = super::pluginexec::failure_for_target(dir).await;
            let id = failure.as_ref().filter(|failure| !failure.id.is_empty()).map(|failure| failure.id.clone().into());
            let (error, ref_id) = match failure {
                Some(failure) => (failure.error, Some(failure.ref_id)),
                None => (error, None),
            };
            PluginInfo {
                id,
                source,
                features: PluginFeatures { server: Some(true), tui: None, rpc: None, gui: None },
                state: failed_state(&error, ref_id),
            }
        }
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
pub(super) async fn inventory(root: &str) -> Vec<PluginInfo> {
    super::pluginexec::catalog_batch_begin(root);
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
                        // Bare specs install on demand (TS `Npm.add` in
                        // the supervisor): resolve from the cache, and
                        // when missing, reify from the registry first.
                        // A spec installed fresh in this pass reports no
                        // `source.version`, exactly like TS: its staged
                        // `metadata()` read runs before the tree edge
                        // carries a version, so the fresh generation is
                        // version-less until the next resolve.
                        let freshly_installed = resolve_npm_package(&spec).await.is_none();
                        if freshly_installed
                            && ensure_installed(&spec).await.is_ok()
                            && let Ok(paths) = opencode_local::paths::Paths::from_env()
                            && let Some((name, raw_spec)) = parse_registry_spec(&spec)
                        {
                            collect_generations(&paths.cache.join("npm").join(npm_cache_key(&spec, &name, &raw_spec)))
                                .await;
                        }
                        if let Some((dir, _name, version)) = resolve_npm_package(&spec).await {
                            let key = spec.clone();
                            let reported_version = if freshly_installed { None } else { version.clone() };
                            let info = package_info(&spec, reported_version, &dir, root).await;
                            // TS supervisor: a newer version that fails to
                            // load is rejected so the previous one wins.
                            let info = if matches!(info.state, PluginState::Failed(_))
                                && let Some(installed_version) = &version
                                && npm_reject(&spec, installed_version).await.unwrap_or(false)
                            {
                                match resolve_npm_package(&spec).await {
                                    Some((prev_dir, _, prev_version)) => {
                                        package_info(&spec, prev_version, &prev_dir, root).await
                                    }
                                    None => info,
                                }
                            } else {
                                info
                            };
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
    super::pluginexec::catalog_batch_end(root).await;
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

/// First 12 hex chars of the SHA-256 of `text` (TS `key()` git hash).
fn sha12_hex(text: &str) -> String {
    use ring::digest::{Context, SHA256};
    let mut context = Context::new(&SHA256);
    context.update(text.as_bytes());
    let digest = context.finish();
    digest.as_ref().iter().take(6).map(|byte| format!("{byte:02x}")).collect()
}

/// TS `gitSlug`: last path segment of the spec (sans `.git`), sanitized.
fn git_slug(spec: &str) -> String {
    let target = spec.split('#').next().unwrap_or(spec);
    let decoded = percent_decode_loose(target);
    let trimmed = decoded.strip_suffix(".git").unwrap_or(&decoded).to_owned();
    let last = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or(&trimmed).to_owned();
    let cleaned: String =
        last.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let cleaned = cleaned.trim_matches('-').to_owned();
    if cleaned.is_empty() { "repository".to_owned() } else { cleaned }
}

fn percent_decode_loose(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// True when a hex string is a full git commit hash (TS `isCommit`:
/// 40 or 64 hex chars).
fn is_commit_hex(text: &str) -> bool {
    (text.len() == 40 || text.len() == 64) && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// A parsed git target (TS `Target` git variant subset): the clone URL
/// (scheme form as written), optional ref, and cache dir name.
struct GitTarget {
    url: String,
    slug: String,
    committish: Option<String>,
    /// `#semver:<range>` fragment (TS `gitRange`): mutually exclusive
    /// with a plain committish in `npm-package-arg`.
    range: Option<String>,
    /// `#path:<subdir>` fragment (TS `gitSubdir`, stored with a leading
    /// `/`): the package root is that subdirectory of the clone.
    path: Option<String>,
    key: String,
}

impl GitTarget {
    fn follows(&self) -> bool {
        self.range.is_some()
    }
    fn mutable(&self) -> bool {
        self.range.is_some() || !self.committish.as_deref().is_some_and(is_commit_hex)
    }
}

/// Parses a git package spec the way `npm-package-arg` does for the
/// forms the preview supports: `git+<url>[#<committish>]`,
/// `git://…`, `ssh://…`, `github:<owner>/<repo>[#<ref>]`, and plain
/// `https://…/*.git` URLs. `None` for non-git specs.
fn parse_git_spec(spec: &str) -> Option<GitTarget> {
    let (url_part, committish, range, subdir) = match spec.split_once('#') {
        Some((url, frag)) => {
            let mut committish: Option<String> = None;
            let mut range: Option<String> = None;
            let mut subdir: Option<String> = None;
            for part in frag.split("::") {
                if part.is_empty() {
                    continue;
                }
                match part.split_once(':') {
                    None => {
                        if committish.is_some() {
                            return None;
                        }
                        committish = Some(part.to_owned());
                    }
                    Some(("semver", value)) => {
                        if range.is_some() || committish.is_some() {
                            return None;
                        }
                        range = Some(percent_decode_loose(value));
                    }
                    Some(("path", value)) => {
                        if subdir.is_some() {
                            return None;
                        }
                        subdir = Some(format!("/{value}"));
                    }
                    Some(_) => {}
                }
            }
            if range.is_some() && committish.is_some() {
                return None;
            }
            (url, committish.filter(|f| !f.is_empty()), range.filter(|r| !r.is_empty()), subdir.filter(|s| s.len() > 1))
        }
        None => (spec, None, None, None),
    };
    // scp-style SSH (`git@host:path`): `npm-package-arg` treats it as git
    // (`isGit`) and hosted-git-info rewrites known hosts to `ssh://…`
    // (appending `.git` when missing); unknown hosts keep the raw form.
    let scp_style = |text: &str| -> Option<String> {
        let (user_host, path) = text.split_once(':')?;
        if user_host.contains('/') || user_host.contains('@') && user_host.matches('@').count() != 1 {
            return None;
        }
        let (user, host) = user_host.split_once('@')?;
        if user.is_empty() || host.is_empty() || path.is_empty() || path.starts_with("//") {
            return None;
        }
        Some(format!("{user}@{host}:{path}"))
    };
    // `npm-package-arg` only accepts `ssh://` for hosted-git-info hosts
    // (github/gitlab/bitbucket); other ssh URLs are `Unsupported URL Type`.
    let ssh_host_known = |text: &str| -> bool {
        let after_scheme = text.split("://").nth(1).unwrap_or("");
        let host = after_scheme.split('@').last().unwrap_or(after_scheme).split('/').next().unwrap_or("");
        ["github.com", "gitlab.com", "bitbucket.org"].contains(&host)
    };
    let bare = url_part.strip_prefix("git+").unwrap_or(url_part);
    let is_git = url_part.starts_with("git+")
        || url_part.starts_with("git://")
        || (bare.starts_with("ssh://") && ssh_host_known(bare))
        || url_part.starts_with("github:")
        || scp_style(bare).is_some()
        || (url_part.contains("://") && url_part.split('#').next().is_some_and(|u| u.ends_with(".git")));
    if !is_git {
        return None;
    }
    let mut url = url_part.strip_prefix("git+").unwrap_or(url_part).to_owned();
    if let Some(rest) = url.strip_prefix("github:") {
        url = format!("https://github.com/{rest}");
        if !url.ends_with(".git") {
            url.push_str(".git");
        }
    } else if url.starts_with("ssh://") {
        // `hosted-git-info` appends `.git` only for known hosts; other
        // hosts keep the URL as written.
        let known_host = ["github.com", "gitlab.com", "bitbucket.org"]
            .iter()
            .any(|host| url.contains(&format!("@{host}/")) || url.contains(&format!("://{host}/")));
        if known_host && !url.ends_with(".git") {
            url.push_str(".git");
        }
    } else if let Some(scp) = scp_style(&url) {
        // Known hosted SSH gets the `ssh://user@host/path` form with a
        // `.git` suffix; unknown hosts keep scp syntax verbatim (git
        // accepts both, so the clone does not change).
        let (user_host, path) = scp.split_once(':').expect("scp shape checked");
        let known_host =
            ["github.com", "gitlab.com", "bitbucket.org"].contains(&user_host.split('@').nth(1).unwrap_or(""));
        if known_host {
            let path = if path.ends_with(".git") { path.to_owned() } else { format!("{path}.git") };
            url = format!("ssh://{user_host}/{path}");
        }
    }
    let slug = git_slug(spec);
    let key = format!("git-{slug}-{}", sha12_hex(spec));
    Some(GitTarget { url, slug, committish, range, path: subdir, key })
}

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

/// Resolves a git spec to its installed directory + revision (TS
/// `Npm.resolve` for git targets): current generation's
/// `node_modules/<name>` where `<name>` comes from the installed
/// manifest's first dependency key or the clone's package name.
async fn resolve_git_package(spec: &str) -> Option<(PathBuf, String, Option<String>)> {
    let target = parse_git_spec(spec)?;
    let paths = opencode_local::paths::Paths::from_env().ok()?;
    let dir = paths.cache.join("npm").join(&target.key);
    let generations = npm_generations(&dir).await;
    let current = generations.last()?;
    let generation_dir = dir.join(current);
    let name = git_installed_name(&generation_dir, &target).await;
    let installed = generation_dir.join("node_modules").join(&name);
    if !installed.is_dir() {
        return None;
    }
    let revision = git_installed_revision(&generation_dir, &name).await;
    Some((installed, name, revision))
}

/// Package name for a git install (TS `installedName`): the clone's
/// manifest `name` when present, else the slug.
async fn git_installed_name(root: &Path, target: &GitTarget) -> String {
    // The installed dir is named by the clone manifest's `name`, which
    // may differ from the slug; the lockfile TS writes carries it as
    // the root package name. Prefer that, then any single package dir.
    if let Ok(text) = tokio::fs::read_to_string(root.join("package-lock.json")).await
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(name) = value.get("name").and_then(serde_json::Value::as_str)
        && !name.is_empty()
    {
        return name.to_owned();
    }
    let modules = root.join("node_modules");
    if let Ok(mut read) = tokio::fs::read_dir(&modules).await {
        let mut names: Vec<String> = Vec::new();
        while let Ok(Some(entry)) = read.next_entry().await {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        names.retain(|name| name != ".bin" && !name.starts_with('.'));
        if names.len() == 1 {
            return names.into_iter().next().expect("one package dir");
        }
    }
    target.slug.clone()
}

/// Revision of a git install from the lockfiles (TS
/// `installedRevision` git branch): `#<40/64-hex>` in the resolved URL.
async fn git_installed_revision(root: &Path, name: &str) -> Option<String> {
    for lock_name in ["package-lock.json", "node_modules/.package-lock.json"] {
        if let Ok(text) = tokio::fs::read_to_string(root.join(lock_name)).await
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
            && let Some(resolved) = value
                .get("packages")
                .and_then(|packages| packages.get(format!("node_modules/{name}").as_str()))
                .and_then(|entry| entry.get("resolved"))
                .and_then(serde_json::Value::as_str)
            && let Some(revision) = git_revision_of(resolved)
        {
            return Some(revision);
        }
    }
    None
}

/// Extracts `#<hex>` from a lockfile resolved URL (TS `gitRevision`).
fn git_revision_of(resolved: &str) -> Option<String> {
    let (_, frag) = resolved.split_once('#')?;
    let hex: String = frag.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    if is_commit_hex(&hex) { Some(hex) } else { None }
}

/// Staging dir for a git clone install (TS `.staging-<started>-<uuid>`).
fn git_staging_dir(root: &Path) -> PathBuf {
    root.join(format!(".staging-{}-{}", opencode_util::time::now_ms(), opencode_api::id::descending()))
}

/// One remote ref line from `git ls-remote` (sha + refname).
struct RemoteRef {
    sha: String,
    name: String,
}

/// Lists every ref of a remote (`git ls-remote <url>`), like
/// `@npmcli/git` `revs()` input lines.
/// Environment for outbound git operations, mirroring `@npmcli/git`
/// (`lib/opts.js`): when the user has not configured an SSH command or
/// askpass (env `GIT_SSH_COMMAND`/`GIT_ASKPASS`, else `core.sshCommand` /
/// `core.askpass` in `~/.gitconfig`), default to accepting new host keys
/// and a no-op askpass so SSH clones never block on a prompt.
fn apply_git_env(cmd: &mut tokio::process::Command) {
    let configured_in_file = |key: &str| -> bool {
        let Ok(home) = std::env::var("HOME") else { return false };
        let Ok(text) = std::fs::read_to_string(std::path::Path::new(&home).join(".gitconfig")) else {
            return false;
        };
        let mut section = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                section = trimmed.eq_ignore_ascii_case("[core]");
                continue;
            }
            if section && trimmed.split('=').next().is_some_and(|name| name.trim().eq_ignore_ascii_case(key)) {
                return true;
            }
        }
        false
    };
    if std::env::var_os("GIT_ASKPASS").is_none() && !configured_in_file("askpass") {
        cmd.env("GIT_ASKPASS", "echo");
    }
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && !configured_in_file("sshCommand") {
        cmd.env("GIT_SSH_COMMAND", "ssh -oStrictHostKeyChecking=accept-new");
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
}

async fn git_ls_remote(url: &str) -> Result<Vec<RemoteRef>, String> {
    use std::process::Stdio;
    let mut ls_cmd = tokio::process::Command::new("git");
    apply_git_env(&mut ls_cmd);
    let out = ls_cmd
        .args(["ls-remote", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let sha = parts.next()?.to_owned();
            let name = parts.next()?.to_owned();
            Some(RemoteRef { sha, name })
        })
        .collect())
}

/// Semver extracted from a tag ref the way `@npmcli/git` does:
/// trailing `v?(\d+\.\d+\.\d+(?:[-+].+)?)` under loose parsing.
fn tag_semver(tag: &str) -> Option<(String, (u64, u64, u64))> {
    let tag = tag.strip_suffix("^{}").unwrap_or(tag);
    let start = tag.rfind(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))?;
    let candidate = &tag[start + 1..];
    let parsed = parse_semmaj(candidate)?;
    // `semver.valid(..., true)` accepts loose forms; require the
    // canonical triple shape after stripping a leading `v`.
    let core = candidate.strip_prefix('v').unwrap_or(candidate);
    if core.split('.').count() != 3 {
        return None;
    }
    Some((format!("{}.{}.{}", parsed.0, parsed.1, parsed.2), parsed))
}

/// Resolves a `#semver:<range>` target to the peeled commit of the
/// highest tag satisfying the range (TS `pickManifest` over
/// `revs.versions`: tags only, peeled `^{}` wins).
async fn resolve_git_range(target: &GitTarget, range: &str) -> Result<String, String> {
    let refs = git_ls_remote(&target.url).await.map_err(|e| format!("Failed to install: {e}"))?;
    // Peeled tag objects replace their unpeeled counterparts.
    let mut peeled: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for r in &refs {
        if let Some(base) = r.name.strip_suffix("^{}") {
            peeled.insert(base.to_owned(), r.sha.clone());
        }
    }
    let mut best: Option<(VersionKey, String)> = None;
    for r in &refs {
        let Some(tag) = r.name.strip_prefix("refs/tags/") else { continue };
        if tag.ends_with("^{}") {
            continue;
        }
        let Some((text, parsed)) = tag_semver(tag) else { continue };
        let ids = prerelease_ids(&text);
        if !satisfies_range_ids(parsed, range, !ids.is_empty(), &ids) {
            continue;
        }
        let sha = peeled.get(&r.name).cloned().unwrap_or_else(|| r.sha.clone());
        if best.as_ref().is_none_or(|(current, _)| {
            cmp_semver_full((parsed, &ids), (current.0, &current.1)) == std::cmp::Ordering::Greater
        }) {
            best = Some(((parsed, ids), sha));
        }
    }
    best.map(|(_, sha)| sha).ok_or_else(|| format!("No matching version found for git range {range}"))
}

/// Clones a git target into `staging/node_modules/<slug>`, checks out
/// the committish when present, and installs its exact dependencies
/// into the same staging tree (recursive, depth-capped like
/// registry installs). The clone's own `package.json` name wins as
/// the installed name when present.
async fn git_clone_into(spec: &str, target: &GitTarget, staging: &Path, depth: usize) -> Result<PathBuf, String> {
    use std::process::Stdio;
    let fail = |extra: String| format!("Failed to install {spec}: {extra}");
    tokio::fs::create_dir_all(staging.join("node_modules")).await.map_err(|e| fail(e.to_string()))?;
    let dest = staging.join("node_modules").join(&target.slug);
    let mut clone_cmd = tokio::process::Command::new("git");
    apply_git_env(&mut clone_cmd);
    clone_cmd
        .args(["clone", "--quiet", &target.url, dest.to_string_lossy().as_ref()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let clone_out = clone_cmd.output().await.map_err(|e| fail(e.to_string()))?;
    if !clone_out.status.success() {
        return Err(fail(format!("git clone failed: {}", String::from_utf8_lossy(&clone_out.stderr).trim())));
    }
    let checkout_ref: Option<String> = match (&target.committish, &target.range) {
        (_, Some(range)) => Some(resolve_git_range(target, range).await?),
        (Some(committish), None) => Some(committish.clone()),
        (None, None) => None,
    };
    if let Some(committish) = &checkout_ref {
        let mut checkout_cmd = tokio::process::Command::new("git");
        checkout_cmd
            .args(["-C", dest.to_string_lossy().as_ref(), "checkout", "--quiet", committish])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let checkout_out = checkout_cmd.output().await.map_err(|e| fail(e.to_string()))?;
        if !checkout_out.status.success() {
            return Err(fail(format!("git checkout failed: {}", String::from_utf8_lossy(&checkout_out.stderr).trim())));
        }
    }
    // HEAD revision for the lockfile TS writes (resolved URL `#<sha>`).
    let revision = {
        let mut head_cmd = tokio::process::Command::new("git");
        head_cmd
            .args(["-C", dest.to_string_lossy().as_ref(), "rev-parse", "HEAD"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        match head_cmd.output().await {
            Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_owned(),
            _ => String::new(),
        }
    };
    // Package root: the `#path:` subdirectory when present (TS
    // `gitSubdir` — Arborist installs that subdir as the package),
    // else the clone root. Contained to the clone: the subdir value is
    // `/`-prefixed like `setGitAttrs`; strip it and refuse escapes.
    let package_root = match &target.path {
        Some(subdir) => {
            let relative = subdir.trim_start_matches('/');
            let candidate = dest.join(relative);
            let mut normalized = std::path::PathBuf::new();
            for part in relative.split('/').filter(|part| !part.is_empty()) {
                match part {
                    "." => {}
                    ".." => {
                        if !normalized.pop() {
                            return Err(fail("git path subdir escapes the repository".into()));
                        }
                    }
                    other => normalized.push(other),
                }
            }
            dest.join(normalized)
        }
        None => dest.clone(),
    };
    if !package_root.join("package.json").is_file() {
        return Err(fail(format!("git path subdir has no package.json: {}", target.path.as_deref().unwrap_or(""))));
    }
    // Package name from the package-root manifest.
    let installed_name = match tokio::fs::read_to_string(package_root.join("package.json")).await {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("name").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| target.slug.clone()),
        Err(_) => target.slug.clone(),
    };
    if package_root != dest {
        // Move the subdir out as the installed package; the rest of the
        // clone stays behind in staging and is discarded with it.
        let moved = staging.join("node_modules").join(&installed_name);
        tokio::fs::rename(&package_root, &moved).await.map_err(|e| fail(e.to_string()))?;
    } else if installed_name != target.slug {
        let renamed = staging.join("node_modules").join(&installed_name);
        tokio::fs::rename(&dest, &renamed).await.map_err(|e| fail(e.to_string()))?;
    }
    let installed_dir = staging.join("node_modules").join(&installed_name);
    // Minimal lockfile carrying the revision (TS reads it back here).
    let lock = serde_json::json!({
        "name": installed_name,
        "lockfileVersion": 3,
        "packages": {
            "": { "name": installed_name },
            format!("node_modules/{installed_name}"): { "resolved": format!("{}#{revision}", target.url) },
        },
    });
    let _ =
        tokio::fs::write(staging.join("package-lock.json"), serde_json::to_string_pretty(&lock).unwrap_or_default())
            .await;
    // Declared dependencies, exact only, same staging tree.
    if depth < 8
        && let Ok(text) = tokio::fs::read_to_string(installed_dir.join("package.json")).await
        && let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(deps) = manifest.get("dependencies").and_then(serde_json::Value::as_object)
    {
        let mut dep_names: Vec<(String, String)> = deps
            .iter()
            .filter_map(|(dep, range)| range.as_str().map(|range| (dep.clone(), range.to_owned())))
            .collect();
        dep_names.sort();
        for (dep_name, dep_range) in dep_names {
            let dep_spec = format!("{dep_name}@{dep_range}");
            if let Err(message) =
                Box::pin(ensure_installed_inner(&dep_spec, Some(staging.to_path_buf()), depth + 1, false)).await
            {
                return Err(fail(message));
            }
        }
    }
    Ok(installed_dir)
}

/// Resolves a bare spec to its installed directory under the npm cache,
/// mirroring TS `Npm.resolve` (current generation only, no install).
async fn resolve_npm_package(spec: &str) -> Option<(PathBuf, String, Option<String>)> {
    if parse_git_spec(spec).is_some() {
        return resolve_git_package(spec).await;
    }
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

/// Registry base URL (TS `NpmConfig.registry`): `npm_config_registry` /
/// `NPM_CONFIG_REGISTRY` env, else the public registry.
fn registry_base() -> String {
    for key in ["npm_config_registry", "NPM_CONFIG_REGISTRY"] {
        if let Ok(value) = std::env::var(key)
            && !value.trim().is_empty()
        {
            return value.trim().trim_end_matches('/').to_owned();
        }
    }
    "https://registry.npmjs.org".to_owned()
}

/// Installs a registry package into the npm cache layout (TS
/// `Npm.install` subset for registry specs without dependencies):
/// no-op when a current generation already has the package; otherwise
/// fetch the packument, download the exact/`latest` tarball, unpack
/// its `package/` prefix into a `.staging-*` dir, and rename it to the
/// next generation (`max(now_ms, newest + 1)`), exactly like TS.
/// Returns the installed directory. Failures are `Err(message)` with
/// the TS `InstallFailedError` summary shape.
async fn ensure_installed(spec: &str) -> Result<PathBuf, String> {
    ensure_installed_inner(spec, None, 0, false).await
}

/// Installs (or force-reinstalls) a git spec (TS `Npm.install` git
/// branch): clone into staging, publish as the next generation.
/// Already-installed git specs are a no-op unless `force`.
async fn ensure_git_installed(
    spec: &str,
    target: &GitTarget,
    install_into: Option<PathBuf>,
    force: bool,
) -> Result<PathBuf, String> {
    let fail = |extra: String| format!("Failed to install {spec}: {extra}");
    if !force
        && install_into.is_none()
        && let Some((installed, _, _)) = resolve_git_package(spec).await
    {
        return Ok(installed);
    }
    let paths = opencode_local::paths::Paths::from_env().map_err(|e| e.to_string())?;
    let dir = paths.cache.join("npm").join(&target.key);
    // TS holds the same `npm-install:<dir>` flock for git installs: one
    // install path for registry and git alike. Only the
    // generation-publishing branch acquires (deps sharing a caller's
    // staging tree must not re-acquire against the parent).
    let _install_lock = if install_into.is_none() {
        let key = format!("npm-install:{}", dir.display());
        let locks = paths.locks();
        let acquired =
            tokio::task::spawn_blocking(move || opencode_local::lock::acquire(&locks, &key, &Default::default()))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| fail(e.to_string()))?;
        Some(acquired)
    } else {
        None
    };
    if !force
        && install_into.is_none()
        && let Some((installed, _, _)) = resolve_git_package(spec).await
    {
        return Ok(installed);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| fail(e.to_string()))?;
    let root = tokio::fs::canonicalize(&dir).await.unwrap_or_else(|_| dir.clone());
    let staging = git_staging_dir(&root);
    let clone_result = git_clone_into(spec, target, &staging, 0).await;
    let installed = clone_result.inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&staging);
    })?;
    if let Some(into) = &install_into {
        let renamed = into.join("node_modules").join(installed.file_name().expect("installed name"));
        tokio::fs::create_dir_all(renamed.parent().expect("dep parent")).await.map_err(|e| fail(e.to_string()))?;
        tokio::fs::rename(&installed, &renamed).await.map_err(|e| fail(e.to_string()))?;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Ok(renamed);
    }
    let completed_at = opencode_util::time::now_ms() as u64;
    let newest = newest_generation(&dir).await;
    let generation_name = completed_at.max(newest + 1).to_string();
    let generation = dir.join(&generation_name);
    tokio::fs::rename(&staging, &generation).await.map_err(|e| fail(e.to_string()))?;
    let name = installed.file_name().expect("installed name").to_owned();
    Ok(generation.join("node_modules").join(name))
}

/// `install_into`: when set, deps land in that existing staging
/// `node_modules` tree instead of publishing their own generation.
async fn ensure_installed_inner(
    spec: &str,
    install_into: Option<PathBuf>,
    depth: usize,
    force: bool,
) -> Result<PathBuf, String> {
    if let Some(target) = parse_git_spec(spec) {
        return ensure_git_installed(spec, &target, install_into, force).await;
    }
    let (name, raw_spec) = parse_registry_spec(spec).ok_or_else(|| format!("Failed to install {spec}"))?;
    let paths = opencode_local::paths::Paths::from_env().map_err(|e| e.to_string())?;
    let dir = paths.cache.join("npm").join(npm_cache_key(spec, &name, &raw_spec));
    if !force && let Some((installed, _, _)) = resolve_npm_package(spec).await {
        return Ok(installed);
    }
    if let Some(into) = &install_into {
        let present = into.join("node_modules").join(&name);
        if present.join("package.json").is_file() {
            return Ok(present);
        }
    }
    // TS `Npm.install` holds `flock.acquire("npm-install:<dir>")` for the
    // whole install (fast path included). The preview mirrors the key on
    // the shared cross-process lock (`Paths.locks()`), but only when this
    // call publishes its own generation: dependency installs into a
    // caller's staging tree must not re-acquire against the parent.
    let _install_lock = if install_into.is_none() {
        let key = format!("npm-install:{}", dir.display());
        let locks = paths.locks();
        let acquired =
            tokio::task::spawn_blocking(move || opencode_local::lock::acquire(&locks, &key, &Default::default()))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("Failed to install {spec}: {e}"))?;
        Some(acquired)
    } else {
        None
    };
    if !force && let Some((installed, _, _)) = resolve_npm_package(spec).await {
        return Ok(installed);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    let root = tokio::fs::canonicalize(&dir).await.unwrap_or_else(|_| dir.clone());
    let registry = registry_base();
    let encoded_name = name.split('/').map(urlencoding_component).collect::<Vec<_>>().join("%2F");
    let fail = |extra: String| format!("Failed to install {spec}: {dir_display}: {extra}", dir_display = dir.display());
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let fetch = |url: String, accept: Option<&'static str>| {
        let transport = &transport;
        async move {
            use opencode_ai::transport::Transport as _;
            let mut headers = std::collections::BTreeMap::new();
            if let Some(accept) = accept {
                headers.insert("accept".to_owned(), accept.to_owned());
            }
            let response = transport
                .send(opencode_ai::transport::HttpRequest { method: "GET".to_owned(), url, headers, body: None })
                .await
                .map_err(|e| e.to_string())?;
            if response.status >= 400 {
                return Err(format!("status {}", response.status));
            }
            let mut body = Vec::new();
            let mut stream = response.body;
            while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
                body.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
            }
            Ok::<Vec<u8>, String>(body)
        }
    };
    let packument_bytes =
        fetch(format!("{registry}/{encoded_name}"), Some("application/vnd.npm.install-v1+json")).await.map_err(fail)?;
    let packument: serde_json::Value = serde_json::from_slice(&packument_bytes).map_err(|e| fail(e.to_string()))?;
    let version_key = if raw_spec == "latest" {
        packument
            .get("dist-tags")
            .and_then(|tags| tags.get("latest"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("latest")
            .to_owned()
    } else {
        raw_spec.clone()
    };
    let version_entry = packument
        .get("versions")
        .and_then(|versions| versions.get(&version_key))
        .ok_or_else(|| fail("version not found".to_owned()))?;
    let tarball = version_entry
        .get("dist")
        .and_then(|dist| dist.get("tarball"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| fail("no tarball".to_owned()))?
        .to_owned();
    let bytes = fetch(tarball, None).await.map_err(fail)?;
    let staging = root.join(format!(".staging-{}-{}", opencode_util::time::now_ms(), opencode_api::id::descending()));
    let target_dir = staging.join("node_modules").join(&name);
    tokio::fs::create_dir_all(&target_dir).await.map_err(|e| e.to_string())?;
    if let Err(message) = unpack_tarball(&bytes, &target_dir) {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(fail(message));
    }
    if !target_dir.join("package.json").is_file() {
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Err(fail("package.json missing".to_owned()));
    }
    // Declared dependencies (exact `name@version` only; ranges and
    // cycles beyond the depth cap fail the install like a bad tree).
    if depth < 8
        && let Ok(manifest_text) = tokio::fs::read_to_string(target_dir.join("package.json")).await
        && let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&manifest_text)
        && let Some(deps) = manifest.get("dependencies").and_then(serde_json::Value::as_object)
    {
        let mut dep_names: Vec<(String, String)> = deps
            .iter()
            .filter_map(|(dep, range)| range.as_str().map(|range| (dep.clone(), range.to_owned())))
            .collect();
        dep_names.sort();
        for (dep_name, dep_range) in dep_names {
            let dep_spec = format!("{dep_name}@{dep_range}");
            if let Err(message) =
                Box::pin(ensure_installed_inner(&dep_spec, Some(staging.clone()), depth + 1, false)).await
            {
                let _ = tokio::fs::remove_dir_all(&staging).await;
                return Err(fail(message));
            }
        }
    }
    if let Some(into) = &install_into {
        let renamed = into.join("node_modules").join(&name);
        tokio::fs::create_dir_all(renamed.parent().expect("dep parent")).await.map_err(|e| e.to_string())?;
        tokio::fs::rename(&target_dir, &renamed).await.map_err(|e| e.to_string())?;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        return Ok(renamed);
    }
    let completed_at = opencode_util::time::now_ms() as u64;
    let newest = newest_generation(&dir).await;
    let generation_name = completed_at.max(newest + 1).to_string();
    let generation = dir.join(&generation_name);
    tokio::fs::rename(&staging, &generation).await.map_err(|e| fail(e.to_string()))?;
    Ok(generation.join("node_modules").join(&name))
}

/// Whether `raw_spec` names what to follow (TS `parse` `follows` for
/// registry specs): a written range, or the `latest` tag as written.
/// Exact versions and dist-tags other than `latest` stay put.
fn spec_follows(raw_spec: &str, written: bool) -> bool {
    written && (raw_spec == "latest" || looks_like_range(raw_spec))
}

/// Heuristic range test (TS `npa` range type): caret/tilde/star/comparators
/// or a range separator. Plain `x.y.z` is an exact version.
fn looks_like_range(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && (text.contains(' ')
            || text.starts_with(['^', '~', '>', '<', '=', '*'])
            || text.contains("||")
            || text.split('.').any(|part| part == "x" || part == "X" || part == "*")
            || text.contains(" - "))
}

/// Outdated cache by spec (TS `PluginUpdate.status` without the 24h
/// cycle: a checked result is reused for the process lifetime).
static NPM_CHECK_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, bool>>> =
    std::sync::OnceLock::new();

fn npm_check_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, bool>> {
    NPM_CHECK_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// TS `Npm.check` git branch: a pinned commit is never outdated;
/// otherwise compare the installed revision with `git ls-remote`.
async fn npm_check_git(spec: &str, target: &GitTarget) -> Result<bool, String> {
    if !target.mutable() {
        return Ok(false);
    }
    let committish = target.committish.as_deref().unwrap_or("");
    let Some((_, _, installed_revision)) = resolve_git_package(spec).await else {
        return Err(format!("Package is not installed: {spec}"));
    };
    let Some(installed_revision) = installed_revision else {
        return Err(format!("Package is not installed: {spec}"));
    };
    if let Some(range) = &target.range {
        let available = resolve_git_range(target, range).await?;
        return Ok(installed_revision != available);
    }
    let reference = if committish.is_empty() { "HEAD".to_owned() } else { committish.to_owned() };
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new("git");
    apply_git_env(&mut cmd);
    cmd.args(["ls-remote", &target.url, &reference]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = cmd.output().await.map_err(|e| format!("Failed to install {spec}: {e}"))?;
    if !out.status.success() {
        return Err(format!("Failed to install {spec}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let available = text
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find(|hash| is_commit_hex(hash))
        .unwrap_or("")
        .to_owned();
    if available.is_empty() {
        return Err(format!("Package revision not found: {spec}"));
    }
    Ok(installed_revision != available)
}

/// TS `Npm.check` for registry specs: exact versions are never outdated;
/// mutable specs compare the installed version with the registry's
/// resolved version. Not installed (or any failure) is `Err` in TS;
/// callers here treat it as "unknown" and keep the previous value.
async fn npm_check(spec: &str) -> Result<bool, String> {
    if let Some(target) = parse_git_spec(spec) {
        return npm_check_git(spec, &target).await;
    }
    let (name, raw_spec) = parse_registry_spec(spec)
        .ok_or_else(|| format!("Package checks only support registry and Git package specs: {spec}"))?;
    let written = spec.rfind('@').is_some_and(|idx| idx > 0);
    if !written && raw_spec == "latest" {
        // Bare name: mutable (`*` range) but does not follow; TS still
        // checks it (check only gates on mutability).
    }
    let exact = !looks_like_range(&raw_spec) && raw_spec != "latest";
    if exact {
        return Ok(false);
    }
    let typed_spec = if written { raw_spec.clone() } else { "latest".to_owned() };
    let _ = typed_spec;
    // Installed version from the current generation.
    let Some((_, _, installed_version)) = resolve_npm_package(spec).await else {
        return Err(format!("Package is not installed: {spec}"));
    };
    let Some(installed_version) = installed_version else {
        return Err(format!("Package is not installed: {spec}"));
    };
    let registry = registry_base();
    let encoded_name = name.split('/').map(urlencoding_component).collect::<Vec<_>>().join("%2F");
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let body =
        npm_fetch(&transport, &format!("{registry}/{encoded_name}"), Some("application/vnd.npm.install-v1+json"))
            .await?;
    let packument: serde_json::Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let available = if raw_spec == "latest" {
        packument
            .get("dist-tags")
            .and_then(|tags| tags.get("latest"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned()
    } else {
        highest_satisfying(&packument, &raw_spec)
    };
    if available.is_empty() {
        return Err(format!("Package revision not found: {spec}"));
    }
    Ok(installed_version != available)
}

/// Highest published version satisfying an npm range (`semver`
/// `maxSatisfying` semantics over the packument's `versions`).
/// `(tuple, prerelease_ids)` with full semver ordering.
type VersionKey = ((u64, u64, u64), Vec<String>);

fn highest_satisfying(packument: &serde_json::Value, range: &str) -> String {
    let versions: Vec<&String> = packument
        .get("versions")
        .and_then(serde_json::Value::as_object)
        .map(|map| map.keys().collect())
        .unwrap_or_default();
    let mut best: Option<(VersionKey, &String)> = None;
    for version in versions {
        let Some(parsed) = parse_semmaj(version) else { continue };
        let ids = prerelease_ids(version);
        let has_pre = !ids.is_empty();
        if !satisfies_range_ids(parsed, range, has_pre, &ids) {
            continue;
        }
        let better = match &best {
            None => true,
            Some((current, _)) => {
                cmp_semver_full((parsed, &ids), (current.0, &current.1)) == std::cmp::Ordering::Greater
            }
        };
        if better {
            best = Some(((parsed, ids), version));
        }
    }
    match best {
        Some((_, version)) => version.trim().trim_start_matches('v').to_owned(),
        None => String::new(),
    }
}

fn parse_semmaj(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.strip_prefix('v').unwrap_or(text);
    let mut parts = core.split('.');
    Some((
        parts.next()?.parse().ok()?,
        parts.next().unwrap_or("0").parse().ok()?,
        parts.next().unwrap_or("0").split(['-', '+']).next()?.parse().ok()?,
    ))
}

/// npm `semver.satisfies` over the preview's `(major, minor, patch)`
/// triples, verified against the installed `semver` 7.x: `||` unions,
/// space-separated intersections, hyphen ranges `a - b`, x-ranges and
/// partials (`1`, `1.2`, `1.x`), `*`/empty, and the prerelease gate (a
/// prerelease version only satisfies a comparator set that mentions a
/// prerelease with the same `[major,minor,patch]` tuple). Range bases
/// keep their own prerelease flag for the gate; published versions
/// reaching here are already core triples, so the candidate's
/// prerelease-ness is recovered from its text at the call sites that
/// parse full versions (`highest_satisfying`); git tags go through
/// `tag_semver`, which only yields canonical triples.
/// Prerelease identifiers of a version text (`-alpha.1+build` -> `["alpha", "1"]`).
fn prerelease_ids(text: &str) -> Vec<String> {
    let core = text.trim().trim_start_matches('v');
    let Some(dash) = core.find('-') else { return Vec::new() };
    let rest = &core[dash + 1..];
    let rest = rest.split('+').next().unwrap_or(rest);
    if rest.is_empty() { Vec::new() } else { rest.split('.').map(ToOwned::to_owned).collect() }
}

/// Full semver ordering over `(tuple, prerelease_ids)`: tuple first;
/// a release outranks every prerelease of the same tuple; identifiers
/// compare numerically when both numeric (numeric < alphanumeric),
/// lexically otherwise; a shorter list that is a prefix sorts first.
fn cmp_semver_full(left: ((u64, u64, u64), &[String]), right: ((u64, u64, u64), &[String])) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match left.0.cmp(&right.0) {
        Ordering::Equal => {}
        other => return other,
    }
    match (left.1.is_empty(), right.1.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
            for (a, b) in left.1.iter().zip(right.1.iter()) {
                let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => a.cmp(b),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            left.1.len().cmp(&right.1.len())
        }
    }
}

/// Raw prerelease segment of a version text (`1.2.3-alpha.1+build` -> `alpha.1`).
fn prerelease_raw(text: &str) -> String {
    let text = text.trim().trim_start_matches('v');
    match text.find('-') {
        Some(idx) => text[idx + 1..].split('+').next().unwrap_or("").to_owned(),
        None => String::new(),
    }
}

/// Expands a caret/tilde comparator to the primitive comparators
/// npm-semver's `replaceCarets`/`replaceTildes` produce (`^1.2.3` ->
/// `>=1.2.3 <2.0.0-0`, `~1.2` -> `>=1.2.0-0 <1.3.0-0`, ...), so the
/// prerelease gate sees the same comparator texts JS would. Non
/// caret/tilde comparators pass through unchanged.
fn expand_caret_tilde(comparator: &str) -> Vec<String> {
    let comparator = comparator.trim();
    let (caret, rest) = if let Some(rest) = comparator.strip_prefix('^') {
        (true, rest)
    } else if let Some(rest) = comparator.strip_prefix('~') {
        (false, rest)
    } else {
        return vec![comparator.to_owned()];
    };
    let (base, specified) = parse_partial(rest);
    let Some((major, minor, patch)) = base else {
        return vec![comparator.to_owned()];
    };
    if specified == 0 {
        return Vec::new();
    }
    let pr = prerelease_raw(rest);
    let lower = if specified >= 3 {
        if pr.is_empty() { format!(">={major}.{minor}.{patch}") } else { format!(">={major}.{minor}.{patch}-{pr}") }
    } else {
        format!(">={major}.{minor}.0-0")
    };
    let upper = if caret {
        if specified == 1 {
            format!("<{}.0.0-0", major + 1)
        } else if specified == 2 {
            if major == 0 { format!("<0.{}.0-0", minor + 1) } else { format!("<{}.0.0-0", major + 1) }
        } else if major == 0 && minor == 0 {
            format!("<0.0.{}-0", patch + 1)
        } else if major == 0 {
            format!("<0.{}.0-0", minor + 1)
        } else {
            format!("<{}.0.0-0", major + 1)
        }
    } else if specified == 1 {
        format!("<{}.0.0-0", major + 1)
    } else {
        format!("<{}.{}.0-0", major, minor + 1)
    };
    vec![lower, upper]
}

/// Whether a primitive comparator text carries a prerelease on the
/// candidate's exact tuple — npm-semver's per-set gate condition.
fn comparator_pre_on_tuple(text: &str, version: (u64, u64, u64)) -> bool {
    let text = text.trim().trim_start_matches(['>', '<', '=']);
    if prerelease_raw(text).is_empty() {
        return false;
    }
    parse_semmaj(text).is_some_and(|tuple| tuple == version)
}

/// Whether any comparator admitted by `comparator` (expanding
/// caret/tilde the way JS does) mentions a prerelease on the
/// candidate's tuple.
fn comparator_mentions_pre_on_tuple(comparator: &str, version: (u64, u64, u64)) -> bool {
    expand_caret_tilde(comparator).iter().any(|c| comparator_pre_on_tuple(c, version))
}

fn satisfies_range_ids(version: (u64, u64, u64), range: &str, version_pre: bool, version_ids: &[String]) -> bool {
    let range = range.trim();
    if range.is_empty() || range == "*" || range == "x" || range == "X" {
        return !version_pre;
    }
    range.split("||").any(|set| satisfies_set_ids(version, set.trim(), version_pre, version_ids))
}

fn satisfies_set_ids(version: (u64, u64, u64), set: &str, version_pre: bool, version_ids: &[String]) -> bool {
    let set = set.trim();
    if set.is_empty() || set == "*" || set == "x" || set == "X" {
        return !version_pre;
    }
    // Hyphen range `a - b` (spaced dash) is one comparator set.
    if let Some((lo, hi)) = set.split_once(" - ") {
        let mentions_pre = comparator_pre_on_tuple(lo, version) || comparator_pre_on_tuple(hi, version);
        if version_pre && !mentions_pre {
            return false;
        }
        let lo_ok = parse_semmaj(lo.trim()).is_some_and(|base| {
            cmp_semver_full((version, version_ids), (base, &prerelease_ids(lo.trim()))) != std::cmp::Ordering::Less
        });
        let hi_parts: Vec<&str> = hi.trim().trim_start_matches('v').split('.').collect();
        let hi_ok = match hi_parts.len() {
            3 => parse_semmaj(hi.trim()).is_some_and(|base| {
                cmp_semver_full((version, version_ids), (base, &prerelease_ids(hi.trim())))
                    != std::cmp::Ordering::Greater
            }),
            2 => parse_semmaj(hi.trim()).is_some_and(|base| version.0 == base.0 && version.1 <= base.1),
            _ => parse_semmaj(hi.trim()).is_some_and(|base| version.0 <= base.0),
        };
        return lo_ok && hi_ok;
    }
    let comparators: Vec<&str> = set.split_whitespace().collect();
    if comparators.is_empty() {
        return !version_pre;
    }
    // Prerelease gate (npm-semver `testSet`): a prerelease candidate
    // satisfies a set only when some comparator in the set carries a
    // prerelease on the candidate's exact tuple. (`>=1.0.0-alpha`
    // admits `1.0.0-alpha` but not `1.0.0-rc.1`… wait, it admits
    // `1.0.0-rc.1`; it admits no prerelease of any *other* tuple.)
    let mentions_pre = comparators.iter().any(|c| comparator_mentions_pre_on_tuple(c, version));
    // A bare `*`/`x` comparator admits no prerelease either (the set
    // early-return above covers a set that is only wildcards).
    if version_pre && !mentions_pre {
        return false;
    }
    comparators.iter().all(|c| satisfies_comparator_ids(version, c, version_ids))
}

fn satisfies_comparator_ids(version: (u64, u64, u64), comparator: &str, version_ids: &[String]) -> bool {
    let comparator = comparator.trim().trim_start_matches('=').trim();
    if comparator == "*" || comparator == "x" || comparator == "X" || comparator.is_empty() {
        return true;
    }
    if let Some(rest) = comparator.strip_prefix('^') {
        // npm caret: ^1.2.3 := >=1.2.3 <2.0.0; ^0.2.3 := >=0.2.3 <0.3.0;
        // ^0.0.3 := >=0.0.3 <0.0.4 (leftmost non-zero component fixed).
        // Partial carets widen: ^1.2.x := >=1.2.0 <2.0.0-0, ^1.x := >=1.0.0 <2.0.0-0.
        let (base, specified) = parse_partial(rest);
        let Some(base) = base else { return false };
        return cmp_semver_full((version, version_ids), (base, &prerelease_ids(rest))) != std::cmp::Ordering::Less
            && if specified >= 2 && base.0 == 0 && base.1 == 0 {
                version == base
            } else if specified >= 3 && base.0 == 0 {
                version.0 == 0 && version.1 == base.1
            } else {
                version.0 == base.0
            };
    }
    if let Some(rest) = comparator.strip_prefix('~') {
        // ~1.2.3 := >=1.2.3 <1.3.0-0; ~1.2 := >=1.2.0 <1.3.0-0; ~1 := >=1.0.0 <2.0.0-0.
        let (base, specified) = parse_partial(rest);
        let Some(base) = base else { return false };
        return cmp_semver_full((version, version_ids), (base, &prerelease_ids(rest))) != std::cmp::Ordering::Less
            && if specified <= 1 { version.0 == base.0 } else { version.0 == base.0 && version.1 == base.1 };
    }
    for (op, rest) in [(">=", 2usize), ("<=", 2), (">", 1), ("<", 1)] {
        if let Some(inner) = comparator.strip_prefix(op) {
            let _ = rest;
            let Some(base) = parse_semmaj(inner) else { return false };
            // A prerelease candidate sorts below its release: `<2.1.0`
            // admits `2.1.0-alpha`, `>2.1.0-alpha` admits `2.1.0`, and
            // `>=2.1.0-alpha` admits the alpha itself. Bases carrying
            // their own prerelease bind the candidate to that tuple.
            let ord = cmp_semver_full((version, version_ids), (base, &prerelease_ids(inner)));
            return match op {
                ">=" => ord != std::cmp::Ordering::Less,
                "<=" => ord != std::cmp::Ordering::Greater,
                ">" => ord == std::cmp::Ordering::Greater,
                _ => ord == std::cmp::Ordering::Less,
            };
        }
    }
    // Bare partial / x-range: `1`, `1.2`, `1.2.x`, `1.x` widen to ranges;
    // a full triple is exact.
    let (base, specified) = parse_partial(comparator);
    let Some(base) = base else { return false };
    match specified {
        0 => true,
        1 => version.0 == base.0,
        2 => version.0 == base.0 && version.1 == base.1,
        _ => cmp_semver_full((version, version_ids), (base, &prerelease_ids(comparator))) == std::cmp::Ordering::Equal,
    }
}

/// Parses a possibly partial/x version (`1`, `1.2`, `1.2.x`, `v1.2.3-beta`)
/// into `(major, minor, patch)` padded with zeros plus how many
/// components were concretely specified (0 for `*`/`x`).
fn parse_partial(text: &str) -> (Option<(u64, u64, u64)>, usize) {
    let text = text.trim().trim_start_matches('v').trim_start_matches('=').trim();
    if text.is_empty() || text == "*" || text == "x" || text == "X" {
        return (Some((0, 0, 0)), 0);
    }
    let core = text.split('-').next().unwrap_or(text).split('+').next().unwrap_or(text);
    let mut values = [0u64; 3];
    let mut specified = 0usize;
    for (idx, part) in core.split('.').take(3).enumerate() {
        if part == "x" || part == "X" || part == "*" || part.is_empty() {
            break;
        }
        match part.parse::<u64>() {
            Ok(value) => {
                values[idx] = value;
                specified = idx + 1;
            }
            Err(_) => return (None, 0),
        }
    }
    (Some((values[0], values[1], values[2])), specified)
}

/// Shared GET helper over the opencode-ai transport (fresh pool).
async fn npm_fetch(
    transport: &opencode_ai::ReqwestTransport,
    url: &str,
    accept: Option<&str>,
) -> Result<Vec<u8>, String> {
    use futures_util::StreamExt as _;
    use opencode_ai::transport::Transport as _;
    let mut headers = std::collections::BTreeMap::new();
    if let Some(accept) = accept {
        headers.insert("accept".to_owned(), accept.to_owned());
    }
    let response = transport
        .send(opencode_ai::transport::HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers,
            body: None,
        })
        .await
        .map_err(|e| e.to_string())?;
    if response.status >= 400 {
        return Err(format!("status {}", response.status));
    }
    let mut body = Vec::new();
    let mut stream = response.body;
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
    }
    Ok(body)
}

/// TS `Npm.reject`: stop using the newest generation when its version
/// matches by writing `<newest>.rejected`. False when there is no
/// previous generation or the newest version differs.
async fn npm_reject(spec: &str, version: &str) -> Result<bool, String> {
    let _ = spec;
    let (name, raw_spec) = parse_registry_spec(spec).ok_or_else(|| format!("Failed to reject {spec}"))?;
    let paths = opencode_local::paths::Paths::from_env().map_err(|e| e.to_string())?;
    let dir = paths.cache.join("npm").join(npm_cache_key(spec, &name, &raw_spec));
    // TS `Npm.reject` holds the same `npm-install:<dir>` flock.
    let key = format!("npm-install:{}", dir.display());
    let locks = paths.locks();
    let _reject_lock =
        tokio::task::spawn_blocking(move || opencode_local::lock::acquire(&locks, &key, &Default::default()))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("Failed to reject {spec}: {e}"))?;
    let generations = npm_generations(&dir).await;
    let Some(newest) = generations.last().cloned() else { return Ok(false) };
    if generations.len() < 2 {
        return Ok(false);
    }
    let index = generations.iter().position(|g| g == &newest).unwrap_or(0);
    let root = dir.join(&newest);
    let installed = root.join("node_modules").join(&name);
    let manifest_version = tokio::fs::read_to_string(installed.join("package.json"))
        .await
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("version").and_then(serde_json::Value::as_str).map(ToOwned::to_owned));
    if manifest_version.as_deref() != Some(version) {
        return Ok(false);
    }
    let _ = index;
    tokio::fs::write(dir.join(format!("{newest}.rejected")), "")
        .await
        .map_err(|e| format!("Failed to reject {spec}: {e}"))?;
    Ok(true)
}

/// TS `Npm.update` for registry specs: force a fresh install of the
/// currently-resolved version (skipping the already-installed fast
/// path), then collect stale generations.
async fn force_reinstall(spec: &str) -> Result<PathBuf, String> {
    let installed = ensure_installed_inner(spec, None, 0, true).await?;
    if let Ok(paths) = opencode_local::paths::Paths::from_env()
        && let Some((name, raw_spec)) = parse_registry_spec(spec)
    {
        collect_generations(&paths.cache.join("npm").join(npm_cache_key(spec, &name, &raw_spec))).await;
    }
    Ok(installed)
}

/// Generation names under `dir`, ascending, `.rejected` twins excluded.
async fn npm_generations(dir: &Path) -> Vec<String> {
    let mut entries: Vec<String> = Vec::new();
    if let Ok(mut read) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = read.next_entry().await {
            entries.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    let mut generations: Vec<String> = entries
        .iter()
        .filter(|e| e.parse::<u64>().is_ok() && !entries.iter().any(|other| other == &format!("{e}.rejected")))
        .cloned()
        .collect();
    generations.sort_by_key(|e| e.parse::<u64>().unwrap_or(0));
    generations
}

/// TS `Npm.collect`: drop generations older than the newest two and
/// older than the retention window, plus stale `.staging-*` dirs.
async fn collect_generations(dir: &Path) {
    const RETENTION_MS: u64 = 7 * 24 * 60 * 60 * 1000;
    const STAGING_RETENTION_MS: u64 = 60 * 60 * 1000;
    let now = opencode_util::time::now_ms() as u64;
    let generations = npm_generations(dir).await;
    let keep: std::collections::HashSet<&str> = generations.iter().rev().take(2).map(String::as_str).collect();
    let Ok(mut read) = tokio::fs::read_dir(dir).await else { return };
    let mut entries = Vec::new();
    while let Ok(Some(entry)) = read.next_entry().await {
        entries.push(entry.file_name().to_string_lossy().into_owned());
    }
    for name in entries {
        let is_staging = name.starts_with(".staging-");
        let timestamp = if is_staging {
            name.strip_prefix(".staging-")
                .and_then(|rest| rest.split('-').next())
                .and_then(|head| head.parse::<u64>().ok())
        } else if let Some(head) = name.split('.').next() {
            head.parse::<u64>().ok()
        } else {
            None
        };
        let Some(timestamp) = timestamp else { continue };
        let maximum_age = if is_staging { STAGING_RETENTION_MS } else { RETENTION_MS };
        if keep.contains(name.as_str()) || now.saturating_sub(timestamp) <= maximum_age {
            continue;
        }
        let _ = tokio::fs::remove_dir_all(dir.join(&name)).await;
    }
}

/// Largest numeric generation under `dir` (0 when none).
async fn newest_generation(dir: &Path) -> u64 {
    let mut newest = 0u64;
    if let Ok(mut read) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = read.next_entry().await {
            if let Ok(n) = entry.file_name().to_string_lossy().parse::<u64>() {
                newest = newest.max(n);
            }
        }
    }
    newest
}

/// Percent-encodes one path component (registry package names are
/// URL-escaped as a single component: `@scope%2Fname`).
fn urlencoding_component(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Unpacks a `.tgz` payload into `dest`, stripping theleading
/// `package/` prefix npm tarballs carry. Synchronous (CPU-bound) —
/// callers run it on the current task; payloads here are small.
fn unpack_tarball(bytes: &[u8], dest: &Path) -> Result<(), String> {
    use std::io::Read as _;
    let gz = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(gz);
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
        let rel = path.strip_prefix("package").unwrap_or(&path).to_path_buf();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(&rel);
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if entry.header().entry_type().is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(|e| e.to_string())?;
            std::fs::write(&out, &buf).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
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
            super::pluginexec::catalog_batch_begin(&root);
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
            super::pluginexec::catalog_batch_end(&root).await;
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

#[cfg(test)]
mod semver_tests {
    use super::*;

    // Expected sets captured from the installed `semver` 7.x
    // (`validRange`/`satisfies`/`maxSatisfying` over this version list).
    const VERSIONS: &[&str] = &[
        "0.0.3",
        "0.1.0",
        "0.2.0",
        "0.2.9",
        "0.3.0",
        "1.0.0",
        "1.2.3",
        "1.2.9",
        "1.3.0",
        "2.0.0",
        "2.1.0-alpha",
        "2.1.0",
        "1.5.0-beta.1",
    ];

    const PRE_VERSIONS: &[&str] = &[
        "2.1.0-alpha",
        "2.1.0-alpha.1",
        "2.1.0-alpha.beta",
        "2.1.0-beta",
        "2.1.0-beta.2",
        "2.1.0-beta.11",
        "2.1.0-rc.1",
        "2.1.0",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
    ];

    fn satisfying_pre(range: &str) -> Vec<String> {
        PRE_VERSIONS
            .iter()
            .filter(|v| {
                let parsed = parse_semmaj(v).unwrap();
                let ids = prerelease_ids(v);
                satisfies_range_ids(parsed, range, !ids.is_empty(), &ids)
            })
            .map(|v| (*v).to_owned())
            .collect()
    }

    #[test]
    fn same_tuple_prerelease_ordering_matches_npm_semver() {
        let cases: &[(&str, &[&str])] = &[
            (
                ">=2.1.0-alpha <2.1.0",
                &[
                    "2.1.0-alpha",
                    "2.1.0-alpha.1",
                    "2.1.0-alpha.beta",
                    "2.1.0-beta",
                    "2.1.0-beta.2",
                    "2.1.0-beta.11",
                    "2.1.0-rc.1",
                ],
            ),
            (
                ">2.1.0-alpha.1 <2.1.0",
                &["2.1.0-alpha.beta", "2.1.0-beta", "2.1.0-beta.2", "2.1.0-beta.11", "2.1.0-rc.1"],
            ),
            (
                "^2.1.0-alpha",
                &[
                    "2.1.0-alpha",
                    "2.1.0-alpha.1",
                    "2.1.0-alpha.beta",
                    "2.1.0-beta",
                    "2.1.0-beta.2",
                    "2.1.0-beta.11",
                    "2.1.0-rc.1",
                    "2.1.0",
                ],
            ),
            (
                ">=1.0.0-alpha.1 <1.0.0",
                &["1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1"],
            ),
            ("<2.1.0-beta", &["2.1.0-alpha", "2.1.0-alpha.1", "2.1.0-alpha.beta", "1.0.0"]),
            ("2.1.0-alpha", &["2.1.0-alpha"]),
        ];
        for (range, expected) in cases {
            assert_eq!(satisfying_pre(range), *expected, "range {range}");
        }
        // maxSatisfying ordering within a tuple: rc.1 beats beta.11.
        let packument = serde_json::json!({
            "versions": {
                "2.1.0-alpha": {}, "2.1.0-beta.2": {}, "2.1.0-beta.11": {}, "2.1.0-rc.1": {}
            }
        });
        assert_eq!(highest_satisfying(&packument, ">=2.1.0-alpha <2.1.0"), "2.1.0-rc.1");
        assert_eq!(highest_satisfying(&packument, ">2.1.0-alpha.1 <2.1.0"), "2.1.0-rc.1");
    }

    fn satisfying(range: &str) -> Vec<String> {
        VERSIONS
            .iter()
            .filter(|v| {
                let parsed = parse_semmaj(v).unwrap();
                let ids = prerelease_ids(v);
                satisfies_range_ids(parsed, range, !ids.is_empty(), &ids)
            })
            .map(|v| (*v).to_owned())
            .collect()
    }

    #[test]
    fn full_range_grammar_matches_npm_semver() {
        let cases: &[(&str, &[&str])] = &[
            ("^0.2.3", &["0.2.9"]),
            ("^0.0.3", &["0.0.3"]),
            ("~1.2.3", &["1.2.3", "1.2.9"]),
            ("~1.2", &["1.2.3", "1.2.9"]),
            ("~1", &["1.0.0", "1.2.3", "1.2.9", "1.3.0"]),
            ("1.x", &["1.0.0", "1.2.3", "1.2.9", "1.3.0"]),
            ("1.2.x", &["1.2.3", "1.2.9"]),
            ("*", &["0.0.3", "0.1.0", "0.2.0", "0.2.9", "0.3.0", "1.0.0", "1.2.3", "1.2.9", "1.3.0", "2.0.0", "2.1.0"]),
            (">=1.2.3 <2.0.0", &["1.2.3", "1.2.9", "1.3.0"]),
            (">1.2.3 <=2.0.0", &["1.2.9", "1.3.0", "2.0.0"]),
            ("1.2.3 - 2.0.0", &["1.2.3", "1.2.9", "1.3.0", "2.0.0"]),
            ("^1.0.0 || ^2.0.0", &["1.0.0", "1.2.3", "1.2.9", "1.3.0", "2.0.0", "2.1.0"]),
            ("<1.2.3 || >2.0.0", &["0.0.3", "0.1.0", "0.2.0", "0.2.9", "0.3.0", "1.0.0", "2.1.0"]),
            ("=1.2.3", &["1.2.3"]),
            ("v1.2.3", &["1.2.3"]),
            ("1.2", &["1.2.3", "1.2.9"]),
            (">=1.2.3", &["1.2.3", "1.2.9", "1.3.0", "2.0.0", "2.1.0"]),
            ("^2.1.0-alpha", &["2.1.0-alpha", "2.1.0"]),
            (">=2.1.0-alpha <2.1.0", &["2.1.0-alpha"]),
            ("2.x", &["2.0.0", "2.1.0"]),
        ];
        for (range, expected) in cases {
            assert_eq!(satisfying(range), *expected, "range {range}");
        }
    }
}
