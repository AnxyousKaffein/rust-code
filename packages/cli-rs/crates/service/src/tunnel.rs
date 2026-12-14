//! The OpenTunnel client in Rust: tunnel identity storage (XDG), the hosted
//! API (create/bind/read certificate with retries), CSR generation, and the
//! bridge that forwards public connections to the local service. Mirrors
//! `@opentunnel/client` 0.6.2 and `remote-tunnel.ts`, so `service set remote
//! true`, `pair --remote` and the managed service's tunnel need no TypeScript
//! SDK.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite;

use opencode_local::paths::Paths;
use serde::{Deserialize, Serialize};

pub mod api;

// ---------------------------------------------------------------------------
// Identity storage (`OpenTunnelStorage.xdg`)
// ---------------------------------------------------------------------------

/// A stored tunnel identity (`OpenTunnelIdentity`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    pub hostname: String,
    pub token: String,
    pub private_key: String,
    pub certificate: String,
    pub chain: String,
    pub certificate_expiry: String,
}

/// A pending identity whose certificate has not been issued yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingIdentity {
    pub id: String,
    pub hostname: String,
    pub token: String,
    pub private_key: String,
    pub csr: String,
}

#[derive(Serialize)]
struct TunnelMeta<'a> {
    id: &'a str,
    hostname: &'a str,
    #[serde(rename = "certificateExpiry")]
    certificate_expiry: &'a str,
}

#[derive(Deserialize)]
struct TunnelMetaIn {
    id: String,
    hostname: String,
    #[serde(rename = "certificateExpiry")]
    certificate_expiry: String,
}

#[derive(Serialize)]
struct PendingMeta<'a> {
    id: &'a str,
    hostname: &'a str,
    csr: &'a str,
}

#[derive(Deserialize)]
struct PendingMetaIn {
    id: String,
    hostname: String,
    csr: String,
}

/// The XDG storage root for a profile (`<data>/opentunnel/<profile>`).
pub fn profile_dir(paths: &Paths, profile: &str) -> PathBuf {
    paths.data.parent().unwrap_or(&paths.data).join("opentunnel").join(profile)
}

fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_private(path: &Path, body: &str) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    use std::io::Write as _;
    options.open(path)?.write_all(body.as_bytes())
}

fn ensure_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Loads a complete identity; `None` when no tunnel metadata exists, an error
/// when the stored identity is incomplete (as the SDK does).
pub fn load(paths: &Paths, profile: &str) -> io::Result<Option<Identity>> {
    let root = profile_dir(paths, profile);
    let Some(metadata) = read_optional(&root.join("tunnel.json"))? else { return Ok(None) };
    let meta: TunnelMetaIn = serde_json::from_str(&metadata).map_err(io::Error::other)?;
    let token = read_optional(&root.join("token"))?;
    let private_key = read_optional(&root.join("private-key.pem"))?;
    let certificate = read_optional(&root.join("certificate.pem"))?;
    let chain = read_optional(&root.join("chain.pem"))?;
    if token.as_deref().is_none_or(|t| t.trim().is_empty())
        || private_key.is_none()
        || certificate.is_none()
        || chain.is_none()
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("Incomplete tunnel identity for {profile}")));
    }
    Ok(Some(Identity {
        id: meta.id,
        hostname: meta.hostname,
        token: token.unwrap().trim().to_owned(),
        private_key: private_key.unwrap(),
        certificate: certificate.unwrap(),
        chain: chain.unwrap(),
        certificate_expiry: meta.certificate_expiry,
    }))
}

/// Loads a pending identity; `None` when none exists.
pub fn load_pending(paths: &Paths, profile: &str) -> io::Result<Option<PendingIdentity>> {
    let root = profile_dir(paths, profile);
    let Some(metadata) = read_optional(&root.join("pending.json"))? else { return Ok(None) };
    let meta: PendingMetaIn = serde_json::from_str(&metadata).map_err(io::Error::other)?;
    let token = read_optional(&root.join("token"))?;
    let private_key = read_optional(&root.join("private-key.pem"))?;
    if token.as_deref().is_none_or(|t| t.trim().is_empty()) || private_key.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Incomplete pending tunnel identity for {profile}"),
        ));
    }
    Ok(Some(PendingIdentity {
        id: meta.id,
        hostname: meta.hostname,
        token: token.unwrap().trim().to_owned(),
        private_key: private_key.unwrap(),
        csr: meta.csr,
    }))
}

/// Saves a pending identity (mode 0600, directory 0700).
pub fn save_pending(paths: &Paths, profile: &str, pending: &PendingIdentity) -> io::Result<()> {
    let root = profile_dir(paths, profile);
    ensure_dir(&root)?;
    let meta = PendingMeta { id: &pending.id, hostname: &pending.hostname, csr: &pending.csr };
    write_private(
        &root.join("pending.json"),
        &format!("{}\n", serde_json::to_string_pretty(&meta).map_err(io::Error::other)?),
    )?;
    write_private(&root.join("token"), &format!("{}\n", pending.token))?;
    write_private(&root.join("private-key.pem"), &pending.private_key)?;
    Ok(())
}

/// Saves a complete identity and removes the pending marker.
pub fn save(paths: &Paths, profile: &str, identity: &Identity) -> io::Result<()> {
    let root = profile_dir(paths, profile);
    ensure_dir(&root)?;
    let meta =
        TunnelMeta { id: &identity.id, hostname: &identity.hostname, certificate_expiry: &identity.certificate_expiry };
    write_private(
        &root.join("tunnel.json"),
        &format!("{}\n", serde_json::to_string_pretty(&meta).map_err(io::Error::other)?),
    )?;
    write_private(&root.join("token"), &format!("{}\n", identity.token))?;
    write_private(&root.join("private-key.pem"), &identity.private_key)?;
    write_private(&root.join("certificate.pem"), &identity.certificate)?;
    write_private(&root.join("chain.pem"), &identity.chain)?;
    let _ = std::fs::remove_file(root.join("pending.json"));
    Ok(())
}

/// The public hostname for a route (`<route>.<hostname>`), once complete.
pub fn hostname(paths: &Paths, profile: &str, route: &str) -> io::Result<Option<String>> {
    match load(paths, profile)? {
        Some(identity) => Ok(Some(format!("{route}.{}", identity.hostname))),
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Provisioning (`tunnel.ensure` / `tunnel.create`)
// ---------------------------------------------------------------------------

/// The API base (`OPENTUNNEL_API`, else the hosted service).
pub fn api_base() -> String {
    std::env::var("OPENTUNNEL_API")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://opentunnel.xyz".into())
}

/// Ensures a tunnel identity exists for `profile`, creating/registering one
/// when needed and resuming pending issuance. Returns the identity.
pub async fn ensure(paths: &Paths, profile: &str, api: &str) -> Result<Identity, api::Error> {
    if let Some(existing) = load(paths, profile).map_err(api::Error::from)? {
        // Check the certificate with the server; a renewed one replaces the stored copy.
        match api::get_certificate(api, &existing.token, &existing.id).await {
            Ok(api::CertState::Ready { certificate, chain, expiry }) if certificate != existing.certificate => {
                let renewed = Identity { certificate, chain, certificate_expiry: expiry, ..existing.clone() };
                save(paths, profile, &renewed).map_err(api::Error::from)?;
                return Ok(renewed);
            }
            Ok(api::CertState::Failed { .. }) => {
                // Re-provision with the same id/hostname/token.
                return provision(paths, profile, api, &existing.id, &existing.hostname, &existing.token).await;
            }
            Ok(_) => return Ok(existing),
            Err(_) if certificate_still_valid(&existing.certificate_expiry) => return Ok(existing),
            Err(error) => return Err(error),
        }
    }
    create(paths, profile, api).await
}

fn certificate_still_valid(expiry: &str) -> bool {
    expiry > iso_now().as_str()
}

fn iso_now() -> String {
    let secs =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    format_iso(secs)
}

fn format_iso(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 1_465);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z", tod / 3600, (tod % 3600) / 60, tod % 60)
}

/// Creates a tunnel (resuming a pending one when present).
pub async fn create(paths: &Paths, profile: &str, api: &str) -> Result<Identity, api::Error> {
    if load(paths, profile).map_err(api::Error::from)?.is_some() {
        return Err(api::Error::message(format!("Profile '{profile}' already has a tunnel")));
    }
    if let Some(pending) = load_pending(paths, profile).map_err(api::Error::from)? {
        return complete_pending(paths, profile, api, pending).await;
    }
    let (id, hostname, token) = api::create_tunnel(api).await?;
    provision(paths, profile, api, &id, &hostname, &token).await
}

async fn provision(
    paths: &Paths,
    profile: &str,
    api: &str,
    id: &str,
    hostname: &str,
    token: &str,
) -> Result<Identity, api::Error> {
    let (private_key, csr) = api::generate_key_and_csr(hostname)?;
    let pending =
        PendingIdentity { id: id.to_owned(), hostname: hostname.to_owned(), token: token.to_owned(), private_key, csr };
    save_pending(paths, profile, &pending).map_err(api::Error::from)?;
    complete_pending(paths, profile, api, pending).await
}

async fn complete_pending(
    paths: &Paths,
    profile: &str,
    api: &str,
    pending: PendingIdentity,
) -> Result<Identity, api::Error> {
    api::bind_certificate(api, &pending.token, &pending.id, &pending.csr).await?;
    let certificate = loop {
        match api::get_certificate(api, &pending.token, &pending.id).await? {
            api::CertState::Ready { certificate, chain, expiry } => {
                break (certificate, chain, expiry);
            }
            api::CertState::Failed { reason } => {
                return Err(api::Error::message(format!("Certificate issuance failed: {reason}")));
            }
            api::CertState::Challenge { .. } | api::CertState::Issuing => {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };
    let identity = Identity {
        id: pending.id.clone(),
        hostname: pending.hostname.clone(),
        token: pending.token.clone(),
        private_key: pending.private_key.clone(),
        certificate: certificate.0,
        chain: certificate.1,
        certificate_expiry: certificate.2,
    };
    save(paths, profile, &identity).map_err(api::Error::from)?;
    Ok(identity)
}

// ---------------------------------------------------------------------------
// Bridge (WebSocket + mTLS termination + forwarding)
// ---------------------------------------------------------------------------

const VERSION: &str = "0.1.0";
const MAX_CONNS: usize = 256;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A route: name → local target (`host:port`).
pub type Routes = HashMap<String, String>;

/// Whether a bridge failure is fatal (no retry), mirroring `remote-tunnel.ts`.
pub fn fatal(message: &str, code: Option<&str>) -> bool {
    matches!(code, Some("bad_token") | Some("cert_not_ready"))
        || message.starts_with("Certificate issuance failed")
        || message.contains("unsupported proxy scheme")
        || message.contains("not a valid proxy URL")
}

fn backoff(attempt: u32) -> Duration {
    let base = 250u64.saturating_mul(1u64 << attempt.min(16)).min(30_000);
    let half = base / 2;
    let jitter = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0))
        % half.max(1);
    Duration::from_millis(half + jitter)
}

fn is_valid_route_name(name: &str) -> bool {
    name == "@"
        || (!name.is_empty()
            && name.len() <= 63
            && !name.starts_with('-')
            && !name.ends_with('-')
            && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

fn parse_target(target: &str) -> Option<(String, u16)> {
    let (host, port) = target.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

/// Validates routes like the SDK's `validateRoutes`.
pub fn validate_routes(routes: &Routes) -> Result<(), String> {
    for (name, target) in routes {
        if !is_valid_route_name(name) {
            return Err(format!("Invalid route name '{name}'"));
        }
        if parse_target(target).is_none() {
            return Err(format!("Invalid target '{target}' for route '{name}': use host:port"));
        }
    }
    Ok(())
}

/// The outcome of a bridge run.
#[derive(Debug)]
pub enum Outcome {
    /// Attached and served until shutdown.
    Shutdown,
    /// A fatal error stopped the tunnel for good.
    Fatal(String),
}

/// Runs the bridge for `route` → `target`, reconnecting with backoff until
/// `shutdown` resolves or a fatal error occurs. `on_url` reports the public
/// URL while attached (and `None` when detached).
pub async fn run_bridge<F, Fut>(
    api_base: &str,
    identity: Identity,
    route: String,
    target: String,
    mut on_url: F,
    mut shutdown: Fut,
) -> Outcome
where
    F: FnMut(Option<String>),
    Fut: std::future::Future<Output = ()> + Unpin,
{
    let mut routes: Routes = HashMap::new();
    routes.insert(route.clone(), target);
    if let Err(error) = validate_routes(&routes) {
        return Outcome::Fatal(error);
    }
    let public = format!("https://{route}.{}", identity.hostname);
    let mut attempt: u32 = 0;
    loop {
        tokio::select! {
            _ = &mut shutdown => {
                on_url(None);
                return Outcome::Shutdown;
            }
            result = session(api_base, &identity, &routes, &mut on_url, &public) => {
                match result {
                    SessionEnd::Retry(error) => {
                        if fatal(&error, None) {
                            return Outcome::Fatal(error);
                        }
                        tokio::select! {
                            _ = &mut shutdown => return Outcome::Shutdown,
                            _ = tokio::time::sleep(backoff(attempt)) => {}
                        }
                        attempt = attempt.saturating_add(1);
                    }
                    SessionEnd::AttachedThen(error) => {
                        if fatal(&error, None) {
                            return Outcome::Fatal(error);
                        }
                        attempt = 0;
                        tokio::select! {
                            _ = &mut shutdown => return Outcome::Shutdown,
                            _ = tokio::time::sleep(backoff(attempt)) => {}
                        }
                        attempt = attempt.saturating_add(1);
                    }
                    SessionEnd::Fatal(error) => return Outcome::Fatal(error),
                }
            }
        }
    }
}

enum SessionEnd {
    Retry(String),
    AttachedThen(String),
    Fatal(String),
}

/// One bridge session. Calls `on_url(Some(public))` once attached and
/// `on_url(None)` when the session ends.
async fn session<F: FnMut(Option<String>)>(
    api_base: &str,
    identity: &Identity,
    routes: &Routes,
    on_url: &mut F,
    public: &str,
) -> SessionEnd {
    let id = percent_encode(&identity.id);
    let ws_url = format!("{}/api/tunnel/{id}/connect", api_base.trim_end_matches('/'))
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let request = match ws_request(&ws_url) {
        Ok(request) => request,
        Err(error) => return SessionEnd::Retry(error),
    };
    let (mut stream, _) = match tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request)).await {
        Ok(Ok(connected)) => connected,
        Ok(Err(error)) => return SessionEnd::Retry(format!("bridge closed: {error}")),
        Err(_) => return SessionEnd::Retry("bridge attach timed out".into()),
    };
    let mut names: Vec<String> = routes.keys().cloned().collect();
    names.sort();
    let attach = serde_json::json!({
        "type": "attach",
        "token": identity.token,
        "transport": "ws",
        "routes": names,
        "client": { "version": VERSION, "max_conns": MAX_CONNS },
    });
    if stream.send(text_of(&attach)).await.is_err() {
        return SessionEnd::Retry("bridge closed".into());
    }
    let secure = tls_server_config(identity);
    let mut attached = false;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut idle_timeout = Duration::from_secs(45);
    let mut last_received = std::time::Instant::now();
    let mut channels: HashMap<u32, tokio::sync::mpsc::Sender<Vec<u8>>> = HashMap::new();
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<(u32, Vec<u8>)>();
    loop {
        tokio::select! {
            tick = heartbeat.tick(), if attached => {
                let _ = tick;
                if last_received.elapsed() > idle_timeout {
                    on_url(None);
                    return SessionEnd::AttachedThen("bridge idle timeout".into());
                }
                let ping = serde_json::json!({ "type": "ping", "time_sent": now_ms() });
                if stream.send(text_of(&ping)).await.is_err() {
                    on_url(None);
                    return SessionEnd::AttachedThen("bridge closed".into());
                }
            }
            frame = out_rx.recv() => {
                if let Some((conn, payload)) = frame {
                    for chunk in payload.chunks(32_768) {
                        if stream.send(tungstenite::Message::Binary(tungstenite::Bytes::from(build_frame(conn, chunk)))).await.is_err() {
                            on_url(None);
                            return SessionEnd::AttachedThen("bridge closed".into());
                        }
                    }
                }
            }
            message = stream.next() => {
                let Some(message) = message else {
                    on_url(None);
                    return if attached { SessionEnd::AttachedThen("bridge closed".into()) } else { SessionEnd::Retry("bridge closed".into()) };
                };
                let message = match message {
                    Ok(message) => message,
                    Err(error) => {
                        on_url(None);
                        return SessionEnd::Retry(format!("bridge closed: {error}"));
                    }
                };
                last_received = std::time::Instant::now();
                match message {
                    tungstenite::Message::Text(text) => {
                        match handle_control(text.as_str()) {
                            Handled::Attached(hb, idle) => {
                                attached = true;
                                heartbeat = tokio::time::interval(hb);
                                heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                                idle_timeout = idle;
                                on_url(Some(public.to_owned()));
                            }
                            Handled::Pong(time_sent) => {
                                let pong = serde_json::json!({ "type": "pong", "time_sent": time_sent });
                                let _ = stream.send(text_of(&pong)).await;
                            }
                            Handled::Retry(error) => { on_url(None); return SessionEnd::Retry(error); }
                            Handled::Fatal(error) => { on_url(None); return SessionEnd::Fatal(error); }
                            Handled::Drain(error) => { on_url(None); return SessionEnd::AttachedThen(error); }
                            Handled::Open { conn, sni } => {
                                let route_name = route_for_sni(&sni, &identity.hostname);
                                let target = route_name.as_deref().and_then(|name| routes.get(name));
                                match target.and_then(|t| parse_target(t)) {
                                    Some((host, port)) if channels.len() < MAX_CONNS => {
                                        let (tx, rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
                                        channels.insert(conn, tx);
                                        let secure = secure.clone();
                                        let out = out_tx.clone();
                                        tokio::spawn(channel_task(conn, host, port, secure, rx, out));
                                    }
                                    _ => {
                                        let code = if channels.len() >= MAX_CONNS { "too_many_connections" } else { "unknown_route" };
                                        let reset = serde_json::json!({ "type": "reset", "conn": conn, "code": code });
                                        let _ = stream.send(text_of(&reset)).await;
                                    }
                                }
                            }
                            Handled::End(conn) | Handled::Reset(conn) => {
                                channels.remove(&conn);
                            }
                            Handled::Ignore => {}
                        }
                    }
                    tungstenite::Message::Binary(data) => {
                        if let Some((conn, payload)) = parse_frame(&data)
                            && let Some(tx) = channels.get(&conn)
                        {
                            let _ = tx.try_send(payload.to_vec());
                        }
                    }
                    tungstenite::Message::Ping(data) => {
                        let _ = stream.send(tungstenite::Message::Pong(data)).await;
                    }
                    tungstenite::Message::Close(_) => {
                        on_url(None);
                        return if attached { SessionEnd::AttachedThen("bridge closed".into()) } else { SessionEnd::Retry("bridge closed".into()) };
                    }
                    _ => {}
                }
            }
        }
    }
}

enum Handled {
    Attached(Duration, Duration),
    Pong(u64),
    Retry(String),
    Fatal(String),
    Drain(String),
    Open { conn: u32, sni: String },
    End(u32),
    Reset(u32),
    Ignore,
}

fn handle_control(text: &str) -> Handled {
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Handled::Ignore,
    };
    let Some(kind) = value.get("type").and_then(serde_json::Value::as_str) else { return Handled::Ignore };
    match kind {
        "attached" => {
            let hb = value.get("heartbeat_ms").and_then(serde_json::Value::as_f64).unwrap_or(15_000.0);
            let idle = value.get("idle_timeout_ms").and_then(serde_json::Value::as_f64).unwrap_or(45_000.0);
            Handled::Attached(
                Duration::from_millis((hb as u64).max(1_000)),
                Duration::from_millis((idle as u64).max(5_000)),
            )
        }
        "attach_error" => {
            let code = value.get("code").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
            if matches!(code.as_str(), "bad_token" | "cert_not_ready") {
                let message = if code == "cert_not_ready" {
                    "Certificate issuance failed: certificate not ready".to_owned()
                } else {
                    format!("Bridge attach failed: {code}")
                };
                Handled::Fatal(message)
            } else {
                Handled::Retry(format!("attach failed: {code}"))
            }
        }
        "ping" => Handled::Pong(value.get("time_sent").and_then(serde_json::Value::as_u64).unwrap_or(0)),
        "drain" => {
            let reason = value.get("reason").and_then(serde_json::Value::as_str).unwrap_or("");
            Handled::Drain(format!("server draining: {reason}"))
        }
        "open" => Handled::Open {
            conn: value.get("conn").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32,
            sni: value.get("sni").and_then(serde_json::Value::as_str).unwrap_or("").to_owned(),
        },
        "end" => Handled::End(value.get("conn").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32),
        "reset" => Handled::Reset(value.get("conn").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32),
        _ => Handled::Ignore,
    }
}

fn route_for_sni(sni: &str, hostname: &str) -> Option<String> {
    if sni == hostname {
        return Some("@".into());
    }
    let suffix = format!(".{hostname}");
    let label = sni.strip_suffix(&suffix)?;
    (!label.is_empty() && !label.contains('.')).then(|| label.to_owned())
}

fn parse_frame(data: &[u8]) -> Option<(u32, &[u8])> {
    if data.len() < 4 {
        return None;
    }
    Some((u32::from_be_bytes([data[0], data[1], data[2], data[3]]), &data[4..]))
}

fn build_frame(conn: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&conn.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn text_of(value: &serde_json::Value) -> tungstenite::Message {
    tungstenite::Message::Text(value.to_string().into())
}

fn ws_request(url: &str) -> Result<tungstenite::http::Request<()>, String> {
    use tungstenite::client::IntoClientRequest as _;
    let uri: tungstenite::http::Uri = url.parse().map_err(|error| format!("{error}"))?;
    tungstenite::client::ClientRequestBuilder::new(uri)
        .with_sub_protocol("opentunnel")
        .with_header("User-Agent", api::USER_AGENT)
        .into_client_request()
        .map(|request| {
            let (parts, ()) = request.into_parts();
            tungstenite::http::Request::from_parts(parts, ())
        })
        .map_err(|error| error.to_string())
}

/// Builds the mTLS server config from the identity (key + leaf + chain).
fn tls_server_config(identity: &Identity) -> Option<Arc<rustls::ServerConfig>> {
    let mut certs = parse_pem_certs(&identity.certificate);
    certs.extend(parse_pem_certs(&identity.chain));
    let key = parse_pem_private_key(&identity.private_key)?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .ok()?;
    Some(Arc::new(config))
}

fn parse_pem_certs(pem: &str) -> Vec<rustls::pki_types::CertificateDer<'static>> {
    let mut certs = Vec::new();
    for block in pem.split("-----BEGIN CERTIFICATE-----").skip(1) {
        let Some(body) = block.split("-----END CERTIFICATE-----").next() else { continue };
        let cleaned: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(der) = base64_decode(&cleaned) {
            certs.push(rustls::pki_types::CertificateDer::from(der));
        }
    }
    certs
}

fn parse_pem_private_key(pem: &str) -> Option<rustls::pki_types::PrivateKeyDer<'static>> {
    for kind in ["PRIVATE KEY", "EC PRIVATE KEY"] {
        let begin = format!("-----BEGIN {kind}-----");
        let end = format!("-----END {kind}-----");
        let Some(rest) = pem.split(&begin).nth(1) else { continue };
        let Some(body) = rest.split(&end).next() else { continue };
        let cleaned: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(der) = base64_decode(&cleaned) {
            return Some(if kind == "PRIVATE KEY" {
                rustls::pki_types::PrivateKeyDer::Pkcs8(der.into())
            } else {
                rustls::pki_types::PrivateKeyDer::Sec1(der.into())
            });
        }
    }
    None
}

fn base64_decode(text: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text)
}

/// One channel: bridge frames carry the visitor's TLS bytes. Termination
/// happens locally over a single duplex: inbound ciphertext is pumped into
/// one half (read by the acceptor), outbound ciphertext is read from the
/// other half back to the bridge, and plaintext proxies to the target.
async fn channel_task(
    conn: u32,
    host: String,
    port: u16,
    secure: Option<Arc<rustls::ServerConfig>>,
    mut rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    out: tokio::sync::mpsc::UnboundedSender<(u32, Vec<u8>)>,
) {
    let Some(secure) = secure else { return };
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    // One duplex: the acceptor owns one end (reads visitor ciphertext, writes
    // ciphertext back); the bridge pumps into/out of the other end. A
    // DuplexStream is bidirectional, so the bridge side both writes inbound
    // ciphertext and reads outbound ciphertext — but those are the same
    // stream, so two tasks would contend. Split it into read/write halves:
    // writes go to the acceptor, reads come from it.
    let (bridge_side, tls_side) = tokio::io::duplex(64 * 1024);
    let (mut read_half, mut write_half) = tokio::io::split(bridge_side);
    let acceptor = tokio_rustls::TlsAcceptor::from(secure);
    let mut target = match tokio::net::TcpStream::connect((host.as_str(), port)).await {
        Ok(stream) => stream,
        Err(_) => return,
    };
    // Bridge -> TLS (visitor ciphertext in).
    let to_tls = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if write_half.write_all(&chunk).await.is_err() {
                break;
            }
        }
    });
    // TLS -> bridge (visitor ciphertext out).
    let from_tls = tokio::spawn(async move {
        let mut buffer = [0u8; 16 * 1024];
        loop {
            match read_half.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.send((conn, buffer[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let accept = tokio::spawn(async move { acceptor.accept(tls_side).await });
    let mut tls = match tokio::time::timeout(Duration::from_secs(10), accept).await {
        Ok(Ok(Ok(stream))) => stream,
        _ => {
            to_tls.abort();
            from_tls.abort();
            return;
        }
    };
    // Plaintext (visitor) <-> target, both directions, over the accepted stream.
    let mut from_visitor = [0u8; 16 * 1024];
    let mut from_target = [0u8; 16 * 1024];
    loop {
        tokio::select! {
            read = tls.read(&mut from_visitor) => {
                match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if target.write_all(&from_visitor[..n]).await.is_err() { break; }
                    }
                }
            }
            read = target.read(&mut from_target) => {
                match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tls.write_all(&from_target[..n]).await.is_err() { break; }
                    }
                }
            }
        }
    }
    to_tls.abort();
    from_tls.abort();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_validate_like_the_sdk() {
        let mut routes: Routes = HashMap::new();
        routes.insert("r0ute".into(), "127.0.0.1:4096".into());
        assert!(validate_routes(&routes).is_ok());
        routes.insert("Bad_Name".into(), "127.0.0.1:4096".into());
        assert!(validate_routes(&routes).is_err());
        let mut routes: Routes = HashMap::new();
        routes.insert("ok".into(), "noport".into());
        assert!(validate_routes(&routes).is_err());
    }

    #[test]
    fn fatal_matches_remote_tunnel() {
        assert!(fatal("Certificate issuance failed: boom", None));
        assert!(fatal("x", Some("bad_token")));
        assert!(fatal("HTTPS_PROXY uses an unsupported proxy scheme 'socks5'", None));
        assert!(!fatal("bridge attach timed out", None));
    }

    #[test]
    fn backend_attach_parses() {
        assert!(matches!(
            handle_control(r#"{"type":"attached","session":"s","heartbeat_ms":15000,"idle_timeout_ms":45000}"#),
            Handled::Attached(_, _)
        ));
        assert!(matches!(handle_control(r#"{"type":"ping","time_sent":7}"#), Handled::Pong(7)));
    }
}
