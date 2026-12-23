//! Location-scoped shell command registry (`server.shell`): spawn one
//! non-interactive command per create, capture combined stdout/stderr to a
//! file under the server temp dir, and page it via `output`. Processes are
//! retained in memory (running + exited until removed or evicted by count),
//! mirroring the observable TS `Shell` service without its daemon/pty pool.

use std::collections::HashMap;
use std::sync::Arc;

use hyper::StatusCode;
use hyper::body::Bytes;
use opencode_api_types::{
    FileDiffInfoStatus, InvalidRequestError, LocationPublicRef, ServiceUnavailableError, SessionMessageShellOutput,
    SessionMessageShellStatus, ShellCreateOutput, ShellGetOutput, ShellID, ShellInfo, ShellInfoTime, ShellListOutput,
    ShellNotFoundError, ShellOutputOutput, TaggedError,
};
use opencode_util::error;
use opencode_util::time::now_ms;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::event_bus::EventBus;
use super::{json, location};

#[derive(Clone)]
struct Run {
    info: ShellInfo,
    child: Arc<Mutex<Option<tokio::process::Child>>>,
}

static REGISTRY: std::sync::OnceLock<Mutex<HashMap<String, Run>>> = std::sync::OnceLock::new();

fn registry() -> &'static Mutex<HashMap<String, Run>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

const MAX_RETAINED: usize = 100;

fn shell_binary() -> String {
    #[cfg(unix)]
    {
        "sh".to_owned()
    }
    #[cfg(not(unix))]
    {
        "cmd".to_owned()
    }
}

fn new_id() -> String {
    format!("sh_{}", opencode_api::id::ascending())
}

#[derive(Deserialize)]
struct CreateInput {
    command: String,
    #[serde(default, deserialize_with = "present")]
    cwd: Option<String>,
    #[serde(default, deserialize_with = "present")]
    timeout: Option<i64>,
    #[serde(default, deserialize_with = "present")]
    metadata: Option<indexmap::IndexMap<String, serde_json::Value>>,
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(decoder: D) -> Result<Option<T>, D::Error> {
    T::deserialize(decoder).map(Some)
}

async fn decode_create(body: hyper::body::Incoming) -> Result<CreateInput, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn unavailable(message: String) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::SERVICE_UNAVAILABLE,
        ServiceUnavailableError { tag: ServiceUnavailableError::TAG.into(), message, service: Some("shell".into()) },
    )
}

fn not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        ShellNotFoundError {
            tag: ShellNotFoundError::TAG.into(),
            id: id.to_owned(),
            message: format!("Shell command not found: {id}"),
        },
    )
}

/// Fire the plugins' `shell` `create.before` hooks (TS
/// `hooks.trigger("shell", "create.before", invocation)`): each loaded
/// plugin subscribed via `ctx.shell.hook` may mutate
/// `command`/`cwd`/`timeout`/`shell`/`env` in order. Returns the mutated
/// invocation. Plugins for the location root of `cwd`'s session are
/// resolved by the caller through `root`; here we need the root.
pub(super) async fn fire_create_before(root: &str, invocation: &mut serde_json::Value) -> Result<(), String> {
    for plugin in super::plugin::loaded_locals(root).await {
        if plugin.shell_hooks.iter().any(|h| h == "create.before") {
            *invocation = plugin.call_shell_hook("create.before", invocation.clone()).await?;
        }
    }
    Ok(())
}

/// Spawn helper shared by the HTTP registry and the preview `shell` tool:
/// creates the capture file, spawns, registers, publishes `shell.created`,
/// and watches to settlement. Returns the running info.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_registered(
    root: &str,
    command: &str,
    cwd: &str,
    timeout_ms: i64,
    metadata: indexmap::IndexMap<String, serde_json::Value>,
    bus: &EventBus,
) -> Result<ShellInfo, String> {
    // TS `Shell.create`: build the invocation, fire `create.before` hooks,
    // then spawn with the mutated command/cwd/shell/env/timeout.
    let mut invocation = serde_json::json!({
        "command": command,
        "cwd": cwd,
        "timeout": timeout_ms,
        "shell": shell_binary(),
        "env": super::runner::active_env_pub(),
    });
    fire_create_before(root, &mut invocation).await?;
    let command = invocation.get("command").and_then(serde_json::Value::as_str).unwrap_or(command).to_owned();
    let cwd = invocation.get("cwd").and_then(serde_json::Value::as_str).unwrap_or(cwd).to_owned();
    let timeout_ms = invocation.get("timeout").and_then(serde_json::Value::as_i64).unwrap_or(timeout_ms);
    let shell_name = invocation.get("shell").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let env_map: std::collections::HashMap<String, String> = invocation
        .get("env")
        .and_then(|v| v.as_object())
        .map(|obj| obj.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect())
        .unwrap_or_default();
    let id = new_id();
    let tmp = opencode_local::paths::temp().join("opencode").join("shell");
    tokio::fs::create_dir_all(&tmp)
        .await
        .map_err(|error| format!("Failed to create shell output directory: {error}"))?;
    let file = tmp.join(format!("{id}.out"));
    let started = now_ms() as f64;
    let capture =
        std::fs::File::create(&file).map_err(|error| format!("Failed to create shell capture file: {error}"))?;
    let capture_err = capture.try_clone().map_err(|error| format!("Failed to clone shell capture file: {error}"))?;
    let mut cmd = shell_command_with(&shell_name);
    for (key, value) in &env_map {
        cmd.env(key, value);
    }
    cmd.current_dir(&cwd)
        .arg(&command)
        .stdout(std::process::Stdio::from(capture))
        .stderr(std::process::Stdio::from(capture_err));
    let child = cmd.spawn().map_err(|error| format!("Failed to start shell command: {error}"))?;
    let pid = child.id().map(|id| id as i64);
    let info = ShellInfo {
        id: ShellID(id.clone()),
        status: SessionMessageShellStatus::Running,
        command: command.clone(),
        cwd: cwd.clone(),
        shell: if shell_name.is_empty() { shell_binary() } else { shell_name },
        file: file.to_string_lossy().into_owned(),
        pid,
        exit: None,
        signal: None,
        metadata,
        time: ShellInfoTime { started, completed: None },
    };
    let run = Run { info: info.clone(), child: Arc::new(Mutex::new(Some(child))) };
    {
        let mut runs = registry().lock().await;
        runs.insert(id.clone(), run.clone());
        evict(&mut runs);
    }
    super::event_bus::publish_shell_created(bus, &info);
    tokio::spawn(watch_run(run, timeout_ms, bus.clone()));
    Ok(info)
}

/// Current info snapshot of a registered run, if still retained.
pub(super) async fn registered_info(id: &str) -> Option<ShellInfo> {
    registry().lock().await.get(id).map(|run| run.info.clone())
}

/// Captured output text of a registered run (empty when unavailable).
pub(super) async fn captured_output(id: &str) -> String {
    let file = {
        let runs = registry().lock().await;
        runs.get(id).map(|run| run.info.file.clone())
    };
    match file {
        Some(path) => tokio::fs::read_to_string(path).await.unwrap_or_default(),
        None => String::new(),
    }
}

/// `POST /api/shell`: spawn one command in the location (or payload cwd).
pub(super) async fn create(
    query: Option<&str>,
    directory_header: Option<&str>,
    body: hyper::body::Incoming,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let input = match decode_create(body).await {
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
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("shell create", location_ref, error);
    }
    let cwd = match &input.cwd {
        Some(value) if !value.is_empty() => {
            let (_, resolved) = match location::from_directory(Some(value)) {
                Ok(value) => value,
                Err(error) => return unavailable(format!("{error}")),
            };
            resolved
        }
        _ => root.clone(),
    };
    if tokio::fs::metadata(&cwd).await.map(|m| !m.is_dir()).unwrap_or(true) {
        return unavailable(format!("Working directory not found: {cwd}"));
    }
    let id = new_id();
    let tmp = opencode_local::paths::temp().join("opencode").join("shell");
    if let Err(error) = tokio::fs::create_dir_all(&tmp).await {
        return unavailable(format!("Failed to create shell output directory: {error}"));
    }
    let file = tmp.join(format!("{id}.out"));
    let started = now_ms() as f64;
    let capture = match std::fs::File::create(&file) {
        Ok(file) => file,
        Err(error) => return unavailable(format!("Failed to create shell capture file: {error}")),
    };
    let capture_err = match capture.try_clone() {
        Ok(file) => file,
        Err(error) => return unavailable(format!("Failed to clone shell capture file: {error}")),
    };
    let mut cmd = shell_command();
    cmd.current_dir(&cwd)
        .arg(&input.command)
        .stdout(std::process::Stdio::from(capture))
        .stderr(std::process::Stdio::from(capture_err));
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => return unavailable(format!("Failed to start shell command: {error}")),
    };
    let pid = child.id().map(|id| id as i64);
    let info = ShellInfo {
        id: ShellID(id.clone()),
        status: SessionMessageShellStatus::Running,
        command: input.command.clone(),
        cwd: cwd.clone(),
        shell: shell_binary(),
        file: file.to_string_lossy().into_owned(),
        pid,
        exit: None,
        signal: None,
        metadata: input.metadata.clone().unwrap_or_default(),
        time: ShellInfoTime { started, completed: None },
    };
    let run = Run { info: info.clone(), child: Arc::new(Mutex::new(Some(child))) };
    {
        let mut runs = registry().lock().await;
        runs.insert(id.clone(), run.clone());
        evict(&mut runs);
    }
    super::event_bus::publish_shell_created(bus, &info);
    tokio::spawn(watch_run(run, input.timeout.unwrap_or(0), bus.clone()));
    json(StatusCode::OK, ShellCreateOutput { location: location_ref, data: info })
}

/// Spawn the resolved shell binary with its `-c`/`/C` flag (TS
/// `ShellSelect.args`): an empty or panel-default shell keeps the
/// platform default; an explicit shell (e.g. `bash`) is used verbatim.
fn shell_command_with(binary: &str) -> tokio::process::Command {
    let binary = if binary.is_empty() { shell_binary() } else { binary.to_owned() };
    #[cfg(unix)]
    {
        let mut cmd = tokio::process::Command::new(&binary);
        cmd.arg("-c");
        cmd
    }
    #[cfg(not(unix))]
    {
        let mut cmd = tokio::process::Command::new(&binary);
        cmd.arg("/C");
        cmd
    }
}

fn shell_command() -> tokio::process::Command {
    #[cfg(unix)]
    {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c");
        cmd
    }
    #[cfg(not(unix))]
    {
        let mut cmd = tokio::process::Command::new("cmd");
        cmd.arg("/C");
        cmd
    }
}

fn evict(runs: &mut HashMap<String, Run>) {
    if runs.len() <= MAX_RETAINED {
        return;
    }
    let mut exited: Vec<(f64, String)> = runs
        .iter()
        .filter(|(_, run)| run.info.status != SessionMessageShellStatus::Running)
        .map(|(id, run)| (run.info.time.completed.unwrap_or(run.info.time.started), id.clone()))
        .collect();
    exited.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, id) in exited {
        if runs.len() <= MAX_RETAINED {
            break;
        }
        runs.remove(&id);
    }
}

async fn watch_run(run: Run, timeout_ms: i64, bus: EventBus) {
    let child_arc = run.child.clone();
    // `wait` runs under the child lock; the timeout branch kills via the same
    // lock after the deadline, so this future only resolves on real exit.
    let wait = async {
        let mut guard = child_arc.lock().await;
        match guard.as_mut() {
            Some(child) => child.wait().await,
            None => Err(std::io::Error::other("shell child already taken")),
        }
    };
    let (status, completed, timed_out) = if timeout_ms > 0 {
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms as u64), wait).await {
            Ok(Ok(status)) => (Some(status), now_ms() as f64, false),
            Ok(Err(_)) => (None, now_ms() as f64, false),
            Err(_) => {
                // Kill on timeout like TS stop("timeout").
                if let Some(child) = child_arc.lock().await.as_mut() {
                    let _ = child.kill().await;
                }
                (None, now_ms() as f64, true)
            }
        }
    } else {
        match wait.await {
            Ok(status) => (Some(status), now_ms() as f64, false),
            Err(_) => (None, now_ms() as f64, false),
        }
    };
    let mut info = run.info.clone();
    info.time.completed = Some(completed);
    if timed_out {
        info.status = SessionMessageShellStatus::Timeout;
    } else if let Some(status) = status {
        info.status = SessionMessageShellStatus::Exited;
        info.exit = status.code().map(|code| code as f64);
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(signal) = status.signal() {
                info.signal = Some(format!("SIG{signal}"));
            }
        }
    } else {
        info.status = SessionMessageShellStatus::Killed;
    }
    {
        let mut runs = registry().lock().await;
        if let Some(stored) = runs.get_mut(&info.id.0) {
            stored.info = info.clone();
        }
    }
    super::event_bus::publish_shell_exited(&bus, &info);
}

/// `GET /api/shell`: running commands for the location.
pub(super) async fn list(
    query: Option<&str>,
    directory_header: Option<&str>,
    _store: &super::session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("shell list", location_ref, error);
    }
    let runs = registry().lock().await;
    let data: Vec<ShellInfo> = runs
        .values()
        .filter(|run| run.info.status == SessionMessageShellStatus::Running && run.info.cwd == root)
        .map(|run| run.info.clone())
        .collect();
    json(StatusCode::OK, ShellListOutput { location: location_ref, data })
}

/// `GET /api/shell/:id`
pub(super) async fn get(
    id: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("shell get", location_ref, error);
    }
    let runs = registry().lock().await;
    match runs.get(id) {
        Some(run) => json(StatusCode::OK, ShellGetOutput { location: location_ref, data: run.info.clone() }),
        None => not_found(id),
    }
}

/// `GET /api/shell/:id/output`: page captured bytes by cursor.
pub(super) async fn output(
    id: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get_param = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let cursor = match get_param("cursor") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value >= 0 => value as usize,
            _ => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a non-negative integer\n  at [\"cursor\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
        },
        None => 0,
    };
    let limit = match get_param("limit") {
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value >= 0 => value as usize,
            _ => {
                return json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: "Expected a non-negative integer\n  at [\"limit\"]".into(),
                        kind: Some("Query".into()),
                        field: None,
                    },
                );
            }
        },
        None => 65536,
    };
    let (location_ref, _root) = location::requested(query, directory_header)?;
    let (file, _status) = {
        let runs = registry().lock().await;
        match runs.get(id) {
            Some(run) => (run.info.file.clone(), run.info.status.clone()),
            None => return not_found(id),
        }
    };
    let bytes = tokio::fs::read(&file).await.unwrap_or_default();
    let size = bytes.len() as i64;
    let start = cursor.min(bytes.len());
    let end = (start + limit).min(bytes.len());
    // Avoid splitting a UTF-8 character at the edges (TS holds straddling bytes).
    let mut from = start;
    while from > 0 && from < bytes.len() && (bytes[from] & 0xC0) == 0x80 {
        from -= 1;
    }
    let mut to = end;
    if to > from && to < bytes.len() && (bytes[to] & 0xC0) == 0x80 {
        // back off to the char start
        let mut probe = to;
        while probe > from && (bytes[probe] & 0xC0) == 0x80 {
            probe -= 1;
        }
        to = probe;
    }
    let text = String::from_utf8_lossy(&bytes[from..to]).into_owned();
    let next_cursor = (from + text.len()) as i64;
    json(
        StatusCode::OK,
        ShellOutputOutput {
            location: location_ref,
            data: SessionMessageShellOutput { output: text, cursor: next_cursor, size, truncated: false },
        },
    )
}

/// `DELETE /api/shell/:id`: terminate (if running) and remove; unknown ids are 204.
pub(super) async fn remove(
    id: &str,
    query: Option<&str>,
    directory_header: Option<&str>,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory_header)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("shell remove", location_ref, error);
    }
    let run = {
        let mut runs = registry().lock().await;
        runs.remove(id)
    };
    if let Some(run) = run {
        if run.info.status == SessionMessageShellStatus::Running
            && let Some(child) = run.child.lock().await.as_mut()
        {
            let _ = child.kill().await;
        }
        let _ = tokio::fs::remove_file(&run.info.file).await;
        super::event_bus::publish_shell_deleted(bus, id);
    }
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

// Keep types referenced for the generated wrappers.
#[allow(dead_code)]
fn _types(_: FileDiffInfoStatus, _: LocationPublicRef) {}
