//! Plugin subcommands, ported from `packages/cli/src/commands/handlers/plugin/`:
//! `list`/`check`/`update` read the server through the generated client and the TUI's
//! configured/discovered plugins through the npm cache; `remove` edits the global
//! `opencode.json` and `cli.json`; `add` installs with npm and records the target by its
//! declared entrypoints.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[cfg(script)]
use std::path::Component;

use opencode_api::generated::types::{
    PluginCheckInput, PluginInfo, PluginListInput, PluginSource, PluginState, PluginUpdateInput,
};
use opencode_local::cli_config::{CliConfig, Plugin};
use opencode_local::jsonc::{self, Segment};
use opencode_local::paths::Paths;
use opencode_plugin::loader::{self, npm};
use opencode_plugin::source::is_plugin;
use opencode_util::error;

use super::Context;
use super::client::{block_on, connect, here};
use crate::args::{PluginArgs, PluginCommand};
use crate::output::{Exit, print};

pub fn run(context: &Context, args: &PluginArgs) -> error::Result<()> {
    match &args.command {
        None => crate::help::print(&["plugin"]),
        Some(PluginCommand::Types { dir }) => types(dir.as_deref()),
        Some(PluginCommand::List { builtin }) => block_on(list(context, *builtin))?,
        Some(PluginCommand::Check { target: Some(target) }) if is_local_plugin(target) => check(Path::new(target)),
        Some(PluginCommand::Check { target }) => block_on(check_packages(context, target.as_deref()))?,
        Some(PluginCommand::Update { target }) => block_on(update(context, target.as_deref()))?,
        Some(PluginCommand::Remove { package }) => remove(package),
        Some(PluginCommand::Add { package }) => add(package),
    }
}

/// Whether `target` names a local script plugin directory rather than an npm package specifier.
fn is_local_plugin(target: &str) -> bool {
    let path = Path::new(target);
    if target == "." || target == ".." || target.starts_with("./") || target.starts_with("../") || path.is_absolute() {
        return true;
    }
    #[cfg(windows)]
    if target.starts_with(".\\") || target.starts_with("..\\") {
        return true;
    }
    path.is_dir() && is_plugin(path)
}

#[cfg(not(script))]
fn types(_dir: Option<&str>) -> error::Result<()> {
    Err(error::Error::msg("this build has no script plugin support (built without the script feature)"))
}

#[cfg(not(script))]
fn check(_dir: &Path) -> error::Result<()> {
    Err(error::Error::msg("this build has no script plugin support (built without the script feature)"))
}

#[cfg(script)]
const STUB_FILE: &str = "opencode-plugin.d.ts";
#[cfg(script)]
const GLOBALS_FILE: &str = "psychoscript.d.ts";

/// Prints the embedded `opencode:plugin` TypeScript declarations to stdout, or writes `opencode-plugin.d.ts` and
/// `psychoscript.d.ts` into `dir`.
#[cfg(script)]
fn types(dir: Option<&str>) -> error::Result<()> {
    let Some(target) = dir else {
        return crate::output::print(opencode_plugin::SCRIPT_TYPES);
    };
    let path = Path::new(target);
    if !path.is_dir() {
        return Err(error::Error::msg(format!("{target}: not a directory")));
    }
    let stub = path.join(STUB_FILE);
    let globals = path.join(GLOBALS_FILE);
    std::fs::write(&stub, opencode_plugin::SCRIPT_TYPES)?;
    std::fs::write(&globals, opencode_plugin::SCRIPT_GLOBALS)?;
    crate::output::print(&format!("wrote {}\nwrote {}\n", stub.display(), globals.display()))
}

/// Validates a script plugin directory's manifest and sources, type-checks its JavaScript entry with `tsc`, and
/// compiles it.
#[cfg(script)]
fn check(dir: &Path) -> error::Result<()> {
    if !dir.is_dir() {
        return Err(error::Error::msg(format!("{}: not a directory", dir.display())));
    }
    if !is_plugin(dir) {
        return Err(error::Error::msg(format!("{}: no {}", dir.display(), opencode_plugin::source::MANIFEST)));
    }
    let sources = opencode_plugin::script::read(dir).map_err(error::Error::msg)?;
    let manifest = opencode_plugin::script::parse_manifest(&sources).map_err(error::Error::msg)?;
    sources.text(&manifest.entry).map_err(error::Error::msg)?;
    // The build first: its refusals (a .ts import) are the loader's, worded the same, where tsc would report them its
    // own way.
    opencode_plugin::script::Built::new(&sources).map_err(error::Error::msg)?;

    // Without Windows' verbatim prefix (`\\?\`): TypeScript 7 refuses such a path, and 5 prints it in its errors.
    let root = opencode_util::path::realpath(dir)
        .ok_or_else(|| error::Error::msg(format!("{}: cannot be resolved", dir.display())))?;
    typecheck(&root, &root.join(&manifest.entry))?;

    let count = sources.files().filter(|(path, _)| *path != opencode_plugin::source::MANIFEST).count();
    crate::output::print(&format!("ok: {} ({count} file(s))\n", manifest.id))
}

#[cfg(script)]
fn typecheck(root: &Path, entry: &Path) -> error::Result<()> {
    use std::io::{ErrorKind, Write};

    let temp = opencode_util::temp::tempdir()?;
    let temp_root = opencode_util::path::realpath(temp.path()).unwrap_or_else(|| temp.path().to_path_buf());
    let globals = temp_root.join(GLOBALS_FILE);
    let stub = temp_root.join(STUB_FILE);
    std::fs::write(&globals, opencode_plugin::SCRIPT_GLOBALS)?;
    std::fs::write(&stub, opencode_plugin::SCRIPT_TYPES)?;
    let config = temp_root.join("tsconfig.json");
    let tsconfig = serde_json::json!({
        "compilerOptions": {
            "strict": true,
            "noEmit": true,
            "noLib": true,
            "allowJs": true,
            "checkJs": true,
            "target": "es2023",
            "types": [],
            "module": "preserve",
            "moduleResolution": "bundler"
        },
        "files": [globals, stub, entry]
    });
    std::fs::write(&config, serde_json::to_vec_pretty(&tsconfig)?)?;

    let tsc = std::env::var_os("OPENCODE_TSC")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(tsc_on_path)
        .unwrap_or_else(|| PathBuf::from("tsc"));
    let result =
        std::process::Command::new(&tsc).current_dir(root).arg("-p").arg(&config).output().map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                return error::Error::msg(format!(
                    "could not run `{}`: install TypeScript (`tsc`) on PATH or set OPENCODE_TSC",
                    tsc.display()
                ));
            }
            error::Error::msg(format!("failed to run `{}`: {error}", tsc.display()))
        })?;
    if !result.status.success() {
        let out = rewrite_tsc_paths(&String::from_utf8_lossy(&result.stdout), root, &temp_root);
        let err = rewrite_tsc_paths(&String::from_utf8_lossy(&result.stderr), root, &temp_root);
        let _ = write!(std::io::stderr().lock(), "{out}{err}");
        return Err(Exit(1).into());
    }
    Ok(())
}

/// Where Windows finds `tsc`: npm and pnpm install a `tsc.cmd`, Bun a `tsc.exe`, and `Command` alone finds only the
/// `.exe`. Elsewhere `Command` looks it up.
#[cfg(script)]
fn tsc_on_path() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    opencode_service::ts_command::search(
        &std::env::var_os("PATH")?,
        std::env::var_os("PATHEXT").as_deref(),
        "tsc",
        |path| path.is_file(),
        |path| std::fs::read_to_string(path).ok(),
    )
}

/// Rewrites `tsc` diagnostic file paths so plugin files print relative to `root` and temporary stub paths drop the
/// temp directory prefix.
#[cfg(script)]
fn rewrite_tsc_paths(text: &str, root: &Path, temp: &Path) -> String {
    text.split_inclusive('\n').map(|line| rewrite_tsc_line(line, root, temp)).collect()
}

#[cfg(script)]
fn rewrite_tsc_line(line: &str, root: &Path, temp: &Path) -> String {
    let trimmed = line.trim_start_matches(' ');
    let indent = &line[..line.len() - trimmed.len()];
    let Some((raw_path, rest)) = trimmed.split_once('(') else {
        return line.to_owned();
    };
    let Some((coords, _)) = rest.split_once(')') else {
        return line.to_owned();
    };
    let Some((l, c)) = coords.split_once(',') else {
        return line.to_owned();
    };
    if raw_path.is_empty()
        || l.is_empty()
        || c.is_empty()
        || !l.bytes().all(|b| b.is_ascii_digit())
        || !c.bytes().all(|b| b.is_ascii_digit())
    {
        return line.to_owned();
    }
    let resolved = normalize_path(&root.join(raw_path));
    let Ok(rel) = resolved.strip_prefix(root).or_else(|_| resolved.strip_prefix(temp)) else {
        return line.to_owned();
    };
    let rel = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    format!("{indent}{rel}({rest}")
}

#[cfg(script)]
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `plugin list`: the server's plugins as a table, plus TUI-only local/package plugins.
async fn list(context: &Context, builtin: bool) -> error::Result<()> {
    let connected = connect(context).await?;
    let paths = Paths::from_env()?;
    let location = here()?;
    let response = connected.client.plugin_list(&PluginListInput { location: Some(location.clone()) }).await?;
    let config = CliConfig::new(&paths);
    let info = config.get().ok();
    let cwd = std::env::current_dir()?;
    let mut entries: Vec<String> = Vec::new();
    if let Some(plugins) = info.as_ref().and_then(|info| info.plugins.as_ref()) {
        entries.extend(plugin_targets(plugins));
    }
    let directories = loader::plugin_directories(&paths.config, &cwd);
    for dir in loader::discover(&directories) {
        entries.push(dir.to_string_lossy().into_owned());
    }
    let config_dir = config.path().parent().map(Path::to_path_buf).unwrap_or_else(|| paths.config.clone());
    let mut tui: Vec<(String, Option<String>)> = Vec::new();
    for target in entries {
        if target.starts_with('-') || target == "*" || target.ends_with(".*") || target.starts_with("opencode.") {
            continue;
        }
        if let Some(local) = loader::local_source(&target, &config_dir) {
            if has_entrypoint(&local, "tui") {
                tui.push((local.to_string_lossy().into_owned(), Some("local".to_string())));
            }
            continue;
        }
        if !installable(&target) {
            continue;
        }
        let Some(pkg) = npm::resolve(&target, &paths.cache) else { continue };
        if has_entrypoint(&pkg.directory, "tui") {
            tui.push((target.clone(), package_version(&pkg.directory)));
        }
    }
    let output = format_list(&response.data, &tui, builtin);
    if output.is_empty() {
        print("No plugins found\n")?;
    } else {
        print(&format!("{output}\n"))?;
    }
    Ok(())
}

fn format_list(plugins: &[PluginInfo], tui: &[(String, Option<String>)], builtin: bool) -> String {
    let mut rows: Vec<(String, String, String)> = Vec::new();
    for plugin in plugins {
        if !builtin && matches!(plugin.source, PluginSource::Builtin(_)) {
            continue;
        }
        let (version, target) = match &plugin.source {
            PluginSource::Package(p) => (p.version.clone().unwrap_or_else(|| "-".to_string()), p.target.clone()),
            PluginSource::Local(l) => ("local".to_string(), l.path.clone()),
            PluginSource::Builtin(_) => ("-".to_string(), "builtin".to_string()),
            PluginSource::Sdk(_) => ("-".to_string(), "sdk".to_string()),
            PluginSource::Unknown(v) => {
                ("-".to_string(), v.get("type").and_then(|t| t.as_str()).unwrap_or("-").to_string())
            }
        };
        rows.push((plugin.id.as_ref().map(ToString::to_string).unwrap_or_else(|| "-".to_string()), version, target));
    }
    let mut seen: HashSet<String> = HashSet::new();
    for (target, version) in tui {
        let dup = plugins.iter().any(|plugin| match &plugin.source {
            PluginSource::Package(p) => &p.target == target,
            PluginSource::Local(l) => &l.path == target,
            _ => false,
        });
        if dup || !seen.insert(target.clone()) {
            continue;
        }
        rows.push(("-".to_string(), version.clone().unwrap_or_else(|| "-".to_string()), target.clone()));
    }
    rows.sort_by(|a, b| {
        super::client::locale_compare(&a.0, &b.0).then_with(|| super::client::locale_compare(&a.2, &b.2))
    });
    if rows.is_empty() {
        return String::new();
    }
    let mut table: Vec<(String, String, String)> = vec![("ID".into(), "VERSION".into(), "SOURCE".into())];
    table.extend(rows.into_iter().map(|(id, version, target)| (id, display_version(&version), target)));
    let w0 = table.iter().map(|row| row.0.chars().count()).max().unwrap_or(0);
    let w1 = table.iter().map(|row| row.1.chars().count()).max().unwrap_or(0);
    table
        .iter()
        .map(|row| format!("{}  {}  {}", pad(&row.0, w0), pad(&row.1, w1), row.2))
        .collect::<Vec<_>>()
        .join("\n")
}

fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width { text.to_string() } else { format!("{text}{}", " ".repeat(width - len)) }
}

/// One package plugin being checked (`inventory.ts`).
struct Item {
    runtime: &'static str,
    target: String,
    name: String,
    version: Option<String>,
    outdated: bool,
    error: Option<String>,
}

/// Server items plus TUI package items for `selected`, or every configured one.
async fn inspect(
    context: &Context,
    selected: Option<&str>,
) -> error::Result<(opencode_api::client::Client, opencode_api::generated::types::LocationQueryInput, Vec<Item>)> {
    let paths = Paths::from_env()?;
    let connected = connect(context).await?;
    let client = connected.client.clone();
    let location = here()?;
    let listed = client.plugin_list(&PluginListInput { location: Some(location.clone()) }).await?;
    let server_targets: HashSet<String> = listed
        .data
        .iter()
        .filter_map(|plugin| match &plugin.source {
            PluginSource::Package(p) => Some(p.target.clone()),
            _ => None,
        })
        .collect();
    let server: Vec<PluginInfo> = match selected {
        None => listed.data,
        Some(target) if server_targets.contains(target) => {
            client
                .plugin_check(&PluginCheckInput { location: Some(location.clone()), target: Some(target.to_string()) })
                .await?
                .data
        }
        Some(_) => listed.data,
    };
    let mut items: Vec<Item> = Vec::new();
    for plugin in &server {
        let PluginSource::Package(p) = &plugin.source else { continue };
        if selected.is_some_and(|target| p.target != target) {
            continue;
        }
        let failed = match &plugin.state {
            PluginState::Failed(f) => Some(f.error.clone()),
            _ => None,
        };
        items.push(Item {
            runtime: "Server",
            target: p.target.clone(),
            name: plugin.id.as_ref().map(ToString::to_string).unwrap_or_else(|| p.target.clone()),
            version: p.version.as_deref().map(display_version_owned),
            outdated: p.outdated.unwrap_or(false),
            error: failed,
        });
    }

    let config = CliConfig::new(&paths);
    let info = config.get().ok();
    let mut configured: Vec<String> = Vec::new();
    if let Some(plugins) = info.as_ref().and_then(|info| info.plugins.as_ref()) {
        for target in plugin_targets(plugins) {
            if target.starts_with('-') || target == "*" || target.ends_with(".*") || target.starts_with("opencode.") {
                continue;
            }
            if installable(&target) && selected.is_none_or(|s| s == target) && !configured.contains(&target) {
                configured.push(target);
            }
        }
    }
    for target in configured {
        let pkg = npm::resolve(&target, &paths.cache);
        let (version, error) = match &pkg {
            Some(pkg) => (
                package_version(&pkg.directory).map(|v| display_version_owned(&v)),
                npm_check_error(&target, &paths.cache),
            ),
            None => (None, Some(format!("Package is not installed: {target}"))),
        };
        let outdated = error.is_none() && npm_outdated(&target, &paths.cache);
        items.push(Item { runtime: "TUI", target: target.clone(), name: target, version, outdated, error });
    }
    if selected.is_some_and(|_| items.is_empty()) {
        opencode_util::bail!("Plugin is not configured: {}", selected.unwrap());
    }
    Ok((client, location, items))
}

async fn check_packages(context: &Context, target: Option<&str>) -> error::Result<()> {
    let (_, _, items) = inspect(context, target).await?;
    let body = format_items(&items);
    print(&format!("{}\n", if body.is_empty() { "No package plugins found".to_string() } else { body }))?;
    if items.iter().any(|item| item.error.is_some()) {
        return Err(Exit(1).into());
    }
    Ok(())
}

fn format_items(items: &[Item]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for runtime in ["Server", "TUI"] {
        let rows: Vec<&Item> = items.iter().filter(|item| item.runtime == runtime).collect();
        if rows.is_empty() {
            continue;
        }
        lines.push(runtime.to_string());
        for item in rows {
            let version = item.version.as_ref().map_or_else(String::new, |v| format!(" {v}"));
            let state = if item.error.is_some() {
                "check failed"
            } else if item.outdated {
                "update available"
            } else {
                "current"
            };
            lines.push(format!("  {}{} ({state})", item.name, version));
        }
    }
    lines.join("\n")
}

async fn update(context: &Context, target: Option<&str>) -> error::Result<()> {
    let (client, location, items) = inspect(context, target).await?;
    let mut exit = 0u8;
    for item in &items {
        if let Some(error) = &item.error {
            eprintln!("Failed to check {} plugin \"{}\": {}", item.runtime, item.name, error);
        }
    }
    let selected: Vec<&Item> = items.iter().filter(|item| item.outdated).collect();
    if selected.is_empty() {
        print("No plugin updates available\n")?;
        if items.iter().any(|item| item.error.is_some()) {
            return Err(Exit(1).into());
        }
        return Ok(());
    }
    let paths = Paths::from_env()?;
    for item in selected {
        let result = if item.runtime == "Server" {
            client
                .plugin_update(&PluginUpdateInput {
                    location: Some(location.clone()),
                    targets: vec![item.target.clone()],
                })
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        } else {
            npm_install(&item.target, &paths.cache, true).map(|_| ()).map_err(|error| error.to_string())
        };
        match result {
            Ok(()) => print(&format!("Updated {} plugin \"{}\"\n", item.runtime, item.name))?,
            Err(error) => {
                eprintln!("Failed to update {} plugin \"{}\": {}", item.runtime, item.name, error);
                exit = 1;
            }
        }
    }
    if exit != 0 {
        return Err(Exit(exit).into());
    }
    Ok(())
}

/// `plugin remove`: drops the spec from the global server config and from the TUI `cli.json`.
fn remove(package: &str) -> error::Result<()> {
    let paths = Paths::from_env()?;
    let global_path = crate::commands::mcp::config_path_pub(&paths.config);
    let server = remove_from_server_config(&global_path, package)?;
    let config = CliConfig::new(&paths);
    let info = config.get().ok();
    let tui = info.as_ref().is_some_and(|info| {
        info.plugins.as_ref().is_some_and(|plugins| plugins.iter().any(|entry| plugin_matches(entry, package)))
    });
    if tui {
        config.update(|draft| {
            if let Some(plugins) = &mut draft.plugins {
                plugins.retain(|entry| !plugin_matches(entry, package));
            }
        })?;
    }
    let mut removed: Vec<String> = Vec::new();
    if server {
        removed.push(global_path.to_string_lossy().into_owned());
    }
    if tui {
        removed.push(config.path().to_string_lossy().into_owned());
    }
    if removed.is_empty() {
        print(&format!("Plugin \"{package}\" is not configured\n"))
    } else {
        print(&format!("Plugin \"{package}\" removed from {}\n", removed.join(", ")))
    }
}

/// `plugin add`: installs the package, then records it where its entrypoints belong.
fn add(package: &str) -> error::Result<()> {
    if !installable(package) {
        opencode_util::bail!("Plugin target must be an npm registry package or Git package specifier");
    }
    let paths = Paths::from_env()?;
    let installed = npm_install(package, &paths.cache, false)?;
    let entrypoints = Entrypoints::of(&installed.directory, Some(&installed.name));
    let target = configuration_target(&entrypoints);
    let Some(target) = target else {
        opencode_util::bail!("Plugin package has no server, GUI, or TUI entrypoint: {package}");
    };

    if target == "server" {
        let config_path = crate::commands::mcp::config_path_pub(&paths.config);
        let changed = write_plugin_config(&config_path, package)?;
        if changed {
            print(&format!("Plugin \"{package}\" installed and added to {}\n", config_path.display()))?;
        } else {
            print(&format!("Plugin \"{package}\" is already configured in {}\n", config_path.display()))?;
        }
        return Ok(());
    }

    let config = CliConfig::new(&paths);
    let before = targets(&config);
    config.update(|draft| {
        let plugins = draft.plugins.get_or_insert_default();
        if !plugins.iter().any(|entry| plugin_matches(entry, package)) {
            plugins.push(Plugin::Name(package.to_string()));
        }
    })?;
    print(&format!("TUI plugin \"{package}\" installed and added to {}\n", config.path().display()))?;
    for added in targets(&config).into_iter().filter(|t| !before.contains(t)) {
        if let Some(line) = not_loaded(&added) {
            println!("{line}");
        }
    }
    Ok(())
}

fn plugin_targets(plugins: &[Plugin]) -> Vec<String> {
    plugins
        .iter()
        .map(|plugin| match plugin {
            Plugin::Name(name) => name.clone(),
            Plugin::Package { package, .. } => package.clone(),
        })
        .collect()
}

fn plugin_matches(entry: &Plugin, spec: &str) -> bool {
    match entry {
        Plugin::Name(name) => name == spec,
        Plugin::Package { package, .. } => package == spec,
    }
}

fn json_matches(entry: &serde_json::Value, spec: &str) -> bool {
    entry.as_str() == Some(spec)
        || entry.as_object().and_then(|obj| obj.get("package")).and_then(|p| p.as_str()) == Some(spec)
}

fn display_version(version: &str) -> String {
    if is_hex_digest(version) { version[..7.min(version.len())].to_string() } else { version.to_string() }
}

fn display_version_owned(version: &str) -> String {
    display_version(version)
}

fn is_hex_digest(version: &str) -> bool {
    (version.len() == 40 || version.len() == 64) && version.bytes().all(|b| b.is_ascii_hexdigit())
}

fn package_version(directory: &Path) -> Option<String> {
    let text = std::fs::read_to_string(directory.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("version").and_then(|v| v.as_str()).map(ToString::to_string)
}

/// Whether `spec` is a registry or Git spec npm-package-arg accepts (TS `isInstallablePackage`).
fn installable(spec: &str) -> bool {
    npm::parse_is_installable(spec)
}

fn npm_check_error(spec: &str, cache: &Path) -> Option<String> {
    npm::check_error(spec, cache)
}

fn npm_outdated(spec: &str, cache: &Path) -> bool {
    npm::is_outdated(spec, cache)
}

/// Installs `spec` into the plugin npm cache (`cache/npm/<key>/<generation>`), mirroring
/// TS `Npm.add`/`Npm.update`: stage under `.staging-<now>-<uuid>`, detect same revision,
/// publish as the newest numeric generation.
fn npm_install(spec: &str, cache: &Path, _update: bool) -> error::Result<npm::Package> {
    let root = cache.join("npm").join(npm::cache_key(spec));
    if let Some(pkg) = npm::resolve(spec, cache) {
        return Ok(pkg);
    }
    let _ = std::fs::create_dir_all(&root);
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
    let staging = root.join(format!(".staging-{now}-{}", uuid_v4()));
    std::fs::create_dir_all(&staging)?;
    let result = run_npm(spec, &staging);
    if let Err(error) = result {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    let pkg = match npm::resolve_in(&staging, spec) {
        Some(pkg) => pkg,
        None => {
            let _ = std::fs::remove_dir_all(&staging);
            opencode_util::bail!("Failed to install {spec}");
        }
    };
    let generation = newest_generation(&root).map_or(now, |n| now.max(n + 1));
    let dest = root.join(generation.to_string());
    std::fs::rename(&staging, &dest)?;
    Ok(npm::Package { directory: dest.join("node_modules").join(&pkg.name), name: pkg.name })
}

fn newest_generation(root: &Path) -> Option<u64> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut best = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = name.parse::<u64>()
            && std::fs::read_dir(root.join(&name)).is_ok()
        {
            best = Some(best.map_or(n, |b: u64| b.max(n)));
        }
    }
    best
}

fn run_npm(spec: &str, dir: &Path) -> error::Result<()> {
    let mut command = std::process::Command::new("npm");
    command
        .args(["install", "--prefix", &dir.to_string_lossy(), "--ignore-scripts", "--no-audit", "--no-fund", spec])
        .stdin(std::process::Stdio::null());
    let output = command.output()?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = format!("{stderr}{stdout}").trim().to_string();
        Err(error::Error::msg(if detail.is_empty() {
            format!("Failed to install {spec}")
        } else {
            format!("Failed to install {spec}: {detail}")
        }))
    }
}

fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut bytes);
    } else {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        bytes[..8].copy_from_slice(&now.to_le_bytes()[..8]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// `Host.Entrypoints`, resolved from the package's declared `exports` (and conventional
/// root files for a local directory without `exports`).
struct Entrypoints {
    server: bool,
    tui: bool,
    gui: bool,
}

impl Entrypoints {
    fn of(directory: &Path, _name: Option<&str>) -> Self {
        let manifest = package_manifest(directory);
        let exports = manifest.as_ref().and_then(|value| value.get("exports"));
        let has = |subpath: &str| match exports {
            Some(exports) => export_matches(exports, subpath),
            None => has_root_file(directory, subpath),
        };
        let server = has("server") || has_root_file(directory, "");
        let tui = has("tui");
        let gui = has("gui-experimental");
        Self { server, tui, gui }
    }
}

fn configuration_target(entrypoints: &Entrypoints) -> Option<&'static str> {
    if entrypoints.server || entrypoints.gui {
        Some("server")
    } else if entrypoints.tui {
        Some("tui")
    } else {
        None
    }
}

fn package_manifest(directory: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(directory.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    if value.as_object().is_some() { Some(value) } else { None }
}

fn export_matches(exports: &serde_json::Value, subpath: &str) -> bool {
    let key = format!("./{subpath}");
    let root_key = ".";
    match exports {
        serde_json::Value::String(_) => subpath.is_empty(),
        serde_json::Value::Object(map) => {
            if let Some(value) = map.get(&key) {
                export_value_matches(value)
            } else if subpath.is_empty() {
                map.get(root_key).is_some_and(export_value_matches)
            } else if let Some(value) = map.get("./*") {
                let _ = value;
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn export_value_matches(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(_) => true,
        serde_json::Value::Object(map) => map.values().any(export_value_matches),
        serde_json::Value::Array(items) => items.iter().any(export_value_matches),
        _ => false,
    }
}

fn has_root_file(directory: &Path, subpath: &str) -> bool {
    let base = if subpath.is_empty() { "index" } else { subpath };
    ["ts", "js", "mjs", "cjs", "mts", "cts"].iter().any(|ext| directory.join(format!("{base}.{ext}")).is_file())
}

fn has_entrypoint(directory: &Path, kind: &str) -> bool {
    Entrypoints::of(directory, None).entry(kind)
}

impl Entrypoints {
    fn entry(&self, kind: &str) -> bool {
        match kind {
            "server" => self.server,
            "tui" => self.tui,
            "gui" => self.gui,
            _ => false,
        }
    }
}

/// `writePluginConfig`: adds `spec` to the global config's `plugins` (JSONC-preserving edit).
fn write_plugin_config(config_path: &Path, spec: &str) -> error::Result<bool> {
    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_string(),
        Err(error) => return Err(error.into()),
    };
    let Some(parsed) = jsonc::parse(&text) else {
        opencode_util::bail!("Invalid global configuration: {}", config_path.display());
    };
    if !parsed.as_object().is_some() {
        opencode_util::bail!("Invalid global configuration: {}", config_path.display());
    }
    let plugins = parsed.get("plugins");
    if plugins.is_some_and(|plugins| !plugins.is_array()) {
        opencode_util::bail!("Invalid plugins configuration: {}", config_path.display());
    }
    if plugins.is_some_and(|plugins| plugins.as_array().is_some_and(|list| list.iter().any(|e| json_matches(e, spec))))
    {
        return Ok(false);
    }
    let mut list: Vec<serde_json::Value> = plugins.and_then(|p| p.as_array().cloned()).unwrap_or_default();
    list.push(serde_json::Value::String(spec.to_string()));
    let updated = jsonc::modify(&text, &[Segment::Key("plugins".to_string())], Some(&serde_json::Value::Array(list)))
        .map_err(|error| error::Error::msg(error.to_string()))?;
    write_config_atomic(config_path, &updated)?;
    Ok(true)
}

/// `removePluginConfig`: drops `spec` from the global config's `plugins`.
fn remove_from_server_config(config_path: &Path, spec: &str) -> error::Result<bool> {
    let Ok(text) = std::fs::read_to_string(config_path) else { return Ok(false) };
    let Some(parsed) = jsonc::parse(&text) else {
        opencode_util::bail!("Invalid global configuration: {}", config_path.display());
    };
    if !parsed.as_object().is_some() {
        opencode_util::bail!("Invalid global configuration: {}", config_path.display());
    }
    let Some(plugins) = parsed.get("plugins").cloned() else { return Ok(false) };
    let Some(list) = plugins.as_array() else {
        opencode_util::bail!("Invalid plugins configuration: {}", config_path.display());
    };
    if !list.iter().any(|entry| json_matches(entry, spec)) {
        return Ok(false);
    }
    let kept: Vec<serde_json::Value> = list.iter().filter(|entry| !json_matches(entry, spec)).cloned().collect();
    let updated = jsonc::modify(&text, &[Segment::Key("plugins".to_string())], Some(&serde_json::Value::Array(kept)))
        .map_err(|error| error::Error::msg(error.to_string()))?;
    write_config_atomic(config_path, &updated)?;
    Ok(true)
}

fn write_config_atomic(path: &Path, text: &str) -> error::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = if text.ends_with('\n') { text.to_string() } else { format!("{text}\n") };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&tmp, &body)?;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, &body)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// What `plugin add` says of the TUI package `added` when `opencode-native` will not load it: this build has no JS host
/// (ts-feature), or `OPENCODE_PLUGIN_JS` turns it off. With the JS host on it says nothing more, as TS.
fn not_loaded(added: &str) -> Option<String> {
    #[cfg(not(feature = "ts"))]
    return Some(format!(
        "opencode-native will not load TUI plugin \"{added}\": this build has no TypeScript plugin support (built \
         without the ts feature). The TypeScript client (opencode) loads it as it is."
    ));
    #[cfg(feature = "ts")]
    return opencode_plugin::pipe::turned_off(std::env::var_os("OPENCODE_PLUGIN_JS").as_deref()).then(|| {
        format!(
            "opencode-native loads TUI plugin \"{added}\" on its JS host, which OPENCODE_PLUGIN_JS turns off: unset it \
             to load it. The TypeScript client (opencode) loads it as it is."
        )
    });
}

/// The `plugins` targets of `cli.json` as the file holds them now.
fn targets(config: &CliConfig) -> Vec<String> {
    let info = config.get().ok();
    let plugins = info.and_then(|info| info.plugins).unwrap_or_default();
    plugins
        .into_iter()
        .map(|plugin| match plugin {
            Plugin::Name(name) => name,
            Plugin::Package { package, .. } => package,
        })
        .collect()
}
