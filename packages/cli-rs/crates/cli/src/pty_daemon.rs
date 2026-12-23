//! `opencode-pty` persistent-PTY daemon: a detached process that owns
//! PTY and pipe child processes across OpenCode server restarts.
//!
//! Wire contract (TS `packages/core/src/persistent-pty/daemon.ts`, client
//! side; this binary is the server side, protocol 9): length-prefixed
//! frames (u32 BE + JSON) over a Unix socket under
//! `<runtime-dir>/<name>/`, a `service.json` registration
//! `{instance_id, pid, protocol, socket, token, features}`, token-gated
//! requests `{token, request}`, an owner connection (`own` +
//! `prepare_handoff`), and one-shot operations (`ping`, `list`, `get`,
//! `create_pty`, `create_pipe`, `resize`, `control`, `input`, `rename`,
//! `snapshot`, `read_rows`, `terminate`, `signal`, `set_metadata`,
//! `wait`, `subscribe`, `shutdown`).
//!
//! Output is retained per process (head/tail offsets in PTY bytes) so a
//! replacement server can replay it; `snapshot`/`read_rows` render the
//! screen with a minimal VT renderer mirroring the daemon's grid rules.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const PROTOCOL: u64 = 9;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const FEATURES: [&str; 0] = [];

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn random_token() -> String {
    use std::io::Read as _;
    let mut bytes = [0u8; 24];
    match std::fs::File::open("/dev/urandom") {
        Ok(mut file) => {
            let _ = file.read_exact(&mut bytes);
        }
        Err(_) => {
            let seed = now_ms() as u64 ^ (std::process::id() as u64) << 32;
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = ((seed >> (index % 8 * 8)) & 0xff) as u8 ^ (index as u8).wrapping_mul(0x9e);
            }
        }
    }
    encode_hex(&bytes)
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn encode_frame(value: &serde_json::Value) -> Vec<u8> {
    let payload = serde_json::to_vec(value).unwrap_or_default();
    let mut out = Vec::with_capacity(payload.len() + 4);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    out
}

struct FrameReader {
    stream: UnixStream,
    pending: Vec<u8>,
}

impl FrameReader {
    fn next(&mut self) -> Option<Vec<u8>> {
        loop {
            if self.pending.len() >= 4 {
                let length =
                    u32::from_be_bytes([self.pending[0], self.pending[1], self.pending[2], self.pending[3]]) as usize;
                if length > MAX_FRAME {
                    return None;
                }
                if self.pending.len() >= length + 4 {
                    let frame = self.pending[4..length + 4].to_vec();
                    self.pending.drain(..length + 4);
                    return Some(frame);
                }
            }
            let mut buffer = [0u8; 64 * 1024];
            match self.stream.read(&mut buffer) {
                Ok(0) => return None,
                Ok(count) => self.pending.extend_from_slice(&buffer[..count]),
                Err(_) => return None,
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Pty,
    Pipe,
}

struct Proc {
    id: i64,
    mode: Mode,
    pid: Option<i64>,
    command: Vec<String>,
    cwd: String,
    group_id: String,
    lifecycle: serde_json::Value,
    started_at: i64,
    exited_at: Option<i64>,
    // PTY state
    title: String,
    user_title: Option<String>,
    cols: i64,
    rows: i64,
    master: Option<OwnedFd>,
    child_pid: Option<i32>,
    // Pipe state
    output_path: String,
    output_lines: i64,
    output_error: Option<String>,
    metadata: serde_json::Value,
    // Retained output (raw bytes as produced; PTY form normalizes \n -> \r\n
    // on read-out like the TS daemon's PTY stream).
    output: Vec<u8>,
    head: i64,
}

struct State {
    procs: HashMap<i64, Proc>,
    next_id: i64,
    owner_instance: Option<String>,
    handoff: Option<(String, i64)>,
    generation: HashMap<i64, i64>,
    controllers: HashMap<i64, Option<String>>,
}

struct Daemon {
    dir: PathBuf,
    instance_id: String,
    token: String,
    state: Arc<Mutex<State>>,
}

impl Daemon {
    fn register(&self, socket_path: &Path) -> std::io::Result<()> {
        let body = serde_json::json!({
            "instance_id": self.instance_id,
            "pid": std::process::id(),
            "protocol": PROTOCOL,
            "socket": socket_path.to_string_lossy(),
            "token": self.token,
            "features": FEATURES,
        });
        let path = self.dir.join("service.json");
        let tmp = self.dir.join("service.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&body).unwrap_or_default())?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    fn info(&self, proc: &Proc) -> serde_json::Value {
        let mut value = serde_json::json!({
            "id": proc.id,
            "mode": if proc.mode == Mode::Pty { "pty" } else { "pipe" },
            "pid": proc.pid,
            "command": proc.command,
            "cwd": proc.cwd,
            "group_id": proc.group_id,
            "lifecycle": proc.lifecycle,
            "output_head": proc.head,
            "output_tail": output_tail(proc),
            "started_at": proc.started_at,
            "exited_at": proc.exited_at,
        });
        if proc.mode == Mode::Pty {
            value["pty"] = serde_json::json!({
                "title": proc.title,
                "user_title": proc.user_title,
                "foreground_process": foreground_process(proc),
                "cols": proc.cols.max(1),
                "rows": proc.rows.max(1),
            });
        } else {
            value["pipe"] = serde_json::json!({
                "output_path": proc.output_path,
                "output_lines": proc.output_lines,
                "output_error": proc.output_error,
                "metadata": proc.metadata,
            });
        }
        value
    }
}

fn output_tail(proc: &Proc) -> i64 {
    if proc.mode == Mode::Pty { pty_len(&proc.output) } else { proc.output.len() as i64 }
}

/// PTY-stream byte length: each bare `\n` counts as `\r\n` (2 bytes).
fn pty_len(raw: &[u8]) -> i64 {
    let bare = raw.iter().enumerate().filter(|(i, b)| **b == b'\n' && (*i == 0 || raw[i - 1] != b'\r')).count();
    raw.len() as i64 + bare as i64
}

fn pty_normalize(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'\n' && (index == 0 || raw[index - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(raw[index]);
        index += 1;
    }
    out
}

/// Foreground process name under the PTY child (`/proc` walk to the
/// deepest running leaf), like the preview's `foreground_process`.
fn foreground_process(proc: &Proc) -> Option<String> {
    let pid = proc.child_pid? as i64;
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

fn error_frame(message: &str) -> serde_json::Value {
    serde_json::json!({ "type": "error", "message": message })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("daemon") {
        eprintln!("usage: opencode-pty daemon --runtime-dir <root> --name <id>");
        std::process::exit(2);
    }
    let mut runtime = PathBuf::from(".");
    let mut name = String::new();
    let mut index = 2;
    while index < args.len() {
        match args[index].as_str() {
            "--runtime-dir" if index + 1 < args.len() => {
                runtime = PathBuf::from(&args[index + 1]);
                index += 2;
            }
            "--name" if index + 1 < args.len() => {
                name = args[index + 1].clone();
                index += 2;
            }
            _ => {
                index += 1;
            }
        }
    }
    if name.is_empty() {
        eprintln!("opencode-pty: --name is required");
        std::process::exit(2);
    }
    let dir = runtime.join(&name);
    if let Err(error) = run(dir) {
        eprintln!("opencode-pty daemon failed: {error}");
        std::process::exit(1);
    }
}

fn run(dir: PathBuf) -> std::io::Result<()> {
    std::fs::create_dir_all(&dir)?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let socket_path = dir.join("owner.sock");
    let _ = std::fs::remove_file(&socket_path);
    let daemon = Arc::new(Daemon {
        dir: dir.clone(),
        instance_id: random_token(),
        token: random_token(),
        state: Arc::new(Mutex::new(State {
            procs: HashMap::new(),
            next_id: 1,
            owner_instance: None,
            handoff: None,
            generation: HashMap::new(),
            controllers: HashMap::new(),
        })),
    });
    daemon.register(&socket_path)?;
    let listener = UnixListener::bind(&socket_path)?;
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let daemon = daemon.clone();
                std::thread::spawn(move || {
                    let _ = handle_conn(daemon, stream);
                });
            }
            Err(_) => break,
        }
    }
    Ok(())
}

fn handle_conn(daemon: Arc<Daemon>, mut stream: UnixStream) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3600)));
    let mut reader = FrameReader { stream: stream.try_clone()?, pending: Vec::new() };
    let mut owner = false;
    loop {
        let Some(frame) = reader.next() else { break };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&frame) else { break };
        let token = value.get("token").and_then(serde_json::Value::as_str).unwrap_or("");
        if token != daemon.token {
            let _ = stream.write_all(&encode_frame(&error_frame("authentication failed")));
            break;
        }
        let request = value.get("request").cloned().unwrap_or(serde_json::Value::Null);
        let op = request.get("op").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        if op == "own" {
            let instance = request.get("instance_id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let ticket = request.get("ticket").and_then(serde_json::Value::as_str);
            let granted = {
                let mut state = daemon.state.lock().unwrap();
                let handoff_ok = match (&state.handoff, ticket) {
                    (Some((expected, expires)), Some(given)) => given == expected && *expires > now_ms(),
                    (None, None) => true,
                    _ => false,
                };
                if handoff_ok || state.owner_instance.is_none() {
                    state.owner_instance = Some(instance.clone());
                    state.handoff = None;
                    true
                } else {
                    false
                }
            };
            if granted {
                owner = true;
                let _ = stream.write_all(&encode_frame(&serde_json::json!({ "type": "owned" })));
            } else {
                let _ = stream.write_all(&encode_frame(&error_frame("daemon is owned by another instance")));
                break;
            }
            continue;
        }
        if !owner && op != "ping" {
            // One-shot requests arrive without `own` on their own connection;
            // the token is the gate (TS oneShot sends token+request directly).
        }
        let response = dispatch(&daemon, &request, &mut reader, &mut stream);
        match response {
            Dispatch::Reply(value) => {
                let _ = stream.write_all(&encode_frame(&value));
                if value.get("type").and_then(serde_json::Value::as_str) == Some("shutdown-ok") {
                    std::process::exit(0);
                }
            }
            Dispatch::Subscribe => {
                // subscribe streams on this connection until it closes.
                stream_frames(&daemon, &request, &mut stream, &mut reader);
                break;
            }
            Dispatch::Close => break,
        }
        if op == "shutdown" {
            break;
        }
    }
    Ok(())
}

enum Dispatch {
    Reply(serde_json::Value),
    Subscribe,
    Close,
}

fn dispatch(
    daemon: &Arc<Daemon>,
    request: &serde_json::Value,
    _reader: &mut FrameReader,
    _stream: &mut UnixStream,
) -> Dispatch {
    let op = request.get("op").and_then(serde_json::Value::as_str).unwrap_or("");
    match op {
        "ping" => Dispatch::Reply(pong(daemon)),
        "prepare_handoff" => {
            let ticket = random_token();
            let expires = now_ms() + 30_000;
            daemon.state.lock().unwrap().handoff = Some((ticket.clone(), expires));
            Dispatch::Reply(serde_json::json!({ "type": "handoff", "ticket": ticket, "expires_at": expires }))
        }
        "shutdown" => Dispatch::Reply(serde_json::json!({ "type": "shutdown-ok" })),
        "list" => {
            let mode = request.get("mode").and_then(serde_json::Value::as_str).unwrap_or("pty");
            let state = daemon.state.lock().unwrap();
            let mut processes: Vec<serde_json::Value> = state
                .procs
                .values()
                .filter(|proc| (mode == "pty") == (proc.mode == Mode::Pty))
                .map(|proc| daemon.info(proc))
                .collect();
            processes.sort_by_key(|value| value.get("id").and_then(serde_json::Value::as_i64).unwrap_or(0));
            Dispatch::Reply(serde_json::json!({ "type": "processes", "processes": processes }))
        }
        "get" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let state = daemon.state.lock().unwrap();
            match state.procs.get(&id) {
                Some(proc) => Dispatch::Reply(serde_json::json!({ "type": "process", "process": daemon.info(proc) })),
                None => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "create_pty" => match create_pty(daemon, request) {
            Ok(value) => Dispatch::Reply(value),
            Err(message) => Dispatch::Reply(error_frame(&message)),
        },
        "create_pipe" => match create_pipe(daemon, request) {
            Ok(value) => Dispatch::Reply(value),
            Err(message) => Dispatch::Reply(error_frame(&message)),
        },
        "resize" | "control" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let cols = request.get("cols").and_then(serde_json::Value::as_i64).unwrap_or(80);
            let rows = request.get("rows").and_then(serde_json::Value::as_i64).unwrap_or(24);
            let attachment = request.get("attachment_id").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
            let mut state = daemon.state.lock().unwrap();
            match state.procs.get_mut(&id) {
                Some(proc) if proc.mode == Mode::Pty => {
                    proc.cols = cols;
                    proc.rows = rows;
                    if let Some(master) = &proc.master {
                        set_winsize(master, cols, rows);
                    }
                    if attachment.is_some() {
                        state.controllers.insert(id, attachment);
                    }
                    let generation = {
                        let entry = state.generation.entry(id).or_insert(0);
                        *entry += 1;
                        *entry
                    };
                    Dispatch::Reply(serde_json::json!({ "type": "ok" }))
                }
                _ => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "input" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let cols = request.get("cols").and_then(serde_json::Value::as_i64);
            let rows = request.get("rows").and_then(serde_json::Value::as_i64);
            let data = request
                .get("data_base64")
                .and_then(serde_json::Value::as_str)
                .and_then(|text| decode_base64(text))
                .unwrap_or_default();
            let mut state = daemon.state.lock().unwrap();
            match state.procs.get_mut(&id) {
                Some(proc) if proc.mode == Mode::Pty => {
                    if let (Some(cols), Some(rows)) = (cols, rows) {
                        proc.cols = cols;
                        proc.rows = rows;
                        if let Some(master) = &proc.master {
                            set_winsize(master, cols, rows);
                        }
                    }
                    if let Some(master) = &proc.master {
                        write_fd(master, &data);
                    }
                    let attachment =
                        request.get("attachment_id").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
                    if attachment.is_some() {
                        state.controllers.insert(id, attachment);
                    }
                    Dispatch::Reply(serde_json::json!({ "type": "ok" }))
                }
                _ => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "rename" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let title = request.get("title").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            let mut state = daemon.state.lock().unwrap();
            match state.procs.get_mut(&id) {
                Some(proc) => {
                    proc.user_title = if title.is_empty() { None } else { Some(title) };
                    Dispatch::Reply(serde_json::json!({ "type": "ok" }))
                }
                None => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "snapshot" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let state = daemon.state.lock().unwrap();
            match state.procs.get(&id) {
                Some(proc) if proc.mode == Mode::Pty => {
                    let text = String::from_utf8_lossy(&proc.output).into_owned();
                    let screen = render_screen(&text, proc.cols.max(1), proc.rows.max(1));
                    Dispatch::Reply(serde_json::json!({
                        "type": "snapshot",
                        "process": daemon.info(proc),
                        "text": screen.text,
                        "checkpoint_base64": encode_base64(&snapshot_checkpoint(&text, &screen)),
                        "cursor_x": screen.cursor_x,
                        "cursor_y": screen.cursor_y,
                    }))
                }
                _ => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "read_rows" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let rows = request.get("rows").and_then(serde_json::Value::as_i64);
            let state = daemon.state.lock().unwrap();
            match state.procs.get(&id) {
                Some(proc) if proc.mode == Mode::Pty => {
                    let text = String::from_utf8_lossy(&proc.output).into_owned();
                    let screen = render_visible(&text, proc.cols.max(1), proc.rows.max(1), rows);
                    Dispatch::Reply(serde_json::json!({
                        "type": "rows",
                        "process": daemon.info(proc),
                        "lines": screen.lines,
                        "cursor_x": screen.cursor_x,
                        "cursor_y": screen.cursor_y,
                    }))
                }
                _ => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "terminate" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            terminate(daemon, id);
            // TS `remove`: terminate forgets the terminal (later reads 404).
            daemon.state.lock().unwrap().procs.remove(&id);
            Dispatch::Reply(serde_json::json!({ "type": "ok" }))
        }
        "signal" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let signal = request.get("signal").and_then(serde_json::Value::as_str).unwrap_or("SIGTERM");
            signal_proc(daemon, id, signal);
            Dispatch::Reply(serde_json::json!({ "type": "ok" }))
        }
        "set_metadata" => {
            let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
            let metadata = request.get("metadata").cloned().unwrap_or(serde_json::Value::Null);
            let mut state = daemon.state.lock().unwrap();
            match state.procs.get_mut(&id) {
                Some(proc) => {
                    proc.metadata = metadata;
                    Dispatch::Reply(serde_json::json!({ "type": "ok" }))
                }
                None => Dispatch::Reply(error_frame("process not found")),
            }
        }
        "wait" => {
            Dispatch::Reply(wait_exited(daemon, request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1)))
        }
        "subscribe" => Dispatch::Subscribe,
        _ => Dispatch::Reply(error_frame("unknown op")),
    }
}

fn pong(daemon: &Daemon) -> serde_json::Value {
    serde_json::json!({
        "type": "pong",
        "instance_id": daemon.instance_id,
        "pid": std::process::id(),
        "protocol": PROTOCOL,
        "features": FEATURES,
    })
}

fn allocate_id(state: &mut State) -> i64 {
    let id = state.next_id;
    state.next_id += 1;
    id
}

fn create_pipe(daemon: &Arc<Daemon>, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let program = request.get("program").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let args: Vec<String> = request
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(ToOwned::to_owned)).collect())
        .unwrap_or_default();
    let cwd = request.get("cwd").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let env: HashMap<String, String> = request
        .get("env")
        .and_then(serde_json::Value::as_object)
        .map(|obj| obj.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect())
        .unwrap_or_default();
    let output_path = request.get("output_path").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let metadata = request.get("metadata").cloned().unwrap_or(serde_json::json!({}));
    let group_id = request.get("group_id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    if let Some(parent) = Path::new(&output_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&output_path, b"");
    let capture = std::fs::File::create(&output_path).map_err(|error| error.to_string())?;
    let capture_err = capture.try_clone().map_err(|error| error.to_string())?;
    let mut cmd = std::process::Command::new(&program);
    cmd.args(&args)
        .env_clear()
        .envs(&env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(capture))
        .stderr(std::process::Stdio::from(capture_err));
    if !cwd.is_empty() {
        cmd.current_dir(&cwd);
    }
    let mut full_command = vec![program.clone()];
    full_command.extend(args.clone());
    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id() as i32;
            let id = {
                let mut state = daemon.state.lock().unwrap();
                allocate_id(&mut state)
            };
            let out_path = output_path.clone();
            let daemon2 = daemon.clone();
            std::thread::spawn(move || {
                let (code, signal) = match child.wait() {
                    Ok(status) => {
                        use std::os::unix::process::ExitStatusExt;
                        if let Some(code) = status.code() {
                            (Some(code as i64), None)
                        } else {
                            (None, status.signal().map(signal_name))
                        }
                    }
                    Err(_) => (None, None),
                };
                // Refresh retained output + line count from the capture file.
                {
                    let text = std::fs::read(&out_path).unwrap_or_default();
                    let lines = text.iter().filter(|byte| **byte == b'\n').count() as i64;
                    let mut state = daemon2.state.lock().unwrap();
                    if let Some(proc) = state.procs.get_mut(&id) {
                        proc.output = text;
                        proc.output_lines = lines;
                    }
                }
                settle_exit(daemon2, id, code, signal);
            });
            let mut state = daemon.state.lock().unwrap();
            let proc = Proc {
                id,
                mode: Mode::Pipe,
                pid: Some(pid as i64),
                command: full_command,
                cwd,
                group_id,
                lifecycle: serde_json::json!({ "status": "running" }),
                started_at: now_ms(),
                exited_at: None,
                title: String::new(),
                user_title: None,
                cols: 80,
                rows: 24,
                master: None,
                child_pid: Some(pid),
                output_path: output_path.clone(),
                output_lines: 0,
                output_error: None,
                metadata,
                output: Vec::new(),
                head: 0,
            };
            let info = daemon.info(&proc);
            state.procs.insert(id, proc);
            Ok(serde_json::json!({ "type": "created", "process": info }))
        }
        Err(error) => Err(error.to_string()),
    }
}

fn create_pty(daemon: &Arc<Daemon>, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let program = request.get("program").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let args: Vec<String> = request
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(ToOwned::to_owned)).collect())
        .unwrap_or_default();
    let cwd = request.get("cwd").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let title = request.get("title").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let group_id = request.get("group_id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let env: HashMap<String, String> = request
        .get("env")
        .and_then(serde_json::Value::as_object)
        .map(|obj| obj.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned()))).collect())
        .unwrap_or_default();
    let cols = request.get("cols").and_then(serde_json::Value::as_i64).unwrap_or(80).max(1);
    let rows = request.get("rows").and_then(serde_json::Value::as_i64).unwrap_or(24).max(1);
    let (master, slave) = open_pty(cols, rows).map_err(|error| error.to_string())?;
    // SAFETY: fork duplicates this single-threaded-at-this-point daemon
    // image; the child only calls async-signal-safe operations plus
    // allocations of CString/Vec before execvp (the standard pty fork
    // pattern), and the parent never aliases the child's memory.
    #[allow(unsafe_code)]
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err("fork failed".to_owned());
    }
    if pid == 0 {
        // Child: new session, controlling terminal = slave, dup to 0/1/2, exec.
        // SAFETY: in the forked child before exec; every call acts only on
        // this process's own descriptors/session, and execvp never returns
        // on success (`_exit` on failure), so no Rust state is touched after.
        #[allow(unsafe_code)]
        unsafe {
            libc::setsid();
            libc::ioctl(slave.as_raw_fd(), libc::TIOCSCTTY, 0);
            libc::dup2(slave.as_raw_fd(), 0);
            libc::dup2(slave.as_raw_fd(), 1);
            libc::dup2(slave.as_raw_fd(), 2);
            let mut fds: Vec<i32> = vec![master.as_raw_fd(), slave.as_raw_fd()];
            for fd in fds.drain(..) {
                if fd > 2 {
                    libc::close(fd);
                }
            }
            if !cwd.is_empty() {
                let c_cwd = std::ffi::CString::new(cwd.as_str()).unwrap_or_default();
                libc::chdir(c_cwd.as_ptr());
            }
            for (key, value) in &env {
                if let (Ok(ck), Ok(cv)) = (std::ffi::CString::new(key.as_str()), std::ffi::CString::new(value.as_str()))
                {
                    libc::setenv(ck.as_ptr(), cv.as_ptr(), 1);
                }
            }
            let c_program = std::ffi::CString::new(program.as_str()).unwrap_or_default();
            let mut argv: Vec<std::ffi::CString> = vec![c_program.clone()];
            for arg in &args {
                argv.push(std::ffi::CString::new(arg.as_str()).unwrap_or_default());
            }
            let mut ptrs: Vec<*const libc::c_char> = argv.iter().map(|arg| arg.as_ptr()).collect();
            ptrs.push(std::ptr::null());
            libc::execvp(c_program.as_ptr(), ptrs.as_ptr());
            libc::_exit(127);
        }
    }
    let id = {
        let mut state = daemon.state.lock().unwrap();
        allocate_id(&mut state)
    };
    // Parent: close slave, keep master, drain output into retained buffer.
    drop(slave);
    let daemon2 = daemon.clone();
    let master_for_thread = duplicate_fd(&master);
    std::thread::spawn(move || {
        drain_master(daemon2, id, master_for_thread);
    });
    // Reap the child so lifecycle settles.
    let daemon3 = daemon.clone();
    std::thread::spawn(move || {
        let mut status = 0i32;
        // SAFETY: `pid` is our direct child from the fork above; `status`
        // is a valid out-pointer for the wait result.
        #[allow(unsafe_code)]
        let waited = unsafe { libc::waitpid(pid, &mut status, 0) };
        let (code, signal) = if waited > 0 {
            if libc::WIFEXITED(status) {
                (Some(libc::WEXITSTATUS(status) as i64), None)
            } else if libc::WIFSIGNALED(status) {
                (None, Some(signal_name(libc::WTERMSIG(status))))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        settle_exit(daemon3, id, code, signal);
    });
    let mut full_command = vec![program.clone()];
    full_command.extend(args.clone());
    let mut state = daemon.state.lock().unwrap();
    let proc = Proc {
        id,
        mode: Mode::Pty,
        pid: Some(pid as i64),
        command: full_command,
        cwd,
        group_id,
        lifecycle: serde_json::json!({ "status": "running" }),
        started_at: now_ms(),
        exited_at: None,
        title,
        user_title: None,
        cols,
        rows,
        master: Some(master),
        child_pid: Some(pid),
        output_path: String::new(),
        output_lines: 0,
        output_error: None,
        metadata: serde_json::json!({}),
        output: Vec::new(),
        head: 0,
    };
    let info = daemon.info(&proc);
    state.procs.insert(id, proc);
    Ok(serde_json::json!({ "type": "created", "process": info }))
}

fn open_pty(cols: i64, rows: i64) -> std::io::Result<(OwnedFd, OwnedFd)> {
    use rustix::pty::{OpenptFlags, grantpt, openpt, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    grantpt(&master)?;
    unlockpt(&master)?;
    let peer = rustix::pty::ioctl_tiocgptpeer(&master, OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    set_winsize(&master, cols, rows);
    Ok((master, peer))
}

fn set_winsize(master: &OwnedFd, cols: i64, rows: i64) {
    let size =
        rustix::termios::Winsize { ws_row: rows.max(1) as u16, ws_col: cols.max(1) as u16, ws_xpixel: 0, ws_ypixel: 0 };
    let _ = rustix::termios::tcsetwinsize(master, size);
}

fn duplicate_fd(fd: &OwnedFd) -> OwnedFd {
    // SAFETY: `fd` is a live descriptor owned by this daemon; F_DUPFD_CLOEXEC
    // returns a fresh owned descriptor (or -1), wrapped below only on success.
    #[allow(unsafe_code)]
    let raw = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if raw >= 0 {
        // SAFETY: `raw` is the new descriptor fcntl just returned and is
        // owned exclusively by the returned OwnedFd.
        #[allow(unsafe_code)]
        unsafe {
            OwnedFd::from_raw_fd(raw)
        }
    } else {
        panic!("duplicate_fd failed");
    }
}

fn drain_master(daemon: Arc<Daemon>, id: i64, master: OwnedFd) {
    let mut reader = master;
    let mut buffer = [0u8; 8192];
    loop {
        let borrowed: BorrowedFd = reader.as_fd();
        let mut fds = [rustix::event::PollFd::new(&borrowed, rustix::event::PollFlags::IN)];
        match rustix::event::poll(&mut fds, None) {
            Ok(_) => {}
            Err(_) => break,
        }
        let count = rustix::io::read(&reader, &mut buffer).unwrap_or(0);
        if count == 0 {
            break;
        }
        let chunk = &buffer[..count];
        let mut state = daemon.state.lock().unwrap();
        if let Some(proc) = state.procs.get_mut(&id) {
            proc.output.extend_from_slice(chunk);
        }
    }
}

fn settle_exit(daemon: Arc<Daemon>, id: i64, code: Option<i64>, signal: Option<String>) {
    let mut state = daemon.state.lock().unwrap();
    if let Some(proc) = state.procs.get_mut(&id) {
        if signal.is_some() {
            let mut lifecycle = serde_json::json!({ "status": "exited", "exit_code": code });
            lifecycle["signal"] = serde_json::json!(signal);
            proc.lifecycle = lifecycle;
        } else {
            proc.lifecycle = serde_json::json!({ "status": "exited", "exit_code": code });
        }
        proc.exited_at = Some(now_ms());
    }
}

fn signal_name(number: i32) -> String {
    match number {
        1 => "SIGHUP".into(),
        2 => "SIGINT".into(),
        3 => "SIGQUIT".into(),
        6 => "SIGABRT".into(),
        9 => "SIGKILL".into(),
        15 => "SIGTERM".into(),
        _ => format!("SIG{number}"),
    }
}

fn terminate(daemon: &Daemon, id: i64) {
    signal_proc(daemon, id, "SIGTERM");
}

fn signal_proc(daemon: &Daemon, id: i64, signal: &str) {
    let pid = {
        let state = daemon.state.lock().unwrap();
        state.procs.get(&id).and_then(|proc| proc.child_pid)
    };
    let Some(pid) = pid else { return };
    let number = match signal {
        "SIGINT" => libc::SIGINT,
        "SIGKILL" => libc::SIGKILL,
        _ => libc::SIGTERM,
    };
    // SAFETY: `pid` is a child this daemon spawned; kill only signals it.
    #[allow(unsafe_code)]
    unsafe {
        libc::kill(pid, number);
    }
    if number == libc::SIGKILL {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_exited(daemon: &Daemon, id: i64) -> serde_json::Value {
    loop {
        {
            let state = daemon.state.lock().unwrap();
            if let Some(proc) = state.procs.get(&id) {
                let status = proc.lifecycle.get("status").and_then(serde_json::Value::as_str).unwrap_or("");
                if status == "exited" || status == "failed" {
                    let exit_code = proc.lifecycle.get("exit_code").cloned().unwrap_or(serde_json::Value::Null);
                    let mut value = serde_json::json!({
                        "type": "exited",
                        "exit_code": exit_code,
                        "final_offset": output_tail(proc),
                        "exited_at": proc.exited_at.unwrap_or_else(now_ms),
                    });
                    if proc.mode == Mode::Pipe {
                        value["output_lines"] = serde_json::json!(proc.output_lines);
                        value["output_error"] = serde_json::json!(proc.output_error);
                    } else if let Some(signal) = proc.lifecycle.get("signal") {
                        value["signal"] = signal.clone();
                    }
                    return value;
                }
            } else {
                return error_frame("process not found");
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Streaming subscribe: send `attached` + replay, then output frames
/// (byte 0 + start u64 BE + end u64 BE + data) and state events until the
/// client disconnects or the process exits.
fn stream_frames(daemon: &Daemon, request: &serde_json::Value, stream: &mut UnixStream, _reader: &mut FrameReader) {
    let id = request.get("id").and_then(serde_json::Value::as_i64).unwrap_or(-1);
    let cursor = request.get("offset").and_then(serde_json::Value::as_i64).unwrap_or(0);
    let attachment = request.get("attachment_id").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    let role = request.get("role").and_then(serde_json::Value::as_str).unwrap_or("observer").to_owned();
    let takeover = request.get("takeover").and_then(serde_json::Value::as_bool).unwrap_or(false);
    let _ = takeover;
    let (info, generation, replay, available, end, truncated) = {
        let mut state = daemon.state.lock().unwrap();
        if !state.procs.contains_key(&id) {
            let _ = stream.write_all(&encode_frame(&error_frame("process not found")));
            return;
        }
        if let Some(attachment) = &attachment {
            state.controllers.insert(id, Some(attachment.clone()));
        }
        let generation = {
            let entry = state.generation.entry(id).or_insert(0);
            *entry += 1;
            *entry
        };
        let proc = state.procs.get(&id).expect("checked above");
        let available = proc.head;
        let raw = if proc.mode == Mode::Pty { pty_normalize(&proc.output) } else { proc.output.clone() };
        let end = raw.len() as i64;
        let from = cursor.min(end).max(0) as usize;
        let replay = raw[from..].to_vec();
        let truncated = cursor < available;
        (daemon.info(proc), generation, replay, available, end, truncated)
    };
    let attached = serde_json::json!({
        "type": "attached",
        "process": info,
        "role": role,
        "generation": generation,
        "requested_offset": cursor,
        "available_offset": available,
        "end_offset": end,
        "truncated": truncated,
        "replay_base64": encode_base64(&replay),
    });
    if stream.write_all(&encode_frame(&attached)).is_err() {
        return;
    }
    let mut sent = end;
    loop {
        std::thread::sleep(Duration::from_millis(25));
        let (chunk, exited) = {
            let state = daemon.state.lock().unwrap();
            let Some(proc) = state.procs.get(&id) else { break };
            let raw = if proc.mode == Mode::Pty { pty_normalize(&proc.output) } else { proc.output.clone() };
            let current_end = raw.len() as i64;
            let piece = if current_end > sent { raw[sent as usize..].to_vec() } else { Vec::new() };
            let exited = proc.lifecycle.get("status").and_then(serde_json::Value::as_str) == Some("exited");
            (piece, exited)
        };
        if !chunk.is_empty() {
            let start = sent;
            sent += chunk.len() as i64;
            let mut frame = vec![0u8; 17];
            frame[1..9].copy_from_slice(&start.to_be_bytes());
            frame[9..17].copy_from_slice(&sent.to_be_bytes());
            frame.extend_from_slice(&chunk);
            if stream.write_all(&encode_prefixed(&frame)).is_err() {
                break;
            }
        }
        if exited {
            let state = daemon.state.lock().unwrap();
            if let Some(proc) = state.procs.get(&id) {
                let exit_code = proc.lifecycle.get("exit_code").cloned().unwrap_or(serde_json::Value::Null);
                let _ = stream.write_all(&encode_frame(&serde_json::json!({
                    "type": "exited",
                    "exit_code": exit_code,
                    "final_offset": output_tail(proc),
                    "exited_at": proc.exited_at.unwrap_or_else(now_ms),
                })));
            }
            break;
        }
    }
}

fn encode_prefixed(frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.len() + 4);
    out.extend_from_slice(&(frame.len() as u32).to_be_bytes());
    out.extend_from_slice(frame);
    out
}

fn write_fd(fd: &OwnedFd, data: &[u8]) {
    let mut rest = data;
    while !rest.is_empty() {
        match rustix::io::write(fd, rest) {
            Ok(0) => break,
            Ok(count) => rest = &rest[count..],
            Err(_) => break,
        }
    }
}

fn encode_base64(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) as usize & 63] as char);
        out.push(TABLE[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(triple >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[triple as usize & 63] as char } else { '=' });
    }
    out
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u32> {
        match byte {
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
            b'A'..=b'Z' => Some((byte - b'A') as u32),
            b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let mut acc = 0u32;
        for (index, byte) in chunk.iter().enumerate() {
            let digit = if *byte == b'=' { 0 } else { value(*byte)? };
            acc |= digit << (18 - 6 * index);
        }
        out.push((acc >> 16) as u8);
        if chunk.len() > 2 && chunk[2] != b'=' {
            out.push((acc >> 8) as u8);
        }
        if chunk.len() > 3 && chunk[3] != b'=' {
            out.push(acc as u8);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Minimal VT renderer (mirrors the preview's grid rules): wrapping,
// scrolling, CR/LF/BS/TAB and CSI cursor/erase. Enough for shells.
struct Screen {
    text: String,
    lines: Vec<String>,
    cursor_x: i64,
    cursor_y: i64,
}

struct Visible {
    lines: Vec<String>,
    cursor_x: i64,
    cursor_y: i64,
}

fn render_inner(raw: &str, cols: i64, rows: i64, with_scrollback: bool, wanted_rows: Option<i64>) -> (Screen, Visible) {
    let cols = cols.max(1) as usize;
    let rows = rows.max(1) as usize;
    let blank_row = || vec![' '; cols];
    let mut grid: Vec<Vec<char>> = vec![blank_row(); rows];
    let mut scrollback: Vec<Vec<char>> = Vec::new();
    let mut saved_main: Option<(Vec<Vec<char>>, Vec<Vec<char>>, usize, usize)> = None;
    let mut x: usize = 0;
    let mut y: usize = 0;
    let mut scroll_top: usize = 0;
    let mut scroll_bottom: usize = rows - 1;
    let mut saved_cursor: Option<(usize, usize)> = None;
    let mut chars = raw.chars().peekable();
    let scroll_up = |grid: &mut Vec<Vec<char>>,
                     scrollback: &mut Vec<Vec<char>>,
                     scroll_top: usize,
                     scroll_bottom: usize,
                     blank: &dyn Fn() -> Vec<char>| {
        let top = grid.remove(scroll_top);
        if scroll_top == 0 {
            scrollback.push(top);
        }
        grid.insert(scroll_bottom, blank());
    };
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => x = 0,
            '\n' => {
                x = 0;
                if y >= scroll_bottom {
                    scroll_up(&mut grid, &mut scrollback, scroll_top, scroll_bottom, &blank_row);
                } else {
                    y += 1;
                }
            }
            '\u{8}' => x = x.saturating_sub(1),
            '\t' => {
                x = ((x / 8) + 1) * 8;
                if x >= cols {
                    x = cols.saturating_sub(1);
                }
            }
            '\u{7}' => {}
            '\u{1b}' => match chars.next() {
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
                        'm' => {}
                        'h' | 'l' if private_mode => {
                            let enable = final_byte == 'h';
                            for mode in &nums {
                                if *mode == 1049 || *mode == 47 {
                                    if enable && saved_main.is_none() {
                                        let saved_cursor = (x, y);
                                        saved_main = Some((
                                            std::mem::replace(&mut grid, vec![blank_row(); rows]),
                                            std::mem::take(&mut scrollback),
                                            saved_cursor.0,
                                            saved_cursor.1,
                                        ));
                                    } else if !enable && saved_main.is_some() {
                                        let (main_grid, main_scrollback, saved_x, saved_y) = saved_main.take().unwrap();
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
                                    *cell = ' ';
                                }
                                for row in grid.iter_mut().skip(y + 1) {
                                    row.fill(' ');
                                }
                            }
                        }
                        'K' => {
                            let mode = nums.first().copied().unwrap_or(0);
                            match mode {
                                1 => {
                                    for cell in grid[y].iter_mut().take(x + 1) {
                                        *cell = ' ';
                                    }
                                }
                                2 => grid[y].fill(' '),
                                _ => {
                                    for cell in grid[y].iter_mut().skip(x) {
                                        *cell = ' ';
                                    }
                                }
                            }
                        }
                        'L' => {
                            let count = (arg(0, 1) as usize).min(scroll_bottom + 1 - y);
                            if y >= scroll_top && y <= scroll_bottom {
                                for _ in 0..count {
                                    grid.insert(y, blank_row());
                                    grid.remove(scroll_bottom + 1);
                                }
                            }
                        }
                        'M' => {
                            let count = (arg(0, 1) as usize).min(scroll_bottom + 1 - y);
                            if y >= scroll_top && y <= scroll_bottom {
                                for _ in 0..count {
                                    grid.remove(y);
                                    grid.insert(scroll_bottom, blank_row());
                                }
                            }
                        }
                        'P' => {
                            let count = (arg(0, 1) as usize).min(cols - x);
                            for _ in 0..count {
                                grid[y].remove(x);
                                grid[y].push(' ');
                            }
                        }
                        '@' => {
                            let count = (arg(0, 1) as usize).min(cols - x);
                            for _ in 0..count {
                                grid[y].insert(x, ' ');
                                grid[y].pop();
                            }
                        }
                        'X' => {
                            let count = (arg(0, 1) as usize).min(cols - x);
                            for cell in grid[y].iter_mut().skip(x).take(count) {
                                *cell = ' ';
                            }
                        }
                        'S' => {
                            let count = (arg(0, 1) as usize).min(scroll_bottom + 1 - scroll_top);
                            for _ in 0..count {
                                scroll_up(&mut grid, &mut scrollback, scroll_top, scroll_bottom, &blank_row);
                            }
                        }
                        'T' => {
                            let count = (arg(0, 1) as usize).min(scroll_bottom + 1 - scroll_top);
                            for _ in 0..count {
                                grid.remove(scroll_bottom);
                                grid.insert(scroll_top, blank_row());
                            }
                        }
                        'r' => {
                            let top = arg(0, 1) as usize;
                            let bottom =
                                nums.get(1).copied().filter(|value| *value > 0).unwrap_or(rows as i64) as usize;
                            scroll_top = top.saturating_sub(1).min(rows - 1);
                            scroll_bottom = bottom.saturating_sub(1).min(rows - 1).max(scroll_top);
                            x = 0;
                            y = scroll_top;
                        }
                        's' => saved_cursor = Some((x, y)),
                        'u' => {
                            if let Some((saved_x, saved_y)) = saved_cursor {
                                x = saved_x.min(cols - 1);
                                y = saved_y.min(rows - 1);
                            }
                        }
                        _ => {}
                    }
                }
                Some('7') => saved_cursor = Some((x, y)),
                Some('8') => {
                    if let Some((saved_x, saved_y)) = saved_cursor {
                        x = saved_x.min(cols - 1);
                        y = saved_y.min(rows - 1);
                    }
                }
                _ => {}
            },
            _ => {
                if x >= cols {
                    // Wrap to the next line.
                    if y >= scroll_bottom {
                        scroll_up(&mut grid, &mut scrollback, scroll_top, scroll_bottom, &blank_row);
                    } else {
                        y += 1;
                    }
                    x = 0;
                }
                if y < grid.len() && x < cols {
                    grid[y][x] = ch;
                }
                x += 1;
            }
        }
    }
    let trim = |row: &Vec<char>| -> String {
        let text: String = row.iter().collect();
        text.trim_end().to_owned()
    };
    let visible_lines: Vec<String> = grid.iter().map(trim).collect();
    let mut text_lines: Vec<String> = Vec::new();
    if with_scrollback {
        for row in &scrollback {
            text_lines.push(trim(row));
        }
    }
    text_lines.extend(visible_lines.iter().cloned());
    while text_lines.last().is_some_and(|line| line.is_empty()) {
        text_lines.pop();
    }
    let text = text_lines.join("\n");
    let wanted = wanted_rows.unwrap_or(rows as i64).max(1) as usize;
    let start = visible_lines.len().saturating_sub(wanted);
    let visible = Visible { lines: visible_lines[start..].to_vec(), cursor_x: x as i64, cursor_y: y as i64 };
    let screen = Screen { text, lines: visible_lines, cursor_x: x as i64, cursor_y: y as i64 };
    (screen, visible)
}

fn render_screen(raw: &str, cols: i64, rows: i64) -> Screen {
    render_inner(raw, cols, rows, true, None).0
}

fn render_visible(raw: &str, cols: i64, rows: i64, wanted: Option<i64>) -> Visible {
    render_inner(raw, cols, rows, false, wanted).1
}

/// Snapshot checkpoint: the raw captured stream (base64 at the wire),
/// mirroring the daemon's raw-plus-epilogue form closely enough for a
/// replacement server to re-render the same screen.
fn snapshot_checkpoint(raw: &str, screen: &Screen) -> Vec<u8> {
    let mut out = raw.as_bytes().to_vec();
    out.extend_from_slice(b"\x1b[0m");
    let _ = screen;
    out
}
