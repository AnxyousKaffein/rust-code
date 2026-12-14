//! PTY sessions (`Pty` service subset): process-local registry with real
//! child processes spawned via the user's shell. `create` starts the command
//! (default: the configured shell), output is captured to a file, and
//! get/list/update/remove plus connect-token follow TS shapes. Persistent
//! PTYs share the same registry (no terminals exist until created).

use std::collections::HashMap;
use std::sync::Arc;

use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use indexmap::IndexMap;
use opencode_api_types::{
    ForbiddenError, Pty, PtyCreateInput, PtyID, PtyNotFoundError, PtyStatus, PtyTicketConnectToken, TaggedError,
};
use opencode_util::error;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::event_bus::EventBus;
use super::session_store::Store;
use super::{json, location};

#[derive(Clone)]
pub(super) struct Session {
    info: Pty,
    child: Arc<Mutex<Option<tokio::process::Child>>>,
    stdin: Arc<Mutex<Option<tokio::process::ChildStdin>>>,
    #[allow(dead_code)]
    capture: std::path::PathBuf,
    size: Option<(i64, i64)>,
    /// Owning session for persistent PTYs (`PersistentPty.Info.sessionID`).
    pub(super) session_id: Option<String>,
    pub(super) user_title: Option<String>,
    /// Attach generation counter (`PersistentPty` attach generations):
    /// increments on every attach, controller or observer.
    generation: i64,
}

static PTYS: std::sync::OnceLock<Mutex<IndexMap<String, Session>>> = std::sync::OnceLock::new();

fn ptys() -> &'static Mutex<IndexMap<String, Session>> {
    PTYS.get_or_init(|| Mutex::new(IndexMap::new()))
}

/// The session's current terminal (`PersistentPty.current`): set when a
/// resize/control/input command or a controller attach lands, cleared when
/// that terminal is removed. `terminal/read` answers null without one.
static CURRENT: std::sync::OnceLock<Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();

fn current_terminal() -> &'static Mutex<HashMap<String, String>> {
    CURRENT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mark_current(session_id: &str, pty_id: &str) {
    if let Ok(mut map) = current_terminal().try_lock() {
        map.insert(session_id.to_owned(), pty_id.to_owned());
    }
}

/// Foreground process name under the terminal's process (`/proc` on Linux):
/// walk descendants to the deepest running leaf (the shell's current job,
/// e.g. `sleep` under `sh`), like the daemon's `foreground_process`.
fn foreground_process(entry: &Session) -> Option<String> {
    let pid = entry.info.pid;
    if pid <= 0 {
        return None;
    }
    fn comm(pid: i64) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
    }
    fn children_of(pid: i64) -> Vec<i64> {
        let mut children = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else { return children };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(child_pid) = name.parse::<i64>() else { continue };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{child_pid}/stat")) else { continue };
            let Some(rest) = stat.rsplit(')').next() else { continue };
            let mut fields = rest.split_whitespace();
            let _state = fields.next();
            if fields.next().and_then(|ppid| ppid.parse::<i64>().ok()) == Some(pid) {
                children.push(child_pid);
            }
        }
        children
    }
    let mut current = pid;
    loop {
        let mut descended = false;
        for child in children_of(current) {
            if std::path::Path::new(&format!("/proc/{child}")).exists() {
                current = child;
                descended = true;
                break;
            }
        }
        if !descended {
            break;
        }
    }
    comm(current)
}

fn not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        PtyNotFoundError {
            tag: PtyNotFoundError::TAG.into(),
            pty_id: id.to_owned(),
            message: format!("PTY session not found: {id}"),
        },
    )
}

fn forbidden(message: &str) -> error::Result<(StatusCode, Bytes)> {
    json(StatusCode::FORBIDDEN, ForbiddenError { tag: ForbiddenError::TAG.into(), message: message.to_owned() })
}

async fn located(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<Result<(opencode_api_types::LocationPublicRef, String), (StatusCode, Bytes)>> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return Ok(Err(location::lookup_error("pty lookup", location_ref, error)?));
    }
    let _ = super::startup::resolve_and_persist_best_effort(store, &root).await;
    Ok(Ok((location_ref, root)))
}

fn capture_path(id: &str) -> std::path::PathBuf {
    opencode_local::paths::temp().join("opencode").join("pty").join(format!("{id}.log"))
}

async fn refresh_status(entry: &mut Session) {
    if entry.info.status == PtyStatus::Exited {
        return;
    }
    let mut guard = entry.child.lock().await;
    if let Some(child) = guard.as_mut()
        && let Ok(Some(status)) = child.try_wait()
    {
        entry.info.status = PtyStatus::Exited;
        entry.info.exit_code = status.code().map(|code| code.max(0) as i64);
    }
}

/// `GET /api/pty`
pub(super) async fn list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let mut map = ptys().lock().await;
            let mut data = Vec::new();
            for entry in map.values_mut() {
                refresh_status(entry).await;
                data.push(entry.info.clone());
            }
            json(StatusCode::OK, opencode_api_types::PtyListOutput { location: location_ref, data })
        }
        Err(reply) => Ok(reply),
    }
}

/// Spawn one PTY child with captured output; returns the registry entry and public info.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_entry(
    id: &str,
    command: Option<String>,
    args: &[String],
    cwd: &str,
    env: IndexMap<String, String>,
    title: String,
    session_id: Option<String>,
    user_title: Option<String>,
    size: Option<(i64, i64)>,
) -> error::Result<Result<(Session, Pty), (StatusCode, Bytes)>> {
    let capture = capture_path(id);
    if let Some(parent) = capture.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let capture_file = match std::fs::OpenOptions::new().create(true).append(true).open(&capture) {
        Ok(file) => file,
        Err(error) => {
            let reply = json(
                StatusCode::SERVICE_UNAVAILABLE,
                opencode_api_types::ServiceUnavailableError {
                    tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                    message: error.to_string(),
                    service: Some("pty".into()),
                },
            )?;
            return Ok(Err(reply));
        }
    };
    let mut process = match &command {
        Some(cmd) => {
            let mut spawned = tokio::process::Command::new(cmd);
            spawned.args(args);
            spawned
        }
        None => tokio::process::Command::new("sh"),
    };
    process.kill_on_drop(true);
    process
        .current_dir(cwd)
        .env("TERM", "xterm-256color")
        .env("OPENCODE_TERMINAL", "1")
        .envs(env)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::from(match capture_file.try_clone() {
            Ok(file) => file,
            Err(error) => {
                let reply = json(
                    StatusCode::SERVICE_UNAVAILABLE,
                    opencode_api_types::ServiceUnavailableError {
                        tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                        message: error.to_string(),
                        service: Some("pty".into()),
                    },
                )?;
                return Ok(Err(reply));
            }
        }))
        .stderr(std::process::Stdio::from(capture_file));
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            let reply = json(
                StatusCode::SERVICE_UNAVAILABLE,
                opencode_api_types::ServiceUnavailableError {
                    tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                    message: error.to_string(),
                    service: Some("pty".into()),
                },
            )?;
            return Ok(Err(reply));
        }
    };
    let pid = child.id().unwrap_or(0) as i64;
    let stdin = child.stdin.take();
    let info = Pty {
        id: PtyID::from(id.to_owned()),
        title,
        command: command.unwrap_or_else(|| "sh".into()),
        args: args.to_vec(),
        cwd: cwd.to_owned(),
        status: PtyStatus::Running,
        pid,
        exit_code: None,
    };
    let entry = Session {
        info: info.clone(),
        child: Arc::new(Mutex::new(Some(child))),
        stdin: Arc::new(Mutex::new(stdin)),
        capture,
        size,
        session_id,
        user_title,
        generation: 0,
    };
    Ok(Ok((entry, info)))
}

/// `POST /api/pty`
pub(super) async fn create(
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    #[derive(Deserialize, Default)]
    struct CreateBody {
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        args: Option<Vec<String>>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        env: Option<IndexMap<String, String>>,
    }
    let decoded: CreateBody = if bytes.is_empty() {
        CreateBody::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(error) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidRequestError {
                        tag: opencode_api_types::InvalidRequestError::TAG.into(),
                        message: error.to_string(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            }
        }
    };
    let input = PtyCreateInput {
        location: None,
        command: decoded.command,
        args: decoded.args,
        cwd: decoded.cwd,
        title: decoded.title,
        env: decoded.env,
    };
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            let cwd = input.cwd.clone().filter(|value| !value.is_empty()).unwrap_or_else(|| root.clone());
            let command = input.command.clone().filter(|value| !value.is_empty());
            let args = input.args.clone().unwrap_or_default();
            let title = input.title.clone().unwrap_or_else(|| command.clone().unwrap_or_else(|| "shell".into()));
            let id = format!("pty_{}", opencode_api::id::ascending());
            let (entry, info) = match spawn_entry(
                &id,
                command.clone(),
                &args,
                &cwd,
                input.env.clone().unwrap_or_default(),
                title.clone(),
                None,
                None,
                None,
            )
            .await?
            {
                Ok(pair) => pair,
                Err(reply) => return Ok(reply),
            };
            ptys().lock().await.insert(id.clone(), entry);
            super::event_bus::publish_pty_created(bus, &info);
            json(StatusCode::OK, opencode_api_types::PtyCreateOutput { location: location_ref, data: info })
        }
        Err(reply) => Ok(reply),
    }
}

/// `GET /api/pty/:ptyID`
pub(super) async fn get(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let mut map = ptys().lock().await;
            match map.get_mut(id) {
                Some(entry) => {
                    refresh_status(entry).await;
                    json(
                        StatusCode::OK,
                        opencode_api_types::PtyGetOutput { location: location_ref, data: entry.info.clone() },
                    )
                }
                None => not_found(id),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// `PUT /api/pty/:ptyID`
pub(super) async fn update(
    id: &str,
    body: Incoming,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize)]
    struct Input {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        size: Option<opencode_api_types::PtyUpdateInputSize>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let input: Input = if bytes.is_empty() {
        Input { title: None, size: None }
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(error) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidRequestError {
                        tag: opencode_api_types::InvalidRequestError::TAG.into(),
                        message: error.to_string(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            }
        }
    };
    match located(query, directory, store).await? {
        Ok((location_ref, _)) => {
            let mut map = ptys().lock().await;
            match map.get_mut(id) {
                Some(entry) => {
                    if let Some(title) = &input.title {
                        entry.info.title = title.clone();
                    }
                    if let Some(size) = &input.size {
                        entry.size = Some((size.cols, size.rows));
                    }
                    refresh_status(entry).await;
                    let info = entry.info.clone();
                    super::event_bus::publish_pty_updated(bus, &info);
                    json(StatusCode::OK, opencode_api_types::PtyUpdateOutput { location: location_ref, data: info })
                }
                None => not_found(id),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// `DELETE /api/pty/:ptyID`
pub(super) async fn remove(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    match located(query, directory, store).await? {
        Ok(_) => {
            let entry = ptys().lock().await.shift_remove(id);
            match entry {
                Some(entry) => {
                    {
                        let mut guard = entry.child.lock().await;
                        if let Some(child) = guard.as_mut() {
                            let _ = child.kill().await;
                        }
                    }
                    super::event_bus::publish_pty_deleted(bus, id);
                    Ok((StatusCode::NO_CONTENT, Bytes::new()))
                }
                None => not_found(id),
            }
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/pty/:ptyID/connect-token`
pub(super) async fn connect_token(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    headers: &hyper::HeaderMap,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let header_ok =
        headers.get("x-opencode-ticket").and_then(|value| value.to_str().ok()).is_some_and(|value| value == "1");
    if !header_ok {
        return forbidden("Invalid PTY connect token request");
    }
    match located(query, directory, store).await? {
        Ok((location_ref, root)) => {
            if !ptys().lock().await.contains_key(id) {
                return not_found(id);
            }
            let (ticket, expires_in) = super::tickets::issue(&format!("pty:{id}"), Some(&root));
            json(
                StatusCode::OK,
                opencode_api_types::PtyConnectTokenOutput {
                    location: location_ref,
                    data: PtyTicketConnectToken { ticket, expires_in },
                },
            )
        }
        Err(reply) => Ok(reply),
    }
}

/// `POST /api/experimental/persistent-pty/shutdown`: no-op (204).
pub(super) fn persistent_shutdown() -> (StatusCode, Bytes) {
    (StatusCode::NO_CONTENT, Bytes::new())
}

/// `POST /api/experimental/persistent-pty/handoff`: no peer instance.
pub(super) fn persistent_handoff() -> error::Result<(StatusCode, Bytes)> {
    json(StatusCode::OK, serde_json::json!({ "handoff": serde_json::Value::Null }))
}

/// Write input to a PTY session's stdin (`Pty.write`/`Attachment.write`).
pub(super) async fn write_input(id: &str, data: &str) -> bool {
    let stdin = {
        let map = ptys().lock().await;
        match map.get(id) {
            Some(entry) if entry.info.status == PtyStatus::Running => entry.stdin.clone(),
            _ => return false,
        }
    };
    use tokio::io::AsyncWriteExt as _;
    let mut guard = stdin.lock().await;
    if let Some(stdin) = guard.as_mut() { stdin.write_all(data.as_bytes()).await.is_ok() } else { false }
}

/// Replay output from `cursor` (TS `Pty.attach`): returns (replay, absolute cursor).
pub(super) async fn attach_replay(id: &str, cursor: Option<i64>) -> Option<(String, i64)> {
    let entry = ptys().lock().await.get(id)?.clone();
    if entry.info.status == PtyStatus::Exited {
        return None;
    }
    let data = tokio::fs::read_to_string(&entry.capture).await.unwrap_or_default();
    let end = data.len() as i64;
    let from = match cursor {
        Some(-1) => end,
        Some(value) if value >= 0 => value.min(end),
        _ => 0,
    };
    Some((data[from as usize..].to_owned(), end))
}

pub(super) async fn exists(id: &str) -> bool {
    ptys().lock().await.contains_key(id)
}

/// Fresh output since a PTY-stream offset (live tailing for persistent
/// attach): CR-normalized bytes plus the new end offset. `None` when exited.
pub(super) async fn attach_fresh_pty(id: &str, sent: i64) -> Option<(Vec<u8>, i64)> {
    let entry = ptys().lock().await.get(id)?.clone();
    if entry.info.status == PtyStatus::Exited {
        return None;
    }
    let raw = tokio::fs::read_to_string(&entry.capture).await.unwrap_or_default();
    let normalized = pty_normalize(&raw);
    let end = normalized.len() as i64;
    let from = sent.min(end).max(0) as usize;
    Some((normalized[from..].to_vec(), end))
}

/// One persistent-PTY attach (`PersistentPty.attach`): bumps the generation,
/// returns the public info plus the replay slice from `cursor`, and marks the
/// terminal current for its session when attached as controller.
pub(super) async fn attach_persistent(
    id: &str,
    cursor: i64,
    controller: bool,
) -> Option<(opencode_api_types::PersistentPtyInfo, i64, Vec<u8>, i64, i64, i64, i64, bool)> {
    let (info, generation, raw, available, session_id) = {
        let mut map = ptys().lock().await;
        let entry = map.get_mut(id)?;
        refresh_status(entry).await;
        if entry.info.status == PtyStatus::Exited {
            return None;
        }
        entry.generation += 1;
        let raw = tokio::fs::read_to_string(&entry.capture).await.unwrap_or_default();
        let available = raw.len() as i64;
        (persistent_info(entry, pty_byte_len(&raw)), entry.generation, raw, available, entry.session_id.clone())
    };
    if controller && let Some(session_id) = &session_id {
        mark_current(session_id, id);
    }
    // Offsets are PTY-stream bytes: `available` is the retained head (0 until
    // trimming, which the preview never does) and the replay/end carry the
    // CR-normalized stream slice from the requested offset.
    let pty_raw = pty_normalize(&raw);
    let pty_end = pty_raw.len() as i64;
    let from = cursor.min(pty_end).max(0) as usize;
    let replay = pty_raw[from..].to_vec();
    Some((info, generation, replay, cursor, 0, pty_end, pty_end, false))
}

/// CR-normalized PTY form of captured pipe output (`\n` → `\r\n`).
fn pty_normalize(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes()
}

/// PTY-stream byte length of captured pipe output: a real PTY emits `\r\n`,
/// so each bare `\n` counts as two bytes (`output.tail` in TS).
fn pty_byte_len(text: &str) -> i64 {
    let bytes = text.as_bytes();
    let bare_newlines = bytes
        .iter()
        .enumerate()
        .filter(|(index, byte)| **byte == b'\n' && (*index == 0 || bytes[index - 1] != b'\r'))
        .count();
    text.len() as i64 + bare_newlines as i64
}

fn persistent_info(entry: &Session, output_len: i64) -> opencode_api_types::PersistentPtyInfo {
    let (cols, rows) = entry.size.unwrap_or((80, 24));
    opencode_api_types::PersistentPtyInfo {
        id: entry.info.id.clone(),
        title: entry.info.title.clone(),
        command: entry.info.command.clone(),
        args: entry.info.args.clone(),
        cwd: entry.info.cwd.clone(),
        status: entry.info.status.clone(),
        pid: entry.info.pid,
        exit_code: entry.info.exit_code,
        session_id: entry.session_id.clone().unwrap_or_default().into(),
        user_title: entry.user_title.clone(),
        foreground_process: foreground_process(entry),
        size: opencode_api_types::PersistentPtyInfoSize { cols, rows },
        // `head` is the retained-stream offset (0 until output is trimmed,
        // which the preview never does); `tail` is the total bytes produced.
        output: opencode_api_types::PersistentPtyInfoOutput { head: 0, tail: output_len },
    }
}

/// Rendered terminal state (`PersistentPty.snapshot`/`read` screen) from the
/// captured output: a `cols`×`rows` grid with wrapping, scrolling and the CSI
/// cursor/erase subset a shell emits. `text` joins screen rows with `\n`,
/// trims trailing blank rows/spaces, and never ends with a newline.
struct Screen {
    text: String,
    cursor_x: i64,
    cursor_y: i64,
    /// Styled runs per text line (without trailing blanks), for checkpoint
    /// re-serialization in the daemon's normalized SGR form.
    styled_lines: Vec<Vec<(String, CellAttrs)>>,
}

/// Per-cell SGR attributes tracked while rendering.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct CellAttrs {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    reverse: bool,
    strikethrough: bool,
    fg: Option<Color>,
    bg: Option<Color>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Color {
    Palette(u8),
    Rgb(u8, u8, u8),
}

impl CellAttrs {
    fn sgr(&self) -> String {
        let mut out = String::from("\x1b[0m");
        if self.bold {
            out.push_str("\x1b[1m");
        }
        if self.dim {
            out.push_str("\x1b[2m");
        }
        if self.italic {
            out.push_str("\x1b[3m");
        }
        if self.underline {
            out.push_str("\x1b[4m");
        }
        if self.blink {
            out.push_str("\x1b[5m");
        }
        if self.reverse {
            out.push_str("\x1b[7m");
        }
        if self.strikethrough {
            out.push_str("\x1b[9m");
        }
        match self.fg {
            Some(Color::Palette(code)) => out.push_str(&format!("\x1b[38;5;{code}m")),
            Some(Color::Rgb(r, g, b)) => out.push_str(&format!("\x1b[38;2;{r};{g};{b}m")),
            None => {}
        }
        match self.bg {
            Some(Color::Palette(code)) => out.push_str(&format!("\x1b[48;5;{code}m")),
            Some(Color::Rgb(r, g, b)) => out.push_str(&format!("\x1b[48;2;{r};{g};{b}m")),
            None => {}
        }
        out
    }

    fn apply(&mut self, params: &[i64]) {
        let mut index = 0;
        let get = |params: &[i64], index: usize| params.get(index).copied().unwrap_or(0);
        while index < params.len() {
            match get(params, index) {
                0 => *self = CellAttrs::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                5 | 6 => self.blink = true,
                7 => self.reverse = true,
                9 => self.strikethrough = true,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                23 => self.italic = false,
                24 => self.underline = false,
                25 => self.blink = false,
                27 => self.reverse = false,
                29 => self.strikethrough = false,
                30..=37 => self.fg = Some(Color::Palette((get(params, index) - 30) as u8)),
                38 | 48 => {
                    let foreground = get(params, index) == 38;
                    let mode = get(params, index + 1);
                    if mode == 5 {
                        let code = get(params, index + 2).clamp(0, 255) as u8;
                        if foreground {
                            self.fg = Some(Color::Palette(code));
                        } else {
                            self.bg = Some(Color::Palette(code));
                        }
                        index += 2;
                    } else if mode == 2 {
                        let color = Color::Rgb(
                            get(params, index + 2).clamp(0, 255) as u8,
                            get(params, index + 3).clamp(0, 255) as u8,
                            get(params, index + 4).clamp(0, 255) as u8,
                        );
                        if foreground {
                            self.fg = Some(color);
                        } else {
                            self.bg = Some(color);
                        }
                        index += 4;
                    }
                }
                39 => self.fg = None,
                40..=47 => self.bg = Some(Color::Palette((get(params, index) - 40) as u8)),
                49 => self.bg = None,
                90..=97 => self.fg = Some(Color::Palette((get(params, index) - 82) as u8)),
                100..=107 => self.bg = Some(Color::Palette((get(params, index) - 92) as u8)),
                _ => {}
            }
            index += 1;
        }
    }
}

fn render_screen(raw: &str, cols: i64, rows: i64) -> Screen {
    render_inner(raw, cols, rows, true)
}

fn render_visible(raw: &str, cols: i64, rows: i64) -> Screen {
    render_inner(raw, cols, rows, false)
}

fn render_inner(raw: &str, cols: i64, rows: i64, with_scrollback: bool) -> Screen {
    let cols = cols.max(1) as usize;
    let rows = rows.max(1) as usize;
    let blank = || vec![' '; cols];
    type Cell = (char, CellAttrs);
    let blank_row = || vec![(' ', CellAttrs::default()); cols];
    let mut grid: Vec<Vec<Cell>> = vec![blank_row(); rows];
    let mut scrollback: Vec<Vec<Cell>> = Vec::new();
    let mut saved_main: Option<(Vec<Vec<Cell>>, Vec<Vec<Cell>>, usize, usize)> = None;
    let mut attrs = CellAttrs::default();
    let mut x: usize = 0;
    let mut y: usize = 0;
    let mut chars = raw.chars().peekable();
    macro_rules! scroll_up {
        () => {{
            let top = grid.remove(0);
            if saved_main.is_none() {
                scrollback.push(top);
            }
            grid.push(blank_row());
        }};
    }
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => x = 0,
            '\n' => {
                // A PTY turns `\n` into `\r\n` on output; the capture here is a
                // pipe, so mirror that (the daemon's screen starts columns at 0).
                x = 0;
                if y + 1 >= rows {
                    scroll_up!();
                } else {
                    y += 1;
                }
            }
            '\u{8}' => x = x.saturating_sub(1),
            '\t' => {
                x = ((x / 8) + 1) * 8;
                if x >= cols {
                    x = cols - 1;
                }
            }
            '\u{7}' => {}
            '\u{1b}' => {
                match chars.next() {
                    Some('[') => {
                        let mut params = String::new();
                        let mut final_byte = '\0';
                        for next in chars.by_ref() {
                            if ('\u{40}'..='\u{7e}').contains(&next) {
                                final_byte = next;
                                break;
                            }
                            params.push(next);
                        }
                        let private_mode = params.starts_with('?');
                        let nums: Vec<i64> = params
                            .split(';')
                            .map(|part| part.trim_start_matches('?').parse::<i64>().unwrap_or(0))
                            .collect();
                        let arg = |index: usize, fallback: i64| {
                            nums.get(index).copied().filter(|value| *value > 0).unwrap_or(fallback)
                        };
                        match final_byte {
                            'm' if !private_mode => attrs.apply(&nums),
                            'h' | 'l' if private_mode => {
                                let enable = final_byte == 'h';
                                for mode in &nums {
                                    if *mode == 1049 || *mode == 47 {
                                        if enable && saved_main.is_none() {
                                            // Entering alternate keeps the cursor
                                            // position (1049 also saves/restores it);
                                            // only the buffer swaps.
                                            let saved_cursor = (x, y);
                                            saved_main = Some((
                                                std::mem::replace(&mut grid, vec![blank_row(); rows]),
                                                std::mem::take(&mut scrollback),
                                                saved_cursor.0,
                                                saved_cursor.1,
                                            ));
                                        } else if !enable && saved_main.is_some() {
                                            let (main_grid, main_scrollback, saved_x, saved_y) =
                                                saved_main.take().unwrap();
                                            grid = main_grid;
                                            scrollback = main_scrollback;
                                            x = saved_x.min(cols - 1);
                                            y = saved_y.min(rows - 1);
                                        }
                                    }
                                }
                            }
                            'A' => y = y.saturating_sub(arg(0, 1) as usize),
                            'B' => y = (y + arg(0, 1) as usize).min(rows - 1),
                            'C' => x = (x + arg(0, 1) as usize).min(cols - 1),
                            'D' => x = x.saturating_sub(arg(0, 1) as usize),
                            'G' => x = (arg(0, 1) as usize).saturating_sub(1).min(cols - 1),
                            'H' | 'f' => {
                                y = (arg(0, 1) as usize).saturating_sub(1).min(rows - 1);
                                x = (arg(1, 1) as usize).saturating_sub(1).min(cols - 1);
                            }
                            'd' => y = (arg(0, 1) as usize).saturating_sub(1).min(rows - 1),
                            'J' => {
                                let mode = nums.first().copied().unwrap_or(0);
                                if mode == 2 || mode == 3 {
                                    grid = vec![blank_row(); rows];
                                    if mode == 3 {
                                        scrollback.clear();
                                    }
                                } else if mode == 0 {
                                    for cell in grid[y].iter_mut().skip(x) {
                                        *cell = (' ', CellAttrs::default());
                                    }
                                    for row in grid.iter_mut().skip(y + 1) {
                                        row.fill((' ', CellAttrs::default()));
                                    }
                                }
                            }
                            'K' => {
                                let mode = nums.first().copied().unwrap_or(0);
                                match mode {
                                    1 => {
                                        for cell in grid[y].iter_mut().take(x + 1) {
                                            *cell = (' ', CellAttrs::default());
                                        }
                                    }
                                    2 => grid[y].fill((' ', CellAttrs::default())),
                                    _ => {
                                        for cell in grid[y].iter_mut().skip(x) {
                                            *cell = (' ', CellAttrs::default());
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(']') => {
                        // OSC: consume through BEL or ST.
                        let mut previous = '\0';
                        for next in chars.by_ref() {
                            if next == '\u{7}' || (previous == '\u{1b}' && next == '\\') {
                                break;
                            }
                            previous = next;
                        }
                    }
                    Some('(') | Some(')') | Some('*') | Some('+') => {
                        let _ = chars.next();
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            ch if ch.is_control() => {}
            ch => {
                grid[y][x] = (ch, attrs);
                x += 1;
                if x >= cols {
                    x = 0;
                    if y + 1 >= rows {
                        scroll_up!();
                    } else {
                        y += 1;
                    }
                }
            }
        }
    }
    let row_text = |row: &[Cell]| row.iter().map(|(ch, _)| *ch).collect::<String>().trim_end().to_owned();
    let mut lines: Vec<String> = Vec::new();
    if with_scrollback {
        lines.extend(scrollback.iter().map(|row| row_text(row)));
    }
    lines.extend(grid.iter().map(|row| row_text(row)));
    let last = lines.iter().rposition(|line| !line.is_empty()).map(|index| index + 1).unwrap_or(0);
    let styled_of = |rows: &[Vec<Cell>]| -> Vec<Vec<(String, CellAttrs)>> {
        rows.iter()
            .map(|row| {
                let end = row.iter().rposition(|(ch, _)| *ch != ' ').map(|index| index + 1).unwrap_or(0);
                let mut runs: Vec<(String, CellAttrs)> = Vec::new();
                for (ch, cell_attrs) in &row[..end] {
                    match runs.last_mut() {
                        Some((text, existing)) if *existing == *cell_attrs => text.push(*ch),
                        _ => runs.push((ch.to_string(), *cell_attrs)),
                    }
                }
                runs
            })
            .collect()
    };
    let mut styled_lines: Vec<Vec<(String, CellAttrs)>> = Vec::new();
    if with_scrollback {
        styled_lines.extend(styled_of(&scrollback));
    }
    styled_lines.extend(styled_of(&grid));
    styled_lines.truncate(last);
    let _ = blank;
    Screen { text: lines[..last].join("\n"), cursor_x: x as i64, cursor_y: y as i64, styled_lines }
}

/// `read_rows` screen text: every visible screen row joined, trailing blank
/// rows kept (TS `response.lines.join("\n")` over the live height).
fn render_read_text(raw: &str, cols: i64, rows: i64) -> String {
    let rows = rows.max(1) as usize;
    let screen = render_visible(raw, cols, rows as i64);
    if screen.text.is_empty() {
        return vec![String::new(); rows].join("\n");
    }
    let mut lines: Vec<&str> = screen.text.lines().collect();
    lines.resize(rows, "");
    lines.join("\n")
}

/// Snapshot checkpoint (`checkpoint_base64` in the daemon): the raw captured
/// output (CR-normalized like a PTY) plus the cursor-positioning epilogue,
/// base64-encoded. The daemon's exact epilogue depends on its VT state; this
/// preview reproduces the observable prefix and final cursor move.
fn snapshot_checkpoint(raw: &str, screen: &Screen, cols: i64) -> String {
    use base64::Engine as _;
    // The daemon re-serializes the screen: each styled run is preceded by a
    // reset plus its normalized SGR attributes, lines joined with `\r\n`, then
    // its reset/tab-stop/cursor epilogue (tab stops every 8 up to `cols`).
    let mut bytes: Vec<u8> = Vec::new();
    let mut emitted = CellAttrs::default();
    for (index, line) in screen.styled_lines.iter().enumerate() {
        if index > 0 {
            bytes.extend_from_slice(b"\r\n");
        }
        for (text, run_attrs) in line {
            if *run_attrs != emitted {
                bytes.extend_from_slice(run_attrs.sgr().as_bytes());
                emitted = *run_attrs;
            }
            bytes.extend_from_slice(text.as_bytes());
        }
        if emitted != CellAttrs::default() {
            bytes.extend_from_slice(b"\x1b[0m");
            emitted = CellAttrs::default();
        }
    }
    let _ = raw;
    bytes.extend_from_slice(b"\x1b[0m\x1b[3g");
    let mut stop = 9;
    while stop <= cols {
        bytes.extend_from_slice(format!("\x1b[{stop}G\x1bH").as_bytes());
        stop += 8;
    }
    bytes.extend_from_slice(format!("\x1b[{};{}H", screen.cursor_y + 1, screen.cursor_x + 1).as_bytes());
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn persistent_entry(id: &str) -> Option<(Session, i64)> {
    let mut map = ptys().lock().await;
    let entry = map.get_mut(id)?;
    refresh_status(entry).await;
    let output_len = tokio::fs::read_to_string(&entry.capture).await.map(|text| pty_byte_len(&text)).unwrap_or(0);
    Some((entry.clone(), output_len))
}

/// `GET /api/experimental/session/:sessionID/terminal`
pub(super) async fn persistent_list(session_id: &str) -> error::Result<(StatusCode, Bytes)> {
    let mut map = ptys().lock().await;
    let mut data = Vec::new();
    for entry in map.values_mut() {
        if entry.session_id.as_deref() != Some(session_id) {
            continue;
        }
        refresh_status(entry).await;
        let output_len = tokio::fs::read_to_string(&entry.capture).await.map(|text| pty_byte_len(&text)).unwrap_or(0);
        data.push(persistent_info(entry, output_len));
    }
    json(StatusCode::OK, serde_json::json!({ "data": data }))
}

/// `GET /api/experimental/session/:sessionID/terminal/read`
pub(super) async fn persistent_read(session_id: &str, _lines: Option<i64>) -> error::Result<(StatusCode, Bytes)> {
    // TS answers from the session's *current* terminal only (marked by a
    // resize/control/input command or a controller attach); otherwise null.
    let current_id = {
        let map = current_terminal().lock().await;
        map.get(session_id).cloned()
    };
    let Some(current_id) = current_id else {
        return json(StatusCode::OK, serde_json::json!({ "data": serde_json::Value::Null }));
    };
    let mut map = ptys().lock().await;
    let Some(entry) = map.get_mut(&current_id) else {
        return json(StatusCode::OK, serde_json::json!({ "data": serde_json::Value::Null }));
    };
    if entry.session_id.as_deref() != Some(session_id) {
        return json(StatusCode::OK, serde_json::json!({ "data": serde_json::Value::Null }));
    }
    refresh_status(entry).await;
    let raw = tokio::fs::read_to_string(&entry.capture).await.unwrap_or_default();
    let (cols, rows) = entry.size.unwrap_or((80, 24));
    let screen = render_screen(&raw, cols, rows);
    let result = opencode_api_types::PersistentPtyReadResult {
        pty_id: entry.info.id.clone(),
        title: entry.info.title.clone(),
        cwd: entry.info.cwd.clone(),
        foreground_process: foreground_process(entry),
        screen: opencode_api_types::PersistentPtyReadResultScreen {
            text: render_read_text(&raw, cols, rows),
            cols,
            rows,
            cursor: opencode_api_types::PersistentPtyReadResultScreenCursor { x: screen.cursor_x, y: screen.cursor_y },
        },
    };
    json(StatusCode::OK, serde_json::json!({ "data": result }))
}

/// `POST /api/experimental/session/:sessionID/terminal`
pub(super) async fn persistent_create(
    session_id: &str,
    body: Incoming,
    store: &Store,
    bus: &EventBus,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize, Default)]
    struct CreateBody {
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        env: IndexMap<String, String>,
        #[serde(default)]
        size: Option<opencode_api_types::PersistentPtyInfoSize>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let decoded: CreateBody = if bytes.is_empty() {
        CreateBody::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(error) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidRequestError {
                        tag: opencode_api_types::InvalidRequestError::TAG.into(),
                        message: error.to_string(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            }
        }
    };
    let Some(_session) = store.get(session_id).await? else {
        return json(
            StatusCode::NOT_FOUND,
            opencode_api_types::SessionNotFoundError {
                tag: opencode_api_types::SessionNotFoundError::TAG.into(),
                session_id: session_id.to_owned(),
                message: format!("Session not found: {session_id}"),
            },
        );
    };
    // TS defaults the terminal cwd to `/`, not the session location.
    let cwd = decoded.cwd.clone().filter(|value| !value.is_empty()).unwrap_or_else(|| "/".to_owned());
    if !std::path::Path::new(&cwd).exists() {
        return json(
            StatusCode::BAD_REQUEST,
            opencode_api_types::InvalidRequestError {
                tag: opencode_api_types::InvalidRequestError::TAG.into(),
                message: format!("Invalid cwd: {cwd}"),
                kind: Some("invalid_cwd".into()),
                field: Some("cwd".into()),
            },
        );
    }
    let id = format!("pty_{}", opencode_api::id::descending());
    let title = if decoded.title.is_empty() {
        format!("Terminal {}", &id[id.len().saturating_sub(4)..])
    } else {
        decoded.title.clone()
    };
    let user_title = (!decoded.title.is_empty()).then(|| decoded.title.clone());
    let size = decoded.size.as_ref().map(|size| (size.cols, size.rows));
    let (entry, info) = match spawn_entry(
        &id,
        decoded.command.clone().filter(|value| !value.is_empty()),
        &decoded.args,
        &cwd,
        decoded.env.clone(),
        title.clone(),
        Some(session_id.to_owned()),
        user_title,
        size,
    )
    .await?
    {
        Ok(pair) => pair,
        Err(reply) => return Ok(reply),
    };
    let output_len = 0;
    let persistent = persistent_info(&entry, output_len);
    ptys().lock().await.insert(id.clone(), entry);
    let _ = bus;
    let _ = info;
    json(StatusCode::OK, serde_json::json!({ "data": persistent }))
}

/// `GET /api/experimental/persistent-pty/:ptyID`
pub(super) async fn persistent_get(id: &str) -> error::Result<(StatusCode, Bytes)> {
    match persistent_entry(id).await {
        Some((entry, output_len)) => {
            json(StatusCode::OK, serde_json::json!({ "data": persistent_info(&entry, output_len) }))
        }
        None => not_found(id),
    }
}

/// `PUT /api/experimental/persistent-pty/:ptyID`
pub(super) async fn persistent_update(id: &str, body: Incoming) -> error::Result<(StatusCode, Bytes)> {
    #[derive(Deserialize, Default)]
    struct UpdateBody {
        #[serde(default)]
        title: Option<Option<String>>,
        #[serde(default)]
        size: Option<opencode_api_types::PersistentPtyInfoSize>,
        #[serde(default)]
        #[allow(dead_code)]
        attachment_id: Option<String>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| std::io::Error::other(error.to_string()))?.to_bytes();
    let decoded: UpdateBody = if bytes.is_empty() {
        UpdateBody::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(input) => input,
            Err(error) => {
                return json(
                    StatusCode::BAD_REQUEST,
                    opencode_api_types::InvalidRequestError {
                        tag: opencode_api_types::InvalidRequestError::TAG.into(),
                        message: error.to_string(),
                        kind: Some("Payload".into()),
                        field: None,
                    },
                );
            }
        }
    };
    let mut map = ptys().lock().await;
    let Some(entry) = map.get_mut(id) else { return not_found(id) };
    if let Some(size) = &decoded.size {
        entry.size = Some((size.cols, size.rows));
        // A resize command marks the terminal as its session's current one.
        if let Some(session_id) = entry.session_id.clone() {
            mark_current(&session_id, id);
        }
    }
    if let Some(title) = &decoded.title {
        entry.user_title = title.clone();
        if let Some(text) = title {
            entry.info.title = text.clone();
        }
    }
    refresh_status(entry).await;
    let output_len = tokio::fs::read_to_string(&entry.capture).await.map(|text| pty_byte_len(&text)).unwrap_or(0);
    let info = persistent_info(entry, output_len);
    json(StatusCode::OK, serde_json::json!({ "data": info }))
}

/// `GET /api/experimental/persistent-pty/:ptyID/snapshot`
pub(super) async fn persistent_snapshot(id: &str) -> error::Result<(StatusCode, Bytes)> {
    match persistent_entry(id).await {
        Some((entry, output_len)) => {
            let raw = tokio::fs::read_to_string(&entry.capture).await.unwrap_or_default();
            let info = persistent_info(&entry, output_len);
            let (cols, rows) = entry.size.unwrap_or((80, 24));
            let screen = render_screen(&raw, cols, rows);
            let checkpoint = snapshot_checkpoint(&raw, &screen, cols);
            json(
                StatusCode::OK,
                serde_json::json!({
                    "data": {
                        "info": info,
                        "text": screen.text,
                        "checkpoint": checkpoint,
                        "cursor": { "x": screen.cursor_x, "y": screen.cursor_y },
                    }
                }),
            )
        }
        None => not_found(id),
    }
}

/// `DELETE /api/experimental/persistent-pty/:ptyID`
pub(super) async fn persistent_remove(id: &str, bus: &EventBus) -> error::Result<(StatusCode, Bytes)> {
    let entry = ptys().lock().await.shift_remove(id);
    match entry {
        Some(entry) => {
            if let Some(session_id) = &entry.session_id
                && let Ok(mut current) = current_terminal().try_lock()
                && current.get(session_id).is_some_and(|value| value == id)
            {
                current.remove(session_id);
            }
            {
                let mut guard = entry.child.lock().await;
                if let Some(child) = guard.as_mut() {
                    let _ = child.kill().await;
                }
            }
            super::event_bus::publish_pty_deleted(bus, id);
            Ok((StatusCode::NO_CONTENT, Bytes::new()))
        }
        None => not_found(id),
    }
}

/// `POST /api/experimental/persistent-pty/:ptyID/connect-token`
pub(super) async fn persistent_connect_token(
    id: &str,
    query: Option<&str>,
    directory: Option<&str>,
    headers: &hyper::HeaderMap,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let header_ok =
        headers.get("x-opencode-ticket").and_then(|value| value.to_str().ok()).is_some_and(|value| value == "1");
    if !header_ok {
        return forbidden("Invalid persistent PTY connect token request");
    }
    if !ptys().lock().await.contains_key(id) {
        return not_found(id);
    }
    match located(query, directory, store).await? {
        Ok((_, root)) => {
            let (ticket, expires_in) = super::tickets::issue(&format!("pty:{id}"), Some(&root));
            json(StatusCode::OK, serde_json::json!({ "data": { "ticket": ticket, "expires_in": expires_in } }))
        }
        Err(reply) => Ok(reply),
    }
}
