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
