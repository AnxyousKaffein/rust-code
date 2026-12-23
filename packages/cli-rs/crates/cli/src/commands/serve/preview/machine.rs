//! Machines (`Machines` service subset): pairing lifecycle plus the
//! Noise_XX link handshake (`noise.rs`). List reflects stored pairings
//! (`unpaired`/`offline`/`online`); `add` mints a real join string against
//! the persisted home key; file routes require a paired machine.

pub(super) mod mux;
pub(super) mod noise;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use opencode_api_types::{
    ConflictError, ForbiddenError, InvalidRequestError, MachineInfo, MachineInvite, MachineInviteReachItem,
    MachineNotFoundError, MachineReach, MachineRefusal, MachineRefusalProtocolError, MachineRefusalProtocolMismatch,
    MachineStatus, MachineStatusIncompatible, MachineStatusOffline, MachineStatusOnline, MachineStatusUnpaired,
    MachineTransport, MachineTransportWebsocket, ServiceUnavailableError, TaggedError, tag,
};
use opencode_util::error;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Deserialize;
use tokio::sync::Mutex;

use super::json;
use super::session_store::Store;

const INVITE_TTL_MS: i64 = 300_000;
const JOIN_MAX_LENGTH: usize = 4096;
const JOIN_PREFIX: &str = "ocjoin_";
const FILE_READ_PATH: &str = "/api/experimental/machine/file/read";
const FILE_TICKET_QUERY: &str = "ticket";
const PROTOCOL_MAX: i64 = 4;
const WORKER_VERSION: &str = "0.2.0";

fn now_ms() -> i64 {
    opencode_util::time::now_ms() as i64
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    SystemRandom::new().fill(&mut bytes).expect("random");
    bytes
}

fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn secret_hash(secret: &[u8]) -> String {
    b64url(digest(&SHA256, secret).as_ref())
}

fn forbidden() -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::FORBIDDEN,
        ForbiddenError {
            tag: ForbiddenError::TAG.into(),
            message: "Machines are disabled; enable experimental.machines".into(),
        },
    )
}

fn not_found(name: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        MachineNotFoundError {
            tag: MachineNotFoundError::TAG.into(),
            machine: name.to_owned(),
            message: format!("No machine named \"{name}\"."),
        },
    )
}

fn invalid_name(name: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: format!(
                "{name_json} is not a machine name. Use lowercase letters, digits and hyphens, starting with a letter, 2 to 63 characters, and not \"local\".",
                name_json = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into())
            ),
            kind: Some("invalid_name".into()),
            field: Some("name".into()),
        },
    )
}

fn valid_machine_name(name: &str) -> bool {
    if name == "local" || name.len() < 2 || name.len() > 63 {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap_or_default();
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

// ---------------------------------------------------------------------------
// Home identity (TS `machine/identity.ts` file layer over `<state>/machine/home-key`)

struct HomeKey {
    seed: [u8; 32],
    public: [u8; 32],
}

static HOME_KEY: OnceLock<std::sync::Mutex<Option<HomeKey>>> = OnceLock::new();

fn home_key_slot() -> &'static std::sync::Mutex<Option<HomeKey>> {
    HOME_KEY.get_or_init(|| std::sync::Mutex::new(None))
}

fn invalid_key_error(file: &Path, reason: &str) -> error::Error {
    error::Error::msg(format!(
        "Cannot use the home key at {}: {}. Every paired machine trusts this key, so it is never replaced.",
        file.display(),
        reason
    ))
}

fn home_key_file() -> error::Result<PathBuf> {
    let paths = opencode_local::paths::Paths::from_env().map_err(|e| error::Error::msg(format!("home key: {e}")))?;
    Ok(paths.state.join("machine").join("home-key"))
}

fn ed25519_public(seed: &[u8; 32]) -> error::Result<Vec<u8>> {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    // ring wants the PKCS#8 document: 16-byte header + 32-byte seed (TS PKCS8 prefix).
    const PKCS8_PREFIX: [u8; 16] =
        [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
    let mut pkcs8 = Vec::with_capacity(48);
    pkcs8.extend_from_slice(&PKCS8_PREFIX);
    pkcs8.extend_from_slice(seed);
    let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
        .map_err(|_| error::Error::msg("home key: invalid Ed25519 seed"))?;
    Ok(pair.public_key().as_ref().to_vec())
}

fn home_identity() -> error::Result<HomeKey> {
    let slot = home_key_slot();
    {
        let guard = slot.lock().map_err(|_| error::Error::msg("home key lock poisoned"))?;
        if let Some(key) = guard.as_ref() {
            return Ok(HomeKey { seed: key.seed, public: key.public });
        }
    }
    let file = home_key_file()?;
    let seed = load_or_create_seed(&file)?;
    let public_bytes = ed25519_public(&seed)?;
    let mut public = [0u8; 32];
    public.copy_from_slice(&public_bytes[..public_bytes.len().min(32)]);
    let key = HomeKey { seed, public };
    let mut guard = slot.lock().map_err(|_| error::Error::msg("home key lock poisoned"))?;
    *guard = Some(HomeKey { seed: key.seed, public: key.public });
    Ok(key)
}

fn load_or_create_seed(file: &Path) -> error::Result<[u8; 32]> {
    match std::fs::read(file) {
        Ok(bytes) => {
            if bytes.len() != 32 {
                return Err(invalid_key_error(file, &format!("expected a 32-byte key, found {} bytes", bytes.len())));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(file)
                    .map(|m| m.permissions().mode())
                    .map_err(|e| invalid_key_error(file, &format!("could not be read: {e}")))?;
                if mode & 0o077 != 0 {
                    return Err(invalid_key_error(
                        file,
                        &format!(
                            "its mode {:o} lets other users read it; run \"chmod 600 {}\"",
                            mode & 0o777,
                            file.display()
                        ),
                    ));
                }
            }
            let mut seed = [0u8; 32];
            seed.copy_from_slice(&bytes);
            Ok(seed)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let dir = file.parent().ok_or_else(|| invalid_key_error(file, "could not be created"))?;
            std::fs::create_dir_all(dir).map_err(|e| invalid_key_error(file, &format!("could not be created: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
            let seed = random_bytes::<32>();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut created =
                options.open(file).map_err(|e| invalid_key_error(file, &format!("could not be created: {e}")))?;
            use std::io::Write as _;
            created.write_all(&seed).map_err(|e| invalid_key_error(file, &format!("could not be created: {e}")))?;
            Ok(seed)
        }
        Err(e) => Err(invalid_key_error(file, &format!("could not be read: {e}"))),
    }
}

fn sign_home(bytes: &[u8]) -> error::Result<[u8; 64]> {
    use ring::signature::Ed25519KeyPair;
    const PKCS8_PREFIX: [u8; 16] =
        [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
    let key = home_identity()?;
    let mut pkcs8 = Vec::with_capacity(48);
    pkcs8.extend_from_slice(&PKCS8_PREFIX);
    pkcs8.extend_from_slice(&key.seed);
    let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
        .map_err(|_| error::Error::msg("home key: invalid Ed25519 seed"))?;
    let signature = pair.sign(bytes);
    let mut out = [0u8; 64];
    out.copy_from_slice(signature.as_ref());
    Ok(out)
}

fn verify_ed25519(public_key: &[u8], bytes: &[u8], signature: &[u8]) -> bool {
    use ring::signature::{ED25519, UnparsedPublicKey};
    if public_key.len() != 32 || signature.len() != 64 {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public_key).verify(bytes, signature).is_ok()
}

// ---------------------------------------------------------------------------
// Join strings (TS `machine/join.ts`)

fn encode_join(home: &[u8; 32], secret: &[u8; 32], expires: i64, reach: &[serde_json::Value]) -> String {
    let wire = serde_json::json!({
        "v": 1,
        "home": b64url(home),
        "secret": b64url(secret),
        "expires": expires,
        "reach": reach,
    });
    format!("{JOIN_PREFIX}{}", b64url(wire.to_string().as_bytes()))
}

fn join_encoded_length(reach: &[serde_json::Value], expires: i64) -> usize {
    encode_join(&[0u8; 32], &[0u8; 32], expires, reach).len()
}

fn join_too_long(length: usize) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: format!("Join string is {length} characters, exceeding the {JOIN_MAX_LENGTH}-character limit."),
            kind: Some("join_too_long".into()),
            field: Some("reach".into()),
        },
    )
}

fn reach_value(item: &MachineInviteReachItem) -> serde_json::Value {
    match item {
        MachineInviteReachItem::Url(url) => serde_json::json!({ "type": "url", "url": url.url }),
        MachineInviteReachItem::Iroh(iroh) => {
            let mut value = serde_json::json!({ "type": "iroh" });
            if let Some(relays) = &iroh.relays {
                value["relays"] = serde_json::json!(relays);
            }
            value
        }
        MachineInviteReachItem::Unknown(raw) => raw.clone(),
    }
}

// ---------------------------------------------------------------------------
// Flag gate (TS `MachineHandler.requireEnabled`): global-config location.

async fn machines_enabled() -> bool {
    let root = super::global_config_root("");
    super::flag::enabled(&root, "machines").await
}

/// Configured iroh relays from the global config
/// (`experimental.machine_relays`, TS `baseConfigMachineRelays`):
/// `None` when unset (-> n0 defaults), `Some(None)` for `false`/empty
/// (-> relays disabled), `Some(Some(urls))` for a custom list. The
/// last document defining the key wins, like the flag resolution.
pub(super) async fn machine_relays() -> Option<Option<Vec<String>>> {
    let root = super::global_config_root("");
    let entries = super::startup::entries_for(&root).await.ok()?;
    for entry in entries.iter().rev() {
        let opencode_api_types::ConfigEntry::Document(document) = entry else { continue };
        let Some(experimental) = &document.info.experimental else { continue };
        let Some(value) = &experimental.machine_relays else { continue };
        return Some(match value {
            opencode_api_types::ConfigEntryDocumentInfoExperimentalMachineRelays::Array(urls) => {
                if urls.is_empty() {
                    None
                } else {
                    Some(urls.clone())
                }
            }
            opencode_api_types::ConfigEntryDocumentInfoExperimentalMachineRelays::Bool(false) => None,
            _ => return None,
        });
    }
    None
}

async fn require_enabled() -> error::Result<Option<error::Result<(StatusCode, Bytes)>>> {
    if machines_enabled().await { Ok(None) } else { Ok(Some(forbidden())) }
}

// ---------------------------------------------------------------------------
// Live connection registry (TS `Machine.make(...).status()` subset)

#[derive(Clone)]
pub(super) struct LiveState {
    pub(super) os: String,
    pub(super) arch: String,
    pub(super) version: Option<String>,
    pub(super) home: Option<String>,
    /// Transport description of the live connection (TS
    /// `carrier.describe()` read at list time): websocket on the WS
    /// route, iroh+route on the QUIC route.
    pub(super) connection: Option<opencode_api_types::MachineTransport>,
}

#[derive(Clone)]
pub(super) enum LiveStatus {
    Online(LiveState),
    Incompatible(MachineRefusal),
}

static LIVE: OnceLock<Mutex<HashMap<String, LiveStatus>>> = OnceLock::new();

fn live_map() -> &'static Mutex<HashMap<String, LiveStatus>> {
    LIVE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record a machine's current live status (`Machines.connect` / `Machines.refuse`).
pub(super) async fn record_online(id: &str, state: LiveState) {
    live_map().lock().await.insert(id.to_owned(), LiveStatus::Online(state));
}

/// Record that a machine's last connection was refused (`Machines.refuse`).
pub(super) async fn record_refused(id: &str, reason: MachineRefusal) {
    // TS driver `refuse`: only recorded while no connection is being served.
    let mut guard = live_map().lock().await;
    if !matches!(guard.get(id), Some(LiveStatus::Online(_))) {
        guard.insert(id.to_owned(), LiveStatus::Incompatible(reason));
    }
}

/// Drop live state on disconnect (`Machine` lose) / remove.
pub(super) async fn record_disconnected(id: &str) {
    live_map().lock().await.remove(id);
}

// ---------------------------------------------------------------------------
// Outbound link channel + RPC replies (TS driver `sendRequest` subset)

/// One outbound unit queued for a machine's worker: a control-channel JSON
/// message (v3 framing applies it whole; mux chops it with credit) or an
/// already-encoded mux frame (OPEN/DATA/WINDOW_UPDATE/RESET, tier-ordered
/// by the mux writer).
#[derive(Clone)]
pub(super) enum Outbound {
    Control(Vec<u8>),
    Frame(Vec<u8>),
}

pub(super) struct BulkChannelState {
    pub(super) ack: Option<tokio::sync::oneshot::Sender<Result<serde_json::Value, ChannelFailure>>>,
    pub(super) chunks: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    pub(super) done: bool,
    pub(super) send_credit: u64,
}

#[derive(Clone)]
#[allow(dead_code)]
pub(super) struct ChannelFailure {
    pub(super) code: u8,
    pub(super) message: String,
    pub(super) fs_error: Option<serde_json::Value>,
}

struct LinkChannel {
    outbox: tokio::sync::mpsc::UnboundedSender<Outbound>,
    pending: HashMap<i64, tokio::sync::oneshot::Sender<serde_json::Value>>,
    next_req: i64,
    mux: bool,
    next_channel: u32,
    bulk_channels: HashMap<u32, BulkChannelState>,
}

static CHANNELS: OnceLock<Mutex<HashMap<String, LinkChannel>>> = OnceLock::new();

fn channels() -> &'static Mutex<HashMap<String, LinkChannel>> {
    CHANNELS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Register a machine's outbound channel when its link opens (`Machine.connect`).
pub(super) async fn register_link(id: &str, mux: bool, outbox: tokio::sync::mpsc::UnboundedSender<Outbound>) {
    channels().lock().await.insert(
        id.to_owned(),
        LinkChannel {
            outbox,
            pending: HashMap::new(),
            next_req: 0,
            mux,
            next_channel: if mux { 3 } else { 2 },
            bulk_channels: HashMap::new(),
        },
    );
}

/// Drop a machine's channel when its link ends; pending waiters get `Unknown`.
pub(super) async fn unregister_link(id: &str) {
    let channel = channels().lock().await.remove(id);
    if let Some(channel) = channel {
        for (_, reply) in channel.pending {
            let _ = reply.send(serde_json::json!({ "__lost": true }));
        }
        for (_, state) in channel.bulk_channels {
            let _ = state.chunks.send(Vec::new());
        }
    }
}

/// Queue one framed message for the worker (`Frames.open` send lane) or, on a
/// mux link, one control-channel JSON message (`Session.send`).
pub(super) async fn send_to_worker(id: &str, message: serde_json::Value) -> bool {
    let guard = channels().lock().await;
    let Some(channel) = guard.get(id) else { return false };
    channel.outbox.send(Outbound::Control(message.to_string().into_bytes())).is_ok()
}

/// Queue an already-encoded mux frame (OPEN/DATA/RESET…) for the worker.
pub(super) async fn send_frame_to_worker(
    id: &str,
    frame: &crate::commands::serve::preview::machine::mux::Frame,
) -> bool {
    let Ok(bytes) = crate::commands::serve::preview::machine::mux::encode(frame) else { return false };
    let guard = channels().lock().await;
    let Some(channel) = guard.get(id) else { return false };
    channel.outbox.send(Outbound::Frame(bytes)).is_ok()
}

/// Whether the machine's live link speaks mux (protocol 4).
pub(super) async fn link_is_mux(id: &str) -> bool {
    channels().lock().await.get(id).is_some_and(|channel| channel.mux)
}

/// Allocate the next home-initiated channel id (odd, ≥3, steps of 2).
pub(super) async fn next_bulk_channel(id: &str) -> Option<u32> {
    let mut guard = channels().lock().await;
    let channel = guard.get_mut(id)?;
    let id_channel = channel.next_channel;
    channel.next_channel += 2;
    Some(id_channel)
}

/// Register a pending bulk channel awaiting its OpenAck.
pub(super) async fn register_bulk(
    id: &str,
    channel_id: u32,
    ack: tokio::sync::oneshot::Sender<Result<serde_json::Value, ChannelFailure>>,
    chunks: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) {
    let mut guard = channels().lock().await;
    if let Some(link) = guard.get_mut(id) {
        link.bulk_channels.insert(channel_id, BulkChannelState { ack: Some(ack), chunks, done: false, send_credit: 0 });
    }
}

/// Deliver an OpenAck to a waiting opener; `Err` when the channel is unknown.
pub(super) async fn deliver_open_ack(id: &str, channel_id: u32, ack: Result<serde_json::Value, ChannelFailure>) {
    let mut guard = channels().lock().await;
    if let Some(link) = guard.get_mut(id)
        && let Some(state) = link.bulk_channels.get_mut(&channel_id)
    {
        if let Ok(value) = &ack {
            state.send_credit = value.get("initialCredit").and_then(serde_json::Value::as_u64).unwrap_or(0);
        }
        if let Some(reply) = state.ack.take() {
            let _ = reply.send(ack);
        }
    }
}

/// Append inbound bulk data; returns false when the channel is unknown/closed.
pub(super) async fn deliver_bulk_data(id: &str, channel_id: u32, payload: &[u8], fin: bool) -> bool {
    let mut guard = channels().lock().await;
    let Some(link) = guard.get_mut(id) else { return false };
    let Some(state) = link.bulk_channels.get_mut(&channel_id) else { return false };
    if state.done {
        return false;
    }
    if !payload.is_empty() {
        let _ = state.chunks.send(payload.to_vec());
    }
    if fin {
        state.done = true;
        let _ = state.chunks.send(Vec::new());
    }
    true
}

/// Fail a bulk channel (Reset from the peer or link end).
pub(super) async fn fail_bulk_channel(id: &str, channel_id: u32, failure: ChannelFailure) {
    let mut guard = channels().lock().await;
    if let Some(link) = guard.get_mut(id)
        && let Some(state) = link.bulk_channels.get_mut(&channel_id)
    {
        if let Some(reply) = state.ack.take() {
            let _ = reply.send(Err(failure.clone()));
        }
        let _ = state.chunks.send(Vec::new());
        state.done = true;
    }
}

/// Current send credit for a bulk channel (0 when unknown).
pub(super) async fn bulk_credit_of(id: &str, channel_id: u32) -> u64 {
    channels()
        .lock()
        .await
        .get(id)
        .and_then(|link| link.bulk_channels.get(&channel_id))
        .map(|state| state.send_credit)
        .unwrap_or(0)
}

/// Spend send credit on a bulk channel.
pub(super) async fn bulk_spend_credit(id: &str, channel_id: u32, amount: u64) {
    let mut guard = channels().lock().await;
    if let Some(link) = guard.get_mut(id)
        && let Some(state) = link.bulk_channels.get_mut(&channel_id)
    {
        state.send_credit = state.send_credit.saturating_sub(amount);
    }
}

/// Return window credit to a bulk channel (WindowUpdate from the peer).
pub(super) async fn bulk_add_credit(id: &str, channel_id: u32, increment: u32) {
    let mut guard = channels().lock().await;
    if let Some(link) = guard.get_mut(id)
        && let Some(state) = link.bulk_channels.get_mut(&channel_id)
    {
        state.send_credit = state.send_credit.saturating_add(increment as u64).min(u32::MAX as u64);
    }
}

/// Send an RPC and await its first reply by `req` (TS `sendRequest`).
/// `Ok(None)` = machine has no live channel; `Ok(Some(value))` = first answer
/// (may carry `__lost` when the link died); `Err` = timeout.
pub(super) async fn call_worker(
    id: &str,
    message: impl Fn(i64) -> serde_json::Value,
    timeout: std::time::Duration,
) -> Result<Option<serde_json::Value>, ()> {
    let (req, rx) = {
        let mut guard = channels().lock().await;
        let Some(channel) = guard.get_mut(id) else { return Ok(None) };
        channel.next_req += 1;
        let req = channel.next_req;
        let (tx, rx) = tokio::sync::oneshot::channel();
        channel.pending.insert(req, tx);
        (req, rx)
    };
    let body = message(req);
    if !send_to_worker(id, body).await {
        channels().lock().await.get_mut(id).map(|c| c.pending.remove(&req));
        return Ok(None);
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(value)) => Ok(Some(value)),
        Ok(Err(_)) => Ok(Some(serde_json::json!({ "__lost": true }))),
        Err(_) => {
            channels().lock().await.get_mut(id).map(|c| c.pending.remove(&req));
            Err(())
        }
    }
}

/// Deliver a worker message to a pending RPC (`Link.pending.deliver` for `update`).
pub(super) async fn deliver_rpc(id: &str, value: serde_json::Value) {
    let req = value.get("req").and_then(serde_json::Value::as_i64);
    let Some(req) = req else { return };
    let mut guard = channels().lock().await;
    if let Some(channel) = guard.get_mut(id)
        && let Some(reply) = channel.pending.remove(&req)
    {
        let _ = reply.send(value);
    }
}

/// Outcome of a worker `fs` call (driver `call` / bulk mappings).
pub(super) enum FsOutcome {
    Ok(serde_json::Value),
    NotFound,
    WrongKind(String),
    Failed(String),
    Offline,
}

fn fs_error_of(value: &serde_json::Value) -> Option<(String, String, Option<String>)> {
    let error = value.get("error")?;
    let kind = error.get("kind")?.as_str()?.to_owned();
    let message = error.get("message")?.as_str()?.to_owned();
    let actual = error.get("actual").and_then(serde_json::Value::as_str).map(ToOwned::to_owned);
    Some((kind, message, actual))
}

fn allows_refusal(call: &str, kind: &str) -> bool {
    if call == "stat" || call == "move" {
        return kind == "not_found";
    }
    (call == "list" || call == "read") && (kind == "not_found" || kind == "wrong_kind")
}

/// One `fs` RPC over the control channel (TS driver `call`).
pub(super) async fn call_fs(id: &str, request: serde_json::Value) -> FsOutcome {
    let call_name = request.get("call").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let answer = call_worker(
        id,
        |req| {
            let mut message = request.clone();
            message["req"] = serde_json::json!(req);
            message
        },
        std::time::Duration::from_secs(30),
    )
    .await;
    match answer {
        Err(()) => FsOutcome::Failed("worker did not answer in time".to_owned()),
        Ok(None) => FsOutcome::Offline,
        Ok(Some(answer)) => {
            if answer.get("__lost") == Some(&serde_json::Value::Bool(true)) {
                return FsOutcome::Failed(format!("Lost connection to {id}"));
            }
            if answer.get("ok") == Some(&serde_json::Value::Bool(true)) {
                let result = answer.get("result").cloned().unwrap_or(serde_json::Value::Null);
                return FsOutcome::Ok(result);
            }
            match fs_error_of(&answer) {
                Some((kind, message, actual)) => {
                    if kind == "not_found" && allows_refusal(&call_name, &kind) {
                        FsOutcome::NotFound
                    } else if kind == "wrong_kind" && allows_refusal(&call_name, &kind) {
                        FsOutcome::WrongKind(actual.unwrap_or_else(|| "file".to_owned()))
                    } else {
                        FsOutcome::Failed(message)
                    }
                }
                None => FsOutcome::Failed("unreadable worker reply".to_owned()),
            }
        }
    }
}

/// Map a `ChannelFailure` from an ack/reset to an `FsOutcome` (TS
/// `mapChannelReadError`/`mapChannelWriteError` reduced to the outcomes the
/// HTTP handlers can surface).
fn channel_failure_outcome(failure: &ChannelFailure) -> FsOutcome {
    if let Some(fs_error) = &failure.fs_error {
        if let Some(value) = serde_json::from_value::<serde_json::Value>(fs_error.clone()).ok().filter(|_| true) {
            let _ = value;
        }
        let kind = fs_error.get("kind").and_then(serde_json::Value::as_str).unwrap_or("");
        let message = fs_error.get("message").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        return match kind {
            "not_found" => FsOutcome::NotFound,
            "wrong_kind" => FsOutcome::WrongKind(
                fs_error.get("actual").and_then(serde_json::Value::as_str).unwrap_or("file").to_owned(),
            ),
            _ => FsOutcome::Failed(message),
        };
    }
    FsOutcome::Failed(failure.message.clone())
}

/// Open a `bulk-read` channel and collect its bytes (TS `bulkReadAll`
/// without the buffered-size cap: the HTTP layer caps by range).
/// Returns `(info, bytes)`.
pub(super) async fn bulk_read_all(
    id: &str,
    path: &str,
    range: Option<(u64, u64)>,
) -> Result<(serde_json::Value, Vec<u8>), FsOutcome> {
    let channel_id = next_bulk_channel(id).await.ok_or(FsOutcome::Offline)?;
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (chunks_tx, mut chunks_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    register_bulk(id, channel_id, ack_tx, chunks_tx).await;
    let mut open = serde_json::json!({
        "kind": "bulk-read",
        "path": path,
        "initialCredit": 1024 * 1024,
    });
    if let Some((offset, length)) = range {
        open["range"] = serde_json::json!({ "offset": offset, "length": length });
    }
    if !send_frame_to_worker(id, &mux::Frame::Open { channel_id, open }).await {
        return Err(FsOutcome::Offline);
    }
    let ack = match ack_rx.await {
        Ok(Ok(value)) => value,
        Ok(Err(failure)) => return Err(channel_failure_outcome(&failure)),
        Err(_) => return Err(FsOutcome::Failed("channel closed".to_owned())),
    };
    let Some(info) = ack.get("info").cloned() else {
        let _ = send_frame_to_worker(
            id,
            &mux::Frame::Reset { channel_id, code: 1, reason: Some("missing FileInfo on bulk-read ack".to_owned()) },
        )
        .await;
        return Err(FsOutcome::Failed("Worker omitted FileInfo on bulk-read".to_owned()));
    };
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(mut chunk) = chunks_rx.recv().await {
        if chunk.is_empty() {
            break;
        }
        bytes.append(&mut chunk);
        // Return half the per-channel window once it is consumed (TS demux).
        if bytes.len() as u64 >= 512 * 1024 {
            let _ = send_frame_to_worker(id, &mux::Frame::WindowUpdate { channel_id, increment: 512 * 1024 }).await;
        }
    }
    // Clean close: reset is a no-op after remote FIN (TS release pattern).
    let _ =
        send_frame_to_worker(id, &mux::Frame::Reset { channel_id, code: 0, reason: Some("Read finished".to_owned()) })
            .await;
    Ok((info, bytes))
}

const BULK_THRESHOLD: usize = 64 * 1024;

/// Write all `bytes` to the worker over a `bulk-write` channel (TS
/// `bulkWriteStream`): OPEN with 4096 initial credit, DATA honouring
/// WINDOW_UPDATE credit, FIN, then the outcome message on the same
/// channel. The outcome is read concurrently with sending (the worker may
/// fail mid-write: `no space left on device` aborts promptly).
pub(super) async fn bulk_write_all(id: &str, path: &str, mode: &str, bytes: &[u8]) -> Result<(), FsOutcome> {
    let channel_id = next_bulk_channel(id).await.ok_or(FsOutcome::Offline)?;
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let (chunks_tx, mut chunks_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    register_bulk(id, channel_id, ack_tx, chunks_tx).await;
    let open = serde_json::json!({
        "kind": "bulk-write",
        "path": path,
        "mode": mode,
        "initialCredit": 4096,
    });
    if !send_frame_to_worker(id, &mux::Frame::Open { channel_id, open }).await {
        return Err(FsOutcome::Offline);
    }
    match ack_rx.await {
        Ok(Ok(_)) => {}
        Ok(Err(failure)) => return Err(channel_failure_outcome(&failure)),
        Err(_) => return Err(FsOutcome::Failed("channel closed".to_owned())),
    }
    // Outcome reader: first non-empty reassembled chunk is the outcome JSON.
    let outcome_task = tokio::spawn(async move {
        let mut reply: Vec<u8> = Vec::new();
        while let Some(mut chunk) = chunks_rx.recv().await {
            if chunk.is_empty() {
                break;
            }
            reply.append(&mut chunk);
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&reply) {
                return Ok::<serde_json::Value, FsOutcome>(value);
            }
        }
        Err(FsOutcome::Failed("Worker returned unreadable bulk-write outcome".to_owned()))
    });
    // Send loop with credit waits.
    let mut offset = 0usize;
    while offset < bytes.len() {
        let credit = bulk_credit_of(id, channel_id).await;
        if credit == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            continue;
        }
        let take = (bytes.len() - offset).min(mux::MAX_PAYLOAD).min(credit as usize).max(1);
        let piece = bytes[offset..offset + take].to_vec();
        bulk_spend_credit(id, channel_id, take as u64).await;
        let done = offset + take >= bytes.len();
        if !send_frame_to_worker(id, &mux::Frame::Data { channel_id, fin: done, msg_end: false, payload: piece }).await
        {
            outcome_task.abort();
            return Err(FsOutcome::Offline);
        }
        offset += take;
        if done {
            break;
        }
    }
    if bytes.is_empty() {
        let _ =
            send_frame_to_worker(id, &mux::Frame::Data { channel_id, fin: true, msg_end: false, payload: Vec::new() })
                .await;
    }
    match outcome_task.await {
        Ok(Ok(value)) => {
            if value.get("ok") == Some(&serde_json::Value::Bool(true)) {
                Ok(())
            } else if let Some(error) = value.get("error") {
                let kind = error.get("kind").and_then(serde_json::Value::as_str).unwrap_or("failed");
                let message = error.get("message").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
                Err(match kind {
                    "not_found" => FsOutcome::NotFound,
                    "wrong_kind" => FsOutcome::WrongKind(
                        error.get("actual").and_then(serde_json::Value::as_str).unwrap_or("file").to_owned(),
                    ),
                    _ => FsOutcome::Failed(message),
                })
            } else {
                Err(FsOutcome::Failed("Worker returned unreadable bulk-write outcome".to_owned()))
            }
        }
        Ok(Err(outcome)) => Err(outcome),
        Err(_) => Err(FsOutcome::Failed("channel closed".to_owned())),
    }
}

/// Write bytes to a machine file: bulk-write over mux when the link is mux
/// and the payload exceeds the threshold, control `fs write` otherwise
/// (TS driver `write`/`append` selection). Bytes travel base64 on control.
pub(super) async fn write_machine_bytes(id: &str, absolute: &str, mode: &str, bytes: &[u8]) -> Result<(), FsOutcome> {
    if link_is_mux(id).await && bytes.len() > BULK_THRESHOLD {
        return bulk_write_all(id, absolute, mode, bytes).await;
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
    match call_fs(
        id,
        serde_json::json!({
            "type": "fs",
            "call": mode,
            "path": absolute,
            "bytes": B64.encode(bytes),
        }),
    )
    .await
    {
        FsOutcome::Ok(_) => Ok(()),
        other => Err(other),
    }
}

fn describe_refusal(reason: &MachineRefusal) -> String {
    match reason {
        MachineRefusal::ProtocolMismatch(mismatch) => {
            let direction = if mismatch.worker < mismatch.server {
                "update opencode-worker on that machine"
            } else {
                "update OpenCode on this server"
            };
            format!("worker speaks protocol {}, this server needs {}; {}", mismatch.worker, mismatch.server, direction)
        }
        MachineRefusal::ProtocolError(_) => {
            "worker sent a first message this server can't read; update opencode-worker on that machine".to_owned()
        }
        MachineRefusal::Unknown(_) => {
            "worker sent a first message this server can't read; update opencode-worker on that machine".to_owned()
        }
    }
}

// ---------------------------------------------------------------------------
// Payload decoding

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
struct AddInput {
    name: String,
    #[serde(default)]
    reach: Vec<ReachInput>,
    #[serde(default)]
    replace: Option<bool>,
}

#[derive(Deserialize)]
struct ReachInput {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    relays: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct UpdateInput {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    mode: Option<String>,
}

fn parse_version(version: &str) -> Option<[i64; 3]> {
    let mut parts = [0i64; 3];
    let mut segments = version.split('.');
    for part in parts.iter_mut() {
        let segment = segments.next()?;
        if segment.is_empty() || !segment.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *part = segment.parse().ok()?;
    }
    if segments.next().is_some() {
        return None;
    }
    Some(parts)
}

fn version_at_least(version: &str, minimum: &str) -> bool {
    let (Some(left), Some(right)) = (parse_version(version), parse_version(minimum)) else {
        return false;
    };
    left[0] != right[0] && left[0] > right[0]
        || left[0] == right[0] && left[1] != right[1] && left[1] > right[1]
        || left[0] == right[0] && left[1] == right[1] && left[2] >= right[2]
}

fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part.len() == 1 || !part.starts_with('0'))
        })
}

// ---------------------------------------------------------------------------
// Routes

/// `GET /api/experimental/machine`
pub(super) async fn list(store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        return reply;
    }
    let rows = store.machine_list().await?;
    let live = live_map().lock().await.clone();
    let mut infos: Vec<MachineInfo> = rows
        .into_iter()
        .map(|row| {
            let status = match live.get(&row.id) {
                Some(LiveStatus::Online(state)) => MachineStatus::Online(MachineStatusOnline {
                    r#type: tag::Online,
                    os: state.os.clone(),
                    arch: state.arch.clone(),
                    version: state.version.clone(),
                    connection: state.connection.clone().or_else(|| {
                        Some(MachineTransport::Websocket(MachineTransportWebsocket { r#type: tag::Websocket }))
                    }),
                }),
                Some(LiveStatus::Incompatible(reason)) => MachineStatus::Incompatible(MachineStatusIncompatible {
                    r#type: tag::Incompatible,
                    reason: reason.clone(),
                }),
                None => {
                    if row.key.is_some() {
                        MachineStatus::Offline(MachineStatusOffline { r#type: tag::Offline })
                    } else {
                        MachineStatus::Unpaired(MachineStatusUnpaired { r#type: tag::Unpaired })
                    }
                }
            };
            MachineInfo { id: row.id, status }
        })
        .collect();
    infos.sort_by(|a, b| a.id.cmp(&b.id));
    json(StatusCode::OK, serde_json::json!({ "data": infos }))
}

/// `POST /api/experimental/machine` (add/invite)
pub(super) async fn add(body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        return reply;
    }
    let input: AddInput = match decode(body).await {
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
    if !valid_machine_name(&input.name) {
        return invalid_name(&input.name);
    }
    let expires = now_ms() + INVITE_TTL_MS;
    let mut reach: Vec<MachineInviteReachItem> = input
        .reach
        .iter()
        .map(|entry| {
            if entry.kind == "iroh" {
                MachineInviteReachItem::Iroh(opencode_api_types::MachineInviteReachItemIroh {
                    r#type: tag::Iroh,
                    relays: entry.relays.clone(),
                })
            } else {
                MachineInviteReachItem::Url(MachineReach {
                    r#type: tag::Url,
                    url: entry.url.clone().unwrap_or_default(),
                })
            }
        })
        .collect();
    // TS `add`: explicit URLs first, then the bound iroh entry appended
    // (bare for n0 defaults, with relays for a custom bind). Only when
    // the endpoint actually bound in this process; waits for the
    // shared bind like TS yielding the cached effect.
    #[cfg(feature = "native-stdio-preview")]
    if let Some(relays) = super::ws::await_iroh_bound().await {
        reach.push(MachineInviteReachItem::Iroh(opencode_api_types::MachineInviteReachItemIroh {
            r#type: tag::Iroh,
            relays,
        }));
    }
    let reach_values: Vec<serde_json::Value> = reach.iter().map(reach_value).collect();
    let length = join_encoded_length(&reach_values, expires);
    if length > JOIN_MAX_LENGTH {
        return join_too_long(length);
    }
    store.machine_insert(&input.name).await?;
    let row = store.machine_row(&input.name).await?;
    let Some(row) = row else { return not_found(&input.name) };
    if row.key.is_some() && input.replace != Some(true) {
        return json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("{} is already paired. Use replace to pair it again.", json_string(&input.name)),
                resource: Some(input.name.clone()),
            },
        );
    }
    let home = home_identity()?;
    let secret = random_bytes::<32>();
    let join = encode_join(&home.public, &secret, expires, &reach_values);
    if join.len() > JOIN_MAX_LENGTH {
        return join_too_long(join.len());
    }
    store.machine_set_invite(&input.name, &secret_hash(&secret), expires, input.replace == Some(true)).await?;
    json(
        StatusCode::OK,
        serde_json::json!({
            "data": MachineInvite {
                name: input.name.clone(),
                join,
                expires,
                reach,
            }
        }),
    )
}

/// `DELETE /api/experimental/machine/:name`
pub(super) async fn remove(name: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        return reply;
    }
    if store.machine_delete(name).await? {
        record_disconnected(name).await;
        Ok((StatusCode::NO_CONTENT, Bytes::new()))
    } else {
        not_found(name)
    }
}

/// `POST /api/experimental/machine/:name/update`
pub(super) async fn update(name: &str, body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        return reply;
    }
    let input: UpdateInput = match decode(body).await {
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
    let row = store.machine_row(name).await?;
    if row.is_none() {
        return not_found(name);
    }
    // TS `Machines.update` validates the version before checking the link.
    let version = input.version.as_deref().unwrap_or(WORKER_VERSION);
    if !valid_version(version) {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!(
                    "{} is not a worker version. Use major.minor.patch, such as {}.",
                    json_string(version),
                    WORKER_VERSION
                ),
                kind: Some("invalid_version".into()),
                field: Some("version".into()),
            },
        );
    }
    let live = live_map().lock().await.clone();
    match live.get(name) {
        Some(LiveStatus::Online(state)) => {
            // TS driver update: no version in hello -> unsupported; already at
            // WORKER_VERSION or newer and none requested -> up-to-date without
            // sending; otherwise the RPC would go to the worker (later slice:
            // the drained link cannot answer yet, so report the timeout shape).
            match &state.version {
                None => json(
                    StatusCode::CONFLICT,
                    ConflictError {
                        tag: ConflictError::TAG.into(),
                        message: format!("{name}'s worker did not update: unsupported"),
                        resource: Some(name.to_owned()),
                    },
                ),
                Some(current) if input.version.is_none() && version_at_least(current, WORKER_VERSION) => json(
                    StatusCode::OK,
                    serde_json::json!({
                        "data": { "machine": name, "version": current.clone(), "state": "up-to-date" }
                    }),
                ),
                Some(_) => {
                    // TS driver update RPC: ask the worker, await its first answer.
                    let mode = input.mode.clone().unwrap_or_else(|| "drain".to_owned());
                    let target = version.to_owned();
                    let answer = call_worker(
                        name,
                        |req| serde_json::json!({ "type": "update", "req": req, "version": target, "mode": mode }),
                        std::time::Duration::from_secs(30),
                    )
                    .await;
                    match answer {
                        Err(()) => json(
                            StatusCode::SERVICE_UNAVAILABLE,
                            ServiceUnavailableError {
                                tag: ServiceUnavailableError::TAG.into(),
                                message: format!("{name}'s worker did not answer the update within 30 seconds."),
                                service: Some(name.to_owned()),
                            },
                        ),
                        Ok(None) => json(
                            StatusCode::SERVICE_UNAVAILABLE,
                            ServiceUnavailableError {
                                tag: ServiceUnavailableError::TAG.into(),
                                message: format!(
                                    "{name} is offline; its worker updates once it reconnects and is asked again."
                                ),
                                service: Some(name.to_owned()),
                            },
                        ),
                        Ok(Some(answer)) if answer.get("__lost") == Some(&serde_json::Value::Bool(true)) => json(
                            StatusCode::SERVICE_UNAVAILABLE,
                            ServiceUnavailableError {
                                tag: ServiceUnavailableError::TAG.into(),
                                message: format!("Lost connection to {name}; the update may or may not have started."),
                                service: Some(name.to_owned()),
                            },
                        ),
                        Ok(Some(answer)) => update_answer_reply(name, version, answer),
                    }
                }
            }
        }
        Some(LiveStatus::Incompatible(reason)) => json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: format!("{name} is offline: {}", describe_refusal(reason)),
                service: Some(name.to_owned()),
            },
        ),
        None => {
            let row = row.unwrap();
            let _ = row.key;
            let offline_message =
                format!("{name} is offline; its worker updates once it reconnects and is asked again.");
            json(
                StatusCode::SERVICE_UNAVAILABLE,
                ServiceUnavailableError {
                    tag: ServiceUnavailableError::TAG.into(),
                    message: offline_message,
                    service: Some(name.to_owned()),
                },
            )
        }
    }
}

/// Map a worker `update` answer to the HTTP reply (TS driver `update` flatMap
/// + `MachineHandler.update` error mapping).
fn update_answer_reply(name: &str, version: &str, answer: serde_json::Value) -> error::Result<(StatusCode, Bytes)> {
    let ok = answer.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(false);
    if !ok {
        let reason = answer.get("reason").and_then(serde_json::Value::as_str).unwrap_or("refused");
        let detail = answer.get("message").and_then(serde_json::Value::as_str).unwrap_or(reason);
        return json(
            StatusCode::CONFLICT,
            ConflictError {
                tag: ConflictError::TAG.into(),
                message: format!("{name}'s worker did not update: {detail}"),
                resource: Some(name.to_owned()),
            },
        );
    }
    let state = answer.get("state").and_then(serde_json::Value::as_str).unwrap_or("downloading");
    let mut data = serde_json::json!({ "machine": name, "version": version, "state": state });
    if let Some(running) = answer.get("runningProcesses") {
        data["runningProcesses"] = running.clone();
    }
    if let Some(forwards) = answer.get("activeForwards") {
        data["activeForwards"] = forwards.clone();
    }
    json(StatusCode::OK, serde_json::json!({ "data": data }))
}

/// `POST /api/experimental/machine/file/ticket?path=...`
pub(super) async fn file_ticket(
    query: Option<&str>,
    store: &Store,
    password_digest: &ring::digest::Digest,
) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        return reply;
    }
    let _ = store;
    let path = query_param(query, "path").unwrap_or_default();
    if !valid_machine_path(&path) {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Not a machine path: {}. Write <machine>:/… or <machine>:~/…", json_string(&path)),
                kind: None,
                field: Some("path".into()),
            },
        );
    }
    // TS issues an hour ticket when a password gates the server (always here).
    let (ticket, expires) = super::issue_file_ticket(password_digest, &path, now_ms());
    let query = format!("path={}&{}={}", urlencoding(&path), FILE_TICKET_QUERY, urlencoding(&ticket));
    json(
        StatusCode::OK,
        serde_json::json!({
            "data": { "url": format!("{FILE_READ_PATH}?{query}"), "expires": expires }
        }),
    )
}

/// TS `parse(text)` + `locate` resolution for machine paths: known machine
/// (store row) required, `~` expanded from the hello home, absoluteness by
/// the worker's platform rules. Returns (machine, absolute) or an HTTP reply.
async fn locate_machine_path(
    text: &str,
    store: &Store,
) -> Result<(String, String, String), error::Result<(StatusCode, Bytes)>> {
    let Some((machine, written)) = parse_machine_path(text) else {
        return Err(json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Not a machine path: {}. Write <machine>:/… or <machine>:~/…", json_string(text)),
                kind: None,
                field: Some("path".into()),
            },
        ));
    };
    let row = store.machine_row(&machine).await.map_err(Err)?;
    let Some(row) = row else { return Err(not_found(&machine)) };
    // Ready check: paired and connected (TS `machines.ready`).
    let live = live_map().lock().await.clone();
    let state = match (row.key.is_some(), live.get(&machine)) {
        (true, Some(LiveStatus::Online(state))) => state.clone(),
        (true, Some(LiveStatus::Incompatible(reason))) => {
            return Err(json(
                StatusCode::SERVICE_UNAVAILABLE,
                ServiceUnavailableError {
                    tag: ServiceUnavailableError::TAG.into(),
                    message: format!("machine {machine} is offline: {}", describe_refusal(reason)),
                    service: Some(machine),
                },
            ));
        }
        _ => {
            return Err(json(
                StatusCode::SERVICE_UNAVAILABLE,
                ServiceUnavailableError {
                    tag: ServiceUnavailableError::TAG.into(),
                    message: format!("machine {machine} is offline"),
                    service: Some(machine),
                },
            ));
        }
    };
    let windows = state.os == "win32";
    let home = state.home.clone();
    let rooted = if (written == "~" || written.starts_with("~/") || (windows && written.starts_with("~\\")))
        && let Some(home) = &home
    {
        format!("{home}{}", &written[1..])
    } else {
        written.to_owned()
    };
    if windows && rooted.starts_with("\\\\") {
        return Err(json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!(
                    "Windows network shares and device paths are not read on machines: {}. Write {machine}:C:\\… or {machine}:~/…",
                    json_string(text)
                ),
                kind: None,
                field: Some("path".into()),
            },
        ));
    }
    let absolute =
        if windows { rooted.len() > 2 && rooted.as_bytes().get(1) == Some(&b':') } else { rooted.starts_with('/') };
    if rooted.starts_with('~') || !absolute {
        let hint = if windows { format!("{machine}:C:\\…") } else { format!("{machine}:/…") };
        return Err(json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!(
                    "Machine paths are absolute or start with ~/: write {hint} or {machine}:~/… (for a local folder with that name, start with ./)"
                ),
                kind: None,
                field: Some("path".into()),
            },
        ));
    }
    Ok((machine, rooted, written.to_owned()))
}

/// Resolve a typed machine path for session tools (TS `FileAccess.place`
/// cross-environment branch): machine name, absolute path on that machine
/// (home-expanded), or `None` when the text does not name a known paired
/// machine. `locate_machine_path` above is the HTTP twin with status replies.
pub(super) async fn resolve_typed_machine_path(text: &str, store: &Store) -> Option<Result<(String, String), String>> {
    if text.contains(char::from(0)) {
        return None;
    }
    let (prefix, rest) = text.split_once(':')?;
    if prefix.len() <= 1 || rest.starts_with("//") {
        return None;
    }
    // TS `typed`: environment prefixes (valid machine names, `local`, workspaces)
    // only; machine-like typos become NotFound there, plain paths stay local here.
    if !valid_machine_name(prefix) {
        return None;
    }
    let rooted = rest.starts_with('/')
        || rest.starts_with('~')
        || {
            let bytes = rest.as_bytes();
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
        }
        || rest.starts_with('\\');
    if !rooted {
        // Known machine + non-rooted rest: TS NotAbsolute. Unknown: plain path.
        let known = store.machine_row(prefix).await.ok().flatten().is_some();
        return known.then(|| {
            Err(format!(
                "Machine paths are absolute or start with ~/: write {prefix}:/… or {prefix}:~/… (for a local folder with that name, start with ./)"
            ))
        });
    }
    let (machine, absolute, _written) = match Box::pin(locate_machine_path(text, store)).await {
        Ok(parts) => parts,
        Err(reply) => {
            let (_, body) = reply.ok()?;
            let message = serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("message").and_then(serde_json::Value::as_str).map(ToOwned::to_owned))
                .unwrap_or_default();
            return Some(Err(message));
        }
    };
    Some(Ok((machine, absolute)))
}

/// TS `EnvironmentPath.parse` for machine paths (rooted machine names only).
fn parse_machine_path(text: &str) -> Option<(String, String)> {
    if text.contains('\0') || text.contains(char::from(0)) {
        return None;
    }
    let (head, rest) = text.split_once(':')?;
    if head.len() <= 1 || rest.starts_with("//") {
        return None;
    }
    if !valid_machine_name(head) {
        return None;
    }
    let windows_ok = rest.starts_with('/')
        || rest.starts_with('~')
        || {
            // `win:C:\…` reads as rooted for a machine name.
            let bytes = rest.as_bytes();
            bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
        }
        || rest.starts_with('\\');
    if !windows_ok {
        return None;
    }
    Some((head.to_owned(), rest.to_owned()))
}

/// TS `fileErrors` mapping onto HTTP errors.
fn file_error_reply(machine: &str, text: &str, kind: &str, outcome: &FsOutcome) -> error::Result<(StatusCode, Bytes)> {
    match outcome {
        FsOutcome::NotFound => json(
            StatusCode::NOT_FOUND,
            opencode_api_types::FileNotFoundError {
                tag: opencode_api_types::FileNotFoundError::TAG.into(),
                path: text.to_owned(),
                message: format!("{kind} not found: {text}"),
            },
        ),
        FsOutcome::WrongKind(_) => json(
            StatusCode::NOT_FOUND,
            opencode_api_types::FileNotFoundError {
                tag: opencode_api_types::FileNotFoundError::TAG.into(),
                path: text.to_owned(),
                message: format!("{kind} not found: {text}"),
            },
        ),
        FsOutcome::Offline => json(
            StatusCode::SERVICE_UNAVAILABLE,
            ServiceUnavailableError {
                tag: ServiceUnavailableError::TAG.into(),
                message: format!("machine {machine} is offline"),
                service: Some(machine.to_owned()),
            },
        ),
        FsOutcome::Failed(reason) => {
            let message = format!("{machine} could not serve {text}: {reason}");
            if reason.contains("EACCES")
                || reason.contains("EPERM")
                || reason.to_lowercase().contains("permission denied")
                || reason.to_lowercase().contains("access is denied")
            {
                json(StatusCode::FORBIDDEN, ForbiddenError { tag: ForbiddenError::TAG.into(), message })
            } else {
                json(
                    StatusCode::CONFLICT,
                    ConflictError { tag: ConflictError::TAG.into(), message, resource: Some(text.to_owned()) },
                )
            }
        }
        FsOutcome::Ok(_) => unreachable!(),
    }
}

/// `GET /api/experimental/machine/file/list?path=...`
pub(super) async fn file_list(query: Option<&str>, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        return reply;
    }
    let path = query_param(query, "path").unwrap_or_default();
    let (machine, absolute, _written) = match locate_machine_path(&path, store).await {
        Ok(parts) => parts,
        Err(reply) => return reply,
    };
    let outcome = call_fs(&machine, serde_json::json!({ "type": "fs", "call": "list", "path": absolute })).await;
    match outcome {
        FsOutcome::Ok(result) => {
            let Some(items) = result.as_array() else {
                return file_error_reply(
                    &machine,
                    &path,
                    "Directory",
                    &FsOutcome::Failed("unexpected result".to_owned()),
                );
            };
            let mut entries: Vec<serde_json::Value> = Vec::new();
            for item in items {
                let Some(name) = item.get("name").and_then(serde_json::Value::as_str) else { continue };
                let ty = item.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
                if ty == "symlink" {
                    // Resolve through a zero-byte read like TS (dangling links drop out).
                    let joined = format!("{}/{}", absolute.trim_end_matches('/'), name);
                    match call_fs(&machine, serde_json::json!({ "type": "fs", "call": "read", "path": joined, "range": { "offset": 0, "length": 0 } })).await {
                        FsOutcome::Ok(info) => {
                            let resolved = info.get("info").and_then(|i| i.get("type")).and_then(serde_json::Value::as_str).unwrap_or("");
                            if resolved == "file" || resolved == "directory" {
                                entries.push(serde_json::json!({
                                    "path": format!("{machine}:{absolute}/{name}"),
                                    "type": resolved,
                                }));
                            }
                        }
                        FsOutcome::WrongKind(actual) if actual == "file" || actual == "directory" => {
                            entries.push(serde_json::json!({
                                "path": format!("{machine}:{absolute}/{name}"),
                                "type": actual,
                            }));
                        }
                        _ => {}
                    }
                    continue;
                }
                if ty == "file" || ty == "directory" {
                    entries.push(serde_json::json!({
                        "path": format!("{machine}:{absolute}/{name}"),
                        "type": ty,
                    }));
                }
            }
            entries.sort_by(|a, b| {
                let (pa, ta) = (a["path"].as_str().unwrap_or(""), a["type"].as_str().unwrap_or(""));
                let (pb, tb) = (b["path"].as_str().unwrap_or(""), b["type"].as_str().unwrap_or(""));
                match (ta, tb) {
                    ("directory", "directory") | ("file", "file") => pa.cmp(pb),
                    ("directory", _) => std::cmp::Ordering::Less,
                    _ => std::cmp::Ordering::Greater,
                }
            });
            json(StatusCode::OK, serde_json::json!({ "data": entries }))
        }
        other => file_error_reply(&machine, &path, "Directory", &other),
    }
}

/// `GET /api/experimental/machine/file/read?path=...` (TS `serveFile` over the
/// machine environment): probe read, validators, single Range, streamed body.
pub(super) async fn file_read(
    query: Option<&str>,
    headers: &hyper::HeaderMap,
    store: &Store,
) -> error::Result<(StatusCode, Vec<(String, String)>, Bytes)> {
    if let Some(reply) = require_enabled().await? {
        let (status, body) = reply?;
        return Ok((status, vec![("content-type".into(), "application/json".into())], body));
    }
    let path = query_param(query, "path").unwrap_or_default();
    let (machine, absolute, _written) = match locate_machine_path(&path, store).await {
        Ok(parts) => parts,
        Err(reply) => {
            let (status, body) = reply?;
            return Ok((status, vec![("content-type".into(), "application/json".into())], body));
        }
    };
    // Probe: one-byte read (follows symlinks, checks kind/size/mtime).
    let probe = call_fs(
        &machine,
        serde_json::json!({ "type": "fs", "call": "read", "path": absolute, "range": { "offset": 0, "length": 1 } }),
    )
    .await;
    let info = match probe {
        FsOutcome::Ok(result) => match result.get("info").cloned() {
            Some(info) => info,
            None => {
                let (status, body) =
                    file_error_reply(&machine, &path, "File", &FsOutcome::Failed("unexpected result".to_owned()))?;
                return Ok((status, vec![("content-type".into(), "application/json".into())], body));
            }
        },
        other => {
            let (status, body) = file_error_reply(&machine, &path, "File", &other)?;
            return Ok((status, vec![("content-type".into(), "application/json".into())], body));
        }
    };
    let size = info.get("size").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let mtime_ms = info.get("mtimeMs").and_then(serde_json::Value::as_i64).filter(|v| *v > 0);
    let etag = format!("W/\"{:x}-{:x}\"", size, mtime_ms.unwrap_or(0));
    let last_modified = mtime_ms.map(super::fs::format_http_date);
    let basename = absolute.rsplit('/').next().unwrap_or("").to_owned();
    let mime = super::fs::mime_type(&basename);
    use super::fs::Range;
    let mut validators: Vec<(String, String)> =
        vec![("cache-control".into(), "private, no-cache, no-transform".into()), ("etag".into(), etag.clone())];
    if let Some(last) = &last_modified {
        validators.push(("last-modified".into(), last.clone()));
    }
    if super::fs::is_not_modified(headers, &etag, last_modified.as_deref()) {
        let mut hdrs = super::fs::download_headers_full(&mime, &basename);
        hdrs.append(&mut validators);
        return Ok((StatusCode::NOT_MODIFIED, hdrs, Bytes::new()));
    }
    let range_header = headers.get("range").and_then(|v| v.to_str().ok()).map(ToOwned::to_owned);
    let is_get = true;
    let range = match (&range_header, is_get) {
        (Some(value), true) if super::fs::matches_if_range(headers, &etag, last_modified.as_deref()) => {
            super::fs::parse_range(value, size)
        }
        _ => Range::None,
    };
    match range {
        Range::Unsatisfiable => Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            vec![
                ("accept-ranges".into(), "bytes".into()),
                ("cache-control".into(), "private, no-store".into()),
                ("content-range".into(), format!("bytes */{size}")),
            ],
            Bytes::new(),
        )),
        Range::Single { start, end } => {
            let length = end - start + 1;
            let bytes = read_machine_range(&machine, &path, &absolute, start, length).await?;
            let mut hdrs = super::fs::download_headers_full(&mime, &basename);
            hdrs.append(&mut validators);
            hdrs.push(("accept-ranges".into(), "bytes".into()));
            hdrs.push(("content-range".into(), format!("bytes {start}-{end}/{size}")));
            hdrs.push(("content-length".into(), length.to_string()));
            Ok((StatusCode::PARTIAL_CONTENT, hdrs, Bytes::from(bytes)))
        }
        Range::None => {
            let bytes = read_machine_range(&machine, &path, &absolute, 0, size).await?;
            let mut hdrs = super::fs::download_headers_full(&mime, &basename);
            hdrs.append(&mut validators);
            hdrs.push(("accept-ranges".into(), "bytes".into()));
            hdrs.push(("content-length".into(), size.to_string()));
            Ok((StatusCode::OK, hdrs, Bytes::from(bytes)))
        }
    }
}

/// Read one range from the machine: bulk when over the threshold on a mux
/// link, control `fs read` otherwise (TS driver `read` selection).
async fn read_machine_range(
    machine: &str,
    text: &str,
    absolute: &str,
    offset: u64,
    length: u64,
) -> error::Result<Vec<u8>> {
    let bulk_threshold: u64 = 64 * 1024;
    if link_is_mux(machine).await && length > bulk_threshold {
        return match bulk_read_all(machine, absolute, Some((offset, length))).await {
            Ok((_info, bytes)) => Ok(bytes),
            Err(outcome) => {
                let (status, body) = file_error_reply(machine, text, "File", &outcome)?;
                Err(error::Error::msg(format!("machine read failed: {status} {}", String::from_utf8_lossy(&body))))
            }
        };
    }
    match call_fs(
        machine,
        serde_json::json!({
            "type": "fs",
            "call": "read",
            "path": absolute,
            "range": { "offset": offset, "length": length },
        }),
    )
    .await
    {
        FsOutcome::Ok(result) => {
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            let encoded = result.get("bytes").and_then(serde_json::Value::as_str).unwrap_or("");
            Ok(B64.decode(encoded).unwrap_or_default())
        }
        other => {
            let (status, body) = file_error_reply(machine, text, "File", &other)?;
            Err(error::Error::msg(format!("machine read failed: {status} {}", String::from_utf8_lossy(&body))))
        }
    }
}

/// Read a whole machine file for session tools (TS driver `read` selection:
/// bulk on mux for whole-file/>threshold ranges, control `fs read` else).
pub(super) async fn read_machine_file(id: &str, absolute: &str) -> Result<Vec<u8>, FsOutcome> {
    if link_is_mux(id).await {
        return bulk_read_all(id, absolute, None).await.map(|(_info, bytes)| bytes);
    }
    match call_fs(id, serde_json::json!({ "type": "fs", "call": "read", "path": absolute })).await {
        FsOutcome::Ok(result) => {
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            let encoded = result.get("bytes").and_then(serde_json::Value::as_str).unwrap_or("");
            Ok(B64.decode(encoded).unwrap_or_default())
        }
        other => Err(other),
    }
}

/// Stat a machine path (`fs stat`): `Ok(Some(info))`, `Ok(None)` = NotFound.
pub(super) async fn stat_machine_file(id: &str, absolute: &str) -> Result<Option<serde_json::Value>, FsOutcome> {
    match call_fs(id, serde_json::json!({ "type": "fs", "call": "stat", "path": absolute })).await {
        FsOutcome::Ok(info) => Ok(Some(info)),
        FsOutcome::NotFound => Ok(None),
        other => Err(other),
    }
}

/// List a machine directory (`fs list`).
pub(super) async fn list_machine_dir(id: &str, absolute: &str) -> Result<Vec<serde_json::Value>, FsOutcome> {
    match call_fs(id, serde_json::json!({ "type": "fs", "call": "list", "path": absolute })).await {
        FsOutcome::Ok(result) => Ok(result.as_array().cloned().unwrap_or_default()),
        other => Err(other),
    }
}

/// Tool-facing error text for a machine `FsOutcome` (TS read/write/edit
/// ToolFailure shapes for the wrapped errors reachable here).
pub(super) fn machine_tool_error(input_path: &str, outcome: &FsOutcome) -> String {
    match outcome {
        FsOutcome::NotFound => format!("File not found: {input_path}"),
        FsOutcome::WrongKind(actual) => format!("Path is a {actual}, not a file: {input_path}"),
        FsOutcome::Failed(message) => message.clone(),
        FsOutcome::Offline => format!("Unable to read {input_path}"),
        FsOutcome::Ok(_) => format!("Unable to read {input_path}"),
    }
}

/// `fs read` one range for machine tools; `Ok(None)` = NotFound.
pub(super) async fn read_machine_range_tool(
    id: &str,
    absolute: &str,
    offset: u64,
    length: u64,
) -> Result<Option<Vec<u8>>, FsOutcome> {
    if link_is_mux(id).await && length > BULK_THRESHOLD as u64 {
        return bulk_read_all(id, absolute, Some((offset, length)))
            .await
            .map(|(_info, bytes)| Some(bytes))
            .map_err(|outcome| outcome);
    }
    match call_fs(
        id,
        serde_json::json!({
            "type": "fs",
            "call": "read",
            "path": absolute,
            "range": { "offset": offset, "length": length },
        }),
    )
    .await
    {
        FsOutcome::Ok(result) => {
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            let encoded = result.get("bytes").and_then(serde_json::Value::as_str).unwrap_or("");
            Ok(Some(B64.decode(encoded).unwrap_or_default()))
        }
        FsOutcome::NotFound => Ok(None),
        other => Err(other),
    }
}

fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    let query = query?;
    url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

fn urlencoding(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn valid_machine_path(path: &str) -> bool {
    machine_of(path).is_some()
}

fn machine_of(path: &str) -> Option<String> {
    let (head, rest) = path.split_once(':')?;
    if !valid_machine_name(head) {
        return None;
    }
    if !rest.starts_with('/') && !rest.starts_with('~') {
        return None;
    }
    Some(head.to_owned())
}

// ---------------------------------------------------------------------------
// Handshake helpers used by `ws.rs`

pub(super) fn home_public_key() -> error::Result<[u8; 32]> {
    Ok(home_identity()?.public)
}

/// The home Ed25519 seed (TS `Identity.seed`): the iroh endpoint's
/// secret key derives its endpoint id from exactly these bytes, so the
/// id always equals the `home` public key of every join string.
pub(super) fn home_seed() -> error::Result<[u8; 32]> {
    Ok(home_identity()?.seed)
}

pub(super) fn sign_home_identity(bytes: &[u8]) -> error::Result<[u8; 64]> {
    sign_home(bytes)
}

pub(super) fn verify_worker_signature(public_key: &[u8], bytes: &[u8], signature: &[u8]) -> bool {
    verify_ed25519(public_key, bytes, signature)
}

pub(super) fn worker_key_b64(key: &[u8]) -> String {
    b64url(key)
}

pub(super) fn secret_digest(secret: &[u8]) -> String {
    secret_hash(secret)
}

pub(super) fn welcome_name(machine: &str) -> String {
    if valid_machine_name(machine) {
        return machine.to_owned();
    }
    let slug: String = machine
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' { c } else { '-' })
        .collect();
    let candidate = if slug.starts_with(|c: char| c.is_ascii_lowercase()) { slug } else { format!("w-{slug}") };
    let candidate: String = candidate.chars().take(63).collect();
    if valid_machine_name(&candidate) { candidate } else { "workspace".to_owned() }
}

pub(super) fn refusal_protocol_mismatch(worker: i64) -> MachineRefusal {
    MachineRefusal::ProtocolMismatch(MachineRefusalProtocolMismatch {
        r#type: tag::ProtocolMismatch,
        worker,
        server: PROTOCOL_MAX,
    })
}

pub(super) fn refusal_protocol_error() -> MachineRefusal {
    MachineRefusal::ProtocolError(MachineRefusalProtocolError { r#type: tag::ProtocolError })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bulk_write_roundtrip_with_fake_peer() {
        // Register a fake mux link whose outbox the test drains as the peer:
        // answer OPEN with OpenAck(credit), collect DATA, grant window,
        // then answer with the ok outcome on FIN.
        let id = "bulk-test-box";
        let (outbox_tx, mut outbox_rx) = tokio::sync::mpsc::unbounded_channel::<Outbound>();
        register_link(id, true, outbox_tx).await;

        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let writer = tokio::spawn({
            let payload = payload.clone();
            let id = id.to_owned();
            async move { bulk_write_all(&id, "/home/worker/out.bin", "write", &payload).await }
        });
        let mut received: Vec<u8> = Vec::new();
        let mut channel_id: u32 = 0;
        loop {
            let outbound = match tokio::time::timeout(std::time::Duration::from_secs(10), outbox_rx.recv()).await {
                Ok(Some(outbound)) => outbound,
                _ => panic!("peer timed out waiting for frames"),
            };
            let Outbound::Frame(bytes) = outbound else { continue };
            let frame = mux::decode(&bytes).expect("frame decodes");
            match frame {
                mux::Frame::Open { channel_id: ch, open } => {
                    channel_id = ch;
                    assert_eq!(open["kind"], "bulk-write");
                    assert_eq!(open["initialCredit"], 4096);
                    deliver_open_ack(id, ch, Ok(serde_json::json!({ "ok": true, "initialCredit": 4096 }))).await;
                }
                mux::Frame::Data { channel_id: ch, fin, payload: piece, .. } => {
                    assert_eq!(ch, channel_id);
                    received.extend_from_slice(&piece);
                    // Grant a fresh window per chunk so the sender never stalls.
                    bulk_add_credit(id, ch, 65536).await;
                    if fin {
                        deliver_bulk_data(id, ch, br#"{"ok":true}"#, true).await;
                        break;
                    }
                }
                _ => {}
            }
        }
        let result = writer.await.expect("writer task");
        assert!(
            result.is_ok(),
            "bulk write failed: {:?}",
            result.map_err(|e| match e {
                FsOutcome::Failed(m) => m,
                _ => "other".to_owned(),
            })
        );
        assert_eq!(received.len(), payload.len());
        assert_eq!(received, payload);
        unregister_link(id).await;
    }

    #[test]
    fn ed25519_seed07_vector() {
        let seed = [7u8; 32];
        let public = ed25519_public(&seed).unwrap();
        assert_eq!(
            public.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"
        );
        use ring::signature::{Ed25519KeyPair, KeyPair as _};
        const PKCS8_PREFIX: [u8; 16] =
            [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20];
        let mut pkcs8 = PKCS8_PREFIX.to_vec();
        pkcs8.extend_from_slice(&seed);
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8).unwrap();
        let sig = pair.sign(b"hello");
        assert_eq!(
            sig.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "359a315920d9541c3cc2a1dd1839f3e40bf23358a1d93a6ebd8303c0310ceb5025e679222ab016b4d822c5001e787e00c0ceaa6ac3c6e80248a944bd47104f0c"
        );
        assert!(verify_ed25519(&public, b"hello", sig.as_ref()));
    }
}
