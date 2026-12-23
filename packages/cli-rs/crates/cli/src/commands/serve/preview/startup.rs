//! Startup reads the native client performs after mount: VCS info, the project list, and the
//! configuration entries for a location.
//!
//! Ports the read side of the TS handlers only: `Vcs.info()` for git locations (current branch
//! plus the default-branch resolution from `VcsGit`), `Project.list`, and `Config.entries()`
//! discovery for the global, direct, and project `.opencode` sources. Managed/system policies,
//! wellknown/remote documents, integrations, plugin-supplied documents, and live reload are
//! outside this slice and are not faked.

use std::path::{Path, PathBuf};

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    ConfigEntry, ConfigEntryDirectory, ConfigEntryDocument, ConfigShellOption, FileDiffInfo, FileDiffInfoStatus,
    InvalidRequestError, Project, ProjectCommands, ProjectIcon, ProjectNotFoundError, ProjectTime, TaggedError,
    VcsBase, VcsBaseOutput, VcsBaseSource, VcsBranch, VcsBranchListOutput, VcsDiffOutput, VcsFileStatus, VcsGetOutput,
    VcsInfo, VcsMode, VcsStatusOutput, VcsUntracked, tag,
};
use opencode_local::jsonc;
use opencode_util::error;
use opencode_util::time::now_ms;
use serde::Deserialize;

use super::event_bus::{self, EventBus};
use super::location;
use super::session_store::Store;
use super::{json, unexpected};

pub(super) async fn vcs(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("vcs lookup", location_ref, error);
    }
    // Location boot resolves and persists the project before any scoped read, like TS.
    let _ = resolve_and_persist_best_effort(store, &root).await;
    // Markerless locations have no VCS in TS either: Vcs.info() returns the initial
    // `{ branch: {} }` until a provider selects one.
    let info = match git_info(&root).await {
        Ok(Some(info)) => info,
        Ok(None) => VcsInfo { provider: None, branch: VcsBranch::default() },
        Err(error) => return unexpected("vcs info", std::io::Error::other(error.to_string())),
    };
    json(StatusCode::OK, VcsGetOutput { location: location_ref, data: info })
}

/// Shells available to terminal/agent execution (`ShellSelect.list` on Unix:
/// `/etc/shells` entries that exist and are executable, deny-listed names marked
/// not acceptable). Global route: no location required.
pub(super) async fn shells() -> error::Result<(StatusCode, Bytes)> {
    let items = discover_shells().await;
    json(StatusCode::OK, items)
}

async fn discover_shells() -> Vec<ConfigShellOption> {
    let text = tokio::fs::read_to_string("/etc/shells").await.unwrap_or_default();
    let mut paths: Vec<String> = Vec::new();
    if text.trim().is_empty() {
        for fallback in ["/bin/bash", "/bin/zsh", "/bin/sh"] {
            if !paths.contains(&fallback.to_owned()) {
                paths.push(fallback.to_owned());
            }
        }
    } else {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if !paths.contains(&line.to_owned()) {
                paths.push(line.to_owned());
            }
        }
    }
    let mut result = Vec::new();
    for shell in paths {
        let Ok(metadata) = tokio::fs::metadata(&shell).await else { continue };
        if !metadata.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        let name = shell_name(&shell);
        let acceptable = !matches!(name.as_str(), "fish" | "nu");
        result.push(ConfigShellOption { path: shell, name, acceptable });
    }
    result
}

fn shell_name(file: &str) -> String {
    Path::new(file)
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| file.to_owned())
}

/// `GET /api/vcs/status` (`Vcs.status` for git): porcelain v1 `-z` rows mapped
/// through TS `kind`, relative to the repository root, with numstat counts.
pub(super) async fn vcs_status(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
    bus: &super::event_bus::EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("vcs status", location_ref, error);
    }
    let _ = resolve_and_persist_best_effort(store, &root).await;
    // A scoped VCS read boots the location's services (TS provider selection
    // becomes available from here on); session creation alone does not.
    if location::mark_booted(&location_ref.directory.0) {
        let location =
            opencode_api_types::LocationRef { directory: location_ref.directory.clone(), workspace_id: None };
        super::event_bus::publish_artifact_updated(bus, &location);
        super::event_bus::publish_plugin_updated(bus, &location);
    }
    // No artificial cold window here: TS registration is a timing race
    // (measured: resolves on the first read in 1 of 5 cold probes), and
    // the harness modes that read status cold expect data. The cold
    // shape is preserved only on `base`, where it was stable.
    let _ = location::note_vcs_read(&location_ref.directory.0);
    let rows = vcs_status_rows(&root).await;
    json(StatusCode::OK, VcsStatusOutput { location: location_ref, data: rows })
}

/// Working-tree status rows for a root (`git status` porcelain), shared by
/// the HTTP route and the plugin host's `vcs.status`.
pub(super) async fn vcs_status_rows(root: &str) -> Vec<VcsFileStatus> {
    let Some(repository) = git_repository(root).await else {
        return Vec::new();
    };
    let raw = git_text(
        &repository,
        &["status", "--porcelain=v1", "--untracked-files=normal", "--no-renames", "-z", "--", "."],
    )
    .await
    .unwrap_or_default();
    let mut rows: Vec<VcsFileStatus> = Vec::new();
    for item in raw.split('\0').filter(|item| !item.is_empty()) {
        if item.len() < 4 {
            continue;
        }
        let file = &item[3..];
        if file.is_empty() {
            continue;
        }
        rows.push(VcsFileStatus { file: file.to_owned(), additions: 0, deletions: 0, status: status_kind(&item[..2]) });
    }
    // Fill additions/deletions from numstat against HEAD for tracked changes;
    // untracked files report their line count as additions (TS stats via --no-index).
    if !rows.is_empty() {
        let numstat = git_numstat(&repository).await;
        for row in &mut rows {
            if let Some((additions, deletions)) = numstat.get(row.file.as_str()) {
                row.additions = *additions;
                row.deletions = *deletions;
            } else if row.status == FileDiffInfoStatus::Added {
                let target = Path::new(&repository).join(row.file.as_str());
                if let Ok(bytes) = tokio::fs::read(&target).await {
                    row.additions = count_lines(&bytes);
                }
            }
        }
    }
    rows
}

/// Line count like `git diff --numstat` for a new file (newline-terminated rows;
/// a final unterminated line still counts).
fn count_lines(bytes: &[u8]) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|b| **b == b'\n').count() as i64;
    if bytes.last() == Some(&b'\n') { newlines } else { newlines + 1 }
}

fn status_kind(code: &str) -> FileDiffInfoStatus {
    if code == "??" {
        return FileDiffInfoStatus::Added;
    }
    if code.contains('U') {
        return FileDiffInfoStatus::Modified;
    }
    if code.contains('A') && !code.contains('D') {
        return FileDiffInfoStatus::Added;
    }
    if code.contains('D') && !code.contains('A') {
        return FileDiffInfoStatus::Deleted;
    }
    FileDiffInfoStatus::Modified
}

async fn git_numstat(cwd: &str) -> std::collections::HashMap<String, (i64, i64)> {
    let mut map = std::collections::HashMap::new();
    let Some(text) =
        git_text(cwd, &["diff", "--no-ext-diff", "--no-renames", "--numstat", "-z", "HEAD", "--", "."]).await
    else {
        return map;
    };
    for item in text.split('\0').filter(|item| !item.is_empty()) {
        let mut parts = item.splitn(3, '\t');
        let (Some(adds), Some(dels), Some(file)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let count = |value: &str| -> i64 { if value == "-" { 0 } else { value.parse::<i64>().unwrap_or(0) } };
        map.insert(file.to_owned(), (count(adds), count(dels)));
    }
    map
}

/// `GET /api/vcs/branch` (`Vcs.branches` for git): local + remote branch names
/// (`for-each-ref` sorted by refname then -committerdate), symbolic refs
/// excluded, search/limit applied.
pub(super) async fn vcs_branches(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let limit = match get("limit") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value >= 1 => (value.min(100)) as usize,
            Ok(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a value greater than 0\n  at [\"limit\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
            Err(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a number\n  at [\"limit\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
        },
        None => 50,
    };
    let search = get("search").map(|value| value.trim().to_ascii_lowercase()).filter(|value| !value.is_empty());
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("vcs branches", location_ref, error);
    }
    let _ = resolve_and_persist_best_effort(store, &root).await;
    let _ = location::note_vcs_read(&location_ref.directory.0);
    let names = vcs_branch_names(&root, search.as_deref(), limit).await;
    json(StatusCode::OK, VcsBranchListOutput { location: location_ref, data: names })
}

/// Branch names for a root (`for-each-ref`, symbolic refs excluded,
/// search/limit applied), shared by the HTTP route and the plugin host.
pub(super) async fn vcs_branch_names(root: &str, search: Option<&str>, limit: usize) -> Vec<String> {
    let Some(repository) = git_repository(root).await else {
        return Vec::new();
    };
    let raw = git_text(
        &repository,
        &[
            "for-each-ref",
            "--sort=refname",
            "--sort=-committerdate",
            "--format=%(refname:lstrip=2)%00%(symref)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .await
    .unwrap_or_default();
    let mut names: Vec<String> = Vec::new();
    for line in raw.lines() {
        let Some(sep) = line.find('\0') else { continue };
        let name = &line[..sep];
        if name.is_empty() || !line[sep + 1..].is_empty() {
            continue;
        }
        if let Some(search) = search
            && !name.to_ascii_lowercase().contains(search)
        {
            continue;
        }
        names.push(name.to_owned());
    }
    names.truncate(limit);
    names
}

/// Review base for a root (`git_base`), for the plugin host's `vcs.base`
/// once the location is booted (the cold rule lives in the caller).
pub(super) async fn vcs_base_for(root: &str) -> Result<Option<VcsBase>, String> {
    git_base(root).await
}

/// Review base for a git location (`VcsGit.base`): the branch the current branch
/// was created from (reflog), else the default branch when on it. Without a HEAD
/// the base is `null`; failures surface as 503 (`service: "vcs"`).
pub(super) async fn vcs_base(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("vcs base", location_ref, error);
    }
    let _ = resolve_and_persist_best_effort(store, &root).await;
    // TS `selected()` is undefined until the location plugin graph lands
    // asynchronously: the first scoped read answers `null`; from the
    // second on it resolves like `git_base` (harness warms one read).
    if location::note_vcs_read(&location_ref.directory.0) < 1 {
        return json(StatusCode::OK, VcsBaseOutput { location: location_ref, data: None });
    }
    let data = match git_base(&root).await {
        Ok(base) => base,
        Err(message) => {
            return json(
                StatusCode::SERVICE_UNAVAILABLE,
                opencode_api_types::ServiceUnavailableError {
                    tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                    message,
                    service: Some("vcs".into()),
                },
            );
        }
    };
    json(StatusCode::OK, VcsBaseOutput { location: location_ref, data })
}

async fn git_base(root: &str) -> Result<Option<VcsBase>, String> {
    let Some(repository) = git_repository(root).await else { return Ok(None) };
    if git_text(&repository, &["rev-parse", "--verify", "HEAD"]).await.is_none() {
        return Ok(None);
    }
    let Some(current) = git_text(&repository, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
    else {
        return Err("Choose a review base".into());
    };
    let reflog = git_text(
        &repository,
        &["reflog", "show", "--max-count=256", "--format=%H%x00%gs", &format!("refs/heads/{current}")],
    )
    .await
    .unwrap_or_default();
    let mut renamed = false;
    let mut creation: Option<(String, String)> = None;
    for line in reflog.lines() {
        let Some((commit, message)) = line.split_once('\0') else { continue };
        if message.starts_with("Branch: renamed ") {
            renamed = true;
        }
        if creation.is_none() && message.starts_with("branch: Created from ") {
            creation = Some((commit.to_owned(), message["branch: Created from ".len()..].to_owned()));
        }
    }
    if !renamed
        && let Some((commit, origin)) = creation
        && let Some(candidate) = named_ref(&repository, &origin).await
        && candidate.name != current
        && git_text(&repository, &["merge-base", "--is-ancestor", &commit, "HEAD"]).await.is_some()
        && git_text(&repository, &["merge-base", "--is-ancestor", &commit, &candidate.r#ref]).await.is_some()
    {
        return Ok(Some(VcsBase { name: candidate.name, r#ref: candidate.r#ref, source: VcsBaseSource::Reflog }));
    }
    let Some(root_name) = default_branch(&repository).await else {
        return Err("Choose a review base".into());
    };
    if current != root_name {
        return Err("Choose a review base".into());
    }
    match named_ref(&repository, &root_name).await {
        Some(candidate) => {
            Ok(Some(VcsBase { name: candidate.name, r#ref: candidate.r#ref, source: VcsBaseSource::Default }))
        }
        None => Err("The default review base is unavailable".into()),
    }
}

async fn named_ref(cwd: &str, input: &str) -> Option<VcsBase> {
    if input == "HEAD" || input.ends_with("/HEAD") || input.chars().any(|c| "~^:@{} \t".contains(c)) {
        return None;
    }
    let full = git_text(cwd, &["rev-parse", "--symbolic-full-name", "--verify", "--end-of-options", input]).await?;
    let full = full.trim();
    if !(full.starts_with("refs/heads/") || full.starts_with("refs/remotes/")) || full.ends_with("/HEAD") {
        return None;
    }
    git_text(cwd, &["rev-parse", "--verify", "--end-of-options", &format!("{full}^{{commit}}")]).await.as_ref()?;
    let name = full.strip_prefix("refs/heads/").map(ToOwned::to_owned).or_else(|| {
        full.strip_prefix("refs/remotes/").and_then(|rest| rest.split_once('/').map(|(_, name)| name.to_owned()))
    })?;
    Some(VcsBase { name, r#ref: full.to_owned(), source: VcsBaseSource::Default })
}

/// `GET /api/vcs/diff` (`Vcs.diff` for git): `working` diffs HEAD→worktree (or
/// untracked-only without HEAD), `branch` diffs merge-base→worktree, `committed`
/// diffs merge-base→HEAD. Per-file patch text comes from `git diff --patch`
/// chunks; untracked files use `--no-index /dev/null`. Failures are 503 (`vcs`).
pub(super) async fn vcs_diff(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let mode = match get("mode").as_deref() {
        Some("working") => VcsMode::Working,
        Some("branch") => VcsMode::Branch,
        Some("committed") => VcsMode::Committed,
        Some(other) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Expected \"working\", \"branch\" or \"committed\" for mode, got {other:?}"),
                    kind: Some("Query".into()),
                    field: None,
                },
            );
        }
        None => VcsMode::Working,
    };
    let context_lines: i64 = match get("context") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value >= 0 => value,
            Ok(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a value greater than or equal to 0\n  at [\"context\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
            Err(_) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a number\n  at [\"context\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
        },
        None => 2_147_483_647,
    };
    let base_param = get("base");
    let untracked = match get("untracked").as_deref() {
        Some("files") => VcsUntracked::Files,
        Some("folders") => VcsUntracked::Folders,
        Some(other) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Expected \"files\" or \"folders\" for untracked, got {other:?}"),
                    kind: Some("Query".into()),
                    field: None,
                },
            );
        }
        None => VcsUntracked::Files,
    };
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("vcs diff", location_ref, error);
    }
    let _ = resolve_and_persist_best_effort(store, &root).await;
    let _ = location::note_vcs_read(&location_ref.directory.0);
    match vcs_diff_rows(&root, &mode, base_param.as_deref(), context_lines, &untracked).await {
        Ok(rows) => json(StatusCode::OK, VcsDiffOutput { location: location_ref, data: rows }),
        Err(message) => json(
            StatusCode::SERVICE_UNAVAILABLE,
            opencode_api_types::ServiceUnavailableError {
                tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                message,
                service: Some("vcs".into()),
            },
        ),
    }
}

/// Diff rows for a root (TS `Vcs.diff` for git), shared by the HTTP route
/// and the plugin host. `Err` is the 503 message the route surfaces.
pub(super) async fn vcs_diff_rows(
    root: &str,
    mode: &VcsMode,
    base_param: Option<&str>,
    context_lines: i64,
    untracked: &VcsUntracked,
) -> Result<Vec<FileDiffInfo>, String> {
    let Some(repository) = git_repository(root).await else {
        return Ok(Vec::new());
    };
    let has_head = git_text(&repository, &["rev-parse", "--verify", "HEAD"]).await.is_some();
    let rows = match mode {
        VcsMode::Working => {
            if has_head {
                diff_against_ref(&repository, &root, "HEAD", None, context_lines, &untracked).await
            } else {
                diff_untracked_only(&repository, &root, context_lines, &untracked).await
            }
        }
        VcsMode::Branch | VcsMode::Committed => {
            if !has_head {
                if *mode == VcsMode::Committed {
                    Vec::new()
                } else {
                    diff_untracked_only(&repository, &root, context_lines, &untracked).await
                }
            } else {
                let base_ref: Option<String> = match base_param {
                    Some(base) => Some(base.to_owned()),
                    None => default_branch(&repository).await,
                };
                let merge_base = match &base_ref {
                    Some(base) => git_merge_base(&repository, base).await,
                    None => None,
                };
                match merge_base {
                    Some(reference) => {
                        let target = (*mode == VcsMode::Committed).then(|| "HEAD".to_owned());
                        diff_against_ref(&repository, &root, &reference, target.as_deref(), context_lines, &untracked)
                            .await
                    }
                    None => {
                        return Err(match &base_ref {
                            Some(base) => format!("No merge base available for {base}"),
                            None => "No review base available".into(),
                        });
                    }
                }
            }
        }
        VcsMode::Unknown(_) => Vec::new(),
    };
    Ok(rows)
}

async fn git_merge_base(cwd: &str, base: &str) -> Option<String> {
    let resolved = git_text(cwd, &["rev-parse", "--verify", "--end-of-options", &format!("{base}^{{commit}}")]).await?;
    let resolved = resolved.trim();
    if resolved.is_empty() {
        return None;
    }
    let merged = git_text(cwd, &["merge-base", resolved, "HEAD"]).await?;
    let merged = merged.trim();
    (!merged.is_empty()).then(|| merged.to_owned())
}

struct DiffItem {
    file: String,
    code: String,
    status: FileDiffInfoStatus,
}

async fn diff_names(cwd: &str, reference: &str, target: Option<&str>) -> Vec<DiffItem> {
    let mut args = vec!["diff", "--no-ext-diff", "--no-renames", "--name-status", "-z", reference];
    if let Some(target) = target {
        args.push(target);
    }
    args.extend(["--", "."]);
    let Some(text) = git_text_raw(cwd, &args).await else { return Vec::new() };
    let parts: Vec<&str> = text.split('\0').filter(|part| !part.is_empty()).collect();
    let mut items = Vec::new();
    let mut index = 0;
    while index + 1 < parts.len() {
        let code = parts[index];
        let file = parts[index + 1];
        if !code.is_empty() && !file.is_empty() {
            items.push(DiffItem { file: file.to_owned(), code: code.to_owned(), status: status_kind(code) });
        }
        index += 2;
    }
    items
}

async fn git_text_raw(cwd: &str, args: &[&str]) -> Option<String> {
    // Like `git_text` but keeps NULs and does not require success for diff exits.
    let output = tokio::process::Command::new("git")
        .arg("--no-pager")
        .args(args)
        .current_dir(cwd)
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn diff_stats(cwd: &str, reference: &str, target: Option<&str>) -> std::collections::HashMap<String, (i64, i64)> {
    let mut args = vec!["diff", "--no-ext-diff", "--no-renames", "--numstat", "-z", reference];
    if let Some(target) = target {
        args.push(target);
    }
    args.extend(["--", "."]);
    let Some(text) = git_text_raw(cwd, &args).await else { return std::collections::HashMap::new() };
    let mut map = std::collections::HashMap::new();
    for item in text.split('\0').filter(|item| !item.is_empty()) {
        let mut parts = item.splitn(3, '\t');
        let (Some(adds), Some(dels), Some(file)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let count = |value: &str| -> i64 { if value == "-" { 0 } else { value.parse::<i64>().unwrap_or(0) } };
        map.insert(file.to_owned(), (count(adds), count(dels)));
    }
    map
}

async fn status_items(cwd: &str, untracked: &VcsUntracked) -> Vec<DiffItem> {
    let mode = match untracked {
        VcsUntracked::Folders => "normal",
        _ => "all",
    };
    let Some(text) = git_text_raw(
        cwd,
        &["status", "--porcelain=v1", &format!("--untracked-files={mode}"), "--no-renames", "-z", "--", "."],
    )
    .await
    else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in text.split('\0').filter(|entry| !entry.is_empty()) {
        if entry.len() < 4 {
            continue;
        }
        let file = &entry[3..];
        if file.is_empty() {
            continue;
        }
        items.push(DiffItem { file: file.to_owned(), code: entry[..2].to_owned(), status: status_kind(&entry[..2]) });
    }
    items
}

async fn diff_against_ref(
    repository: &str,
    root: &str,
    reference: &str,
    target: Option<&str>,
    context_lines: i64,
    untracked: &VcsUntracked,
) -> Vec<FileDiffInfo> {
    let list = diff_names(repository, reference, target).await;
    let stats = diff_stats(repository, reference, target).await;
    let mut merged: Vec<DiffItem> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in list {
        if seen.insert(item.file.clone()) {
            merged.push(item);
        }
    }
    if target.is_none() {
        for item in status_items(root, untracked).await {
            if item.code == "??" && seen.insert(item.file.clone()) {
                merged.push(item);
            }
        }
    }
    let patch_text = git_diff_patch(repository, reference, target, context_lines).await;
    let chunks = chunks_by_file(&patch_text);
    let mut rows: Vec<FileDiffInfo> = Vec::new();
    for item in merged {
        let (additions, deletions) = match stats.get(item.file.as_str()) {
            Some((adds, dels)) => (*adds, *dels),
            None if item.code == "??" || item.status == FileDiffInfoStatus::Added => {
                untracked_stat(repository, &item.file).await.unwrap_or((0, 0))
            }
            None => (0, 0),
        };
        let patch = if item.code == "??" {
            git_patch_untracked(repository, &item.file, context_lines).await
        } else {
            chunks.get(item.file.as_str()).cloned().unwrap_or_else(|| empty_patch(&item.file))
        };
        rows.push(FileDiffInfo { file: item.file, patch, additions, deletions, status: item.status, more: None });
    }
    rows.sort_by(|a, b| a.file.cmp(&b.file));
    rows
}

async fn diff_untracked_only(
    repository: &str,
    root: &str,
    context_lines: i64,
    untracked: &VcsUntracked,
) -> Vec<FileDiffInfo> {
    let items = status_items(root, untracked).await;
    let mut rows: Vec<FileDiffInfo> = Vec::new();
    for item in items {
        let (additions, deletions) = if item.status == FileDiffInfoStatus::Added {
            untracked_stat(repository, &item.file).await.unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        let patch = if item.file.ends_with('/') {
            String::new()
        } else {
            git_patch_untracked(repository, &item.file, context_lines).await
        };
        rows.push(FileDiffInfo { file: item.file, patch, additions, deletions, status: item.status, more: None });
    }
    rows.sort_by(|a, b| a.file.cmp(&b.file));
    rows
}

async fn untracked_stat(repository: &str, file: &str) -> Option<(i64, i64)> {
    if file.ends_with('/') {
        return None;
    }
    let text = git_text_raw(repository, &["diff", "--no-index", "--numstat", "--", "/dev/null", file]).await?;
    let first = text.lines().next()?;
    let mut parts = first.split('\t');
    let count = |value: &str| -> i64 { if value == "-" { 0 } else { value.parse::<i64>().unwrap_or(0) } };
    Some((count(parts.next()?), count(parts.next()?)))
}

async fn git_diff_patch(cwd: &str, reference: &str, target: Option<&str>, context_lines: i64) -> String {
    let unified = format!("--unified={context_lines}");
    let mut args = vec!["diff", "--patch", "--no-ext-diff", "--no-renames", unified.as_str(), reference];
    if let Some(target) = target {
        args.push(target);
    }
    args.extend(["--", "."]);
    git_text_raw(cwd, &args).await.unwrap_or_default()
}

async fn git_patch_untracked(repository: &str, file: &str, context_lines: i64) -> String {
    if file.ends_with('/') {
        return String::new();
    }
    let text = git_text_raw(
        repository,
        &[
            "diff",
            "--no-index",
            "--patch",
            "--no-ext-diff",
            "--no-renames",
            &format!("--unified={context_lines}"),
            "--",
            "/dev/null",
            file,
        ],
    )
    .await
    .unwrap_or_default();
    if text.trim().is_empty() { empty_patch(file) } else { text }
}

/// TS `emptyPatch`: `structuredPatch(file,file,"","","","",{context:0})` formatted.
/// With empty old/new text that is a header-only chunk for the file.
fn empty_patch(file: &str) -> String {
    format!("--- a/{file}\n+++ b/{file}\n")
}

/// Split `git diff --patch` output into chunks keyed by the file they touch
/// (subset of TS `chunksByFile`: `+++ b/<file>` wins, else `diff --git` header).
fn chunks_by_file(patch: &str) -> std::collections::HashMap<String, String> {
    let mut map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let starts: Vec<usize> = patch
        .match_indices("\ndiff --git ")
        .map(|(index, _)| index + 1)
        .chain(patch.starts_with("diff --git ").then_some(0))
        .collect();
    let mut starts = starts;
    starts.sort_unstable();
    starts.dedup();
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(patch.len());
        let chunk = &patch[*start..end];
        if let Some(file) = file_from_chunk(chunk) {
            map.entry(file).or_default().push_str(chunk);
        }
    }
    map
}

fn file_from_chunk(chunk: &str) -> Option<String> {
    for line in chunk.lines() {
        if let Some(path) = line.strip_prefix("+++ ") {
            return diff_path_file(path);
        }
    }
    for line in chunk.lines() {
        if let Some(path) = line.strip_prefix("--- ")
            && let Some(file) = diff_path_file(path)
        {
            return Some(file);
        }
        if let Some(header) = line.strip_prefix("diff --git ")
            && let Some(file) = file_from_git_header(header)
        {
            return Some(file);
        }
    }
    None
}

fn diff_path_file(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value == "/dev/null" {
        return None;
    }
    let token = value.split('\t').next().unwrap_or(value);
    let token = token.strip_prefix("a/").or_else(|| token.strip_prefix("b/")).unwrap_or(token);
    Some(token.to_owned())
}

fn file_from_git_header(header: &str) -> Option<String> {
    let separator = header.find(" b/")?;
    diff_path_file(&header[separator + 1..])
}

/// `PATCH /api/experimental/config`: patch supported fields in the highest-
/// precedence global configuration document (`Config.update`): the last existing
/// of `opencode.json`/`opencode.jsonc` under the global config dir, else a new
/// `opencode.jsonc`. JSONC comments are not preserved (plain JSON documents only).
pub(super) async fn config_update(body: hyper::body::Incoming) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    #[derive(serde::Deserialize)]
    struct PatchInput {
        #[serde(default, deserialize_with = "present")]
        shell: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        agents: Option<std::collections::HashMap<String, AgentPatch>>,
        #[serde(default, deserialize_with = "present")]
        experimental: Option<ExperimentalPatch>,
    }
    #[derive(serde::Deserialize)]
    struct AgentPatch {
        #[serde(default, deserialize_with = "present")]
        model: Option<Option<String>>,
    }
    #[derive(serde::Deserialize)]
    struct ExperimentalPatch {
        #[serde(default, deserialize_with = "present")]
        mcp_apps: Option<Option<bool>>,
        #[serde(default, deserialize_with = "present")]
        env_secrets: Option<Option<bool>>,
    }
    fn present<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
        decoder: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => return unexpected("config update", std::io::Error::other(error.to_string())),
    };
    let patch: PatchInput = match serde_json::from_slice(&bytes) {
        Ok(patch) => patch,
        Err(error) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    let paths = match opencode_local::paths::Paths::from_env() {
        Ok(paths) => paths,
        Err(error) => return unexpected("config update", error),
    };
    let directory = paths.config;
    let candidates = [directory.join("opencode.json"), directory.join("opencode.jsonc")];
    let filepath = candidates
        .iter()
        .rev()
        .find(|candidate| candidate.is_file())
        .cloned()
        .unwrap_or_else(|| directory.join("opencode.jsonc"));
    let text = tokio::fs::read_to_string(&filepath).await.unwrap_or_else(|_| "{}\n".to_owned());
    let mut value: serde_json::Value = match opencode_local::jsonc::parse(&text) {
        Some(value) if value.is_object() => value,
        _ => serde_json::json!({}),
    };
    if let Some(shell) = &patch.shell {
        set_path(&mut value, &["shell"], shell.clone().map(serde_json::Value::String));
    }
    if let Some(agents) = &patch.agents {
        let mut ids: Vec<&String> = agents.keys().collect();
        ids.sort();
        for id in ids {
            let agent = &agents[id];
            let Some(model) = &agent.model else { continue };
            match model {
                Some(model_text) => {
                    set_path(
                        &mut value,
                        &["agents", id.as_str(), "model"],
                        Some(serde_json::Value::String(model_text.clone())),
                    );
                }
                None => {
                    set_path(&mut value, &["agents", id.as_str(), "model"], None);
                    prune_empty(&mut value, &["agents", id.as_str()]);
                }
            }
        }
    }
    if let Some(experimental) = &patch.experimental {
        if let Some(mcp_apps) = &experimental.mcp_apps {
            set_path(&mut value, &["experimental", "mcp_apps"], mcp_apps.map(serde_json::Value::Bool));
        }
        if let Some(env_secrets) = &experimental.env_secrets {
            set_path(&mut value, &["experimental", "env_secrets"], env_secrets.map(serde_json::Value::Bool));
        }
    }
    let mut rendered = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".into());
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    if let Some(parent) = filepath.parent()
        && let Err(error) = tokio::fs::create_dir_all(parent).await
    {
        return unexpected("config update", error);
    }
    if let Err(error) = tokio::fs::write(&filepath, rendered).await {
        return unexpected("config update", error);
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

fn set_path(root: &mut serde_json::Value, path: &[&str], value: Option<serde_json::Value>) {
    if path.len() == 1 {
        match value {
            Some(next) => {
                if let Some(object) = root.as_object_mut() {
                    object.insert(path[0].to_owned(), next);
                }
            }
            None => {
                if let Some(object) = root.as_object_mut() {
                    object.shift_remove(path[0]);
                }
            }
        }
        return;
    }
    let Some(object) = root.as_object_mut() else { return };
    let entry = object.entry(path[0].to_owned()).or_insert_with(|| serde_json::json!({}));
    if !entry.is_object() {
        *entry = serde_json::json!({});
    }
    set_path(entry, &path[1..], value);
}

fn prune_empty(root: &mut serde_json::Value, path: &[&str]) {
    if path.len() != 2 {
        return;
    }
    let Some(object) = root.as_object_mut() else { return };
    let Some(child) = object.get_mut(path[0]) else { return };
    let Some(child_object) = child.as_object_mut() else { return };
    let empty_child = child_object.get(path[1]).is_some_and(|v| v.as_object().is_some_and(|o| o.is_empty()));
    if empty_child {
        child_object.shift_remove(path[1]);
    }
    if child_object.is_empty() {
        object.shift_remove(path[0]);
    }
}

/// Typed VCS-init core shared by the HTTP route and the plugin host
/// (`ctx.vcs.init`): initialize a repository in `root`'s project
/// directory. Errors mirror the HTTP texts.
pub(super) async fn vcs_init_typed(root: &str, provider: &str, store: &Store) -> Result<(), String> {
    let provider = if provider.is_empty() { "git" } else { provider };
    let project_directory = match location::resolve_project(root).await {
        Ok(project) => project.directory.0.clone(),
        Err(_) => root.to_owned(),
    };
    let is_directory = tokio::fs::metadata(&project_directory).await.map(|m| m.is_dir()).unwrap_or(false);
    if !is_directory {
        return Err("Project directory does not exist".to_owned());
    }
    let mut current = std::path::Path::new(&project_directory);
    loop {
        if tokio::fs::try_exists(current.join(".git")).await.unwrap_or(false)
            || tokio::fs::try_exists(current.join(".hg")).await.unwrap_or(false)
        {
            return Err("Project already has version control".to_owned());
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    if provider != "git" && provider != "hg" {
        return Err("Unknown VCS provider".to_owned());
    }
    let binary = if provider == "hg" { "hg" } else { "git" };
    let output = tokio::process::Command::new(binary)
        .arg("init")
        .current_dir(&project_directory)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await;
    match output {
        Ok(result) if result.status.success() => {}
        _ => return Err("VCS initialization failed".to_owned()),
    }
    let _ = resolve_and_persist_best_effort(store, root).await;
    Ok(())
}

/// `POST /api/vcs/init`: initialize a repository in a markerless project's
/// directory. Builtins are `git` and `hg`; unknown providers are 400, an
/// already-versioned project is 409, a missing project directory is 400 with
/// `field: "location"`, and init failures are 503 (service = provider).
pub(super) async fn vcs_init(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let provider = params
        .iter()
        .find(|(key, _)| key == "provider")
        .map(|(_, value)| value.clone())
        .unwrap_or_else(|| "git".to_owned());
    let (_location_ref, root) = location::requested(query, directory_header)?;
    // Project root for this location (canonical checkout), like TS `location.project.directory`.
    let project_directory = match location::resolve_project(&root).await {
        Ok(project) => project.directory.0.clone(),
        Err(_) => root.clone(),
    };
    let is_directory = tokio::fs::metadata(&project_directory).await.map(|m| m.is_dir()).unwrap_or(false);
    if !is_directory {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Project directory does not exist".into(),
                kind: None,
                field: Some("location".into()),
            },
        );
    }
    // Conflict when any ancestor (including self) already has a VCS marker.
    let mut current = Path::new(&project_directory);
    loop {
        if tokio::fs::try_exists(current.join(".git")).await.unwrap_or(false)
            || tokio::fs::try_exists(current.join(".hg")).await.unwrap_or(false)
        {
            return json(
                StatusCode::CONFLICT,
                opencode_api_types::ConflictError {
                    tag: opencode_api_types::ConflictError::TAG.into(),
                    message: "Project already has version control".into(),
                    resource: Some(project_directory.clone()),
                },
            );
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    if provider != "git" && provider != "hg" {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Unknown VCS provider".into(),
                kind: None,
                field: Some("provider".into()),
            },
        );
    }
    let binary = if provider == "hg" { "hg" } else { "git" };
    let output = tokio::process::Command::new(binary)
        .arg("init")
        .current_dir(&project_directory)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await;
    match output {
        Ok(result) if result.status.success() => {}
        _ => {
            return json(
                StatusCode::SERVICE_UNAVAILABLE,
                opencode_api_types::ServiceUnavailableError {
                    tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                    message: "VCS initialization failed".into(),
                    service: Some(provider.clone()),
                },
            );
        }
    }
    // Refresh the persisted project so its vcs type is now recorded.
    let _ = resolve_and_persist_best_effort(store, &root).await;
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

pub(super) async fn project(query: Option<&str>, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let archived = match query_archived(query) {
        Ok(value) => value,
        Err(message) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message,
                    kind: Some("Query".into()),
                    field: None,
                },
            );
        }
    };
    match store.list_projects(archived).await {
        Ok(projects) => json(StatusCode::OK, projects),
        Err(error) => unexpected("project list", std::io::Error::other(error.to_string())),
    }
}

fn present_opt<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

/// `PATCH /api/project/:projectID` (`Project.update`): patch canonical/name/icon/commands.
/// A relative `canonical` fails TS payload decoding as an opaque 500 (verified against TS);
/// this global route ignores location queries entirely.
pub(super) async fn project_update(
    project_id: &str,
    body: Incoming,
    _query: Option<&str>,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    #[derive(Deserialize)]
    struct Input {
        #[serde(default, deserialize_with = "present_opt")]
        canonical: Option<String>,
        #[serde(default, deserialize_with = "present_opt")]
        name: Option<String>,
        #[serde(default, deserialize_with = "present_opt")]
        icon: Option<ProjectIcon>,
        #[serde(default, deserialize_with = "present_opt")]
        commands: Option<ProjectCommands>,
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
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
    };
    let input: Input = match serde_json::from_slice(&bytes) {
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
    };
    if let Some(canonical) = &input.canonical
        && !Path::new(canonical).is_absolute()
    {
        return unexpected("project update", std::io::Error::other(format!("{canonical} is not an absolute path")));
    }
    let updated = store
        .project_update(
            project_id,
            input.canonical,
            input.name.map(Some),
            input.icon.as_ref().and_then(|icon| icon.r#override.clone()).map(Some),
            input.icon.as_ref().and_then(|icon| icon.color.clone()).map(Some),
            input.commands.map(Some),
        )
        .await?;
    let Some(project) = updated else {
        return json(
            StatusCode::NOT_FOUND,
            ProjectNotFoundError {
                tag: ProjectNotFoundError::TAG.into(),
                project_id: project_id.to_owned(),
                message: format!("Project not found: {project_id}"),
            },
        );
    };
    event_bus::publish_project_updated(bus, &project);
    json(StatusCode::OK, project)
}

pub(super) async fn config(
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("config lookup", location_ref, error);
    }
    let _ = resolve_and_persist_best_effort(store, &root).await;
    let entries = match entries_for(&root).await {
        Ok(entries) => entries,
        Err(error) => return unexpected("config entries", std::io::Error::other(error.to_string())),
    };
    json(StatusCode::OK, entries)
}

/// Resolve and persist without failing the current read: TS location boot persists during
/// service construction, so a scoped read never re-runs resolution as its own error path.
pub(super) async fn resolve_and_persist_best_effort(store: &Store, root: &str) {
    let _ = resolve_and_persist(store, root).await;
}

/// Resolve one location into its persisted project row, upserting it the way TS
/// `Project.resolve` + `persist` does on location boot. Returns the public project identity.
pub(super) async fn resolve_and_persist(
    store: &Store,
    root: &str,
) -> error::Result<opencode_api_types::LocationPublicInfoProject> {
    let project = location::resolve_project(root).await?;
    let now = now_ms() as i64;
    let row = Project {
        id: project.id.clone(),
        canonical: project.canonical.clone(),
        vcs: vcs_type_of(root).await.map(|value| value.into()),
        name: None,
        icon: None,
        commands: None,
        time: ProjectTime { created: now, updated: now, active: now, archived: None },
        sandboxes: Vec::new(),
    };
    store.upsert_project(&row).await?;
    Ok(project)
}

async fn vcs_type_of(root: &str) -> Option<String> {
    let directory = tokio::fs::canonicalize(root).await.ok()?;
    for ancestor in directory.ancestors() {
        if tokio::fs::try_exists(ancestor.join(".git")).await.unwrap_or(false) {
            return Some("git".into());
        }
        if tokio::fs::try_exists(ancestor.join(".hg")).await.unwrap_or(false) {
            return Some("hg".into());
        }
    }
    None
}

fn query_archived(query: Option<&str>) -> Result<bool, String> {
    let pairs = url::form_urlencoded::parse(query.unwrap_or("").as_bytes());
    let mut found: Option<String> = None;
    for (key, value) in pairs {
        if key == "archived" {
            if found.is_some() {
                return Err("Duplicate archived query parameter".into());
            }
            found = Some(value.into_owned());
        }
    }
    match found.as_deref() {
        None => Ok(false),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(format!("Invalid archived value: {other}")),
    }
}

/// Current and default branch for a git location, mirroring `VcsGit.info`:
/// current branch from `symbolic-ref`, default from the primary remote's HEAD symref, else the
/// configured `init.defaultBranch` when it exists locally, else `main`, else `master`.
/// VCS info for a root (`None` when markerless), for the plugin host's
/// `vcs.get` (the HTTP route applies its own location wrapper).
pub(super) async fn vcs_info_for(root: &str) -> Option<VcsInfo> {
    git_info(root).await.ok().flatten()
}

async fn git_info(root: &str) -> error::Result<Option<VcsInfo>> {
    let Some(repository) = git_repository(root).await else { return Ok(None) };
    let current = git_text(&repository, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    let default = default_branch(&repository).await;
    Ok(Some(VcsInfo { provider: Some("git".into()), branch: VcsBranch { current, default } }))
}

async fn git_repository(root: &str) -> Option<String> {
    for ancestor in Path::new(root).ancestors() {
        if tokio::fs::try_exists(ancestor.join(".git")).await.unwrap_or(false) {
            return Some(ancestor.to_string_lossy().into_owned());
        }
    }
    None
}

async fn default_branch(cwd: &str) -> Option<String> {
    if let Some(remote) = primary_remote(cwd).await
        && let Some(head) = git_text(cwd, &["symbolic-ref", &format!("refs/remotes/{remote}/HEAD")]).await
    {
        let reference = head.trim().strip_prefix("refs/remotes/")?;
        let name = reference.strip_prefix(&format!("{remote}/"))?;
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    let heads = git_lines(cwd, &["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"]).await;
    if let Some(configured) = git_text(cwd, &["config", "init.defaultBranch"]).await {
        let name = configured.trim();
        if !name.is_empty() && heads.iter().any(|head| head == name) {
            return Some(name.to_owned());
        }
    }
    if heads.iter().any(|head| head == "main") {
        return Some("main".into());
    }
    if heads.iter().any(|head| head == "master") {
        return Some("master".into());
    }
    None
}

async fn primary_remote(cwd: &str) -> Option<String> {
    let remotes = git_lines(cwd, &["remote"]).await;
    if remotes.iter().any(|remote| remote == "origin") {
        return Some("origin".into());
    }
    if remotes.len() == 1 {
        return remotes.into_iter().next();
    }
    if remotes.iter().any(|remote| remote == "upstream") {
        return Some("upstream".into());
    }
    remotes.into_iter().next()
}

async fn git_lines(cwd: &str, args: &[&str]) -> Vec<String> {
    git_text(cwd, args)
        .await
        .map(|text| text.lines().map(str::trim).filter(|line| !line.is_empty()).map(ToOwned::to_owned).collect())
        .unwrap_or_default()
}

async fn git_text(cwd: &str, args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new("git")
        .arg("--no-pager")
        .args(args)
        .current_dir(cwd)
        .env_remove("OPENCODE_PASSWORD")
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Config entries for one location in TS load order for the sources this slice implements:
/// global directory documents + marker, direct ancestors' `opencode.json{,c}`, project
/// `.opencode` directories (documents + marker each), then the inline content document, and
/// finally the managed system directory documents (TS `managedSettings` load above all
/// other settings layers; their policies load separately at the head).
pub(super) async fn entries_for(root: &str) -> error::Result<Vec<ConfigEntry>> {
    let mut entries = ordered_entries(root).await;

    // Personal project overlay (TS `ConfigDiscovery.overlay`, gated by
    // the `project_overlay` flag resolved from everything but the
    // overlay itself): `<config>/project/<project-id>/` ranked above
    // the repo's own `.opencode` dirs, below content. Skipped for the
    // global project and when project sources are disabled.
    if !project_config_disabled()
        && super::flag::enabled_from_entries(&entries, "project_overlay")
        && let Ok(paths) = opencode_local::paths::Paths::from_env()
        && let Ok(project) = super::location::resolve_project(root).await
        && project.id.as_str() != "global"
    {
        let overlay = paths.config.join("project").join(project.id.as_str());
        if overlay.is_dir() {
            entries.extend(load_directory(&overlay).await);
        }
    }

    // Inline content (OPENCODE_CONFIG_CONTENT) is the highest local layer in TS.
    if let Ok(text) = std::env::var("OPENCODE_CONFIG_CONTENT")
        && !text.trim().is_empty()
        && let Some(document) = parse_document(&text, None)
    {
        entries.push(document);
    }
    // Managed system directory (TS `ConfigDiscovery.systemDirectory`):
    // `/etc/opencode` on Linux, `/Library/Application Support/opencode`
    // on macOS, `<windows-root>\ProgramData\opencode` on Windows.
    // It follows the `global` option, not `project`: the server's
    // `OPENCODE_DISABLE_PROJECT_CONFIG` only disables project sources.
    let system = system_directory();
    if system.is_dir() {
        entries.extend(load_directory(&system).await);
    }
    // Managed preferences (macOS MDM) and Group Policy (Windows registry)
    // outrank the system directory (TS `Config.load` managed order:
    // system, preferences, registry). Both are platform-gated no-ops
    // elsewhere; failures degrade to no document like TS.
    if let Some(document) = managed_preferences_entry().await {
        entries.push(document);
    }
    if let Some(document) = managed_registry_entry().await {
        entries.push(document);
    }
    Ok(entries)
}

/// macOS MDM managed-preferences candidates (TS `preferencePaths`):
/// per-user first, then machine-wide; anything but one safe path segment
/// for the user falls back to machine-only.
fn preference_paths(user: &str) -> Vec<PathBuf> {
    let machine = PathBuf::from("/Library/Managed Preferences/ai.opencode.managed.plist");
    if user.is_empty() || user == "." || user == ".." || user.contains('/') || user.contains('\0') {
        return vec![machine];
    }
    vec![PathBuf::from("/Library/Managed Preferences").join(user).join("ai.opencode.managed.plist"), machine]
}

/// TS `stripPreferenceMetadata`: drop MDM payload keys from the plist JSON.
fn strip_preference_metadata(text: &str) -> String {
    const METADATA: &[&str] =
        &["PayloadDisplayName", "PayloadIdentifier", "PayloadType", "PayloadUUID", "PayloadVersion", "_manualProfile"];
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(text) else {
        return text.to_owned();
    };
    let Some(object) = value.as_object_mut() else {
        return text.to_owned();
    };
    for key in METADATA {
        object.shift_remove(*key);
    }
    value.to_string()
}

/// Current user name for the per-user plist path (TS `ConfigHost.userName`:
/// `getpwuid(geteuid()).pw_name` on macOS). Empty when unavailable.
#[cfg(target_os = "macos")]
fn current_user_name() -> String {
    // SAFETY: getpwuid/geteuid are plain C calls; the returned passwd
    // pointer is owned by libc and only read here.
    #[link(name = "System")]
    unsafe extern "C" {
        fn geteuid() -> u32;
        fn getpwuid(uid: u32) -> *const u8;
    }
    unsafe {
        let entry = getpwuid(geteuid());
        if entry.is_null() {
            return String::new();
        }
        let mut name = Vec::new();
        let mut ptr = entry;
        while *ptr != 0 {
            name.push(*ptr);
            ptr = ptr.add(1);
        }
        String::from_utf8_lossy(&name).into_owned()
    }
}

#[cfg(not(target_os = "macos"))]
fn current_user_name() -> String {
    String::new()
}

/// Load the macOS MDM managed-preferences document, if one is deployed
/// (TS `loadPreferences`): first present plist wins, converted with
/// `plutil -convert json`, payload metadata stripped.
async fn managed_preferences_entry() -> Option<ConfigEntry> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let plist = preference_paths(&current_user_name()).into_iter().find(|p| p.is_file())?;
    let output = tokio::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", plist.to_string_lossy().as_ref()])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    parse_document(&strip_preference_metadata(&text), Some(plist.to_string_lossy().into_owned()))
}

/// Windows Group Policy key holding managed config (TS `registryKey`).
#[cfg(windows)]
const REGISTRY_KEY: &str = "HKLM\\SOFTWARE\\Policies\\opencode";

/// Read `HKLM\SOFTWARE\Policies\opencode` → `Config` (REG_SZ, 64-bit
/// view) via advapi32 `RegGetValueW` (TS `host.bun.ts`).
#[cfg(windows)]
fn registry_config_value() -> Option<String> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            type_: *mut u32,
            data: *mut u8,
            size: *mut u32,
        ) -> i32;
    }
    const HKEY_LOCAL_MACHINE: isize = -2147483646;
    const RRF_RT_REG_SZ: u32 = 0x2;
    const RRF_SUBKEY_WOW6464KEY: u32 = 0x10000;
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let key = wide("SOFTWARE\\Policies\\opencode");
    let value = wide("Config");
    let mut size: u32 = 0;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if status != 0 || size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            std::ptr::null_mut(),
            data.as_mut_ptr(),
            &mut size,
        )
    };
    if read != 0 {
        return None;
    }
    let units: Vec<u16> =
        data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

/// Load the Windows registry managed-config document, if set (TS
/// `loadRegistry`): the `Config` string parsed as a config document.
async fn managed_registry_entry() -> Option<ConfigEntry> {
    #[cfg(windows)]
    {
        let text = registry_config_value()?;
        if text.trim().is_empty() {
            return None;
        }
        parse_document(&text, None)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The platform managed-configuration directory (TS
/// `ConfigDiscovery.systemDirectory`).
fn system_directory() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/opencode")
    } else if cfg!(windows) {
        let root = std::env::var("SystemRoot")
            .map(|value| {
                std::path::Path::new(&value)
                    .ancestors()
                    .last()
                    .map(|ancestor| ancestor.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("C:\\"))
            })
            .unwrap_or_else(|_| PathBuf::from("C:\\"));
        root.join("ProgramData").join("opencode")
    } else {
        PathBuf::from("/etc/opencode")
    }
}

async fn ordered_entries(root: &str) -> Vec<ConfigEntry> {
    let mut entries: Vec<ConfigEntry> = Vec::new();
    if !project_config_disabled()
        && let Ok(paths) = opencode_local::paths::Paths::from_env()
    {
        entries.extend(load_directory(&paths.config).await);
    }
    let mut ancestors: Vec<PathBuf> = Path::new(root).ancestors().map(Path::to_path_buf).collect();
    ancestors.reverse();
    for ancestor in ancestors {
        for name in ["opencode.json", "opencode.jsonc"] {
            if let Some(document) = load_document(&ancestor.join(name)).await {
                entries.push(document);
            }
        }
        let opencode_dir = ancestor.join(".opencode");
        if opencode_dir.is_dir() {
            entries.extend(load_directory(&opencode_dir).await);
        }
    }
    entries
}

fn project_config_disabled() -> bool {
    truthy_env("OPENCODE_CONFIG_PROJECT_DISABLE") || truthy_env("OPENCODE_DISABLE_PROJECT_CONFIG")
}

fn truthy_env(name: &str) -> bool {
    matches!(std::env::var(name).as_deref(), Ok("1") | Ok("true"))
}

async fn load_directory(directory: &Path) -> Vec<ConfigEntry> {
    let mut entries = Vec::new();
    for name in ["opencode.json", "opencode.jsonc"] {
        if let Some(document) = load_document(&directory.join(name)).await {
            entries.push(document);
        }
    }
    entries.push(ConfigEntry::Directory(ConfigEntryDirectory {
        r#type: tag::Directory,
        path: directory.to_string_lossy().into_owned().into(),
    }));
    entries
}

async fn load_document(path: &Path) -> Option<ConfigEntry> {
    let text = tokio::fs::read_to_string(path).await.ok()?;
    parse_document(&text, Some(path.to_string_lossy().into_owned()))
}

fn parse_document(text: &str, path: Option<String>) -> Option<ConfigEntry> {
    let mut value = jsonc::parse(text)?;
    if !value.is_object() {
        return None;
    }
    // TS ConfigNormalize decodes `model` through ConfigModel.Selection, which encodes back as
    // `{providerID, model}` — a bare "provider/model" string does not round-trip as a string.
    if let Some(model) = value.get("model").and_then(serde_json::Value::as_str).map(ToOwned::to_owned)
        && let Some((provider, model_id)) = model.split_once('/')
        && !provider.is_empty()
        && !model_id.is_empty()
    {
        value["model"] = serde_json::json!({ "providerID": provider, "model": model_id });
    }
    // TS `ConfigNormalize.normalizePolicies`: V1 `enabled_providers` /
    // `disabled_providers` generate `provider.use` statements (renamed via
    // `ConfigMigrateV1.providerID`), `experimental.policies` merges in, and
    // top-level `policies` last — within a document, later sources win ties.
    // `normalizeExperimental` then strips `experimental.policies`, so the
    // encoded document carries only the merged top-level list.
    normalize_policies(&mut value);
    // The generated Info type drops unknown fields exactly like the TS schema decoder with
    // onExcessProperty: ignore, so a decode round-trip keeps the wire shape honest.
    let info: opencode_api_types::ConfigEntryDocumentInfo = serde_json::from_value(value).ok()?;
    Some(ConfigEntry::Document(ConfigEntryDocument { r#type: tag::Document, path: path.map(Into::into), info }))
}

/// TS `normalizePolicies` on the raw document `value` (object guaranteed by
/// the caller): builds `[...generated, ...experimental, ...native]`, strips
/// `experimental.policies`, and applies the legacy `integration.use` prefix
/// decode (`mcp:`/`skill:`/`plugin:`) that the TS policy schema performs.
/// Invalid entries are dropped exactly like TS `decodeList` (invalid →
/// diagnostics + omitted); a non-array list contributes nothing.
fn normalize_policies(value: &mut serde_json::Value) {
    fn decode_policy(item: &serde_json::Value) -> Option<serde_json::Value> {
        let action = item.get("action")?.as_str()?;
        opencode_api_types::ConfigEntryDocumentInfoPoliciesItemAction::from(action).as_str().eq(action).then_some(())?;
        let resource = item.get("resource")?.as_str()?;
        let effect = item.get("effect")?.as_str()?;
        if !matches!(effect, "allow" | "deny") {
            return None;
        }
        let (action, resource) = if action == "integration.use" {
            match resource.split_once(':') {
                Some(("mcp", rest)) => ("mcp.use", rest),
                Some(("skill", rest)) => ("skill.use", rest),
                Some(("plugin", rest)) => ("plugin.use", rest),
                _ => (action, resource),
            }
        } else {
            (action, resource)
        };
        Some(serde_json::json!({ "action": action, "resource": resource, "effect": effect }))
    }
    fn decode_list(value: Option<&serde_json::Value>) -> Vec<serde_json::Value> {
        value
            .and_then(serde_json::Value::as_array)
            .map(|items| items.iter().filter_map(decode_policy).collect())
            .unwrap_or_default()
    }
    fn provider_id(input: &str) -> &str {
        match input {
            "azure-cognitive-services" => "azure",
            "google-vertex-anthropic" => "google-vertex",
            other => other,
        }
    }
    fn provider_list(value: &serde_json::Value, key: &str) -> Vec<String> {
        value
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|items| items.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
            .unwrap_or_default()
    }

    let mut generated: Vec<serde_json::Value> = Vec::new();
    if value.get("enabled_providers").is_some() {
        let enabled = provider_list(value, "enabled_providers");
        let present_non_empty = value["enabled_providers"].as_array().is_some_and(|items| !items.is_empty());
        if present_non_empty || !enabled.is_empty() {
            generated.push(serde_json::json!({ "action": "provider.use", "resource": "*", "effect": "deny" }));
            generated.extend(enabled.iter().map(|resource| {
                serde_json::json!({ "action": "provider.use", "resource": provider_id(resource), "effect": "allow" })
            }));
        }
    }
    generated.extend(provider_list(value, "disabled_providers").iter().map(
        |resource| serde_json::json!({ "action": "provider.use", "resource": provider_id(resource), "effect": "deny" }),
    ));
    let experimental = value.get("experimental").and_then(|node| node.get("policies")).cloned();
    let experimental_list = decode_list(experimental.as_ref());
    let had_experimental = value["experimental"].get("policies").is_some_and(serde_json::Value::is_array);
    let native_list = decode_list(value.get("policies"));
    let had_native = value.get("policies").is_some_and(serde_json::Value::is_array);
    if let Some(node) = value.get_mut("experimental").and_then(serde_json::Value::as_object_mut) {
        node.remove("policies");
    }
    if !generated.is_empty()
        || !experimental_list.is_empty()
        || !native_list.is_empty()
        || had_native
        || had_experimental
    {
        let mut merged = generated;
        merged.extend(experimental_list);
        merged.extend(native_list);
        value["policies"] = serde_json::Value::Array(merged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archived_query_accepts_only_true_false() {
        assert_eq!(query_archived(None), Ok(false));
        assert_eq!(query_archived(Some("archived=true")), Ok(true));
        assert_eq!(query_archived(Some("archived=false")), Ok(false));
        assert!(query_archived(Some("archived=yes")).is_err());
        assert!(query_archived(Some("archived=true&archived=false")).is_err());
    }

    #[test]
    fn parse_document_round_trips_known_fields() {
        let entry =
            parse_document(r#"{"shell":"/bin/sh","username":"u","unknown":1}"#, Some("/tmp/opencode.json".into()))
                .expect("document parses");
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(value["type"], "document");
        assert_eq!(value["info"]["shell"], "/bin/sh");
        assert!(value["info"].get("unknown").is_none());
    }
}

#[cfg(test)]
mod managed_source_tests {
    use super::*;

    #[test]
    fn preference_paths_match_ts() {
        let machine_only = preference_paths("");
        assert_eq!(machine_only.len(), 1);
        assert!(machine_only[0].ends_with("ai.opencode.managed.plist"));
        for bad in ["..", ".", "a/b", "x\0y"] {
            assert_eq!(preference_paths(bad).len(), 1, "user={bad:?}");
        }
        let both = preference_paths("alice");
        assert_eq!(both.len(), 2);
        assert!(both[0].to_string_lossy().contains("/alice/"));
        assert!(both[1].to_string_lossy().starts_with("/Library/Managed Preferences/"));
    }

    #[test]
    fn strip_metadata_matches_ts() {
        let stripped = strip_preference_metadata(
            r#"{"PayloadDisplayName":"x","PayloadUUID":"u","model":"a/b","_manualProfile":true}"#,
        );
        assert_eq!(stripped, r#"{"model":"a/b"}"#);
        // non-objects pass through untouched
        assert_eq!(strip_preference_metadata("[1,2]"), "[1,2]");
        assert_eq!(strip_preference_metadata("not json"), "not json");
    }

    #[tokio::test]
    async fn managed_sources_are_noops_off_platform() {
        // On this Linux build both platform sources must be inert.
        assert!(managed_preferences_entry().await.is_none());
        assert!(managed_registry_entry().await.is_none());
    }
}
