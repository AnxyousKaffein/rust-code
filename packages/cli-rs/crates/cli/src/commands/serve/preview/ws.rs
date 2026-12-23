//! Minimal RFC6455 server for PTY connect upgrades: peek the request head,
//! complete the handshake, replay captured output (chunked at 64 KiB like TS
//! `PtyProtocol.chunks`), send the cursor meta frame (0x00 + JSON), then
//! stream appended output and forward client frames to the PTY stdin.

use std::collections::HashMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use opencode_util::error;
use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

use super::machine;
use super::pty;
use super::session_store::Store;

/// One ordered binary-message carrier for a machine link (TS
/// `Link.Carrier`): the WebSocket route and the Iroh QUIC stream both
/// carry the same Noise_XX handshake and framed messages, differing
/// only in how a message is delimited on the wire. `describe` mirrors
/// TS: the transport description read at list time.
pub(super) trait LinkCarrier: Sized + Send {
    type ReadHalf: LinkReadHalf + Send + 'static;
    type WriteHalf: LinkWriteHalf + Send + 'static;

    fn describe(&self) -> Option<serde_json::Value>;
    fn describe_transport(&self) -> Option<opencode_api_types::MachineTransport> {
        let value = self.describe()?;
        serde_json::from_value(value).ok()
    }
    fn split(self) -> (Self::ReadHalf, Self::WriteHalf);
}

/// Reading half of a link carrier: ordered binary messages.
pub(super) trait LinkReadHalf: Unpin {
    fn next_message(&mut self) -> impl std::future::Future<Output = Option<Vec<u8>>> + Send;
}

/// Writing half of a link carrier: ordered binary messages.
pub(super) trait LinkWriteHalf: Unpin {
    fn write_message(&mut self, message: &[u8]) -> impl std::future::Future<Output = Result<(), ()>> + Send;
}

/// WebSocket carrier: binary frames (opcode 2), ping skipped, any
/// other frame ends the carrier (TS: a text message ends it).
pub(super) struct WsCarrier {
    socket: TcpStream,
    pending: Vec<u8>,
}

impl WsCarrier {
    pub(super) fn new(socket: TcpStream, pending: Vec<u8>) -> Self {
        Self { socket, pending }
    }
}

pub(super) struct WsReadHalf {
    read: tokio::io::ReadHalf<TcpStream>,
    pending: Vec<u8>,
}

pub(super) struct WsWriteHalf {
    write: tokio::io::WriteHalf<TcpStream>,
}

impl LinkReadHalf for WsReadHalf {
    async fn next_message(&mut self) -> Option<Vec<u8>> {
        next_binary(&mut self.read, &mut self.pending).await
    }
}

impl LinkWriteHalf for WsWriteHalf {
    async fn write_message(&mut self, message: &[u8]) -> Result<(), ()> {
        self.write.write_all(&frame(2, message)).await.map_err(|_| ())
    }
}

impl LinkCarrier for WsCarrier {
    type ReadHalf = WsReadHalf;
    type WriteHalf = WsWriteHalf;

    fn describe(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "type": "websocket" }))
    }

    fn split(self) -> (WsReadHalf, WsWriteHalf) {
        let (read, write) = tokio::io::split(self.socket);
        (WsReadHalf { read, pending: self.pending }, WsWriteHalf { write })
    }
}

/// Iroh QUIC carrier (TS `Iroh.carrier`): each message the WebSocket
/// route carries as one binary message is a 2-byte big-endian length
/// plus its bytes on one bidirectional stream. Reads ask the stream
/// for the next chunk and reassemble across partial reads, holding
/// back at most one extra message (TS `held`/`offset`/`end`).
#[cfg(feature = "native-stdio-preview")]
pub(super) struct IrohCarrier {
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    connection: iroh::endpoint::Connection,
}

#[cfg(feature = "native-stdio-preview")]
pub(super) struct IrohReadHalf {
    recv: iroh::endpoint::RecvStream,
    held: Vec<u8>,
    offset: usize,
    end: usize,
}

#[cfg(feature = "native-stdio-preview")]
pub(super) struct IrohWriteHalf {
    send: iroh::endpoint::SendStream,
}

#[cfg(feature = "native-stdio-preview")]
impl IrohReadHalf {
    async fn fill(&mut self, need: usize) -> Option<()> {
        while self.end - self.offset < need {
            let mut buf = vec![0u8; 64 * 1024];
            let read = self.recv.read(&mut buf).await.ok()??;
            if read == 0 {
                return None;
            }
            buf.truncate(read);
            if self.held.len() - self.end < buf.len() {
                let needed = (self.end - self.offset + buf.len()).max(need);
                let mut next = vec![0u8; needed.max(self.held.len())];
                next[..self.end - self.offset].copy_from_slice(&self.held[self.offset..self.end]);
                self.held = next;
                self.end -= self.offset;
                self.offset = 0;
            }
            self.held[self.end..self.end + buf.len()].copy_from_slice(&buf);
            self.end += buf.len();
        }
        Some(())
    }
}

#[cfg(feature = "native-stdio-preview")]
impl LinkReadHalf for IrohReadHalf {
    async fn next_message(&mut self) -> Option<Vec<u8>> {
        self.fill(2).await?;
        let len = u16::from_be_bytes([self.held[self.offset], self.held[self.offset + 1]]) as usize;
        self.fill(2 + len).await?;
        let message = self.held[self.offset + 2..self.offset + 2 + len].to_vec();
        self.offset += 2 + len;
        if self.offset == self.end {
            self.offset = 0;
            self.end = 0;
        }
        Some(message)
    }
}

#[cfg(feature = "native-stdio-preview")]
impl LinkWriteHalf for IrohWriteHalf {
    async fn write_message(&mut self, message: &[u8]) -> Result<(), ()> {
        if message.len() > u16::MAX as usize {
            return Err(());
        }
        let mut framed = Vec::with_capacity(message.len() + 2);
        framed.extend_from_slice(&(message.len() as u16).to_be_bytes());
        framed.extend_from_slice(message);
        self.send.write_all(&framed).await.map_err(|_| ())
    }
}

#[cfg(feature = "native-stdio-preview")]
impl IrohCarrier {
    pub(super) fn new(
        send: iroh::endpoint::SendStream,
        recv: iroh::endpoint::RecvStream,
        connection: iroh::endpoint::Connection,
    ) -> Self {
        Self { send, recv, connection }
    }
}

#[cfg(feature = "native-stdio-preview")]
fn readings_route(relayed: bool, rtt_micros: u64) -> Option<opencode_api_types::MachineTransportIrohRoute> {
    Some(opencode_api_types::MachineTransportIrohRoute {
        path: if relayed {
            opencode_api_types::MachineTransportIrohRoutePath::Relayed
        } else {
            opencode_api_types::MachineTransportIrohRoutePath::Direct
        },
        rtt: rtt_micros as f64 / 1000.0,
    })
}

impl LinkCarrier for IrohCarrier {
    type ReadHalf = IrohReadHalf;
    type WriteHalf = IrohWriteHalf;

    fn describe(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "type": "iroh" }))
    }

    fn split(self) -> (IrohReadHalf, IrohWriteHalf) {
        (IrohReadHalf { recv: self.recv, held: Vec::new(), offset: 0, end: 0 }, IrohWriteHalf { send: self.send })
    }

    fn describe_transport(&self) -> Option<opencode_api_types::MachineTransport> {
        // TS: selected path if any, else direct before relayed, then
        // lowest RTT. No path yet means a bare iroh description.
        let paths = self.connection.paths();
        let entries: Vec<(bool, bool, u64)> =
            paths.iter().map(|p| (p.is_selected(), p.is_relay(), p.rtt().as_micros() as u64)).collect();
        let chosen = entries
            .iter()
            .find(|(selected, _, _)| *selected)
            .or_else(|| entries.iter().min_by_key(|(_, relay, rtt)| (*relay as u8, *rtt)));
        let route = chosen.and_then(|(_, relay, rtt)| readings_route(*relay, *rtt));
        Some(opencode_api_types::MachineTransport::Iroh(opencode_api_types::MachineTransportIroh {
            r#type: opencode_api_types::tag::Iroh,
            route,
        }))
    }
}

const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const REPLAY_CHUNK: usize = 64 * 1024;

fn accept_key(client_key: &str) -> String {
    let input = format!("{client_key}{GUID}");
    STANDARD.encode(digest(&SHA1_FOR_LEGACY_USE_ONLY, input.as_bytes()).as_ref())
}

fn parse_head(head: &str) -> Option<(String, HashMap<String, String>)> {
    let mut lines = head.lines();
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_lowercase(), value.trim().to_owned());
        }
    }
    Some((format!("{method} {path}"), headers))
}

fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers.get(name).map(String::as_str)
}

pub(super) async fn is_pty_upgrade_head(socket: &TcpStream) -> bool {
    let mut buf = [0u8; 4096];
    let Ok(read) = socket.peek(&mut buf).await else { return false };
    if read == 0 {
        return false;
    }
    let text = String::from_utf8_lossy(&buf[..read]);
    let Some((first, headers)) = parse_head(&text) else { return false };
    let path = first.split_whitespace().nth(1).unwrap_or("");
    let is_pty_connect = (path.starts_with("/api/pty/") && path.contains("/connect"))
        || (path.starts_with("/api/experimental/persistent-pty/") && path.contains("/connect"))
        || path.starts_with("/api/experimental/machine/link")
        || path.starts_with("/api/experimental/client-mcp");
    is_pty_connect
        && header(&headers, "upgrade").is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
        && header(&headers, "sec-websocket-key").is_some()
}

fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 10);
    out.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        out.push(len as u8);
    } else if len <= u16::MAX as usize {
        out.push(126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

fn query_param(path: &str, name: &str) -> Option<String> {
    let query = path.split_once('?').map(|(_, query)| query)?;
    url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

/// `GET /api/experimental/persistent-pty/:ptyID/connect` (WS): ticket-gated
/// attach with `attached` + replay + `replay_complete` frames (TS
/// `persistentPty.connect`). Observers never write input; controllers do.
async fn serve_persistent_attach(
    mut socket: TcpStream,
    path: &str,
    headers: &HashMap<String, String>,
    pty_id: &str,
) -> error::Result<()> {
    if let Some(ticket) = query_param(path, "ticket") {
        let raw_query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
        let directory = super::location::requested(Some(raw_query), None).map(|(_, root)| root).ok();
        if !super::tickets::consume(&ticket, &format!("pty:{pty_id}"), directory.as_deref()) {
            let _ = socket.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
            return Ok(());
        }
    }
    let cursor_raw = query_param(path, "cursor").unwrap_or_else(|| "0".to_owned());
    let Ok(cursor) = cursor_raw.parse::<i64>() else {
        let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    };
    if cursor < 0 {
        let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    }
    let observer = query_param(path, "role").as_deref() == Some("observer");
    let attachment_id = query_param(path, "attachment_id")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| opencode_local::id::v4());
    let framed_input = query_param(path, "input_protocol").as_deref() == Some("1");
    let Some((info, generation, replay, requested, available, end_offset, _pty_end, _truncated)) =
        pty::attach_persistent(pty_id, cursor, !observer).await
    else {
        let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    };
    let client_key = header(headers, "sec-websocket-key").unwrap_or("").to_owned();
    let accept = accept_key(&client_key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    socket.write_all(handshake.as_bytes()).await?;
    let attached = serde_json::json!({
        "type": "attached",
        "attachmentID": attachment_id,
        "inputProtocol": if framed_input { 1 } else { 0 },
        "info": info,
        "role": if observer { "observer" } else { "controller" },
        "generation": generation,
        "replay": {
            "requestedOffset": requested,
            "availableOffset": available,
            "endOffset": end_offset,
            "truncated": false,
        },
    });
    if socket.write_all(&frame(1, attached.to_string().as_bytes())).await.is_err() {
        return Ok(());
    }
    if !replay.is_empty() && socket.write_all(&frame(2, &replay)).await.is_err() {
        return Ok(());
    }
    let complete = serde_json::json!({ "type": "replay_complete", "endOffset": end_offset });
    if socket.write_all(&frame(1, complete.to_string().as_bytes())).await.is_err() {
        return Ok(());
    }
    let mut sent = end_offset;
    let mut pending: Vec<u8> = Vec::new();
    loop {
        let frame_fut = read_frame_buffered(&mut socket, &mut pending);
        match tokio::time::timeout(std::time::Duration::from_millis(200), frame_fut).await {
            Ok(Some((opcode, payload))) => match opcode {
                8 => break,
                9 => {
                    let _ = socket.write_all(&frame(10, &payload)).await;
                }
                1 | 2 if !observer => {
                    if framed_input && payload.len() >= 5 {
                        // [type][cols u16][rows u16][data...]: type 1 = input.
                        if payload[0] == 1 {
                            let data = &payload[5..];
                            if let Ok(text) = std::str::from_utf8(data) {
                                pty::write_input(pty_id, text).await;
                            }
                        }
                    } else if let Ok(text) = std::str::from_utf8(&payload) {
                        pty::write_input(pty_id, text).await;
                    }
                }
                _ => {}
            },
            Ok(None) => break,
            Err(_) => {}
        }
        if let Some((fresh, end)) = pty::attach_fresh_pty(pty_id, sent).await {
            if end > sent {
                for chunk in fresh.chunks(REPLAY_CHUNK) {
                    if socket.write_all(&frame(2, chunk)).await.is_err() {
                        return Ok(());
                    }
                }
                sent = end;
            }
        } else {
            let _ = socket.write_all(&frame(8, &1000u16.to_be_bytes())).await;
            break;
        }
    }
    Ok(())
}

pub(super) async fn serve_pty_upgrade(mut socket: TcpStream, store: &Store) -> error::Result<()> {
    // Machine link and client-MCP attach are handled by their own minimal
    // paths below (peeked on the same raw socket).
    {
        let mut peek_buf = [0u8; 4096];
        if let Ok(read) = socket.peek(&mut peek_buf).await
            && read > 0
        {
            let text = String::from_utf8_lossy(&peek_buf[..read]).into_owned();
            if let Some((first, _headers)) = parse_head(&text) {
                let path = first.split_whitespace().nth(1).unwrap_or("").split('?').next().unwrap_or("");
                if path == "/api/experimental/machine/link" {
                    return serve_machine_link(socket, &text, store).await;
                }
                if path == "/api/experimental/client-mcp" {
                    return serve_mcp_client(socket, &text, store).await;
                }
            }
        }
    }
    let mut buf = [0u8; 8192];
    let read = socket.read(&mut buf).await.unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..read]).into_owned();
    let Some((first, headers)) = parse_head(&text) else { return Ok(()) };
    let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
    // /api/pty/:ptyID/connect
    let bare_path = path.split('?').next().unwrap_or(&path).to_owned();
    if let Some(rest) = bare_path.strip_prefix("/api/experimental/persistent-pty/") {
        let Some(pty_id) = rest.strip_suffix("/connect").map(ToOwned::to_owned) else { return Ok(()) };
        return serve_persistent_attach(socket, &path, &headers, &pty_id).await;
    }
    let Some(pty_id) =
        bare_path.strip_prefix("/api/pty/").and_then(|rest| rest.strip_suffix("/connect")).map(ToOwned::to_owned)
    else {
        return Ok(());
    };
    let _ = store;
    // Single-use ticket (TS `pty.connect`): a present `?ticket=` must consume
    // against scope `pty:<id>` + the request directory; refusal is 403-empty.
    // Without a ticket the upgrade already passed Basic auth above.
    if let Some(ticket) = query_param(&path, "ticket") {
        // Same resolution as emission (`located`): query directory, else cwd.
        let raw_query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
        let directory = super::location::requested(Some(raw_query), None).map(|(_, root)| root).ok();
        if !super::tickets::consume(&ticket, &format!("pty:{pty_id}"), directory.as_deref()) {
            let _ = socket.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
            return Ok(());
        }
    }
    if !pty::exists(&pty_id).await {
        let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    }
    let client_key = header(&headers, "sec-websocket-key").unwrap_or("").to_owned();
    let accept = accept_key(&client_key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    socket.write_all(handshake.as_bytes()).await?;

    let cursor: Option<i64> = query_param(&path, "cursor").and_then(|value| value.parse().ok());
    let Some((replay, absolute)) = pty::attach_replay(&pty_id, cursor).await else {
        // Exited between check and attach: close 4404 like TS.
        let _ = socket.write_all(&frame(8, &4404u16.to_be_bytes())).await;
        return Ok(());
    };
    for chunk in replay.as_bytes().chunks(REPLAY_CHUNK) {
        if socket.write_all(&frame(1, chunk)).await.is_err() {
            return Ok(());
        }
    }
    let meta = format!("{{\"cursor\":{absolute}}}");
    let mut meta_frame = vec![0u8];
    meta_frame.extend_from_slice(meta.as_bytes());
    if socket.write_all(&frame(2, &meta_frame)).await.is_err() {
        return Ok(());
    }

    // Frame loop: client text/binary -> PTY stdin; ping -> pong; close -> end.
    // Live tailing happens by re-reading the capture file between frame reads
    // with a short timeout.
    let mut sent = absolute;
    let mut pending: Vec<u8> = Vec::new();
    if read > text.find("\r\n\r\n").map(|index| index + 4).unwrap_or(text.len()) {
        let start = text.find("\r\n\r\n").map(|index| index + 4).unwrap_or(text.len());
        pending.extend_from_slice(&buf[start..read]);
    }
    loop {
        let frame_fut = read_frame_buffered(&mut socket, &mut pending);
        match tokio::time::timeout(std::time::Duration::from_millis(200), frame_fut).await {
            Ok(Some((opcode, payload))) => match opcode {
                8 => break,
                9 => {
                    let _ = socket.write_all(&frame(10, &payload)).await;
                }
                1 | 2 => {
                    if let Ok(text) = String::from_utf8(payload.clone()) {
                        pty::write_input(&pty_id, &text).await;
                    } else if let Ok(text) = std::str::from_utf8(&payload) {
                        pty::write_input(&pty_id, text).await;
                    }
                }
                _ => {}
            },
            Ok(None) => break,
            Err(_) => {}
        }
        // Tail new output.
        if let Some((fresh, end)) = pty::attach_replay(&pty_id, Some(sent)).await {
            if end > sent {
                for chunk in fresh.as_bytes().chunks(REPLAY_CHUNK) {
                    if socket.write_all(&frame(1, chunk)).await.is_err() {
                        return Ok(());
                    }
                }
                sent = end;
            }
        } else {
            // Exited: flush remaining then close 1000.
            let _ = socket.write_all(&frame(8, &1000u16.to_be_bytes())).await;
            break;
        }
    }
    Ok(())
}

/// `GET /api/experimental/machine/link` (WS): behind the `machines` flag
/// (on by default in dev builds, read from the global-config location like
/// TS). Without the flag the route does not exist (404 empty). With it, the
/// upgrade is accepted and the Noise_XX responder runs (TS `Link.serve`):
/// msg1 (32 B) → msg2 (192 B, home Ed25519 proof) → msg3 (193 B, worker
/// Ed25519 proof + join flag/secret) → welcome (transport-encrypted) → the
/// worker's framed hello. Every refusal is a bare close 1008 with no reason
/// and no extra frames, exactly like TS.
async fn serve_machine_link(mut socket: TcpStream, head: &str, store: &Store) -> error::Result<()> {
    let Some((_first, headers)) = parse_head(head) else { return Ok(()) };
    let global_root = super::global_config_root("");
    let enabled = super::flag::enabled(&global_root, "machines").await;
    if !enabled {
        let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    }
    // Consume the peeked request head (peek does not consume).
    let mut buf = [0u8; 8192];
    let read = socket.read(&mut buf).await.unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..read]).into_owned();
    let mut pending: Vec<u8> = Vec::new();
    if let Some(end) = text.find("\r\n\r\n") {
        pending.extend_from_slice(&buf[end + 4..read]);
    }
    let client_key = header(&headers, "sec-websocket-key").unwrap_or("").to_owned();
    let accept = accept_key(&client_key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if socket.write_all(handshake.as_bytes()).await.is_err() {
        return Ok(());
    }
    // Whole responder inside the 10s deadline (TS `Link.serve` timeout).
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        machine_link_responder(WsCarrier::new(socket, pending), store),
    )
    .await;
    match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(mut write_half)) => {
            // Refused: bare policy close, nothing more.
            let _ = write_half.write.write_all(&frame(8, &1008u16.to_be_bytes())).await;
            Ok(())
        }
        Err(_) => Ok(()),
    }
}

/// Shared state of the one iroh bind per process (TS
/// `Effect.cached` in `MachineHandler`): whether it bound, and the
/// custom relays it carries into join strings (`None` = n0 defaults).
#[cfg(feature = "native-stdio-preview")]
static IROH_STATE: std::sync::OnceLock<std::sync::Mutex<Option<Option<Vec<String>>>>> = std::sync::OnceLock::new();

#[cfg(feature = "native-stdio-preview")]
fn iroh_state() -> &'static std::sync::Mutex<Option<Option<Vec<String>>>> {
    IROH_STATE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Whether the iroh endpoint bound, and its custom relays if any
/// (`Some(None)` bound with n0 defaults, `Some(Some(urls))` custom,
/// `None` not bound). Read by machine `add` for the join `reach`.
#[cfg(feature = "native-stdio-preview")]
pub(super) fn iroh_bound_relays() -> Option<Option<Vec<String>>> {
    iroh_state().lock().ok().and_then(|guard| guard.clone())
}

/// Waits (bounded) for the shared bind to land, like TS `add` yielding
/// the cached `iroh` effect. The eager spawn at serve start races the
/// first `add`; without the wait a cold N0 bind would be missed.
#[cfg(feature = "native-stdio-preview")]
pub(super) async fn await_iroh_bound() -> Option<Option<Vec<String>>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if let Some(value) = iroh_bound_relays() {
            return Some(value);
        }
        if std::time::Instant::now() >= deadline {
            return iroh_bound_relays();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[cfg(feature = "native-stdio-preview")]
fn set_iroh_bound(relays: Option<Vec<String>>) {
    if let Ok(mut guard) = iroh_state().lock() {
        *guard = Some(relays);
    }
}

/// Machine Iroh endpoint (TS `Iroh.listen`): binds the home endpoint
/// (endpoint id = the join strings' `home` key) with ALPN
/// `opencode-link/1` and serves every link that arrives on it through
/// the same responder as the WebSocket route. Preset by
/// `experimental.machine_relays`: unset -> N0 (public relays +
/// pkarr DNS lookup, so workers resolve the endpoint id); `false` or
/// empty -> N0DisableRelay (direct UDP only, lookup still on);
/// a list -> N0 with `RelayMode::custom` over exactly those URLs
/// (an unparsable list falls back to no-custom, like TS's
/// config-read failure default). The loopback test bind
/// (`OPENCODE_IROH_LOOPBACK=1`, TS `Testing.offline`) stays Minimal.
/// A bind failure leaves WebSocket-only service, exactly like TS
/// without its binding.
#[cfg(feature = "native-stdio-preview")]
pub(super) async fn serve_iroh_endpoint(store: Store) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use iroh::{RelayMode, SecretKey, endpoint::presets};

    let seed =
        machine::home_seed().map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.to_string().into() })?;
    let loopback = std::env::var_os("OPENCODE_IROH_LOOPBACK").is_some_and(|v| v == "1");
    let configured = if loopback { None } else { machine::machine_relays().await };
    let (mut builder, bound_relays) = if loopback {
        (
            iroh::Endpoint::builder(presets::Minimal)
                .secret_key(SecretKey::from_bytes(&seed))
                .alpns(vec![b"opencode-link/1".to_vec()]),
            None,
        )
    } else {
        match &configured {
            Some(Some(urls)) => {
                let relays: Vec<iroh::RelayUrl> = urls.iter().filter_map(|u| u.parse().ok()).collect();
                let effective = if relays.is_empty() { None } else { Some(urls.clone()) };
                (
                    iroh::Endpoint::builder(presets::N0)
                        .secret_key(SecretKey::from_bytes(&seed))
                        .alpns(vec![b"opencode-link/1".to_vec()])
                        .relay_mode(RelayMode::custom(relays)),
                    effective,
                )
            }
            Some(None) => (
                iroh::Endpoint::builder(presets::N0DisableRelay)
                    .secret_key(SecretKey::from_bytes(&seed))
                    .alpns(vec![b"opencode-link/1".to_vec()]),
                None,
            ),
            None => (
                iroh::Endpoint::builder(presets::N0)
                    .secret_key(SecretKey::from_bytes(&seed))
                    .alpns(vec![b"opencode-link/1".to_vec()]),
                None,
            ),
        }
    };
    if loopback {
        builder = builder.bind_addr("127.0.0.1:0")?;
    }
    let endpoint = builder.bind().await?;
    set_iroh_bound(bound_relays);
    if loopback {
        eprintln!("opencode-iroh-endpoint: {:?}", endpoint.addr());
    }
    let handshakes = std::sync::Arc::new(tokio::sync::Semaphore::new(32));
    loop {
        let Some(incoming) = endpoint.accept().await else { break };
        let Ok(permit) = handshakes.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let store = store.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let accepting = match incoming.accept() {
                Ok(accepting) => accepting,
                Err(_) => return,
            };
            let connection = match tokio::time::timeout(std::time::Duration::from_secs(10), accepting).await {
                Ok(Ok(connection)) => connection,
                _ => return,
            };
            let (send, recv) =
                match tokio::time::timeout(std::time::Duration::from_secs(10), connection.accept_bi()).await {
                    Ok(Ok(pair)) => pair,
                    _ => return,
                };
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                machine_link_responder(IrohCarrier::new(send, recv, connection), &store),
            )
            .await;
        });
    }
    Ok(())
}

/// The Noise_XX responder + hello gate over any link carrier.
/// `Err(())` = refused (the WS layer writes its bare 1008 close;
/// other carriers just drop); `Ok(())` = link served until close.
async fn machine_link_responder<C: LinkCarrier>(carrier: C, store: &Store) -> Result<(), C::WriteHalf> {
    // TS reads the description at list time; capture it from the
    // carrier before splitting (QUIC paths may still settle after,
    // the value mirrors the connection at hello time).
    let connection = carrier.describe_transport();
    let (mut read_half, mut write_half) = carrier.split();
    use super::machine::noise::{Handshake, Transport, generate_key_pair};

    const PROLOGUE: &[u8] = b"opencode-link-v1";
    const HOME: &[u8] = b"opencode-link-v1/home:";
    const MACHINE: &[u8] = b"opencode-link-v1/machine:";
    const KEY: usize = 32;
    const SIGNATURE: usize = 64;
    const FIRST: usize = KEY;
    const SECOND: usize = KEY + KEY + 16 + (KEY + SIGNATURE) + 16;
    const THIRD: usize = KEY + 16 + (KEY + SIGNATURE + 1 + KEY) + 16;
    const REKEY_INTERVAL: u64 = 1 << 20;

    let home_public = match machine::home_public_key() {
        Ok(key) => key,
        Err(_) => return Err(write_half),
    };
    let local = generate_key_pair();
    let local_public = local.public;
    let mut noise = Handshake::new(false, PROLOGUE, local, None);

    // Message 1: exactly 32 bytes, else refused (TS `receive`).
    let Some(msg1) = read_half.next_message().await else { return Err(write_half) };
    if msg1.len() != FIRST {
        return Err(write_half);
    }
    if noise.read(&msg1).is_err() {
        return Err(write_half);
    }
    let Some(h1) = noise.hash() else { return Err(write_half) };

    // Message 2: e, s, { home key || sign(HOME || local static || h1) }.
    let mut signed_home = Vec::with_capacity(HOME.len() + KEY + 32);
    signed_home.extend_from_slice(HOME);
    signed_home.extend_from_slice(&local_public);
    signed_home.extend_from_slice(&h1);
    let signature = match machine::sign_home_identity(&signed_home) {
        Ok(signature) => signature,
        Err(_) => return Err(write_half),
    };
    let mut payload2 = Vec::with_capacity(KEY + SIGNATURE);
    payload2.extend_from_slice(&home_public);
    payload2.extend_from_slice(&signature);
    let msg2 = match noise.write(&payload2) {
        Ok(message) => message,
        Err(_) => return Err(write_half),
    };
    if msg2.len() != SECOND {
        return Err(write_half);
    }
    if write_half.write_message(&msg2).await.is_err() {
        return Err(write_half);
    }
    let Some(h2) = noise.hash() else { return Err(write_half) };

    // Message 3: s, { worker key || sign(MACHINE || remote static || h2) || flag || secret }.
    let Some(msg3) = read_half.next_message().await else { return Err(write_half) };
    if msg3.len() != THIRD {
        return Err(write_half);
    }
    let payload3 = match noise.read(&msg3) {
        Ok(payload) => payload,
        Err(_) => return Err(write_half),
    };
    if payload3.len() != KEY + SIGNATURE + 1 + KEY {
        return Err(write_half);
    }
    let Some(remote_static) = noise.remote_static() else { return Err(write_half) };
    let worker_key = &payload3[..KEY];
    let worker_signature = &payload3[KEY..KEY + SIGNATURE];
    let flag = payload3[KEY + SIGNATURE];
    let secret = &payload3[KEY + SIGNATURE + 1..];
    let mut signed_worker = Vec::with_capacity(MACHINE.len() + KEY + 32);
    signed_worker.extend_from_slice(MACHINE);
    signed_worker.extend_from_slice(&remote_static);
    signed_worker.extend_from_slice(&h2);
    if !machine::verify_worker_signature(worker_key, &signed_worker, worker_signature) {
        return Err(write_half);
    }
    if flag > 1 || (flag == 0 && !secret.iter().all(|byte| *byte == 0)) {
        return Err(write_half);
    }
    let key_b64 = machine::worker_key_b64(worker_key);
    let machine_id = match store.machine_identify(&key_b64).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            if flag != 1 {
                return Err(write_half);
            }
            let digest = machine::secret_digest(secret);
            let now = opencode_util::time::now_ms() as i64;
            match store.machine_join(&digest, &key_b64, now).await {
                Ok(Some(id)) => id,
                _ => return Err(write_half),
            }
        }
        Err(_) => return Err(write_half),
    };
    let transport: Transport = match noise.split(REKEY_INTERVAL) {
        Ok(transport) => transport,
        Err(_) => return Err(write_half),
    };
    let mut send = transport.send;
    let mut receive = transport.receive;
    let welcome = machine::welcome_name(&machine_id);
    let welcome_cipher = match send.encrypt(welcome.as_bytes()) {
        Ok(cipher) => cipher,
        Err(_) => return Err(write_half),
    };
    if write_half.write_message(&welcome_cipher).await.is_err() {
        return Err(write_half);
    }

    // First framed message must be the hello (TS serveWith).
    let Some(first) = read_framed_message_carrier(&mut read_half, &mut receive).await else {
        return Err(write_half);
    };
    let hello = Hello::parse(&first);
    match hello {
        HelloOutcome::Accepted(parsed) => {
            machine::record_online(
                &machine_id,
                machine::LiveState {
                    os: parsed.os.clone(),
                    arch: parsed.arch.clone(),
                    version: parsed.version.clone(),
                    home: parsed.home.clone(),
                    connection: connection.clone(),
                },
            )
            .await;
            if parsed.protocol == 4 {
                serve_mux_link(read_half, write_half, &machine_id, send, &mut receive).await;
            } else {
                drain_until_close(read_half, write_half, &machine_id, send, &mut receive).await;
            }
            machine::record_disconnected(&machine_id).await;
            Ok(())
        }
        HelloOutcome::Mismatch { worker } => {
            let reason = machine::refusal_protocol_mismatch(worker);
            machine::record_refused(&machine_id, reason.clone()).await;
            let mut refused = serde_json::json!({
                "type": "hello-refused",
                "reason": "protocol-mismatch",
                "minProtocol": 3,
                "maxProtocol": 4,
            });
            if worker < 3 {
                refused["recommendedVersion"] = serde_json::json!("0.2.0");
            }
            let _ = write_framed_message_carrier(&mut write_half, &mut send, refused.to_string().as_bytes()).await;
            Err(write_half)
        }
        HelloOutcome::Unreadable => {
            machine::record_refused(&machine_id, machine::refusal_protocol_error()).await;
            Err(write_half)
        }
    }
}

struct ParsedHello {
    protocol: i64,
    os: String,
    arch: String,
    version: Option<String>,
    home: Option<String>,
}

enum HelloOutcome {
    Accepted(ParsedHello),
    Mismatch { worker: i64 },
    Unreadable,
}

struct Hello;

impl Hello {
    fn parse(bytes: &[u8]) -> HelloOutcome {
        let Ok(text) = std::str::from_utf8(bytes) else { return HelloOutcome::Unreadable };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return HelloOutcome::Unreadable;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("hello") {
            return HelloOutcome::Unreadable;
        }
        let Some(protocol) = value.get("protocol").and_then(serde_json::Value::as_i64) else {
            return HelloOutcome::Unreadable;
        };
        if !(3..=4).contains(&protocol) {
            return HelloOutcome::Mismatch { worker: protocol };
        }
        // Full Hello validation (TS `decodeHello`): required strings, home pattern, processes array.
        let get_str = |name: &str| value.get(name).and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let (Some(os), Some(arch), Some(home), Some(_instance)) =
            (get_str("os"), get_str("arch"), get_str("home"), get_str("instance"))
        else {
            return HelloOutcome::Unreadable;
        };
        let home_ok = home.starts_with('/')
            || home.get(1..3).is_some_and(|drive| {
                drive.starts_with(':')
                    && home[..1].chars().all(|c| c.is_ascii_alphabetic())
                    && matches!(home.as_bytes().get(2), Some(b'\\' | b'/'))
            })
            || home.starts_with("\\\\");
        if !home_ok {
            return HelloOutcome::Unreadable;
        }
        if value.get("processes").and_then(serde_json::Value::as_array).is_none() {
            return HelloOutcome::Unreadable;
        }
        if let Some(shell) = value.get("shell")
            && !shell.is_null()
            && shell.as_str().is_none()
        {
            return HelloOutcome::Unreadable;
        }
        let version = value.get("version").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
        let home = get_str("home");
        HelloOutcome::Accepted(ParsedHello { protocol, os, arch, version, home })
    }
}

/// Next binary WS message payload, or `None` on close/transport end.
/// Text frames end the carrier here too (TS: a text message ends it).
async fn next_binary<R: tokio::io::AsyncRead + Unpin>(socket: &mut R, pending: &mut Vec<u8>) -> Option<Vec<u8>> {
    loop {
        match read_frame_buffered(socket, pending).await {
            Some((2, payload)) => return Some(payload),
            Some((9, _payload)) => continue,
            Some(_) | None => return None,
        }
    }
}

/// TS `Frames.read` over a link carrier: de-frame one application
/// message (tag 0 final / 1 more with a full 65,518-byte piece,
/// 160 MiB cap). Identical piece rules on every carrier.
async fn read_framed_message_carrier<R: LinkReadHalf + Unpin>(
    carrier: &mut R,
    receive: &mut super::machine::noise::TransportCipher,
) -> Option<Vec<u8>> {
    const PIECE: usize = 65_535 - 16 - 1;
    const MAX_MESSAGE: usize = 160 * 1024 * 1024;
    let mut pieces: Vec<u8> = Vec::new();
    loop {
        let ciphertext = carrier.next_message().await?;
        let frame = receive.decrypt(&ciphertext).ok()?;
        let (&tag, piece) = frame.split_first()?;
        if tag != 0 && (tag != 1 || frame.len() != PIECE + 1) {
            return None;
        }
        if pieces.len() + piece.len() > MAX_MESSAGE {
            return None;
        }
        pieces.extend_from_slice(piece);
        if tag == 0 {
            return Some(pieces);
        }
    }
}

/// TS `Frames.write` over a link carrier, for one application message.
async fn write_framed_message_carrier<W: LinkWriteHalf + Unpin>(
    carrier: &mut W,
    send: &mut super::machine::noise::TransportCipher,
    message: &[u8],
) -> Result<(), ()> {
    const PIECE: usize = 65_535 - 16 - 1;
    const MAX_MESSAGE: usize = 160 * 1024 * 1024;
    if message.len() > MAX_MESSAGE {
        return Err(());
    }
    let chunks = if message.is_empty() { 1 } else { message.len().div_ceil(PIECE) };
    for index in 0..chunks {
        let start = index * PIECE;
        let end = (start + PIECE).min(message.len());
        let piece = if message.is_empty() { &[][..] } else { &message[start..end] };
        let mut plain = Vec::with_capacity(piece.len() + 1);
        plain.push(if start + PIECE >= message.len() { 0 } else { 1 });
        plain.extend_from_slice(piece);
        let cipher = send.encrypt(&plain).map_err(|_| ())?;
        carrier.write_message(&cipher).await?;
    }
    Ok(())
}

/// Serve a protocol-3 link until the peer closes: one writer task encrypts
/// queued outbound messages (TS `Frames.open` outbox), the read side answers
/// pending RPCs by `req` (first `update` replies today; other worker
/// messages are dropped until their handlers land). Protocol-4 mux is a
/// later slice; frames on such a link are drained the same way for now.
async fn drain_until_close<R: LinkReadHalf + Unpin + Send + 'static, W: LinkWriteHalf + Unpin + Send + 'static>(
    mut read_half: R,
    mut write_half: W,
    machine_id: &str,
    send: super::machine::noise::TransportCipher,
    receive: &mut super::machine::noise::TransportCipher,
) {
    let (outbox_tx, mut outbox_rx) = tokio::sync::mpsc::unbounded_channel::<machine::Outbound>();
    machine::register_link(machine_id, false, outbox_tx).await;
    let writer = tokio::spawn(async move {
        let mut send = send;
        while let Some(outbound) = outbox_rx.recv().await {
            let machine::Outbound::Control(message) = outbound else { continue };
            if write_framed_message_carrier(&mut write_half, &mut send, &message).await.is_err() {
                break;
            }
        }
    });
    while let Some(bytes) = read_framed_message_carrier(&mut read_half, receive).await {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            machine::deliver_rpc(machine_id, value).await;
        }
    }
    writer.abort();
    machine::unregister_link(machine_id).await;
}

async fn serve_mux_link<R: LinkReadHalf + Unpin, W: LinkWriteHalf + Unpin>(
    mut read_half: R,
    mut write_half: W,
    machine_id: &str,
    send: super::machine::noise::TransportCipher,
    receive: &mut super::machine::noise::TransportCipher,
) {
    use super::machine::mux;

    let (outbox_tx, mut outbox_rx) = tokio::sync::mpsc::unbounded_channel::<machine::Outbound>();
    machine::register_link(machine_id, true, outbox_tx).await;

    // SETTINGS goes out immediately (tier0), before anything else.
    let settings = serde_json::json!({
        "version": 1,
        "controlCredit": mux::DEFAULT_CONTROL_CREDIT,
        "maxBulkPayload": mux::MAX_PAYLOAD,
        "channels": ["bulk-read", "bulk-write"],
    });
    let mut send_cipher = send;
    let mut send_credit: u64 = mux::INITIAL_CONTROL_CREDIT;
    let mut peer_settings = false;

    let settings_frame = match mux::encode(&mux::Frame::Settings(settings)) {
        Ok(bytes) => bytes,
        Err(_) => {
            machine::unregister_link(machine_id).await;
            return;
        }
    };
    match send_cipher.encrypt(&settings_frame) {
        Ok(cipher) => {
            if write_half.write_message(&cipher).await.is_err() {
                machine::unregister_link(machine_id).await;
                return;
            }
        }
        Err(_) => {
            machine::unregister_link(machine_id).await;
            return;
        }
    }

    // Outbound control pieces (whole messages) awaiting credit.
    let mut outbound: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut outbound_offset = 0usize;
    // Inbound control reassembly + credit bookkeeping (TS `ch1`).
    let mut recv_credit: u64 = mux::DEFAULT_CONTROL_CREDIT;
    let mut consumed: u64 = 0;
    let mut pending_in: Vec<u8> = Vec::new();
    let mut pending_in_bytes: usize = 0;

    let mut writer_done = false;
    loop {
        // Drain outbound control data while credit allows (tier1 after tier0
        // SETTINGS/WindowUpdate frames, which are written inline below).
        while !outbound.is_empty() && send_credit > 0 {
            let head_len = outbound.front().map(|m| m.len()).unwrap_or(0);
            let remaining = head_len - outbound_offset;
            let take = remaining.min(mux::MAX_PAYLOAD).min(send_credit as usize);
            let done = outbound_offset + take >= head_len;
            let piece: Vec<u8> = outbound.front().unwrap()[outbound_offset..outbound_offset + take].to_vec();
            if done {
                outbound.pop_front();
                outbound_offset = 0;
            } else {
                outbound_offset += take;
            }
            send_credit -= take as u64;
            let plaintext = match mux::encode(&mux::Frame::Data {
                channel_id: mux::CONTROL_CHANNEL,
                fin: false,
                msg_end: done,
                payload: piece,
            }) {
                Ok(bytes) => bytes,
                Err(_) => {
                    writer_done = true;
                    break;
                }
            };
            match send_cipher.encrypt(&plaintext) {
                Ok(cipher) => {
                    if write_half.write_message(&cipher).await.is_err() {
                        writer_done = true;
                        break;
                    }
                }
                Err(_) => {
                    writer_done = true;
                    break;
                }
            }
        }
        if writer_done {
            break;
        }
        // Select between outbound work and the next inbound frame: a poll
        // then a blocking read (the old shape) deadlocks when a control
        // message lands in the outbox while the read waits (the worker is
        // waiting for exactly that message).
        let received = tokio::select! {
            incoming = outbox_rx.recv() => {
                match incoming {
                    Some(machine::Outbound::Control(message)) => {
                        outbound.push_back(message);
                        continue;
                    }
                    Some(machine::Outbound::Frame(bytes)) => {
                        // Tier0/tier3 frame (OPEN, bulk DATA, RESET…): write now.
                        match send_cipher.encrypt(&bytes) {
                            Ok(cipher) => {
                                if write_half.write_message(&cipher).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                        continue;
                    }
                    None => break,
                }
            }
            bytes = read_half.next_message() => bytes,
        };
        let ciphertext = match received {
            Some(bytes) => bytes,
            None => break,
        };
        let plaintext = match receive.decrypt(&ciphertext) {
            Ok(plain) => plain,
            Err(_) => break,
        };
        if !mux::is_mux_frame(&plaintext) {
            break;
        }
        let decoded = match mux::decode(&plaintext) {
            Ok(frame) => frame,
            Err(_) => break,
        };
        match decoded {
            mux::Frame::Settings(value) => {
                if !peer_settings {
                    peer_settings = true;
                    if let Some(credit) = value.get("controlCredit").and_then(serde_json::Value::as_u64)
                        && credit > mux::INITIAL_CONTROL_CREDIT
                    {
                        let delta = credit - mux::INITIAL_CONTROL_CREDIT;
                        if send_credit + delta > mux::MAX_WINDOW {
                            break;
                        }
                        send_credit += delta;
                    }
                }
            }
            mux::Frame::WindowUpdate { channel_id, increment } => {
                if channel_id == mux::CONTROL_CHANNEL {
                    if send_credit + increment as u64 > mux::MAX_WINDOW {
                        break;
                    }
                    send_credit += increment as u64;
                } else {
                    machine::bulk_add_credit(machine_id, channel_id, increment).await;
                }
            }
            mux::Frame::OpenAck { channel_id, ack } => {
                if ack.get("ok") == Some(&serde_json::Value::Bool(true)) {
                    machine::deliver_open_ack(machine_id, channel_id, Ok(ack)).await;
                } else {
                    let failure = machine::ChannelFailure {
                        code: ack.get("code").and_then(serde_json::Value::as_u64).unwrap_or(4) as u8,
                        message: ack.get("message").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
                        fs_error: ack.get("fsError").cloned(),
                    };
                    machine::deliver_open_ack(machine_id, channel_id, Err(failure)).await;
                }
            }
            mux::Frame::Data { channel_id, fin, payload, .. } if channel_id != mux::CONTROL_CHANNEL => {
                if !machine::deliver_bulk_data(machine_id, channel_id, &payload, fin).await {
                    break;
                }
            }
            mux::Frame::Reset { channel_id, code, reason } => {
                machine::fail_bulk_channel(
                    machine_id,
                    channel_id,
                    machine::ChannelFailure {
                        code,
                        message: reason.unwrap_or_else(|| format!("Channel reset ({code})")),
                        fs_error: None,
                    },
                )
                .await;
            }
            mux::Frame::Data { channel_id, msg_end, payload, .. } if channel_id == mux::CONTROL_CHANNEL => {
                if payload.len() as u64 > recv_credit {
                    break;
                }
                recv_credit -= payload.len() as u64;
                pending_in_bytes += payload.len();
                if pending_in_bytes > mux::MAX_CONTROL_MESSAGE {
                    break;
                }
                pending_in.extend_from_slice(&payload);
                if msg_end {
                    let message = std::mem::take(&mut pending_in);
                    let total = pending_in_bytes;
                    pending_in_bytes = 0;
                    consumed += total as u64;
                    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&message) {
                        machine::deliver_rpc(machine_id, value).await;
                    }
                    // Return consumed credit once at least half the window is used.
                    if consumed >= mux::DEFAULT_CONTROL_CREDIT / 2 {
                        let inc = consumed as u32;
                        consumed = 0;
                        recv_credit += inc as u64;
                        if let Ok(wbytes) =
                            mux::encode(&mux::Frame::WindowUpdate { channel_id: mux::CONTROL_CHANNEL, increment: inc })
                            && let Ok(cipher) = send_cipher.encrypt(&wbytes)
                        {
                            let _ = write_half.write_message(&cipher).await;
                        }
                    }
                } else if pending_in.is_empty() {
                    consumed += payload.len() as u64;
                }
            }
            // Other frame kinds (bulk channels, resets, goaway) end the demux
            // for this slice, like a TS reader failure closing the link.
            _ => break,
        }
    }
    machine::unregister_link(machine_id).await;
}

async fn read_frame_buffered<R: tokio::io::AsyncRead + Unpin>(
    stream: &mut R,
    pending: &mut Vec<u8>,
) -> Option<(u8, Vec<u8>)> {
    if pending.len() >= 2 {
        let opcode = pending[0] & 0x0f;
        let masked = pending[1] & 0x80 != 0;
        let mut len = (pending[1] & 0x7f) as u64;
        let mut offset = 2usize;
        if len == 126 {
            if pending.len() < 4 {
                // fallthrough to stream read below
            } else {
                len = u16::from_be_bytes([pending[2], pending[3]]) as u64;
                offset = 4;
            }
        } else if len == 127 && pending.len() >= 10 {
            len = u64::from_be_bytes(pending[2..10].try_into().unwrap());
            offset = 10;
        }
        let mask_at = offset;
        if masked {
            offset += 4;
        }
        if pending.len() >= offset + len as usize {
            let mut payload: Vec<u8> = pending[offset..offset + len as usize].to_vec();
            if masked {
                for (index, byte) in payload.iter_mut().enumerate() {
                    *byte ^= pending[mask_at + index % 4];
                }
            }
            pending.drain(..offset + len as usize);
            return Some((opcode, payload));
        }
    }
    let mut chunk = [0u8; 8192];
    let read = stream.read(&mut chunk).await.ok()?;
    if read == 0 {
        return None;
    }
    pending.extend_from_slice(&chunk[..read]);
    Box::pin(read_frame_buffered(stream, pending)).await
}

/// `GET /api/experimental/client-mcp?name=...`: client-hosted MCP over WS.
/// Without a valid ticket the attach is refused; with one, the server
/// registers the client under `name`, sends `initialize` + `tools/list`
/// (the client answers them), routes session-runner `tools/call` requests
/// through the socket, and unregisters on close.
async fn serve_mcp_client(mut socket: TcpStream, head: &str, _store: &Store) -> error::Result<()> {
    let Some((first, headers)) = parse_head(head) else { return Ok(()) };
    let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
    let ticket = query_param(&path, "ticket");
    let name = query_param(&path, "name").unwrap_or_default();
    let raw_query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
    let directory = super::location::requested(Some(raw_query), None).map(|(_, root)| root).ok();
    // Single-use ticket scoped to (client name, directory), like TS
    // `PtyTicket.consume`: a mismatched/unknown/expired ticket refuses (403
    // empty); without a ticket the request already passed Basic auth above.
    let refused = match &ticket {
        Some(ticket) => !super::tickets::consume(ticket, &format!("mcp:{name}"), directory.as_deref()),
        None => false,
    };
    if refused {
        let _ = socket.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
        return Ok(());
    }
    // Consume the request head already peeked (not read yet on this socket:
    // peek does not consume, so read it now).
    let mut buf = [0u8; 8192];
    let _ = socket.read(&mut buf).await;
    let client_key = header(&headers, "sec-websocket-key").unwrap_or("").to_owned();
    let accept = accept_key(&client_key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    socket.write_all(handshake.as_bytes()).await?;
    let server_name = if name.is_empty() { "client".to_owned() } else { name };
    let (outbox_tx, mut outbox_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let inbox: super::mcp::ClientInbox = std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
    let next_id = std::sync::Arc::new(tokio::sync::Mutex::new(0i64));
    let outbox = std::sync::Arc::new(tokio::sync::Mutex::new(outbox_tx));
    super::mcp::register_client(&server_name, outbox.clone(), inbox.clone(), next_id.clone()).await;
    let (mut read_half, mut write_half) = tokio::io::split(socket);
    let writer = tokio::spawn(async move {
        while let Some(message) = outbox_rx.recv().await {
            if write_half.write_all(&frame(1, message.as_bytes())).await.is_err() {
                break;
            }
        }
    });
    // Initial handshake: the client answers both like any MCP server.
    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": { "roots": {}, "extensions": super::mcp::extensions_capabilities_pub() },
            "clientInfo": { "name": "opencode", "version": "unknown" },
        },
    });
    let tools_list = serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
    {
        let guard = outbox.lock().await;
        let _ = guard.send(initialize.to_string());
        let _ = guard.send(tools_list.to_string());
    }
    let mut pending: Vec<u8> = Vec::new();
    loop {
        match read_frame_buffered(&mut read_half, &mut pending).await {
            Some((8, _)) | None => break,
            Some((9, payload)) => {
                let guard = outbox.lock().await;
                let _ = guard.send(
                    serde_json::json!({ "jsonrpc": "2.0", "id": -1, "result": { "pong": payload.len() } }).to_string(),
                );
            }
            Some((1, payload)) | Some((2, payload)) => {
                let Ok(text) = String::from_utf8(payload) else { continue };
                let Ok(message) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
                if let Some(id) = message.get("id").and_then(serde_json::Value::as_i64) {
                    if let Some(error) = message.get("error") {
                        let text = error
                            .get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("client MCP error")
                            .to_owned();
                        super::mcp::client_reply(&inbox, id, Err(text)).await;
                    } else if let Some(result) = message.get("result") {
                        if id == 1 {
                            // initialize reply: follow with the initialized notification.
                            let note = serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
                            let guard = outbox.lock().await;
                            let _ = guard.send(note.to_string());
                        } else if id == 2 {
                            let tools =
                                result.get("tools").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
                            super::mcp::set_client_tools(&server_name, tools).await;
                        }
                        super::mcp::client_reply(&inbox, id, Ok(result.clone())).await;
                    }
                }
            }
            Some(_) => {}
        }
    }
    writer.abort();
    super::mcp::unregister_client(&server_name).await;
    Ok(())
}
