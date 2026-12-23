//! Git reference cache: materializes plugin/config `git` references in the
//! shared repository cache. Matches TS `RepositoryCache.ensure`'s daily
//! throttle, clone/fetch/reset behavior and hourly polling at the observable
//! level; system Git performs the transport, as in the rest of the preview.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;

const DAY_MS: u128 = 24 * 60 * 60 * 1000;
const HOUR_MS: u128 = 60 * 60 * 1000;

static POLLING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn polling_roots() -> &'static Mutex<HashSet<String>> {
    POLLING.get_or_init(|| Mutex::new(HashSet::new()))
}

async fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = tokio::process::Command::new("git");
    command
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .stdin(std::process::Stdio::null());
    let output = command.output().await.map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn is_checkout(path: &Path) -> bool {
    path.join(".git").exists()
}

fn marker_path(local_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.reference-attempted", local_path.to_string_lossy()))
}

async fn attempted_at(local_path: &Path) -> Option<u128> {
    let bytes = tokio::fs::read(marker_path(local_path)).await.ok()?;
    let text = String::from_utf8_lossy(&bytes);
    text.trim().parse().ok()
}

async fn record_attempt(local_path: &Path) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis()).unwrap_or(0);
    let _ = tokio::fs::write(marker_path(local_path), now.to_string()).await;
}

/// Ensures one Git checkout. `repository` is the original source URL; the
/// cache path comes from the projected `Reference.Info`.
pub(super) async fn ensure(repositories_root: &Path, repository: &str, local_path: &Path, branch: Option<&str>) {
    let Some(parent) = local_path.parent() else { return };
    let _ = tokio::fs::create_dir_all(parent).await;
    let existing = is_checkout(local_path);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis()).unwrap_or(0);
    let previous = attempted_at(local_path).await;
    let refresh = existing && previous.is_none_or(|attempted| now.saturating_sub(attempted) >= DAY_MS);
    let status = if !existing {
        "cloned"
    } else if refresh {
        "refreshed"
    } else {
        "cached"
    };
    if status == "cached" {
        return;
    }
    record_attempt(local_path).await;
    if status == "cloned" {
        let mut args = vec!["clone", "--quiet", repository];
        if let Some(branch) = branch {
            args.extend(["--branch", branch]);
        }
        let destination = local_path.to_string_lossy().into_owned();
        args.push(destination.as_str());
        let _ = git(parent, &args).await;
        return;
    }
    if !existing {
        return;
    }
    let _ = git(local_path, &["fetch", "--all", "--prune"]).await;
    if let Some(branch) = branch {
        let _ = git(local_path, &["fetch", "--quiet", "origin", branch]).await;
        let _ = git(local_path, &["checkout", "--quiet", "-B", branch, &format!("origin/{branch}")]).await;
        let _ = git(local_path, &["reset", "--quiet", "--hard", &format!("origin/{branch}")]).await;
    } else {
        let default = git(local_path, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
            .await
            .ok()
            .and_then(|value| value.strip_prefix("origin/").map(ToOwned::to_owned))
            .or({
                let fallback =
                    git(local_path, &["for-each-ref", "--format=%(refname:short)", "refs/remotes/origin/*"]).await;
                fallback.ok().and_then(|output| {
                    output.lines().map(str::trim).find(|line| !line.is_empty()).map(ToOwned::to_owned)
                })
            });
        let Some(branch) = default else { return };
        let _ = git(local_path, &["checkout", "--quiet", "-B", &branch, &format!("origin/{branch}")]).await;
        let _ = git(local_path, &["reset", "--quiet", "--hard", &format!("origin/{branch}")]).await;
    }
}

/// Ensures the effective Git references and keeps hourly polling alive while
/// at least one exists (TS `Reference.refresh` + `syncPolling`).
pub(super) async fn reconcile_once(
    root: &str,
    store: &super::session_store::Store,
    references: &[opencode_api_types::ReferenceInfo],
) {
    let Ok(paths) = opencode_local::paths::Paths::from_env() else { return };
    for reference in references {
        let opencode_api_types::ReferenceSource::Git(source) = &reference.source else { continue };
        let local_path = PathBuf::from(reference.path.as_str());
        ensure(&paths.repos, &source.repository, &local_path, source.branch.as_deref()).await;
    }
}

/// Ensures current references and arms hourly polling while Git refs exist.
pub(super) async fn reconcile(
    root: &str,
    store: &super::session_store::Store,
    references: &[opencode_api_types::ReferenceInfo],
) {
    reconcile_once(root, store, references).await;
    let has_git =
        references.iter().any(|reference| matches!(reference.source, opencode_api_types::ReferenceSource::Git(_)));
    let mut polling = polling_roots().lock().await;
    if has_git {
        if polling.insert(root.to_owned()) {
            let root = root.to_owned();
            let store = store.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(HOUR_MS as u64)).await;
                    let references = super::catalogs::references_for_root(&root, &store).await;
                    if !references
                        .iter()
                        .any(|reference| matches!(reference.source, opencode_api_types::ReferenceSource::Git(_)))
                    {
                        polling_roots().lock().await.remove(&root);
                        return;
                    }
                    reconcile_once(&root, &store, &references).await;
                }
            });
        }
    } else {
        polling.remove(root);
    }
}
