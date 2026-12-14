//! Project worktrees (`server.worktree`): the git strategy only (the preview's
//! default), mirroring TS `Worktree.create/remove/refresh` + `Git.worktree.*`:
//! `git worktree add --detach`, `git worktree remove [--force]`, and
//! `git worktree list --porcelain` discovery reconciled into the inventory.

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    InvalidRequestError, Project, ProjectNotFoundError, TaggedError, WorktreeError, WorktreeErrorData, WorktreeInfo,
};
use opencode_util::error;
use serde::Deserialize;

use super::event_bus::{self, EventBus};
use super::json;
use super::session_store::Store;

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

fn worktree_error(message: String, force_required: Option<bool>) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        WorktreeError {
            tag: WorktreeError::TAG.into(),
            name: "WorktreeError".into(),
            data: WorktreeErrorData { message, force_required },
        },
    )
}

fn missing_project(project_id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        ProjectNotFoundError {
            tag: ProjectNotFoundError::TAG.into(),
            project_id: project_id.to_owned(),
            message: format!("Project not found: {project_id}"),
        },
    )
}

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

async fn git_output(cwd: &str, args: &[&str]) -> Option<(bool, String, String)> {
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
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    Some((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

async fn git_repository(directory: &str) -> Option<String> {
    let output = git_output(directory, &["rev-parse", "--show-toplevel"]).await?;
    output.0.then(|| {
        let top = output.1.trim();
        if top.is_empty() { directory.to_owned() } else { top.to_owned() }
    })
}

async fn canonical_dir(path: &str) -> Option<String> {
    tokio::fs::canonicalize(path).await.ok().map(|p| p.to_string_lossy().into_owned())
}

/// `POST /api/worktree`: create a linked worktree, record it, run setup.
pub(super) async fn create(body: Incoming, store: &Store, bus: &EventBus) -> error::Result<(StatusCode, Bytes)> {
    let input: CreateInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: reason,
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match create_inner(&input, store, bus).await {
        Ok(directory) => json(StatusCode::OK, WorktreeInfo { directory: directory.into() }),
        Err(message) => worktree_error(message, None),
    }
}

/// Creation core shared by the HTTP route and the plugin host's
/// `worktree.create` (git strategy). Errors are failure messages.
async fn create_inner(input: &CreateInput, store: &Store, bus: &EventBus) -> Result<String, String> {
    let Some(project_row) = store.project_row(&input.project_id).await.map_err(|e| e.to_string())? else {
        return Err(format!("Project not found: {}", input.project_id));
    };
    // Settings: default parent under data/worktree/<first 6 of project id>.
    let parent = match &input.directory {
        Some(directory) => directory.clone(),
        None => opencode_local::paths::Paths::from_env()
            .map(|paths| {
                paths
                    .data
                    .join("worktree")
                    .join(&input.project_id[..input.project_id.len().min(6)])
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_else(|_| ".".to_owned()),
    };
    let source_requested = input.from.clone().unwrap_or_else(|| project_row.canonical.0.clone());
    let Some(source_directory) = canonical_dir(&source_requested).await else {
        return Err(format!(
            "Cannot create a worktree from {source_requested}: it is not a checkout of this project that supports worktrees, such as a git repository"
        ));
    };
    if store.worktree_find(&input.project_id, &source_directory).await.map_err(|e| e.to_string())?.is_none()
        && source_directory != canonical_dir(&project_row.canonical.0).await.unwrap_or_default()
    {
        // TS requires the source to be a known checkout (root or saved row).
        // The canonical project root qualifies by definition.
        return Err(format!(
            "Cannot create a worktree from {source_requested}: it is not a checkout of this project that supports worktrees, such as a git repository"
        ));
    }
    if let Err(error) = tokio::fs::create_dir_all(&parent).await {
        return Err(format!("Worktree directory unavailable: {parent}: {error}"));
    }
    let name = input.name.clone().unwrap_or_else(slug);
    let mut suffix = 1;
    let mut destination = format!("{parent}/{name}");
    loop {
        if !tokio::fs::try_exists(&destination).await.unwrap_or(false) && !std::path::Path::new(&destination).exists() {
            break;
        }
        suffix += 1;
        if suffix > 10 {
            return Err(format!("Worktree destination already exists: {destination}"));
        }
        destination = format!("{parent}/{name}-{suffix}");
    }
    let Some(repository) = git_repository(&source_directory).await else {
        return Err(format!(
            "Cannot create a worktree from {source_requested}: it is not a checkout of this project that supports worktrees, such as a git repository"
        ));
    };
    let reference = input.branch.as_deref().unwrap_or("HEAD");
    let add_result = git_output(&repository, &["worktree", "add", "--detach", "--", &destination, reference])
        .await
        .unwrap_or((false, String::new(), "git unavailable".to_owned()));
    if !add_result.0 {
        let stderr = add_result.2;
        let message = if stderr.trim().is_empty() {
            "Worktree strategy git failed to create: git worktree add failed".to_owned()
        } else {
            stderr.trim().to_owned()
        };
        return Err(message);
    }
    let Some(created_directory) = canonical_dir(&destination).await else {
        return Err(format!("Worktree directory unavailable: {destination}"));
    };
    // Claim the source checkout as an unowned inventory root (TS discovery
    // records it with no strategy; create surfaces it in list afterwards).
    // Inserted strictly before the created row so newest-first ordering puts
    // the created worktree first, like TS (whose root row predates create).
    let _ = store.worktree_record(&input.project_id, &source_directory, None, false).await;
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let changed = store
        .worktree_record(&input.project_id, &created_directory, Some("git"), true)
        .await
        .map_err(|e| e.to_string())?;
    if changed {
        event_bus::publish_worktree_updated(bus, &input.project_id);
    }
    // Setup command (`commands.start`) runs in the new worktree; failure rolls back.
    if let Some(command) = project_start_command(&project_row)
        && !command.is_empty()
    {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.arg("/C").arg(&command);
            c
        } else {
            let mut c = tokio::process::Command::new("bash");
            c.arg("-lc").arg(&command);
            c
        };
        cmd.current_dir(&created_directory)
            .env("OPENCODE_WORKTREE_BASE", &source_directory)
            .env("OPENCODE_WORKTREE_PATH", &created_directory)
            .stdin(std::process::Stdio::null());
        let ok = cmd.output().await.map(|output| output.status.success()).unwrap_or(false);
        if !ok {
            let _ = git_output(&repository, &["worktree", "remove", "--force", &created_directory]).await;
            let _ = tokio::fs::remove_dir_all(&created_directory).await;
            if store.worktree_delete(&input.project_id, &created_directory).await.map_err(|e| e.to_string())? {
                event_bus::publish_worktree_updated(bus, &input.project_id);
            }
            return Err("Worktree strategy git failed to create: setup command failed".into());
        }
    }
    Ok(created_directory)
}

/// Git-strategy creation for the plugin host (`worktree.create` with no
/// registered strategy): the created directory, or the failure message.
pub(super) async fn create_for_host(
    store: &Store,
    bus: &EventBus,
    project_id: &str,
    from: Option<&str>,
    branch: Option<&str>,
    directory: Option<&str>,
    name: Option<&str>,
) -> Result<String, String> {
    let input = CreateInput {
        project_id: project_id.to_owned(),
        from: from.map(ToOwned::to_owned),
        branch: branch.map(ToOwned::to_owned),
        directory: directory.map(ToOwned::to_owned),
        name: name.map(ToOwned::to_owned),
    };
    create_inner(&input, store, bus).await
}

fn project_start_command(project: &Project) -> Option<String> {
    project.commands.as_ref().and_then(|commands| commands.start.clone()).map(|s| s.trim().to_owned())
}

#[derive(Deserialize)]
pub(super) struct CreateInput {
    #[serde(rename = "projectID")]
    pub(super) project_id: String,
    #[serde(default, deserialize_with = "present")]
    pub(super) from: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) branch: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) directory: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub(super) name: Option<String>,
}

fn slug() -> String {
    // Cheap local slug (TS uses a word list; only shape matters here: unique-ish).
    format!("wt-{}", opencode_api::id::descending())
}

/// `DELETE /api/worktree`: remove a saved worktree via its recorded strategy.
pub(super) async fn remove(body: Incoming, store: &Store, bus: &EventBus) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        #[serde(rename = "projectID")]
        project_id: String,
        directory: String,
        force: bool,
    }
    let input: Input = match decode(body).await {
        Ok(input) => input,
        Err(reason) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: reason,
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match remove_inner(&input.project_id, &input.directory, input.force, store, bus).await {
        Ok(()) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        Err(message) => worktree_error(message, None),
    }
}

/// Removal core shared by the HTTP route and the plugin host.
async fn remove_inner(
    project_id: &str,
    directory_input: &str,
    force: bool,
    store: &Store,
    bus: &EventBus,
) -> Result<(), String> {
    let Some(project_row) = store.project_row(project_id).await.map_err(|e| e.to_string())? else {
        return Err(format!("Project not found: {project_id}"));
    };
    let Some(directory) = canonical_dir(directory_input).await else {
        return Err(format!("Invalid worktree directory: {directory_input}"));
    };
    let Some(stored) = store.worktree_find(project_id, &directory).await.map_err(|e| e.to_string())? else {
        return Err(format!("Invalid worktree directory: {directory}"));
    };
    let strategy = stored.strategy.clone().unwrap_or_default();
    if strategy.is_empty() {
        return Err(format!("Invalid worktree directory: {directory}"));
    }
    if strategy != "git" {
        return Err(format!("Worktree strategy unavailable: {strategy}"));
    }
    let discard = |store: &Store, bus: &EventBus, project_id: String, directory: String| {
        let store = store.clone();
        let bus = bus.clone();
        async move {
            let _ = tokio::fs::remove_dir_all(&directory).await;
            if store.worktree_delete(&project_id, &directory).await.unwrap_or(false) {
                event_bus::publish_worktree_updated(&bus, &project_id);
            }
        }
    };
    let checkout_exists = tokio::fs::metadata(&project_row.canonical.0).await.map(|m| m.is_dir()).unwrap_or(false);
    if !checkout_exists {
        if !force {
            return Err(format!("Cannot check {directory} for changes because its repository is missing"));
        }
        discard(store, bus, project_id.to_owned(), directory.clone()).await;
        return Ok(());
    }
    let Some(repository) = git_repository(&directory).await else {
        if !force {
            return Err(format!("Cannot check {directory} for changes because its repository is missing"));
        }
        discard(store, bus, project_id.to_owned(), directory.clone()).await;
        return Ok(());
    };
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&directory);
    let (ok, _stdout, stderr) = git_output(&repository, &args).await.unwrap_or((false, String::new(), String::new()));
    if !ok {
        let dirty = stderr.contains("contains modified or untracked files") || stderr.contains("is dirty");
        if dirty && !force {
            return Err(format!(
                "Worktree strategy git failed to remove: {directory} contains modified or untracked files"
            ));
        }
        return Err(format!("Worktree strategy git failed to remove: {}", stderr.trim()));
    }
    if store.worktree_delete(project_id, &directory).await.map_err(|e| e.to_string())? {
        event_bus::publish_worktree_updated(bus, project_id);
    }
    Ok(())
}

/// `POST /api/worktree/refresh`: discover via git and reconcile the inventory.
pub(super) async fn refresh(body: Incoming, store: &Store, bus: &EventBus) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        #[serde(rename = "projectID")]
        project_id: String,
    }
    let input: Input = match decode(body).await {
        Ok(input) => input,
        Err(reason) => {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: reason,
                    kind: Some("Payload".into()),
                    field: None,
                },
            );
        }
    };
    match refresh_inner(&input.project_id, store, bus).await {
        Ok(()) => Ok((StatusCode::NO_CONTENT, Bytes::new())),
        Err(message) => worktree_error(message, None),
    }
}

/// Refresh core shared by the HTTP route and the plugin host.
async fn refresh_inner(project_id: &str, store: &Store, bus: &EventBus) -> Result<(), String> {
    let Some(project_row) = store.project_row(project_id).await.map_err(|e| e.to_string())? else {
        return Err(format!("Project not found: {project_id}"));
    };
    let stored = store.worktree_list(project_id).await.map_err(|e| e.to_string())?;
    let checkout = project_row.canonical.0.clone();
    let have_checkout = tokio::fs::metadata(&checkout).await.map(|m| m.is_dir()).unwrap_or(false);
    // Discovery roots: the checkout plus unowned saved rows that still exist.
    let mut roots: Vec<String> = Vec::new();
    if have_checkout {
        roots.push(checkout.clone());
    }
    for row in &stored {
        if row.strategy.is_none() && tokio::fs::metadata(&row.directory.0).await.map(|m| m.is_dir()).unwrap_or(false) {
            roots.push(row.directory.0.clone());
        }
    }
    let mut discovered: Vec<(String, Option<String>)> = Vec::new();
    for root_dir in &roots {
        let Some(repository) = git_repository(root_dir).await else { continue };
        let Some((true, stdout, _)) = git_output(&repository, &["worktree", "list", "--porcelain"]).await else {
            continue;
        };
        for (index, line) in stdout.lines().filter(|line| line.starts_with("worktree ")).enumerate() {
            let raw = line["worktree ".len()..].trim();
            let resolved =
                if std::path::Path::new(raw).is_absolute() { raw.to_owned() } else { format!("{}/{raw}", repository) };
            let Some(directory) = canonical_dir(&resolved).await else { continue };
            let strategy = if index == 0 { None } else { Some("git".to_owned()) };
            if !discovered.iter().any(|(d, _)| d == &directory) {
                discovered.push((directory, strategy));
            }
        }
    }
    let mut changed = false;
    for (directory, strategy) in &discovered {
        if store.worktree_record(project_id, directory, strategy.as_deref(), false).await.map_err(|e| e.to_string())? {
            changed = true;
        }
    }
    for row in &stored {
        if !tokio::fs::metadata(&row.directory.0).await.map(|m| m.is_dir()).unwrap_or(false)
            && store.worktree_delete(project_id, &row.directory.0).await.map_err(|e| e.to_string())?
        {
            changed = true;
        }
    }
    if changed {
        event_bus::publish_worktree_updated(bus, project_id);
    }
    Ok(())
}

/// Removal core for the plugin host (`worktree.remove`, git strategy).
pub(super) async fn remove_for_host(
    store: &Store,
    bus: &EventBus,
    project_id: &str,
    directory: &str,
    force: bool,
) -> Result<(), String> {
    remove_inner(project_id, directory, force, store, bus).await
}

/// Refresh core for the plugin host (`worktree.refresh`).
pub(super) async fn refresh_for_host(store: &Store, bus: &EventBus, project_id: &str) -> Result<(), String> {
    refresh_inner(project_id, store, bus).await
}

/// Saved inventory rows for a project (plugin host `worktree.list`
/// without discovery, like the HTTP list route).
pub(super) async fn list_for_project(
    store: &Store,
    project_id: &str,
) -> Result<Vec<opencode_api_types::WorktreeDirectory>, String> {
    store.worktree_list(project_id).await.map_err(|e| e.to_string())
}
