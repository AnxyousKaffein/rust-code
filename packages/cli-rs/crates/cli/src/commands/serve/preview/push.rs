//! Push notifications (`PushList` subset): in-memory devices/settings/bells
//! with TS validation (https callback, future expiry, base64 uncompressed
//! P-256 phone key via ECDH agreement) and exact error shapes.

use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use hyper::StatusCode;
use hyper::body::{Bytes, Incoming};
use indexmap::IndexMap;
use opencode_api_types::{InvalidRequestError, PushDeviceNotFoundError, TaggedError};
use opencode_util::error;
use serde::Deserialize;
use tokio::sync::Mutex;

use super::json;
use super::session_store::Store;

#[derive(Clone)]
struct Device {
    id: String,
    name: String,
    platform: String,
    #[allow(dead_code)]
    callback_url: String,
    expires_at: i64,
    phone_key: String,
    server_key: String,
    secret: String,
    settings_default: String,
    sessions: IndexMap<String, Bell>,
    paused: bool,
    created_at: i64,
    updated_at: i64,
}

#[derive(Clone)]
struct Bell {
    level: String,
    until: Option<i64>,
}

#[derive(Clone, Default)]
struct State {
    devices: IndexMap<String, Device>,
    settings_paused: bool,
    settings_until: Option<i64>,
    session_bells: IndexMap<String, Bell>,
    /// `push:sent:<id>` registry (TS `KV`): which devices got a notification,
    /// so a later clear reaches only them.
    sent: IndexMap<String, (String, Vec<String>)>,
}

static PUSH: std::sync::OnceLock<Arc<Mutex<State>>> = std::sync::OnceLock::new();

fn state() -> &'static Arc<Mutex<State>> {
    PUSH.get_or_init(|| Arc::new(Mutex::new(State::default())))
}

fn invalid(message: String) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError { tag: InvalidRequestError::TAG.into(), message, kind: None, field: None },
    )
}

fn invalid_payload(message: String) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message,
            kind: Some("Payload".into()),
            field: None,
        },
    )
}

fn not_found(id: &str) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::NOT_FOUND,
        PushDeviceNotFoundError {
            tag: PushDeviceNotFoundError::TAG.into(),
            device_id: id.to_owned(),
            message: format!("No phone registered with ID {id}."),
        },
    )
}

fn now_ms() -> i64 {
    opencode_util::time::now_ms() as i64
}

fn valid_url(value: &str) -> bool {
    match opencode_api_types::js::parse_url(value) {
        Ok(url) => url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        Err(_) => false,
    }
}

/// ECDH agreement like TS `PushCrypto.agree`: base64 roundtrip, 65-byte
/// uncompressed point, secret via HKDF-SHA256(context, device id).
fn agree(phone_key_b64: &str, device_id: &str) -> Option<(String, String)> {
    use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
    use ring::rand::SystemRandom;

    let phone = STANDARD.decode(phone_key_b64).ok()?;
    if STANDARD.encode(&phone) != phone_key_b64 || phone.len() != 65 || phone[0] != 4 {
        return None;
    }
    let rng = SystemRandom::new();
    let server = EphemeralPrivateKey::generate(&ECDH_P256, &rng).ok()?;
    let server_key = STANDARD.encode(server.compute_public_key().ok()?.as_ref());
    let peer = UnparsedPublicKey::new(&ECDH_P256, &phone);
    let shared: Vec<u8> = agree_ephemeral(server, &peer, |material| material.to_vec()).ok()?;
    // HKDF-Extract+Expand (RFC 5869) with SHA-256, salt = device id, info = context.
    let context = b"OpenCode mobile notifications v2";
    let salt = device_id.as_bytes();
    let prk = {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, salt);
        ring::hmac::sign(&key, &shared).as_ref().to_vec()
    };
    let mut okm = Vec::new();
    let mut block: Vec<u8> = Vec::new();
    for counter in 1..=1u8 {
        let mut input = block.clone();
        input.extend_from_slice(context);
        input.push(counter);
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &prk);
        block = ring::hmac::sign(&key, &input).as_ref().to_vec();
        okm.extend_from_slice(&block);
    }
    okm.truncate(32);
    Some((server_key, STANDARD.encode(&okm)))
}

fn live_bells(bells: &IndexMap<String, Bell>, now: i64) -> IndexMap<String, Bell> {
    bells
        .iter()
        .filter(|(_, bell)| bell.until.is_none_or(|until| until > now))
        .map(|(key, bell)| (key.clone(), bell.clone()))
        .collect()
}

fn device_value(device: &Device, now: i64) -> serde_json::Value {
    let sessions: serde_json::Map<String, serde_json::Value> =
        live_bells(&device.sessions, now).iter().map(|(id, bell)| (id.clone(), bell_value(bell))).collect();
    serde_json::json!({
        "id": device.id,
        "name": device.name,
        "platform": device.platform,
        "expiresAt": device.expires_at,
        "settings": { "default": device.settings_default },
        "paused": device.paused,
        "sessions": sessions,
        "time": { "created": device.created_at, "updated": device.updated_at },
    })
}

fn bell_value(bell: &Bell) -> serde_json::Value {
    match bell.until {
        Some(until) => serde_json::json!({ "level": bell.level, "until": until }),
        None => serde_json::json!({ "level": bell.level }),
    }
}

fn info_value(state: &State, now: i64) -> serde_json::Value {
    let expired = state.settings_until.is_some_and(|until| until <= now);
    let settings = if expired || !state.settings_paused {
        serde_json::json!({ "paused": false })
    } else {
        match state.settings_until {
            Some(until) => serde_json::json!({ "paused": true, "until": until }),
            None => serde_json::json!({ "paused": true }),
        }
    };
    let devices: Vec<serde_json::Value> = state
        .devices
        .values()
        .filter(|device| device.expires_at > now)
        .map(|device| device_value(device, now))
        .collect();
    let sessions: serde_json::Map<String, serde_json::Value> = state
        .session_bells
        .iter()
        .filter(|(_, bell)| bell.until.is_none_or(|until| until > now))
        .map(|(id, bell)| (id.clone(), bell_value(bell)))
        .collect();
    serde_json::json!({ "settings": settings, "devices": devices, "sessions": sessions })
}

/// Whether any phone is registered (TS `PushList.hasDevices`), for the
/// plugin host's `experimental.push.send` gate.
pub(super) async fn has_devices() -> bool {
    state().lock().await.devices.len() > 0
}

/// `GET /api/experimental/push`
pub(super) async fn get(store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    let guard = state().lock().await;
    json(StatusCode::OK, serde_json::json!({ "data": info_value(&guard, now_ms()) }))
}

#[derive(Deserialize)]
struct RegisterInput {
    #[serde(rename = "callbackURL")]
    callback_url: String,
    #[serde(rename = "expiresAt")]
    expires_at: i64,
    #[serde(rename = "publicKey")]
    public_key: String,
    platform: String,
    name: String,
    #[serde(default)]
    settings: Option<DeviceSettingsInput>,
}

#[derive(Deserialize)]
struct DeviceSettingsInput {
    #[serde(rename = "default")]
    default_level: String,
}

async fn decode<T: serde::de::DeserializeOwned>(body: Incoming) -> Result<T, String> {
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| error.to_string())?.to_bytes();
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

/// `PUT /api/experimental/push/device/:deviceID`
pub(super) async fn register(id: &str, body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    let input: RegisterInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => return invalid(reason),
    };
    let now = now_ms();
    if !valid_url(&input.callback_url) {
        return invalid("callbackURL must be an https URL with no username or password".into());
    }
    if input.expires_at <= now {
        return invalid("expiresAt must be in the future".into());
    }
    let mut guard = state().lock().await;
    let existing = guard.devices.get(id).filter(|device| device.expires_at > now).cloned();
    let settings_default = input
        .settings
        .as_ref()
        .map(|settings| settings.default_level.clone())
        .or_else(|| existing.as_ref().map(|device| device.settings_default.clone()))
        .unwrap_or_else(|| "all".into());
    let (server_key, secret) = match &existing {
        Some(device) if device.phone_key == input.public_key => (device.server_key.clone(), device.secret.clone()),
        _ => match agree(&input.public_key, id) {
            Some(pair) => pair,
            None => return invalid("publicKey must be a base64 uncompressed P-256 public key".into()),
        },
    };
    let device = Device {
        id: id.to_owned(),
        name: input.name.clone(),
        platform: input.platform.clone(),
        callback_url: input.callback_url.clone(),
        expires_at: input.expires_at,
        phone_key: input.public_key.clone(),
        server_key: server_key.clone(),
        secret,
        settings_default,
        sessions: existing.as_ref().map(|device| device.sessions.clone()).unwrap_or_default(),
        paused: existing.as_ref().map(|device| device.paused).unwrap_or(false),
        created_at: existing.as_ref().map(|device| device.created_at).unwrap_or(now),
        updated_at: now,
    };
    guard.devices.insert(id.to_owned(), device);
    json(StatusCode::OK, serde_json::json!({ "data": { "publicKey": server_key } }))
}

/// `DELETE /api/experimental/push/device/:deviceID` (204 always).
pub(super) async fn remove(id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    state().lock().await.devices.shift_remove(id);
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

#[derive(Deserialize)]
struct DevicePatchInput {
    #[serde(default)]
    paused: Option<bool>,
    #[serde(default)]
    settings: Option<DeviceSettingsInput>,
}

/// `PATCH /api/experimental/push/device/:deviceID`
pub(super) async fn update(id: &str, body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    let input: DevicePatchInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => return invalid(reason),
    };
    let now = now_ms();
    let mut guard = state().lock().await;
    let Some(device) = guard.devices.get_mut(id).filter(|device| device.expires_at > now) else {
        return not_found(id);
    };
    if let Some(paused) = input.paused {
        device.paused = paused;
    }
    if let Some(settings) = &input.settings {
        device.settings_default = settings.default_level.clone();
    }
    device.sessions = live_bells(&device.sessions, now);
    device.updated_at = now;
    let value = device_value(device, now);
    json(StatusCode::OK, serde_json::json!({ "data": value }))
}

#[derive(Deserialize)]
struct BellInput {
    level: String,
    #[serde(default)]
    until: Option<i64>,
}

fn check_bell(input: &BellInput, now: i64) -> Result<Bell, String> {
    if !matches!(input.level.as_str(), "all" | "attention" | "none") {
        // TS decodes `Push.Level` before the handler runs: invalid values are a
        // Payload decoding failure, not the core `InvalidError` reason shape.
        return Err("Expected Push.Level\n  at [\"level\"]".into());
    }
    if let Some(until) = input.until
        && until <= now
    {
        return Err("until must be in the future".into());
    }
    Ok(Bell { level: input.level.clone(), until: input.until })
}

fn subagent_message() -> error::Result<(StatusCode, Bytes)> {
    invalid("Set the bell on the top-level session, not on a subagent".into())
}

async fn reject_subagent(session_id: &str, store: &Store) -> error::Result<Option<(StatusCode, Bytes)>> {
    match store.get(session_id).await? {
        Some(session) if session.parent_id.is_some() => Ok(Some(subagent_message()?)),
        _ => Ok(None),
    }
}

/// `PUT /api/experimental/push/device/:deviceID/session/:sessionID`
pub(super) async fn set_device_bell(
    id: &str,
    session_id: &str,
    body: Incoming,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = reject_subagent(session_id, store).await? {
        return Ok(reply);
    }
    let input: BellInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => return invalid(reason),
    };
    let now = now_ms();
    let bell = match check_bell(&input, now) {
        Ok(bell) => bell,
        Err(reason) if reason.starts_with("Expected Push.Level") => return invalid_payload(reason),
        Err(reason) => return invalid(reason),
    };
    let mut guard = state().lock().await;
    let Some(device) = guard.devices.get_mut(id).filter(|device| device.expires_at > now) else {
        return not_found(id);
    };
    device.sessions.insert(session_id.to_owned(), bell.clone());
    device.updated_at = now;
    json(StatusCode::OK, serde_json::json!({ "data": bell_value(&bell) }))
}

/// `DELETE /api/experimental/push/device/:deviceID/session/:sessionID`
pub(super) async fn remove_device_bell(
    id: &str,
    session_id: &str,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    let now = now_ms();
    let mut guard = state().lock().await;
    let Some(device) = guard.devices.get_mut(id).filter(|device| device.expires_at > now) else {
        return not_found(id);
    };
    device.sessions.shift_remove(session_id);
    device.updated_at = now;
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

/// `PUT /api/experimental/push/session/:sessionID`
pub(super) async fn set_session_bell(
    session_id: &str,
    body: Incoming,
    store: &Store,
) -> error::Result<(StatusCode, Bytes)> {
    if let Some(reply) = reject_subagent(session_id, store).await? {
        return Ok(reply);
    }
    let input: BellInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => return invalid(reason),
    };
    let bell = match check_bell(&input, now_ms()) {
        Ok(bell) => bell,
        Err(reason) if reason.starts_with("Expected Push.Level") => return invalid_payload(reason),
        Err(reason) => return invalid(reason),
    };
    state().lock().await.session_bells.insert(session_id.to_owned(), bell.clone());
    json(StatusCode::OK, serde_json::json!({ "data": bell_value(&bell) }))
}

/// `DELETE /api/experimental/push/session/:sessionID`
pub(super) async fn remove_session_bell(session_id: &str, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    state().lock().await.session_bells.shift_remove(session_id);
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

#[derive(Deserialize)]
struct SettingsInput {
    paused: bool,
    #[serde(default)]
    until: Option<i64>,
}

/// `PUT /api/experimental/push/settings`
pub(super) async fn set_settings(body: Incoming, store: &Store) -> error::Result<(StatusCode, Bytes)> {
    let _ = store;
    let input: SettingsInput = match decode(body).await {
        Ok(input) => input,
        Err(reason) => return invalid(reason),
    };
    let now = now_ms();
    if input.paused && input.until.is_some_and(|until| until <= now) {
        return invalid("until must be in the future".into());
    }
    let mut guard = state().lock().await;
    if input.paused {
        guard.settings_paused = true;
        guard.settings_until = input.until;
    } else {
        guard.settings_paused = false;
        guard.settings_until = None;
    }
    let value = if guard.settings_paused {
        match guard.settings_until {
            Some(until) => serde_json::json!({ "paused": true, "until": until }),
            None => serde_json::json!({ "paused": true }),
        }
    } else {
        serde_json::json!({ "paused": false })
    };
    json(StatusCode::OK, serde_json::json!({ "data": value }))
}

// ---------------------------------------------------------------------------
// Sender (TS `PushSender`): seal + POST fan-out with retries, `sent`
// registry for clears. The relay delivers a silent box without an alert;
// it only wakes the app.

const MAX_MESSAGE_BYTES: usize = 2600;
const MAX_BODY_CHARS: usize = 200;
const PUSH_ATTEMPTS: u32 = 3;
const PUSH_CONTEXT: &[u8] = b"OpenCode mobile notifications v2";

/// One notification about to be delivered (TS `PushSender.Notification`).
#[derive(Clone)]
pub(super) struct Notification {
    pub(super) id: String,
    pub(super) ntype: String,
    pub(super) session_id: String,
    pub(super) directory: String,
    pub(super) time: i64,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) data: serde_json::Value,
    pub(super) attention: bool,
}

/// Encrypts a message for one phone: base64 of nonce, ciphertext and tag
/// (TS `PushCrypto.seal`: AES-256-GCM, AAD `<context>:<device id>`).
fn seal(secret_b64: &str, device_id: &str, plaintext: &str) -> Option<String> {
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
    use ring::rand::{SecureRandom, SystemRandom};

    let secret = STANDARD.decode(secret_b64).ok()?;
    if secret.len() != 32 {
        return None;
    }
    let rng = SystemRandom::new();
    let mut nonce_bytes = [0u8; 12];
    rng.fill(&mut nonce_bytes).ok()?;
    let key = UnboundKey::new(&AES_256_GCM, &secret).ok()?;
    let sealing = LessSafeKey::new(key);
    let aad_text = format!("{}:{}", String::from_utf8_lossy(PUSH_CONTEXT), device_id);
    let mut body = plaintext.as_bytes().to_vec();
    sealing
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce_bytes), Aad::from(aad_text.as_bytes()), &mut body)
        .ok()?;
    let mut out = nonce_bytes.to_vec();
    out.extend_from_slice(&body);
    Some(STANDARD.encode(out))
}

/// Drops chars from the end of `text` until its JSON is at least `bytes`
/// shorter, then adds "…" (TS `shorten`). `None` when nothing is left.
fn shorten(text: &str, bytes: usize) -> Option<String> {
    let mut chars: Vec<char> = text.chars().collect();
    let mut dropped = 0usize;
    while !chars.is_empty() && dropped < bytes + 3 {
        let ch = chars.pop()?;
        let mut buf = [0u8; 4];
        let encoded = serde_json::to_string(ch.encode_utf8(&mut buf)).ok()?;
        dropped += encoded.len().saturating_sub(2);
    }
    if chars.is_empty() {
        return None;
    }
    let mut out: String = chars.into_iter().collect();
    out.push('…');
    Some(out)
}

/// The JSON the phone decrypts (TS `PushSender.message`), cut so the box
/// stays within the relay limit. Ids, title and body are never cut; body
/// is capped at 200 chars first.
fn message_text(notification: &Notification) -> String {
    let chars: Vec<char> = notification.body.chars().collect();
    let body: String = if chars.len() > MAX_BODY_CHARS {
        let mut cut: String = chars[..MAX_BODY_CHARS - 1].iter().collect();
        cut.push('…');
        cut
    } else {
        notification.body.clone()
    };
    let make = |data: &serde_json::Value| -> String {
        let mut value = serde_json::json!({
            "v": 1,
            "type": notification.ntype,
            "id": notification.id,
            "time": notification.time,
            "sessionID": notification.session_id,
            "directory": notification.directory,
            "title": notification.title,
            "body": body,
            "data": data,
        });
        if notification.attention {
            value["attention"] = serde_json::json!(true);
        }
        serde_json::to_string(&value).unwrap_or_default()
    };
    let mut data = notification.data.clone();
    let initial = make(&data);
    if initial.len() <= MAX_MESSAGE_BYTES {
        return initial;
    }
    // Cut steps in TS order: inlineReply, text, error.message, resources,
    // field options descriptions, field descriptions. Each cut measures
    // against the full serialized message.
    let over = |candidate: &serde_json::Value| -> usize { make(candidate).len().saturating_sub(MAX_MESSAGE_BYTES) };
    let mut sizes_ok = false;
    if data.get("inlineReply").is_some() {
        data.as_object_mut().map(|map| map.remove("inlineReply"));
        data.as_object_mut().map(|map| map.insert("truncated".into(), serde_json::json!(true)));
        sizes_ok = make(&data).len() <= MAX_MESSAGE_BYTES;
    }
    if !sizes_ok && data.get("text").is_some() {
        data.as_object_mut().map(|map| map.remove("text"));
        data.as_object_mut().map(|map| map.insert("truncated".into(), serde_json::json!(true)));
        sizes_ok = make(&data).len() <= MAX_MESSAGE_BYTES;
    }
    if !sizes_ok
        && let Some(message) = data
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
    {
        let marked = {
            let mut marked = data.clone();
            marked.as_object_mut().map(|map| map.insert("truncated".into(), serde_json::json!(true)));
            marked
        };
        if let Some(short) = shorten(&message, over(&marked)) {
            if let Some(error) = data.get_mut("error") {
                error.as_object_mut().map(|map| map.insert("message".into(), serde_json::json!(short)));
            }
            data.as_object_mut().map(|map| map.insert("truncated".into(), serde_json::json!(true)));
            sizes_ok = make(&data).len() <= MAX_MESSAGE_BYTES;
        }
    }
    if !sizes_ok && let Some(resources) = data.get("resources").and_then(serde_json::Value::as_array).cloned() {
        let total = resources.len();
        let mut kept: Vec<serde_json::Value> = Vec::new();
        for item in &resources {
            let mut candidate = data.clone();
            let mut trial = kept.clone();
            trial.push(item.clone());
            if let Some(map) = candidate.as_object_mut() {
                map.insert("resources".into(), serde_json::json!(trial));
                map.insert("truncated".into(), serde_json::json!(true));
                if trial.len() < total {
                    map.insert("resourceCount".into(), serde_json::json!(total));
                }
            }
            let over_bytes = over(&candidate);
            if over_bytes > 0 {
                if let Some(text) = item.as_str()
                    && let Some(short) = shorten(text, over_bytes)
                {
                    kept.push(serde_json::json!(short));
                }
                break;
            }
            kept.push(item.clone());
        }
        if let Some(map) = data.as_object_mut() {
            map.insert("resources".into(), serde_json::json!(kept));
            map.insert("truncated".into(), serde_json::json!(true));
            // resourceCount only when something was dropped (TS: kept < all).
        }
        sizes_ok = make(&data).len() <= MAX_MESSAGE_BYTES;
    }
    if sizes_ok {
        return make(&data);
    }
    // Final fallback: keep only the id-ish fields (TS last `make`).
    let keep = [
        "requestID",
        "formID",
        "replySessionID",
        "kind",
        "fieldCount",
        "decisions",
        "outcome",
        "messageID",
        "idleMessageID",
        "background",
    ];
    let mut slim = serde_json::Map::new();
    if let Some(map) = data.as_object() {
        for key in keep {
            if let Some(value) = map.get(key) {
                slim.insert(key.to_owned(), value.clone());
            }
        }
    }
    slim.insert("truncated".into(), serde_json::json!(true));
    make(&serde_json::Value::Object(slim))
}

/// Bell level for a device+session (TS `PushSender.level`).
fn effective_level(device: &Device, sessions: &IndexMap<String, Bell>, session_id: &str, now: i64) -> String {
    let device_bell = device.sessions.get(session_id).filter(|bell| bell.until.is_none_or(|until| until > now));
    if let Some(bell) = device_bell {
        return bell.level.clone();
    }
    if let Some(bell) = sessions.get(session_id).filter(|bell| bell.until.is_none_or(|until| until > now)) {
        return bell.level.clone();
    }
    device.settings_default.clone()
}

/// Deliver one sealed box to one device (TS `PushSender.push`): POST
/// `{box}` (or `{box, silent}`), 3 attempts with 1s backoff, 404/410
/// deregisters the device when the callback matches.
async fn deliver_box(device: &Device, text: &str, silent: bool) -> Result<(), String> {
    let Some(box_text) = seal(&device.secret, &device.id, text) else {
        return Err("seal failed".to_owned());
    };
    let transport = opencode_ai::ReqwestTransport::new(opencode_ai::ReqwestTransport::fresh_client());
    let payload = if silent {
        serde_json::json!({ "box": box_text, "silent": true })
    } else {
        serde_json::json!({ "box": box_text })
    };
    let body_value = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    for attempt in 1..=PUSH_ATTEMPTS {
        let status: Option<u16> = {
            use opencode_ai::transport::Transport as _;
            let mut headers = std::collections::BTreeMap::new();
            headers.insert("content-type".to_owned(), "application/json".to_owned());
            let request = opencode_ai::transport::HttpRequest {
                method: "POST".to_owned(),
                url: device.callback_url.clone(),
                headers,
                body: Some(Bytes::from(body_value.clone())),
            };
            match transport.send(request).await {
                Ok(response) => Some(response.status),
                Err(_error) => None,
            }
        };
        match status {
            Some(404 | 410) => {
                let mut guard = state().lock().await;
                if guard.devices.get(&device.id).is_some_and(|stored| stored.callback_url == device.callback_url) {
                    guard.devices.shift_remove(&device.id);
                }
                return Ok(());
            }
            Some(status) if status < 300 => return Ok(()),
            Some(status) if status < 500 => return Err(format!("relay rejected a push notification: {status}")),
            _ => {
                if attempt < PUSH_ATTEMPTS {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
    }
    Err(format!("gave up sending a push notification after {PUSH_ATTEMPTS} attempts"))
}

/// Sends a notification to every phone that wants it (TS
/// `PushSender.deliver`): global pause, per-device pause, bell level
/// gating, `sent` registry written before pushing.
pub(super) async fn send_notification(notification: Notification) {
    let now = now_ms();
    let (targets, previous): (Vec<Device>, Option<Vec<String>>) = {
        let guard = state().lock().await;
        let paused = guard.settings_paused && guard.settings_until.is_none_or(|until| until > now);
        if paused {
            return;
        }
        let devices: Vec<Device> = guard
            .devices
            .values()
            .filter(|device| device.expires_at > now)
            .filter(|device| !device.paused)
            .filter(|device| {
                let wanted = effective_level(device, &guard.session_bells, &notification.session_id, now);
                wanted != "none" && !(wanted == "attention" && !notification.attention)
            })
            .cloned()
            .collect();
        let previous = guard.sent.get(&notification.id).map(|(_, ids)| ids.clone());
        (devices, previous)
    };
    if targets.is_empty() {
        return;
    }
    {
        let mut guard = state().lock().await;
        let mut merged: Vec<String> = previous.unwrap_or_default();
        for device in &targets {
            if !merged.contains(&device.id) {
                merged.push(device.id.clone());
            }
        }
        guard.sent.insert(notification.id.clone(), (notification.session_id.clone(), merged));
    }
    let text = message_text(&notification);
    for device in &targets {
        let _ = deliver_box(device, &text, false).await;
    }
}

/// Clears notifications from the phones that got them (TS
/// `PushSender.clear`): silent boxes with `{v:1, type:"clear", ids, time}`.
pub(super) async fn clear_notifications(ids: &[String], time: i64) {
    if ids.is_empty() {
        return;
    }
    let mut cleared: Vec<(String, Vec<String>)> = Vec::new();
    {
        let mut guard = state().lock().await;
        for id in ids {
            if let Some((_, devices)) = guard.sent.shift_remove(id) {
                cleared.push((id.clone(), devices));
            }
        }
    }
    if cleared.is_empty() {
        return;
    }
    let now = now_ms();
    let devices: Vec<Device> = {
        let guard = state().lock().await;
        guard.devices.values().filter(|device| device.expires_at > now).cloned().collect()
    };
    for (id, device_ids) in &cleared {
        let text = serde_json::json!({ "v": 1, "type": "clear", "ids": [id], "time": time }).to_string();
        for device in devices.iter().filter(|device| device_ids.contains(&device.id)) {
            let _ = deliver_box(device, &text, true).await;
        }
    }
}

/// Clears every notification sent for a session (TS `PushSender.clearSession`).
pub(super) async fn clear_session_notifications(session_id: &str, time: i64) {
    let ids: Vec<String> = {
        let guard = state().lock().await;
        guard.sent.iter().filter(|(_, (owner, _))| owner == session_id).map(|(id, _)| id.clone()).collect()
    };
    clear_notifications(&ids, time).await;
}
