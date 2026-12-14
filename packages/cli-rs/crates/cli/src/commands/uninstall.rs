//! Native `uninstall`: stops background services, removes the shared cache, cleans shell
//! PATH entries for curl installs, and runs the package-manager removal for the detected
//! install method. Mirrors `packages/cli/src/commands/handlers/uninstall.ts` plus the
//! method/removal detection of `packages/cli/src/services/updater.ts`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use opencode_local::paths::Paths;
use opencode_util::error;

use super::Context;
use super::auth::require_interactive;
use super::client::block_on;
use super::service::Local;
use crate::args::UninstallArgs;
use crate::help::VERSION;
use crate::prompt::{self, log};

const WINGET_PACKAGE: &str = "Anomaly.OpenCode";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    Curl,
    Brew,
    Winget,
    Npm,
    Pnpm,
    Bun,
    Yarn,
    Vp,
}

impl Method {
    fn label(self) -> &'static str {
        match self {
            Method::Curl => "curl",
            Method::Brew => "brew",
            Method::Winget => "winget",
            Method::Npm => "npm",
            Method::Pnpm => "pnpm",
            Method::Bun => "bun",
            Method::Yarn => "yarn",
            Method::Vp => "vp",
        }
    }
}

/// What a package-method removal runs, and what the plan prints for it.
struct Removal {
    command: Vec<String>,
}

struct Install {
    executable: PathBuf,
    package: Option<String>,
    formula: Option<&'static str>,
    winget: bool,
    owner: bool,
    npm_prefix: Option<PathBuf>,
    npm_bin: Option<PathBuf>,
    prefix_npm: Option<PathBuf>,
}

impl Install {
    fn detect() -> Self {
        let executable = real_exe();
        let package = installed_package(&executable);
        let formula =
            ["opencode", "opencode-beta", "opencode-v2"].into_iter().find(|name| path_has_cellar(&executable, name));
        let winget = path_contains(&executable, "winget") && path_contains(&executable, "anomaly.opencode_");
        let owner = package.is_some()
            && ((path_has_segment(&executable, "tools") && path_has_segment(&executable, "packages"))
                || is_mise_npm(&executable));
        let package_dir = executable.parent().and_then(|p| p.parent()).map(Path::to_path_buf);
        let (npm_prefix, npm_bin, prefix_npm) = match (&package, &package_dir) {
            (Some(pkg), Some(dir)) => {
                let tail = format!("/lib/node_modules/{pkg}");
                let rendered = dir.to_string_lossy().replace('\\', "/");
                if !cfg!(windows) && rendered.ends_with(&tail) {
                    let prefix = PathBuf::from(&rendered[..rendered.len() - tail.len()]);
                    let bin = prefix.join("bin");
                    let npm = if bin.join("npm").is_file() { Some(bin.join("npm")) } else { None };
                    (Some(prefix), Some(bin), npm)
                } else {
                    (None, None, None)
                }
            }
            _ => (None, None, None),
        };
        Self { executable, package, formula, winget, owner, npm_prefix, npm_bin, prefix_npm }
    }

    fn npm(&self) -> String {
        self.prefix_npm.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "npm".to_string())
    }

    async fn method(&self, paths: &Paths) -> Option<Method> {
        let curl = paths.home.join(".opencode/bin").join(if cfg!(windows) { "opencode.exe" } else { "opencode" });
        let curl_real = std::fs::canonicalize(&curl).unwrap_or(curl);
        if self.executable == curl_real {
            return Some(Method::Curl);
        }
        if self.formula.is_some() {
            return Some(Method::Brew);
        }
        if self.winget {
            return Some(Method::Winget);
        }
        let package = self.package.as_ref()?;
        if self.owner {
            return None;
        }
        let text = self.executable.to_string_lossy().to_lowercase().replace('\\', "/");
        let parts: HashSet<&str> = text.split('/').map(|part| part.trim_start_matches('.')).collect();
        let mut checks: Vec<(Method, Vec<String>)> = vec![
            (Method::Npm, {
                let mut args = vec![self.npm(), "list".into(), "-g".into(), "--depth=0".into()];
                if let Some(prefix) = &self.npm_prefix {
                    args.push("--prefix".into());
                    args.push(prefix.to_string_lossy().into_owned());
                }
                args.push(package.clone());
                args
            }),
            (Method::Pnpm, vec!["pnpm".into(), "list".into(), "-g".into(), "--depth=0".into(), package.clone()]),
            (Method::Bun, vec!["bun".into(), "pm".into(), "ls".into(), "-g".into()]),
            (Method::Yarn, vec!["yarn".into(), "global".into(), "list".into()]),
            (Method::Vp, vec!["vp".into(), "list".into(), "-g".into(), "--json".into(), package.clone()]),
        ];
        checks.sort_by_key(|(method, _)| std::cmp::Reverse(parts.contains(method.label())));
        let mut found = None;
        for (method, args) in checks {
            let out = run_capture(&args, &self.npm_bin, Duration::from_secs(30)).await;
            let hit = match method {
                Method::Vp => out.as_deref().is_some_and(|text| vp_has(text, package)),
                _ => out.as_deref().is_some_and(|text| text.contains(package.as_str())),
            };
            if hit {
                found = Some(method);
                break;
            }
        }
        found
    }

    fn removal(&self, method: Method) -> Option<Removal> {
        if method == Method::Winget {
            let mut command = vec!["winget".to_string(), "uninstall".to_string()];
            command.extend(winget_args().iter().map(ToString::to_string));
            return Some(Removal { command });
        }
        if matches!(method, Method::Curl | Method::Brew) {
            return None;
        }
        let package = self.package.as_ref()?;
        let command = match method {
            Method::Npm => {
                let mut args = vec![self.npm(), "uninstall".into(), "--global".into()];
                if let Some(prefix) = &self.npm_prefix {
                    args.push("--prefix".into());
                    args.push(prefix.to_string_lossy().into_owned());
                }
                args.push(package.clone());
                args
            }
            Method::Pnpm => vec!["pnpm".into(), "remove".into(), "--global".into(), package.clone()],
            Method::Bun => vec!["bun".into(), "remove".into(), "--global".into(), package.clone()],
            Method::Yarn => vec!["yarn".into(), "global".into(), "remove".into(), package.clone()],
            Method::Vp => vec!["vp".into(), "uninstall".into(), "-g".into(), package.clone()],
            Method::Curl | Method::Brew | Method::Winget => unreachable!(),
        };
        Some(Removal { command })
    }
}

fn winget_args() -> Vec<&'static str> {
    vec![
        "--id",
        WINGET_PACKAGE,
        "--exact",
        "--source",
        "winget",
        "--accept-source-agreements",
        "--disable-interactivity",
    ]
}

fn real_exe() -> PathBuf {
    std::env::current_exe()
        .and_then(|exe| std::fs::canonicalize(&exe).or(Ok(exe)))
        .unwrap_or_else(|_| PathBuf::from("opencode"))
}

fn path_contains(path: &Path, needle: &str) -> bool {
    path.to_string_lossy().to_lowercase().contains(&needle.to_lowercase())
}

fn path_has_cellar(path: &Path, name: &str) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    text.split('/').collect::<Vec<_>>().windows(2).any(|pair| pair[0] == "Cellar" && pair[1] == name)
}

fn path_has_segment(path: &Path, name: &str) -> bool {
    path.components().filter_map(|c| c.as_os_str().to_str()).any(|c| c == name)
}

fn is_mise_npm(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/");
    text.split('/').any(|part| part.starts_with("npm-")) && text.contains("/installs/")
}

fn installed_package(executable: &Path) -> Option<String> {
    let dir = executable.parent()?.parent()?;
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let name = value.get("name")?.as_str()?;
    if !matches!(name, "@opencode/cli" | "@opencode/cli-node" | "@opencode-ai/cli" | "@opencode-ai/cli-node") {
        return None;
    }
    let bins = value.get("bin").and_then(|bin| bin.as_object())?;
    let owns = bins.values().filter_map(|bin| bin.as_str()).any(|bin| dir.join(bin) == executable.to_path_buf());
    if owns { Some(name.to_string()) } else { None }
}

fn vp_has(text: &str, package: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .is_some_and(|items| items.iter().any(|item| item.get("name").and_then(|n| n.as_str()) == Some(package)))
}

async fn run_capture(args: &[String], npm_bin: &Option<PathBuf>, timeout: Duration) -> Option<String> {
    let (program, rest) = args.split_first()?;
    let mut command = Command::new(program);
    command.args(rest).stdin(std::process::Stdio::null());
    if npm_bin.is_some() {
        let mut path = String::new();
        if let Some(bin) = npm_bin {
            path.push_str(&bin.to_string_lossy());
            path.push(':');
        }
        path.push_str(&std::env::var("PATH").unwrap_or_default());
        command.env("PATH", path);
    }
    let output =
        tokio::time::timeout(timeout, tokio::task::spawn_blocking(move || command.output())).await.ok()?.ok()?.ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn run_status(
    args: &[String],
    npm_bin: &Option<PathBuf>,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let (program, rest) = args.split_first().ok_or_else(|| "empty command".to_string())?;
    let mut command = Command::new(program);
    command.args(rest).stdin(std::process::Stdio::null());
    if npm_bin.is_some() {
        let mut path = String::new();
        if let Some(bin) = npm_bin {
            path.push_str(&bin.to_string_lossy());
            path.push(':');
        }
        path.push_str(&std::env::var("PATH").unwrap_or_default());
        command.env("PATH", path);
    }
    let output = tokio::time::timeout(timeout, tokio::task::spawn_blocking(move || command.output()))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    Ok((
        output.status.code().unwrap_or(1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

fn concise_detail(input: &str) -> Option<String> {
    let cleaned = opencode_ui::terminal_text(input);
    let lines: Vec<String> = cleaned
        .replace('\r', "\n")
        .split('\n')
        .map(|line| line.trim_end().to_string())
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let tail = lines.iter().rev().take(12).rev().cloned().collect::<Vec<_>>().join("\n");
    let clipped = tail.chars().count() > 2_000;
    let detail = if clipped {
        let chars: Vec<char> = tail.chars().collect();
        format!("…{}", chars[chars.len().saturating_sub(1_999)..].iter().collect::<String>())
    } else {
        tail
    };
    if lines.len() <= 12 && !clipped {
        Some(detail)
    } else {
        Some(format!("{detail}\n\nOutput shortened to the last 12 lines."))
    }
}

fn result_detail(code: i32, stdout: &str, stderr: &str) -> String {
    concise_detail(stderr)
        .or_else(|| concise_detail(stdout))
        .unwrap_or_else(|| format!("The command exited with code {code} without any error output."))
}

pub fn run(_context: &Context, args: &UninstallArgs) -> error::Result<()> {
    let paths = Paths::from_env()?;
    let install = Install::detect();
    block_on(run_inner(&paths, &install, args))?
}

async fn run_inner(paths: &Paths, install: &Install, args: &UninstallArgs) -> error::Result<()> {
    prompt::intro("Uninstall OpenCode");
    let method = install.method(paths).await;
    let removal = method.and_then(|m| install.removal(m));
    // Data, config, and state hold sessions, credentials, settings, and prompt history; uninstall only removes the cache.
    let services: Vec<String> = match std::fs::read_dir(&paths.state) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str().map(ToString::to_string))
            .filter(|name| is_service_registration(name))
            .collect(),
        Err(_) => Vec::new(),
    };
    let shell = if method == Some(Method::Curl) { shell_configs(paths) } else { Vec::new() };

    log::info(&format!("Installation method: {}", method.map_or("unknown", |m| m.label())));
    log::message("The following global files will be removed (shared by OpenCode versions and channels):");
    if paths.cache.exists() {
        log::info(&format!("  Cache: {}", paths.cache.display()));
    }
    for name in &services {
        log::info(&format!("  Stop background service and persistent terminals: {}", paths.state.join(name).display()));
    }
    for file in &shell {
        log::info(&format!("  Shell PATH: {}", file.display()));
    }
    if let Some(removal) = &removal {
        log::info(&format!("  Package: {}", removal.command.join(" ")));
    }
    if method == Some(Method::Curl) {
        log::info(&format!("  Binary (manual removal): {}", install.executable.display()));
    }
    if method.is_none() {
        log::warn("Could not detect the installation method. Remove the installation manually after cleanup.");
    }

    if args.dry_run {
        log::warn("Dry run - no changes made");
        prompt::outro("Done");
        return Ok(());
    }
    if !args.force {
        require_interactive("Use --force to uninstall without an interactive terminal, or --dry-run to preview.")?;
        let accepted = prompt::confirm("Are you sure you want to uninstall?").initial_value(false).prompt()?;
        if !accepted {
            prompt::outro("Cancelled");
            return Ok(());
        }
    }

    let mut errors: Vec<String> = Vec::new();
    let mut progress = prompt::spinner();

    if !services.is_empty() {
        progress.start("Stopping background services...");
        let local = Local::from_env()?;
        let stopped = stop_services(&local, paths, &services).await;
        match stopped {
            Ok(()) => progress.stop("Background services stopped"),
            Err(error) => {
                progress.stop_with("Failed to stop background services", 2);
                errors.push(error.to_string());
            }
        }
    }

    if cfg!(windows) {
        retain_executable(paths, install);
    }

    progress.start("Removing Cache...");
    match remove_cache(&paths.cache) {
        Ok(()) => progress.stop("Removed Cache"),
        Err(error) => {
            progress.stop_with("Failed to remove Cache", 2);
            errors.push(format!("Cache: {error}"));
        }
    }

    for file in &shell {
        match clean_shell_file(file) {
            Ok(()) => {}
            Err(error) => errors.push(format!("Shell config {}: {error}", file.display())),
        }
    }

    if let Some(removal) = &removal {
        progress.start(&format!("Running {}...", removal.command.join(" ")));
        match run_status(&removal.command, &install.npm_bin, Duration::from_secs(300)).await {
            Ok((0, _, _)) => progress.stop("Package removed"),
            Ok((code, stdout, stderr)) => {
                progress.stop_with("Package manager uninstall failed", 2);
                errors.push(result_detail(code, &stdout, &stderr));
                log::warn(&format!("Run manually: {}", removal.command.join(" ")));
            }
            Err(error) => {
                progress.stop_with("Package manager uninstall failed", 2);
                errors.push(error);
                log::warn(&format!("Run manually: {}", removal.command.join(" ")));
            }
        }
    }

    if method == Some(Method::Curl) {
        log::message("To finish removing the binary, run:");
        log::info(&format!("  rm '{}'", install.executable.to_string_lossy().replace('\'', "'\\''")));
    }

    if !errors.is_empty() {
        return Err(error::Error::msg(errors.join("\n")));
    }
    prompt::outro("Done");
    Ok(())
}

fn is_service_registration(name: &str) -> bool {
    name == "service.json" || (name.starts_with("service-") && name.ends_with(".json"))
}

async fn stop_services(local: &Local, paths: &Paths, services: &[String]) -> error::Result<()> {
    let transport = local.transport();
    for name in services {
        let file = paths.state.join(name);
        let _ = shutdown_persistent_pty(transport.clone(), &file).await;
        opencode_service::stop::stop(
            transport.clone(),
            &file,
            opencode_service::stop::Pty::Clear,
            opencode_service::stop::Poll::default(),
        )
        .await?;
    }
    Ok(())
}

async fn shutdown_persistent_pty(transport: std::sync::Arc<dyn opencode_api::transport::Transport>, file: &Path) {
    let Some(info) = opencode_local::registration::read(file) else { return };
    let Ok(client) = opencode_service::probe::Endpoint::new(&info.url, info.password.clone()).client(transport) else {
        return;
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), client.experimental_persistent_pty_shutdown()).await;
}

fn retain_executable(_paths: &Paths, _install: &Install) {
    // Windows retained-image relocation has no Rust equivalent yet; the running
    // executable can still be replaced/deleted on Windows when a hard link exists.
    // Recorded as a divergence alongside the native upgrade's retained copy.
}

fn remove_cache(cache: &Path) -> Result<(), String> {
    if !cache.exists() {
        return Ok(());
    }
    remove_dir_all_retry(cache)
}

fn remove_dir_all_retry(path: &Path) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..=40 {
        match std::fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = error.to_string();
                if !cfg!(windows) || attempt == 40 {
                    return Err(last);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Err(last)
}

fn shell_configs(paths: &Paths) -> Vec<PathBuf> {
    let bin = match std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) {
        Some(bin) => bin,
        None => return Vec::new(),
    };
    let self_name = std::env::current_exe().ok().and_then(|exe| exe.file_name().map(|n| n.to_os_string()));
    let entries: Vec<_> = std::fs::read_dir(&bin)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(ToString::to_string))
        .collect();
    if entries.iter().any(|name| Some(name.as_str()) != self_name.as_deref().map(|n| n.to_str().unwrap_or_default())) {
        return Vec::new();
    }
    let home = &paths.home;
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let zsh = std::env::var_os("ZDOTDIR").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.clone());
    let home_str = home.to_string_lossy();
    let candidates: Vec<PathBuf> =
        match std::env::var("SHELL").unwrap_or_else(|_| "bash".into()).rsplit('/').next().unwrap_or("bash") {
            "fish" => vec![join(home, ".config/fish/config.fish"), xdg.join("fish/config.fish")],
            "zsh" => vec![zsh.join(".zshrc"), zsh.join(".zshenv"), xdg.join("zsh/.zshrc"), xdg.join("zsh/.zshenv")],
            "ash" | "sh" => vec![home.join(".ashrc"), home.join(".profile")],
            _ => vec![
                home.join(".bashrc"),
                home.join(".bash_profile"),
                home.join(".profile"),
                xdg.join("bash/.bashrc"),
                xdg.join("bash/.bash_profile"),
            ],
        };
    let _ = home_str;
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|file| seen.insert(file.clone()))
        .filter(|file| {
            std::fs::read_to_string(file).map(|content| clean_shell_config(&content) != content).unwrap_or(false)
        })
        .collect()
}

fn join(home: &Path, rest: &str) -> PathBuf {
    home.join(rest)
}

fn clean_shell_file(file: &Path) -> Result<(), String> {
    let content = std::fs::read_to_string(file).map_err(|error| error.to_string())?;
    std::fs::write(file, clean_shell_config(&content)).map_err(|error| error.to_string())
}

fn clean_shell_config(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').collect();
    let entry = |line: &str| {
        let trimmed = line.trim();
        (trimmed.starts_with("export PATH=")
            || trimmed.starts_with("fish_add_path")
                && trimmed["fish_add_path".len()..].starts_with(|c: char| c.is_whitespace()))
            && line.contains(".opencode/bin")
    };
    lines
        .iter()
        .enumerate()
        .filter(|(index, line)| {
            !entry(line) && !(line.trim() == "# opencode" && entry(lines.get(index + 1).copied().unwrap_or("")))
        })
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n")
}

// The version is kept beside the native binary's own update channel data; uninstall
// detection mirrors TS updater's executable-based checks and adds nothing of its own.
fn _version() -> &'static str {
    VERSION
}
