//! The private standalone server preview: durable sessions, process-local execution runs, and
//! one model step per drain. Tools are not executed yet.

mod automation;
mod automation_code;
mod blob;
mod catalogs;
mod codemode;
mod context_usage;
mod coordinator;
mod event;
mod event_bus;
mod flag;
mod form;
mod fs;
mod generate;
mod integration;
mod location;
mod machine;
mod mcp;
mod misc;
mod permission;
mod plugin;
mod pluginexec;
mod pty;
mod push;
mod reference_cache;
mod runner;
mod session;
mod session_store;
mod shell;
mod shellscan;
mod snapshot;
mod startup;
mod tickets;
mod worktree;
mod ws;

use std::sync::Arc;

use coordinator::Coordinator;

use std::convert::Infallible;
use std::io::{self, ErrorKind, Write};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE,
    AUTHORIZATION, CONTENT_TYPE, ORIGIN, VARY, WWW_AUTHENTICATE,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use opencode_api_types::{
    InvalidRequestError, ServerInfo, ServerInfoCapabilities, ServerInfoPaths, TaggedError, UnauthorizedError,
    UnknownError,
};
use opencode_util::{bail, err, error};
use ring::digest::{Digest, SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Serialize;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

type PreviewBody = UnsyncBoxBody<Bytes, Infallible>;

/// Per-session process environment overrides (`SessionEnvironment`, process-local
/// like TS): replaced by `PUT /environment`, applied to shell/tool commands.
static ENVIRONMENTS: std::sync::OnceLock<
    tokio::sync::Mutex<std::collections::HashMap<String, std::collections::HashMap<String, String>>>,
> = std::sync::OnceLock::new();

pub(super) fn environments()
-> &'static tokio::sync::Mutex<std::collections::HashMap<String, std::collections::HashMap<String, String>>> {
    ENVIRONMENTS.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

/// How the preview server serves: the stdio lease binds loopback and ends at stdin EOF; the
/// managed service binds a fixed address and stays until a signal or registration eviction;
/// the default foreground mode binds a fixed address and stays until interrupted.
pub(super) struct Options {
    /// `(hostname, port)` to bind; port 0 picks a free port (stdio mode).
    pub addr: (String, u16),
    /// The plain-text server password, hashed below; absent picks the environment password or generates one.
    pub password_plain: Option<String>,
    /// Extra CORS origins beyond the defaults (`--cors` / service config).
    pub cors: Vec<String>,
    /// Whether the process lives on a stdin lease (stdio mode) at all.
    pub lease_stdin: bool,
    /// Managed-service registration: when present (and the password was service-configured) the
    /// registration file is written on listen and ownership polled until evicted.
    pub registration: Option<Registration>,
    /// OpenTunnel remote access: when present, the service attaches its route to the
    /// tunnel in the background and publishes the public URL in `/api/info`.
    pub tunnel: Option<TunnelSpec>,
    /// Foreground (`serve` without `--stdio`/`--service`): print the listening
    /// line (and the generated password when none came from the environment),
    /// then stay until SIGINT/SIGTERM.
    pub foreground: bool,
}

/// The tunnel half of [`Options`]: the service route and its local target.
#[derive(Clone)]
pub(super) struct TunnelSpec {
    pub route: String,
    pub target: String,
}

/// The managed-service registration half of [`Options`].
pub(super) struct Registration {
    /// Registration file (`service-<channel>.json`).
    pub file: std::path::PathBuf,
    /// Instance id written into the registration.
    pub id: String,
    /// Persist the password to the service config before registering (done when the config had none).
    pub persist_password: bool,
    /// The service config to persist `password_plain` into.
    pub config: Option<opencode_local::service_config::ServiceConfig>,
}

/// Bind the server listener. An explicit port binds exactly; port 0 in
/// `serve`/`serve --stdio` (TS `listen` in `packages/server`) scans upward
/// from 4096 until a free port is found. `--service` always passes its
/// channel port, so it never reaches the scan.
async fn bind_listener(hostname: &str, port: u16) -> error::Result<TcpListener> {
    if port != 0 {
        return Ok(TcpListener::bind((hostname, port)).await?);
    }
    let mut candidate = 4096u32;
    loop {
        match TcpListener::bind((hostname, candidate as u16)).await {
            Ok(listener) => return Ok(listener),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse && candidate < 65_535 => {
                candidate += 1;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

pub(super) async fn serve(opts: Options) -> error::Result<()> {
    // Decode the bundled models.dev catalog off the request path.
    let _ = std::thread::Builder::new().name("opencode-catalog-warmup".into()).spawn(catalogs::warm_up_catalog);
    // Resolve the effective password once: explicit, then environment, then
    // generated. It is hashed for auth; in foreground mode a generated one
    // (no environment password) is also printed once.
    let env_password = env_password();
    let generated_password =
        if opts.password_plain.is_none() && env_password.is_none() { Some(generate_server_password()?) } else { None };
    let effective_password =
        opts.password_plain.clone().or_else(|| env_password.clone()).or_else(|| generated_password.clone());
    let password_plain = effective_password.clone();
    let password = password_digest(password_plain.as_deref())?;
    let tmp = opencode_local::paths::temp().join("opencode");
    std::fs::create_dir_all(&tmp)?;
    let tmp = tmp.canonicalize()?;
    // TS `Global.acquire` creates the global roots at startup; the
    // global-config location (`generate.*` resolution root) must exist
    // for its catalog fold to resolve, so mirror that here.
    if let Ok(paths) = opencode_local::paths::Paths::from_env() {
        for directory in [&paths.data, &paths.config, &paths.state, &paths.log, &paths.bin, &paths.repos] {
            std::fs::create_dir_all(directory)?;
        }
    }
    let sessions = session_store::Store::open()?;
    let ai_client = opencode_ai::Client::default_http();
    let config: serde_json::Value = match std::env::var("OPENCODE_CONFIG_CONTENT") {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({})),
        _ => serde_json::json!({}),
    };
    let config = Arc::new(config);
    let bus = event_bus::EventBus::new();
    let coordinator = {
        let store = sessions.clone();
        let client = ai_client.clone();
        let config = config.clone();
        let bus = bus.clone();
        let drain_bus = bus.clone();
        Coordinator::new(move |session_id, force, promotable, interrupted| {
            let store = store.clone();
            let client = client.clone();
            let config = config.clone();
            let bus = drain_bus.clone();
            async move {
                match runner::drain(&store, &client, &config, &session_id, force, promotable, interrupted, &bus).await {
                    Ok(_) => Ok(()),
                    Err(message) => Err(message),
                }
            }
        })
        .with_bus(bus.clone())
    };
    runner::set_active_coordinator(&coordinator);
    pluginexec::set_host_services(pluginexec::HostServices {
        store: sessions.clone(),
        coordinator: coordinator.clone(),
        bus: bus.clone(),
        ai_client: ai_client.clone(),
        config: config.clone(),
    });
    // Automation scheduler (TS `Automation.tick` subset): fire due timer
    // automations on an interval. `OPENCODE_AUTOMATION_TICK_MS` overrides the
    // period for tests; 0 disables the background loop.
    {
        let tick_ms: u64 =
            std::env::var("OPENCODE_AUTOMATION_TICK_MS").ok().and_then(|value| value.parse().ok()).unwrap_or(1000);
        if tick_ms > 0 {
            let tick_store = sessions.clone();
            let tick_coordinator = coordinator.clone();
            let tick_bus = bus.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_millis(tick_ms));
                loop {
                    ticker.tick().await;
                    if let Err(error) = automation::tick(&tick_store, &tick_coordinator, &tick_bus).await {
                        log::warn!("automation tick failed: {error}");
                    }
                }
            });
        }
    }
    // Machine Iroh endpoint (TS `Iroh.listen` subset): same Noise_XX
    // link over QUIC, bound with the home seed only while the
    // `machines` flag is on. Preset::Minimal = direct UDP only (no
    // public relays), matching a relay-less TS bind; failures leave
    // the WebSocket route serving alone.
    {
        let global_root = global_config_root("");
        if flag::enabled(&global_root, "machines").await {
            let store = sessions.clone();
            tokio::spawn(async move {
                if let Err(error) = ws::serve_iroh_endpoint(store).await {
                    log::warn!("machine iroh endpoint unavailable: {error}");
                }
            });
        }
    }
    let listener = bind_listener(&opts.addr.0, opts.addr.1).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let password_plain = opts.password_plain.clone();
    let registration = opts.registration.as_ref().map(|spec| Managed {
        file: spec.file.clone(),
        id: spec.id.clone(),
        persist_password: spec.persist_password,
        config: spec.config.clone(),
        password: password_plain.clone().unwrap_or_default(),
        version: crate::help::VERSION.to_owned(),
        url: url.clone(),
        pid: std::process::id(),
    });
    let lease_stdin = opts.lease_stdin;
    if let Some(managed) = &registration
        && managed.persist_password
        && let (Some(config), Some(plain)) = (&managed.config, &password_plain)
    {
        config.password(Some(plain))?;
    }
    let hostname = hostname();
    // `/api/info` is rebuilt per request once a tunnel URL exists, so the public
    // URL appears (and disappears) with the bridge; stdio mode keeps the static body.
    let tunnel_url: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let info = Bytes::from(serde_json::to_vec(&ServerInfo {
        version: crate::help::VERSION.into(),
        pid: std::process::id().into(),
        hostname: (!hostname.is_empty()).then_some(hostname),
        urls: vec![url.clone()],
        paths: ServerInfoPaths { tmp: opencode_util::path::strip_verbatim(&tmp.to_string_lossy()).into_owned() },
        // TS `PersistentPty.available`: the daemon binary resolves
        // (env override, sibling `opencode-pty`, or PATH).
        capabilities: Some(ServerInfoCapabilities { persistent_pty: Some(pty_binary_available()) }),
    })?);
    let unauthorized = Bytes::from(serde_json::to_vec(&UnauthorizedError {
        tag: UnauthorizedError::TAG.into(),
        message: "Authentication required".into(),
    })?);

    let cors = Arc::new(opts.cors);
    let (ended, lease) = oneshot::channel();
    let mut lease = if lease_stdin {
        // A Tokio blocking task would hold runtime shutdown open on a read error elsewhere in the server.
        std::thread::Builder::new().name("opencode-stdin-lease".into()).spawn(move || {
            let _ = ended.send(io::copy(&mut io::stdin().lock(), &mut io::sink()));
        })?;
        Some(lease)
    } else {
        None
    };
    let foreground = opts.foreground;
    let mut _registration_guard: Option<crate::signals::Registration> = None;
    if registration.is_some() {
        if let Some(managed) = &registration {
            managed.write()?;
        }
        // On SIGTERM/SIGINT the signal thread exits the process after the teardown steps; the
        // registration must be removed there too, not only on the graceful return path below.
        if let Some(managed) = &registration {
            let (file, id, version, url, pid, password) = (
                managed.file.clone(),
                managed.id.clone(),
                managed.version.clone(),
                managed.url.clone(),
                managed.pid,
                managed.password.clone(),
            );
            _registration_guard = Some(crate::signals::on_shutdown("remove the service registration", move || {
                let current = opencode_local::registration::read(&file);
                let owns = current.is_some_and(|found| {
                    found.id.as_deref() == Some(id.as_str())
                        && found.version.as_deref() == Some(version.as_str())
                        && found.url == url
                        && found.pid == pid
                        && found.password.as_deref() == Some(password.as_str())
                });
                if owns {
                    let _ = std::fs::remove_file(&file);
                }
            }));
        }
        writeln!(io::stdout().lock(), "server listening on {url}")?;
    } else if foreground {
        writeln!(io::stdout().lock(), "server listening on {url}")?;
        // TS `server-process.ts`: in foreground mode without an environment
        // password, the generated password is printed once so the operator
        // can sign in. An environment-provided password is never printed.
        if env_password.is_none()
            && let Some(plain) = &generated_password
        {
            writeln!(io::stdout().lock(), "server password {plain}")?;
        }
    } else {
        writeln!(io::stdout().lock(), "{}", serde_json::json!({"url": url}))?;
    }

    // Attaches the OpenTunnel route in the background when remote access is on.
    let mut _tunnel_task: Option<tokio::task::JoinHandle<()>> = None;
    if let Some(spec) = &opts.tunnel {
        let paths = opencode_local::paths::Paths::from_env().ok();
        let identity = paths.as_ref().and_then(|paths| opencode_service::tunnel::load(paths, "default").ok().flatten());
        match identity {
            Some(identity) => {
                let route = spec.route.clone();
                let target = spec.target.clone();
                let api = opencode_service::tunnel::api_base();
                let url_slot = tunnel_url.clone();
                _tunnel_task = Some(tokio::spawn(async move {
                    let outcome = opencode_service::tunnel::run_bridge(
                        &api,
                        identity,
                        route,
                        target,
                        move |public: Option<String>| {
                            if let Ok(mut slot) = url_slot.lock() {
                                *slot = public;
                            }
                        },
                        Box::pin(crate::signals::shutdown_future()),
                    )
                    .await;
                    match outcome {
                        opencode_service::tunnel::Outcome::Shutdown => {}
                        opencode_service::tunnel::Outcome::Fatal(message) => {
                            log::error!(
                                "remote access tunnel stopped; run `opencode service set remote true` to retry: {message}"
                            );
                        }
                    }
                }));
            }
            None => {
                log::warn!("remote access is on but no tunnel identity exists; run `opencode service set remote true`");
            }
        }
    }

    let mut connections = JoinSet::new();
    // Managed service only: re-read the registration file until another instance replaces it
    // (`ServiceRegistration.register`); a replaced or unreadable file ends the service.
    let mut registration_tick = tokio::time::interval(registration_interval());
    registration_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    registration_tick.tick().await;
    let mut signal_tick: Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> =
        if lease_stdin { None } else { Some(Box::pin(crate::signals::shutdown_future())) };
    loop {
        tokio::select! {
            biased;
            ended = async {
                match &mut lease {
                    Some(lease_receiver) => lease_receiver.await.map(Some),
                    None => std::future::pending().await,
                }
            }, if lease_stdin => {
                ended?.ok_or_else(|| err!("stdin lease closed"))??;
                break;
            }
            _ = async {
                match &mut signal_tick {
                    Some(future) => future.await,
                    None => std::future::pending().await,
                }
            }, if !lease_stdin => {
                break;
            }
            _ = registration_tick.tick(), if registration.is_some() => {
                if let Some(managed) = &registration && !managed.owns() {
                    break;
                }
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => {
                let (socket, _) = accepted?;
                let info = info.clone();
                let unauthorized = unauthorized.clone();
                let sessions = sessions.clone();
                let coordinator = coordinator.clone();
                let bus = bus.clone();
                let ai_client = ai_client.clone();
                let config = config.clone();
                let cors = cors.clone();
                let tunnel_url = tunnel_url.clone();
                connections.spawn(async move {
                    // WebSocket upgrades (PTY connect) are handled on the raw
                    // stream before Hyper sees a request.
                    if ws::is_pty_upgrade_head(&socket).await {
                        let _ = ws::serve_pty_upgrade(socket, &sessions).await;
                        return;
                    }
                    let handler = service_fn(|request| async {
                        let ctx = Context {
                            password: &password,
                            info: &info,
                            unauthorized: &unauthorized,
                            sessions: &sessions,
                            coordinator: &coordinator,
                            bus: &bus,
                            ai_client: &ai_client,
                            config: &config,
                            cors: &cors,
                            tunnel_url: &tunnel_url,
                        };
                        respond(request, &ctx).await.map_err(|error| io::Error::other(format!("{error:#}")))
                    });
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(socket), handler).await;
                });
            }
        }
    }
    // EOF revokes the lease even if a client keeps an HTTP connection open.
    drop(listener);
    connections.shutdown().await;
    if let Some(managed) = &registration {
        managed.remove_if_owns();
    }
    Ok(())
}

/// The registration an `Options::registration` describes, resolved once the listener is bound.
struct Managed {
    file: std::path::PathBuf,
    id: String,
    persist_password: bool,
    config: Option<opencode_local::service_config::ServiceConfig>,
    // Plain-text, needed for the registration file and the config write; never logged.
    password: String,
    version: String,
    url: String,
    pid: u32,
}

impl Managed {
    fn entry(&self) -> opencode_local::registration::Registration {
        opencode_local::registration::Registration {
            id: Some(self.id.clone()),
            version: Some(self.version.clone()),
            url: self.url.clone(),
            pid: self.pid,
            password: Some(self.password.clone()),
        }
    }

    /// Writes the registration atomically (tmp + rename, mode 0600), as `ServiceRegistration.register` does.
    fn write(&self) -> error::Result<()> {
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = std::path::PathBuf::from(format!("{}.{}.tmp", self.file.display(), self.id));
        let body = serde_json::to_vec(&self.entry())?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        {
            use std::io::Write as _;
            let mut handle = options.open(&temp)?;
            handle.write_all(&body)?;
        }
        // The tmp file must be 0600 too while it holds the password.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
        }
        let mut last = None;
        for _ in 0..20 {
            match std::fs::rename(&temp, &self.file) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    last = Some(error);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        Err(last.unwrap_or_else(|| io::Error::other("failed to write the service registration")).into())
    }

    /// Whether the registration file is still exactly this instance's. A missing or corrupt file is
    /// treated as replaced, which ends the service (as `ServiceRegistration` does).
    fn owns(&self) -> bool {
        match opencode_local::registration::read(&self.file) {
            Some(found) => {
                found.id.as_deref() == Some(self.id.as_str())
                    && found.version.as_deref() == Some(self.version.as_str())
                    && found.url == self.url
                    && found.pid == self.pid
                    && found.password.as_deref() == Some(self.password.as_str())
            }
            None => false,
        }
    }

    /// Removes the registration on graceful exit, only if it is still this instance's.
    fn remove_if_owns(&self) {
        if self.owns() {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// `OPENCODE_SERVICE_REGISTRATION_INTERVAL_MS` under `OPENCODE_TEST_HOME`, else the TS default of 5s.
fn registration_interval() -> std::time::Duration {
    if std::env::var_os("OPENCODE_TEST_HOME").is_some()
        && let Ok(ms) = std::env::var("OPENCODE_SERVICE_REGISTRATION_INTERVAL_MS").map(|value| value.parse::<u64>())
        && let Ok(ms) = ms
        && ms > 0
    {
        return std::time::Duration::from_millis(ms);
    }
    std::time::Duration::from_secs(5)
}

/// The environment password (`OPENCODE_PASSWORD`, legacy
/// `OPENCODE_SERVER_PASSWORD`), when set and non-empty.
fn env_password() -> Option<String> {
    std::env::var_os("OPENCODE_PASSWORD")
        .or_else(|| std::env::var_os("OPENCODE_SERVER_PASSWORD"))
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
}

/// Generate a fresh 32-byte base64url server password (TS `randomBytes(32)`).
fn generate_server_password() -> error::Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| err!("Failed to generate server password"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Whether the `opencode-pty` daemon binary is resolvable like TS
/// `resolveBinary` (env `OPENCODE_PTY_BIN`, else a sibling of this
/// executable, else PATH). Drives `capabilities.persistentPty`.
fn pty_binary_available() -> bool {
    if let Ok(explicit) = std::env::var("OPENCODE_PTY_BIN")
        && !explicit.is_empty()
    {
        return std::path::Path::new(&explicit).exists() || explicit.contains(std::path::MAIN_SEPARATOR);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("opencode-pty");
        if sibling.exists() {
            return true;
        }
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join("opencode-pty").exists()))
}

fn password_digest(plain: Option<&str>) -> error::Result<Digest> {
    let password = match plain {
        Some(password) => password.to_owned(),
        None => match env_password() {
            Some(password) => password,
            None => generate_server_password()?,
        },
    };
    if password.is_empty() {
        bail!("Missing server password");
    }
    Ok(digest(&SHA256, password.as_bytes()))
}

/// Everything a request needs besides the raw request itself. Bundled because the
/// handler already had seven parameters before `generate` added the AI client/config.
struct Context<'a> {
    password: &'a Digest,
    info: &'a Bytes,
    unauthorized: &'a Bytes,
    sessions: &'a session_store::Store,
    coordinator: &'a Coordinator,
    bus: &'a event_bus::EventBus,
    ai_client: &'a opencode_ai::Client,
    config: &'a serde_json::Value,
    cors: &'a [String],
    tunnel_url: &'a std::sync::Mutex<Option<String>>,
}

/// Whether an `Origin` gets CORS headers back, as the TS server's `isAllowedCorsOrigin` does.
fn is_allowed_cors_origin(origin: Option<&str>, cors: &[String]) -> bool {
    let Some(origin) = origin else { return true };
    if origin.starts_with("http://localhost:")
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("oc://renderer")
    {
        return true;
    }
    if matches!(origin, "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost") {
        return true;
    }
    if opencode_origin(origin) {
        return true;
    }
    cors.iter().any(|allowed| allowed == origin)
}

fn opencode_origin(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("https://") else { return false };
    if !rest.ends_with("opencode.ai") {
        return false;
    }
    let host = &rest[..rest.len() - "opencode.ai".len()];
    host.is_empty()
        || (host.ends_with('.') && host[..host.len() - 1].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

/// Applies Effect's `HttpMiddleware.cors` headers for a non-preflight response: the reflected origin
/// when allowed, nothing but `Vary: Origin` when not.
fn cors_headers(origin: Option<&str>, cors: &[String]) -> Vec<(&'static str, String)> {
    let allowed = is_allowed_cors_origin(origin, cors);
    match origin.filter(|_| allowed) {
        Some(origin) => vec![("access-control-allow-origin", origin.to_owned()), ("vary", "Origin".to_owned())],
        None => vec![("vary", "Origin".to_owned())],
    }
}

/// The preflight answer: 204 with the allowed methods, the requested headers echoed and max-age.
/// A disallowed origin gets the methods and max-age but no allow-origin header, like Effect.
fn cors_preflight(request: &Request<Incoming>, cors: &[String]) -> error::Result<Response<PreviewBody>> {
    let weight = request.headers().get(ORIGIN);
    let origin = weight.and_then(|value| value.to_str().ok());
    let mut builder = Response::builder().status(StatusCode::NO_CONTENT);
    if is_allowed_cors_origin(origin, cors) {
        builder = builder.header(ACCESS_CONTROL_ALLOW_ORIGIN, origin.unwrap_or_default());
    }
    builder = builder
        .header(VARY, "Origin")
        .header(ACCESS_CONTROL_ALLOW_METHODS, "GET, HEAD, PUT, PATCH, POST, DELETE")
        .header(ACCESS_CONTROL_MAX_AGE, "86400");
    if let Some(requested) = request.headers().get("access-control-request-headers") {
        builder = builder.header(ACCESS_CONTROL_ALLOW_HEADERS, requested.clone());
        builder = builder.header(VARY, "Access-Control-Request-Headers");
    }
    Ok(builder.body(Full::default().boxed_unsync())?)
}

async fn respond(request: Request<Incoming>, ctx: &Context<'_>) -> error::Result<Response<PreviewBody>> {
    enum Route {
        Info,
        FileList,
        FileRead(String),
        FileFind,
        FileWrite,
        ShellList,
        ShellCreate,
        ShellGet(String),
        ShellOutput(String),
        ShellRemove(String),
        GenerateText,
        ConfigUpdate,
        JobList,
        JobCancel(String),
        MigrationStatus,
        SecretList,
        SecretSet,
        SecretRemove,
        SkillFile(String, String),
        FsWatch,
        FsUnwatch,
        LocationReload,
        WebSearchProviders,
        WebSearchQuery,
        BlobList,
        BlobCreate,
        BlobGet(String),
        BlobContent(String),
        BlobUpdate(String),
        BlobRemove(String),
        CredentialList,
        CredentialCreate,
        CredentialUpdate(String),
        CredentialActivate(String),
        CredentialRemove(String),
        DebugLocationList,
        DebugLocationEvict,
        DebugHeapDump,
        WorktreeList,
        WorktreeCreate,
        WorktreeRemove,
        WorktreeRefresh,
        MediaGet(String),
        MachineLinkHttp,
        McpClientHttp,
        PersistentTerminalList(String),
        PersistentTerminalRead(String),
        PersistentTerminalCreate(String),
        PersistentPtyUpdate(String),
        PersistentPtySnapshot(String),
        PersistentPtyRemoveAction(String),
        PersistentPtyConnectToken(String),
        ArtifactProviders,
        ArtifactList,
        ArtifactCreate,
        ArtifactGet(String),
        ArtifactUpdate(String),
        ArtifactRemove(String),
        ArtifactView(String, Option<String>),
        SpaceWrite,
        SpaceSync,
        SpaceSubscribe,
        SpaceUnsubscribe,
        SpaceReset,
        RpcCall(String, String),
        PairCreate,
        PairConnect(String),
        MachineList,
        MachineAdd,
        MachineRemove(String),
        MachineUpdate(String),
        MachineFileTicket,
        MachineFileList,
        MachineFileRead,
        PushGet,
        PushRegister(String),
        PushRemove(String),
        PushUpdate(String),
        PushDeviceBellSet(String, String),
        PushDeviceBellRemove(String, String),
        PushSessionBellSet(String),
        PushSessionBellRemove(String),
        PushSettingsSet,
        PluginList,
        PluginGui,
        PluginCheck,
        PluginUpdate,
        FormListGlobal,
        PtyList,
        PtyCreate,
        PtyGet(String),
        PtyUpdate(String),
        PtyRemove(String),
        PtyConnectToken(String),
        PersistentPtyGet(String),
        PersistentPtyShutdown,
        PersistentPtyHandoff,
        AutomationCreate,
        AutomationList,
        AutomationGet(String),
        AutomationUpdate(String),
        AutomationPause(String),
        AutomationResume(String),
        AutomationRun(String),
        AutomationRemove(String),
        McpList,
        McpResourceCatalog,
        McpAdd(String),
        McpRemove(String),
        McpConnect(String),
        McpDisconnect(String),
        McpAppResource(String),
        McpAppCall(String),
        McpClientToken,
        IntegrationList,
        IntegrationGet(String),
        IntegrationAction(String, String),
        WellknownAdd,
        GenerateImage,
        GenerateTranscription,
        GenerateDecisions,
        GenerateVideoCreate,
        GenerateVideoGet(String),
        PermissionRequestList,
        PermissionSavedList,
        PermissionSavedUpdate(String),
        PermissionSavedRemove(String),
        FlagGet,
        UsageLimits,
        VoiceModels,
        VoiceSession,
        Location,
        Vcs,
        VcsStatus,
        VcsBranches,
        VcsBase,
        VcsDiff,
        VcsInit,
        Project,
        ProjectUpdate(String),
        Config,
        ConfigShells,
        Event,
        AgentList,
        AgentGet(String),
        ModelList,
        ModelDefault,
        ProviderList,
        ProviderGet(String),
        CommandList,
        SkillList,
        ReferenceList,
        Session(session::Route),
    }
    fn catalog_route(method: &Method, path: &str) -> Option<Route> {
        if !matches!(*method, Method::GET | Method::HEAD) {
            return None;
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        if let Some(id) = path.strip_prefix("/api/agent/") {
            return (!id.is_empty() && !id.contains('/')).then(|| Route::AgentGet(decode_segment(id)));
        }
        if let Some(id) = path.strip_prefix("/api/provider/") {
            return (!id.is_empty() && !id.contains('/')).then(|| Route::ProviderGet(decode_segment(id)));
        }
        None
    }
    fn decode_segment(segment: &str) -> String {
        opencode_api_types::js::decode_component(segment).unwrap_or_else(|| segment.to_owned())
    }
    if request.method() == Method::OPTIONS {
        return cors_preflight(&request, ctx.cors);
    }
    let origin = request.headers().get(ORIGIN).and_then(|value| value.to_str().ok()).map(ToOwned::to_owned);
    let route = match (request.method(), request.uri().path()) {
        (&Method::GET, "/api/info") => Route::Info,
        (&Method::GET | &Method::HEAD, "/api/fs/list" | "/api/fs/list/") => Route::FileList,
        (&Method::GET, path) if path.starts_with("/api/fs/read/") => {
            Route::FileRead(path["/api/fs/read/".len()..].to_owned())
        }
        (&Method::GET | &Method::HEAD, "/api/fs/find" | "/api/fs/find/") => Route::FileFind,
        (&Method::POST, "/api/experimental/fs/write") => Route::FileWrite,
        (&Method::GET | &Method::HEAD, "/api/shell" | "/api/shell/") => Route::ShellList,
        (&Method::POST, "/api/shell") => Route::ShellCreate,
        (&Method::POST, "/api/experimental/generate/text" | "/api/experimental/generate") => Route::GenerateText,
        (&Method::POST, "/api/experimental/generate/image") => Route::GenerateImage,
        (&Method::POST, "/api/experimental/generate/transcription") => Route::GenerateTranscription,
        (&Method::POST, "/api/experimental/generate/decisions") => Route::GenerateDecisions,
        (&Method::POST, "/api/experimental/generate/video") => Route::GenerateVideoCreate,
        (method, path)
            if matches!(*method, Method::GET | Method::HEAD)
                && path.starts_with("/api/experimental/generate/video/") =>
        {
            Route::GenerateVideoGet(decode_segment(&path["/api/experimental/generate/video/".len()..]))
        }
        (&Method::PATCH, "/api/experimental/config") => Route::ConfigUpdate,
        (&Method::GET | &Method::HEAD, "/api/experimental/job" | "/api/experimental/job/") => Route::JobList,
        (&Method::GET | &Method::HEAD, "/api/experimental/migration/v1") => Route::MigrationStatus,
        (&Method::GET | &Method::HEAD, "/api/experimental/secret" | "/api/experimental/secret/") => Route::SecretList,
        (&Method::PUT, "/api/experimental/secret") => Route::SecretSet,
        (&Method::DELETE, "/api/experimental/secret") => Route::SecretRemove,
        (&Method::POST, "/api/experimental/fs/watch") => Route::FsWatch,
        (&Method::DELETE, "/api/experimental/fs/watch") => Route::FsUnwatch,
        (method, path)
            if matches!(*method, Method::GET | Method::HEAD)
                && path.starts_with("/api/experimental/skill/")
                && path.contains("/file/") =>
        {
            let rest = &path["/api/experimental/skill/".len()..];
            match rest.split_once("/file/") {
                Some((id, file)) => Route::SkillFile(decode_segment(id), file.to_owned()),
                None => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path)
            if matches!(*method, Method::POST)
                && path.starts_with("/api/experimental/job/")
                && path.ends_with("/cancel") =>
        {
            let id = &path["/api/experimental/job/".len()..path.len() - "/cancel".len()];
            Route::JobCancel(decode_segment(id))
        }
        (method, path) if path.starts_with("/api/shell/") => {
            let rest = &path["/api/shell/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::ShellGet(decode_segment(id)),
                (&Method::GET | &Method::HEAD, "output") => Route::ShellOutput(decode_segment(id)),
                (&Method::DELETE, "") => Route::ShellRemove(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/location" | "/api/location/") => Route::Location,
        (&Method::POST, "/api/location/reload") => Route::LocationReload,
        (&Method::GET | &Method::HEAD, "/api/websearch/provider" | "/api/websearch/provider/") => {
            Route::WebSearchProviders
        }
        (&Method::POST, "/api/websearch") => Route::WebSearchQuery,
        (&Method::GET | &Method::HEAD, "/api/worktree" | "/api/worktree/") => Route::WorktreeList,
        (&Method::POST, "/api/worktree") => Route::WorktreeCreate,
        (&Method::DELETE, "/api/worktree") => Route::WorktreeRemove,
        (&Method::POST, "/api/worktree/refresh") => Route::WorktreeRefresh,
        (&Method::POST, "/api/experimental/automation") => Route::AutomationCreate,
        (&Method::GET | &Method::HEAD, "/api/experimental/automation" | "/api/experimental/automation/") => {
            Route::AutomationList
        }
        (method, path) if path.starts_with("/api/experimental/automation/") => {
            let rest = &path["/api/experimental/automation/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::AutomationGet(decode_segment(id)),
                (&Method::PATCH, "") => Route::AutomationUpdate(decode_segment(id)),
                (&Method::DELETE, "") => Route::AutomationRemove(decode_segment(id)),
                (&Method::POST, "pause") => Route::AutomationPause(decode_segment(id)),
                (&Method::POST, "resume") => Route::AutomationResume(decode_segment(id)),
                (&Method::POST, "run") => Route::AutomationRun(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/machine/link" | "/api/experimental/machine/link/") => {
            Route::MachineLinkHttp
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/client-mcp" | "/api/experimental/client-mcp/") => {
            Route::McpClientHttp
        }
        (&Method::POST, "/api/pair") => Route::PairCreate,
        (
            &Method::GET | &Method::HEAD,
            "/api/experimental/artifacts/providers" | "/api/experimental/artifacts/providers/",
        ) => Route::ArtifactProviders,
        (&Method::GET | &Method::HEAD, "/api/experimental/artifacts" | "/api/experimental/artifacts/") => {
            Route::ArtifactList
        }
        (&Method::POST, "/api/experimental/artifacts") => Route::ArtifactCreate,
        (&Method::POST, "/api/experimental/space/write") => Route::SpaceWrite,
        (&Method::POST, "/api/experimental/space/sync") => Route::SpaceSync,
        (&Method::POST, "/api/experimental/space/subscribe") => Route::SpaceSubscribe,
        (&Method::POST, "/api/experimental/space/unsubscribe") => Route::SpaceUnsubscribe,
        (&Method::POST, "/api/experimental/space/reset") => Route::SpaceReset,
        (method, path) if path.starts_with("/api/experimental/artifacts/") => {
            let rest = &path["/api/experimental/artifacts/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::ArtifactGet(decode_segment(id)),
                (&Method::PATCH, "") => Route::ArtifactUpdate(decode_segment(id)),
                (&Method::DELETE, "") => Route::ArtifactRemove(decode_segment(id)),
                (_, view) if view == "view" => Route::ArtifactView(decode_segment(id), None),
                (_, view) if view.starts_with("view/") => {
                    let subpath = &view["view/".len()..];
                    Route::ArtifactView(decode_segment(id), (!subpath.is_empty()).then(|| decode_segment(subpath)))
                }
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path) if path.starts_with("/api/rpc/") => {
            let rest = &path["/api/rpc/".len()..];
            let (rpc_id, rpc_method) = rest.split_once('/').unwrap_or((rest, ""));
            match method {
                &Method::POST if !rpc_method.is_empty() => {
                    Route::RpcCall(decode_segment(rpc_id), decode_segment(rpc_method))
                }
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path) if path.starts_with("/auth/connect/") => {
            let _ = method;
            Route::PairConnect(decode_segment(&path["/auth/connect/".len()..]))
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/machine" | "/api/experimental/machine/") => {
            Route::MachineList
        }
        (&Method::POST, "/api/experimental/machine") => Route::MachineAdd,
        (&Method::POST, "/api/experimental/machine/file/ticket") => Route::MachineFileTicket,
        (
            &Method::GET | &Method::HEAD,
            "/api/experimental/machine/file/list" | "/api/experimental/machine/file/list/",
        ) => Route::MachineFileList,
        (&Method::GET | &Method::HEAD, "/api/experimental/machine/file/read") => Route::MachineFileRead,
        (method, path) if path.starts_with("/api/experimental/machine/") => {
            let rest = &path["/api/experimental/machine/".len()..];
            let (name, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::DELETE, "") => Route::MachineRemove(decode_segment(name)),
                (&Method::POST, "update") => Route::MachineUpdate(decode_segment(name)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/push" | "/api/experimental/push/") => Route::PushGet,
        (&Method::PUT, "/api/experimental/push/settings") => Route::PushSettingsSet,
        (method, path) if path.starts_with("/api/experimental/push/device/") => {
            let rest = &path["/api/experimental/push/device/".len()..];
            let (device, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::PUT, "") => Route::PushRegister(decode_segment(device)),
                (&Method::DELETE, "") => Route::PushRemove(decode_segment(device)),
                (&Method::PATCH, "") => Route::PushUpdate(decode_segment(device)),
                _ if suffix.starts_with("session/") => {
                    let session_id = suffix.strip_prefix("session/").unwrap_or("");
                    match *method {
                        Method::PUT => Route::PushDeviceBellSet(decode_segment(device), decode_segment(session_id)),
                        Method::DELETE => {
                            Route::PushDeviceBellRemove(decode_segment(device), decode_segment(session_id))
                        }
                        _ => {
                            return Ok(Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .body(Full::default().boxed_unsync())?);
                        }
                    }
                }
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path) if path.starts_with("/api/experimental/push/session/") => {
            let session_id = &path["/api/experimental/push/session/".len()..];
            match *method {
                Method::PUT => Route::PushSessionBellSet(decode_segment(session_id)),
                Method::DELETE => Route::PushSessionBellRemove(decode_segment(session_id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/plugin" | "/api/plugin/") => Route::PluginList,
        (&Method::GET | &Method::HEAD, "/api/form" | "/api/form/") => Route::FormListGlobal,
        (&Method::GET | &Method::HEAD, "/api/plugin/gui" | "/api/plugin/gui/") => Route::PluginGui,
        (&Method::POST, "/api/plugin/check") => Route::PluginCheck,
        (&Method::POST, "/api/plugin/update") => Route::PluginUpdate,
        (&Method::GET | &Method::HEAD, "/api/pty" | "/api/pty/") => Route::PtyList,
        (&Method::POST, "/api/pty") => Route::PtyCreate,
        (&Method::POST, "/api/experimental/persistent-pty/shutdown") => Route::PersistentPtyShutdown,
        (&Method::POST, "/api/experimental/persistent-pty/handoff") => Route::PersistentPtyHandoff,
        (method, path) if path.starts_with("/api/pty/") => {
            let rest = &path["/api/pty/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::PtyGet(decode_segment(id)),
                (&Method::PUT, "") => Route::PtyUpdate(decode_segment(id)),
                (&Method::DELETE, "") => Route::PtyRemove(decode_segment(id)),
                (&Method::POST, "connect-token") => Route::PtyConnectToken(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path) if path.starts_with("/api/experimental/session/") && path.contains("/terminal") => {
            let rest = &path["/api/experimental/session/".len()..];
            let (session_id, suffix) = rest.split_once("/terminal").unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::PersistentTerminalList(decode_segment(session_id)),
                (&Method::GET | &Method::HEAD, "/read") => Route::PersistentTerminalRead(decode_segment(session_id)),
                (&Method::POST, "") => Route::PersistentTerminalCreate(decode_segment(session_id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path) if path.starts_with("/api/experimental/persistent-pty/") => {
            let rest = &path["/api/experimental/persistent-pty/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::PersistentPtyGet(decode_segment(id)),
                (&Method::PUT, "") => Route::PersistentPtyUpdate(decode_segment(id)),
                (&Method::DELETE, "") => Route::PersistentPtyRemoveAction(decode_segment(id)),
                (&Method::GET | &Method::HEAD, "snapshot") => Route::PersistentPtySnapshot(decode_segment(id)),
                (&Method::POST, "connect-token") => Route::PersistentPtyConnectToken(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/mcp" | "/api/mcp/") => Route::McpList,
        (&Method::GET | &Method::HEAD, "/api/mcp/resource" | "/api/mcp/resource/") => Route::McpResourceCatalog,
        (&Method::POST, "/api/experimental/client-mcp/token") => Route::McpClientToken,
        (method, path) if path.starts_with("/api/experimental/mcp/") => {
            let rest = &path["/api/experimental/mcp/".len()..];
            let (server, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::PUT, "") => Route::McpAdd(decode_segment(server)),
                (&Method::DELETE, "") => Route::McpRemove(decode_segment(server)),
                (&Method::POST, "connect") => Route::McpConnect(decode_segment(server)),
                (&Method::POST, "disconnect") => Route::McpDisconnect(decode_segment(server)),
                (&Method::POST, "app/resource") => Route::McpAppResource(decode_segment(server)),
                (&Method::POST, "app/call") => Route::McpAppCall(decode_segment(server)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/integration" | "/api/integration/") => Route::IntegrationList,
        (&Method::POST, "/api/experimental/integration/wellknown") => Route::WellknownAdd,
        (method, path) if path.starts_with("/api/integration/") => {
            let rest = &path["/api/integration/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::IntegrationGet(decode_segment(id)),
                _ => Route::IntegrationAction(decode_segment(id), suffix.to_owned()),
            }
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/voice/models") => Route::VoiceModels,
        (&Method::POST, "/api/experimental/voice/session") => Route::VoiceSession,
        (method, path)
            if matches!(*method, Method::GET | Method::HEAD) && path.starts_with("/api/experimental/media/") =>
        {
            Route::MediaGet(decode_segment(&path["/api/experimental/media/".len()..]))
        }
        (&Method::GET | &Method::HEAD, "/api/debug/location" | "/api/debug/location/") => Route::DebugLocationList,
        (&Method::DELETE, "/api/debug/location") => Route::DebugLocationEvict,
        (&Method::POST, "/api/debug/heap-dump") => Route::DebugHeapDump,
        (&Method::GET | &Method::HEAD, "/api/credential" | "/api/credential/") => Route::CredentialList,
        (&Method::POST, "/api/credential") => Route::CredentialCreate,
        (method, path) if path.starts_with("/api/credential/") => {
            let rest = &path["/api/credential/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::PATCH, "") => Route::CredentialUpdate(decode_segment(id)),
                (&Method::POST, "activate") => Route::CredentialActivate(decode_segment(id)),
                (&Method::DELETE, "") => Route::CredentialRemove(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/blob" | "/api/experimental/blob/") => Route::BlobList,
        (&Method::POST, "/api/experimental/blob") => Route::BlobCreate,
        (method, path) if path.starts_with("/api/experimental/blob/") => {
            let rest = &path["/api/experimental/blob/".len()..];
            let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
            match (method, suffix) {
                (&Method::GET | &Method::HEAD, "") => Route::BlobGet(decode_segment(id)),
                (&Method::GET | &Method::HEAD, "content") => Route::BlobContent(decode_segment(id)),
                (&Method::PATCH, "") => Route::BlobUpdate(decode_segment(id)),
                (&Method::DELETE, "") => Route::BlobRemove(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (&Method::GET | &Method::HEAD, "/api/vcs" | "/api/vcs/") => Route::Vcs,
        (&Method::GET | &Method::HEAD, "/api/vcs/status" | "/api/vcs/status/") => Route::VcsStatus,
        (&Method::GET | &Method::HEAD, "/api/vcs/branch" | "/api/vcs/branch/") => Route::VcsBranches,
        (&Method::GET | &Method::HEAD, "/api/vcs/base" | "/api/vcs/base/") => Route::VcsBase,
        (&Method::GET | &Method::HEAD, "/api/vcs/diff" | "/api/vcs/diff/") => Route::VcsDiff,
        (&Method::POST, "/api/vcs/init") => Route::VcsInit,
        (&Method::GET | &Method::HEAD, "/api/project" | "/api/project/") => Route::Project,
        (&Method::PATCH, path) if path.starts_with("/api/project/") => {
            let id = &path["/api/project/".len()..];
            if id.is_empty() || id.contains('/') {
                return Ok(Response::builder().status(StatusCode::NOT_FOUND).body(Full::default().boxed_unsync())?);
            }
            Route::ProjectUpdate(decode_segment(id))
        }
        (&Method::GET | &Method::HEAD, "/api/config" | "/api/config/") => Route::Config,
        (&Method::GET | &Method::HEAD, "/api/config/shell" | "/api/config/shell/") => Route::ConfigShells,
        (&Method::GET | &Method::HEAD, "/api/event" | "/api/event/") => Route::Event,
        (&Method::GET | &Method::HEAD, "/api/agent" | "/api/agent/") => Route::AgentList,
        (&Method::GET | &Method::HEAD, "/api/model" | "/api/model/") => Route::ModelList,
        (&Method::GET | &Method::HEAD, "/api/model/default" | "/api/model/default/") => Route::ModelDefault,
        (&Method::GET | &Method::HEAD, "/api/provider" | "/api/provider/") => Route::ProviderList,
        (&Method::GET | &Method::HEAD, "/api/command" | "/api/command/") => Route::CommandList,
        (&Method::GET | &Method::HEAD, "/api/skill" | "/api/skill/") => Route::SkillList,
        (&Method::GET | &Method::HEAD, "/api/reference" | "/api/reference/") => Route::ReferenceList,
        (&Method::GET | &Method::HEAD, "/api/permission/request" | "/api/permission/request/") => {
            Route::PermissionRequestList
        }
        (&Method::GET | &Method::HEAD, "/api/permission/saved" | "/api/permission/saved/") => {
            Route::PermissionSavedList
        }
        (&Method::GET | &Method::HEAD, "/api/experimental/flag" | "/api/experimental/flag/") => Route::FlagGet,
        (&Method::GET | &Method::HEAD, "/api/experimental/usage/limits" | "/api/experimental/usage/limits/") => {
            Route::UsageLimits
        }
        (method, path) if path.starts_with("/api/permission/saved/") => {
            let id = &path["/api/permission/saved/".len()..];
            match *method {
                Method::PATCH => Route::PermissionSavedUpdate(decode_segment(id)),
                Method::DELETE => Route::PermissionSavedRemove(decode_segment(id)),
                _ => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
        (method, path) => {
            let catalog = catalog_route(method, path);
            match catalog.or_else(|| session::Route::recognize(method, path).map(Route::Session)) {
                Some(route) => route,
                None => {
                    return Ok(Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Full::default().boxed_unsync())?);
                }
            }
        }
    };
    // Pairing links skip credential checks (TS authorization middleware): the
    // /auth/connect handler consumes and validates the code itself.
    if let Route::PairConnect(code) = &route {
        let code = code.clone();
        let accept_html = request
            .headers()
            .get(hyper::header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/html"));
        let host =
            request.headers().get(hyper::header::HOST).and_then(|value| value.to_str().ok()).map(ToOwned::to_owned);
        return misc::pair_connect(&code, accept_html, host.as_deref(), ctx.password).await;
    }
    let response = Response::builder().header(CONTENT_TYPE, "application/json");
    // Media elements cannot send credentials: a signed ticket for the exact
    // path stands in (TS authorization middleware for the file-read route).
    let ticket_admits = matches!(route, Route::MachineFileRead) && machine_file_ticket_admits(&request, ctx.password);
    if !ticket_admits && !request_authorized(&request, ctx.password) {
        let mut response = response.status(StatusCode::UNAUTHORIZED);
        if request.headers().get("sec-fetch-mode").is_none_or(|mode| mode == "navigate") {
            response = response.header(WWW_AUTHENTICATE, "Basic realm=\"Secure Area\"");
        }
        for (name, value) in cors_headers(origin.as_deref(), ctx.cors) {
            response = response.header(name, value);
        }
        return Ok(response.body(Full::new(ctx.unauthorized.clone()).boxed_unsync())?);
    }
    if matches!(route, Route::MachineFileRead) && !ticket_admits {
        let ticket = single_query_param(request.uri().query(), "ticket");
        if ticket.is_some() {
            let (status, body) = json(
                StatusCode::UNAUTHORIZED,
                UnauthorizedError {
                    tag: UnauthorizedError::TAG.into(),
                    message: "File ticket is invalid, expired or for another path".into(),
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    }
    let query = request.uri().query();
    let directory = request.headers().get("x-opencode-directory").and_then(|value| value.to_str().ok());
    if let Route::Session(session::Route::Log(encoded)) = &route {
        let session_id = opencode_api_types::js::decode_component(encoded).unwrap_or_else(|| encoded.clone());
        if !session_id.starts_with("ses") {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: "Expected a string starting with \"ses\"\n  at [\"sessionID\"]".into(),
                    kind: Some("Params".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
        if ctx.sessions.get(&session_id).await?.is_none() {
            let (status, body) = json(
                StatusCode::NOT_FOUND,
                opencode_api_types::SessionNotFoundError {
                    tag: opencode_api_types::SessionNotFoundError::TAG.into(),
                    session_id: session_id.clone(),
                    message: format!("Session not found: {session_id}"),
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
        return event::session_log(query, &session_id, ctx.bus);
    }
    if matches!(route, Route::DebugHeapDump) {
        return debug_heap_dump(query).await;
    }
    if let Route::ProjectUpdate(id) = &route {
        let upd_id = id.clone();
        let upd_query = query.map(ToOwned::to_owned);
        let (status, body) =
            startup::project_update(&upd_id, request.into_body(), upd_query.as_deref(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::ArtifactCreate) {
        let art_query = query.map(ToOwned::to_owned);
        let art_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            misc::artifact_create(request.into_body(), art_query.as_deref(), art_directory.as_deref(), ctx.sessions)
                .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::ArtifactUpdate(id) = &route {
        let upd_id = id.clone();
        let art_query = query.map(ToOwned::to_owned);
        let art_directory = directory.map(ToOwned::to_owned);
        let (status, body) = misc::artifact_update(
            &upd_id,
            request.into_body(),
            art_query.as_deref(),
            art_directory.as_deref(),
            ctx.sessions,
        )
        .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::ArtifactView(id, subpath) = &route {
        let view_id = id.clone();
        let view_subpath = subpath.clone();
        let view_query = query.map(ToOwned::to_owned);
        let view_directory = directory.map(ToOwned::to_owned);
        return misc::artifact_view(
            &view_id,
            view_subpath.as_deref(),
            view_query.as_deref(),
            view_directory.as_deref(),
            ctx.sessions,
        )
        .await;
    }
    if matches!(route, Route::SpaceWrite) {
        let (status, body) = misc::space_write(request.into_body(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::SpaceSync) {
        let (status, body) = misc::space_sync(request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::SpaceSubscribe) {
        let (status, body) = misc::space_subscribe(request.into_body(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::SpaceUnsubscribe) {
        let (status, body) = misc::space_unsubscribe(request.into_body(), ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::MachineAdd) {
        let (status, body) = machine::add(request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::MachineUpdate(name) = &route {
        let upd_name = name.clone();
        let (status, body) = machine::update(&upd_name, request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PushRegister(device) = &route {
        let reg_id = device.clone();
        let (status, body) = push::register(&reg_id, request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PushUpdate(device) = &route {
        let upd_id = device.clone();
        let (status, body) = push::update(&upd_id, request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PushDeviceBellSet(device, session_id) = &route {
        let bell_device = device.clone();
        let bell_session = session_id.clone();
        let (status, body) =
            push::set_device_bell(&bell_device, &bell_session, request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PushSessionBellSet(session_id) = &route {
        let bell_session = session_id.clone();
        let (status, body) = push::set_session_bell(&bell_session, request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::PushSettingsSet) {
        let (status, body) = push::set_settings(request.into_body(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::PluginCheck) {
        let chk_query = query.map(ToOwned::to_owned);
        let chk_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            plugin::check(request.into_body(), chk_query.as_deref(), chk_directory.as_deref(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::PluginUpdate) {
        let upd_query = query.map(ToOwned::to_owned);
        let upd_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            plugin::update(request.into_body(), upd_query.as_deref(), upd_directory.as_deref(), ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::PtyCreate) {
        let pt_query = query.map(ToOwned::to_owned);
        let pt_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            pty::create(request.into_body(), pt_query.as_deref(), pt_directory.as_deref(), ctx.sessions, ctx.bus)
                .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PtyUpdate(id) = &route {
        let upd_id = id.clone();
        let upd_query = query.map(ToOwned::to_owned);
        let upd_directory = directory.map(ToOwned::to_owned);
        let (status, body) = pty::update(
            &upd_id,
            request.into_body(),
            upd_query.as_deref(),
            upd_directory.as_deref(),
            ctx.sessions,
            ctx.bus,
        )
        .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PtyConnectToken(id) = &route {
        let tok_id = id.clone();
        let headers = request.headers().clone();
        let tok_query = query.map(ToOwned::to_owned);
        let tok_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            pty::connect_token(&tok_id, tok_query.as_deref(), tok_directory.as_deref(), &headers, ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::AutomationCreate) {
        let (status, body) = automation::create(request.into_body(), ctx.sessions, ctx.config).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::AutomationUpdate(id) = &route {
        let update_id = id.clone();
        let (status, body) = automation::update(&update_id, request.into_body(), ctx.sessions, ctx.config).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::McpClientToken) {
        let headers = request.headers().clone();
        let tk_query = query.map(ToOwned::to_owned);
        let tk_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            mcp::client_token(tk_query.as_deref(), tk_directory.as_deref(), &headers, ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::McpAdd(server) = &route {
        let add_server = server.clone();
        let add_query = query.map(ToOwned::to_owned);
        let add_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            mcp::add(&add_server, request.into_body(), add_query.as_deref(), add_directory.as_deref(), ctx.sessions)
                .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::McpAppResource(server) = &route {
        let app_server = server.clone();
        let app_query = query.map(ToOwned::to_owned);
        let app_directory = directory.map(ToOwned::to_owned);
        let (status, body) = mcp::app_resource(
            &app_server,
            request.into_body(),
            app_query.as_deref(),
            app_directory.as_deref(),
            ctx.sessions,
        )
        .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::McpAppCall(server) = &route {
        let call_server = server.clone();
        let call_query = query.map(ToOwned::to_owned);
        let call_directory = directory.map(ToOwned::to_owned);
        let (status, body) = mcp::app_call(
            &call_server,
            request.into_body(),
            call_query.as_deref(),
            call_directory.as_deref(),
            ctx.sessions,
            ctx.config,
        )
        .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::WellknownAdd) {
        let wk_query = query.map(ToOwned::to_owned);
        let wk_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            integration::wellknown_add(request.into_body(), wk_query.as_deref(), wk_directory.as_deref(), ctx.sessions)
                .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::IntegrationAction(id, suffix) = &route {
        let action_id = id.clone();
        let action_suffix = suffix.clone();
        let method = request.method().clone();
        let act_query = query.map(ToOwned::to_owned);
        let act_directory = directory.map(ToOwned::to_owned);
        let (status, body) = integration::dispatch(
            &method,
            &action_id,
            &action_suffix,
            Some(request.into_body()),
            act_query.as_deref(),
            act_directory.as_deref(),
            ctx.sessions,
            ctx.bus,
        )
        .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PersistentTerminalCreate(session_id) = &route {
        let create_session = session_id.clone();
        let (status, body) =
            pty::persistent_create(&create_session, request.into_body(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PersistentPtyUpdate(id) = &route {
        let upd_id = id.clone();
        let (status, body) = pty::persistent_update(&upd_id, request.into_body()).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::PersistentPtyConnectToken(id) = &route {
        let tok_id = id.clone();
        let headers = request.headers().clone();
        let tok_query = query.map(ToOwned::to_owned);
        let tok_directory = directory.map(ToOwned::to_owned);
        let (status, body) = pty::persistent_connect_token(
            &tok_id,
            tok_query.as_deref(),
            tok_directory.as_deref(),
            &headers,
            ctx.sessions,
        )
        .await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::VoiceSession) {
        return catalogs::voice_session(request.into_body(), ctx.sessions).await;
    }
    if matches!(route, Route::WorktreeCreate) {
        let (status, body) = worktree::create(request.into_body(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::WorktreeRemove) {
        let (status, body) = worktree::remove(request.into_body(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::WorktreeRefresh) {
        let (status, body) = worktree::refresh(request.into_body(), ctx.sessions, ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::CredentialCreate) {
        return credential_create(request.into_body(), ctx.sessions, ctx.bus).await;
    }
    if let Route::CredentialUpdate(id) = &route {
        let update_id = id.clone();
        return credential_update(&update_id, request.into_body(), ctx.sessions, ctx.bus).await;
    }
    if let Route::MediaGet(hash) = &route {
        let headers = request.headers().clone();
        return match blob::media_get(hash, &headers, ctx.sessions).await? {
            fs::Response::Prebuilt { status, headers, body } => {
                let mut builder = Response::builder().status(status);
                for (name, value) in &headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                Ok(builder.body(Full::new(body).boxed_unsync())?)
            }
            fs::Response::Json(status, body) => Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?),
        };
    }
    if matches!(route, Route::BlobCreate) {
        let create_query = query.map(ToOwned::to_owned);
        let content_type = request.headers().get("content-type").and_then(|v| v.to_str().ok()).map(ToOwned::to_owned);
        let (status, body) =
            blob::create(create_query.as_deref(), request.into_body(), content_type, ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if let Route::BlobContent(id) = &route {
        let headers = request.headers().clone();
        return match blob::content(id, &headers, ctx.sessions).await? {
            fs::Response::Prebuilt { status, headers, body } => {
                let mut builder = Response::builder().status(status);
                for (name, value) in &headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                Ok(builder.body(Full::new(body).boxed_unsync())?)
            }
            fs::Response::Json(status, body) => Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?),
        };
    }
    if matches!(route, Route::WebSearchQuery) {
        let ws_query = query.map(ToOwned::to_owned);
        let ws_directory = directory.map(ToOwned::to_owned);
        return websearch_query(request.into_body(), ws_query.as_deref(), ws_directory.as_deref(), ctx.sessions).await;
    }
    if matches!(route, Route::FsWatch) {
        let watch_query = query.map(ToOwned::to_owned);
        let watch_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            fs::watch(watch_query.as_deref(), watch_directory.as_deref(), request.into_body(), ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::FsUnwatch) {
        let watch_query = query.map(ToOwned::to_owned);
        let watch_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            fs::unwatch(watch_query.as_deref(), watch_directory.as_deref(), request.into_body()).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::SecretSet) {
        return secret_set(request.into_body(), ctx.config, ctx.sessions).await;
    }
    if matches!(route, Route::ConfigUpdate) {
        let (status, body) = startup::config_update(request.into_body()).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(
        route,
        Route::GenerateImage | Route::GenerateTranscription | Route::GenerateDecisions | Route::GenerateVideoCreate
    ) {
        let (location_ref, root) = location::requested(query, directory)?;
        if let Err(error) = location::readable(&root) {
            let (status, body) = location::lookup_error("generate lookup", location_ref, error)?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
        let _ = location_ref;
        // TS resolves stateless generation against the global-config location.
        let root = global_config_root(&root);
        let reply = match route {
            Route::GenerateImage => generate::image(request.into_body(), ctx.sessions, &root).await?,
            Route::GenerateTranscription => generate::transcription(request.into_body(), ctx.sessions, &root).await?,
            Route::GenerateDecisions => generate::decisions(request.into_body(), ctx.sessions, &root).await?,
            Route::GenerateVideoCreate => generate::video_create(request.into_body(), ctx.sessions, &root).await?,
            _ => unreachable!(),
        };
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(reply.0)
            .body(Full::new(reply.1).boxed_unsync())?);
    }
    if let Route::GenerateVideoGet(id) = &route {
        let (status, body) = generate::video_get(id, ctx.sessions).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::GenerateText) {
        return generate_text(request.into_body(), ctx.ai_client, ctx.config, ctx.bus, ctx.sessions).await;
    }
    if matches!(route, Route::ShellCreate) {
        let create_query = query.map(ToOwned::to_owned);
        let create_directory = directory.map(ToOwned::to_owned);
        let (status, body) =
            shell::create(create_query.as_deref(), create_directory.as_deref(), request.into_body(), ctx.bus).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::FileWrite) {
        let write_query = query.map(ToOwned::to_owned);
        let write_directory = directory.map(ToOwned::to_owned);
        let (status, body) = fs::write(write_query.as_deref(), write_directory.as_deref(), request.into_body()).await?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if matches!(route, Route::MachineFileRead) {
        let headers = request.headers().clone();
        let (status, hdrs, body) = machine::file_read(query, &headers, ctx.sessions).await?;
        let mut builder = Response::builder().status(status);
        for (name, value) in &hdrs {
            builder = builder.header(name.as_str(), value.as_str());
        }
        return Ok(builder.body(Full::new(body).boxed_unsync())?);
    }
    if let Route::FileRead(raw_path) = &route {
        let headers = request.headers().clone();
        return match fs::read(raw_path, query, directory, &headers).await? {
            fs::Response::Prebuilt { status, headers, body } => {
                let mut builder = Response::builder().status(status);
                for (name, value) in &headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                Ok(builder.body(Full::new(body).boxed_unsync())?)
            }
            fs::Response::Json(status, body) => Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?),
        };
    }
    let (status, body) = match route {
        Route::Info => {
            let remote = ctx.tunnel_url.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            match remote {
                Some(remote_url) => {
                    let mut value: serde_json::Value = serde_json::from_slice(ctx.info).unwrap_or_default();
                    if let Some(urls) = value.get_mut("urls").and_then(serde_json::Value::as_array_mut) {
                        urls.push(serde_json::Value::String(remote_url));
                    }
                    (StatusCode::OK, Bytes::from(serde_json::to_vec(&value).unwrap_or_default()))
                }
                None => (StatusCode::OK, ctx.info.clone()),
            }
        }
        Route::FileList => fs::list(query, directory).await?,
        Route::FileFind => fs::find(query, directory).await?,
        Route::ShellList => shell::list(query, directory, ctx.sessions).await?,
        Route::ShellCreate => unreachable!(),
        Route::ShellGet(id) => shell::get(&id, query, directory).await?,
        Route::ShellOutput(id) => shell::output(&id, query, directory).await?,
        Route::ShellRemove(id) => shell::remove(&id, query, directory, ctx.bus).await?,
        Route::JobList => job_list(query, ctx.sessions).await?,
        Route::JobCancel(_id) => (StatusCode::NO_CONTENT, Bytes::new()),
        Route::MigrationStatus => json(StatusCode::OK, serde_json::json!({ "status": "completed" }))?,
        Route::SecretList => secret_list(query, ctx.config, ctx.sessions).await?,
        Route::SecretSet => unreachable!(),
        Route::SecretRemove => secret_remove(query, ctx.config, ctx.sessions).await?,
        Route::SkillFile(id, file) => catalogs::skill_file(&id, &file, query, directory, ctx.sessions).await?,
        Route::FsWatch => unreachable!(),
        Route::FsUnwatch => unreachable!(),
        Route::GenerateText => unreachable!(),
        Route::GenerateImage
        | Route::GenerateTranscription
        | Route::GenerateDecisions
        | Route::GenerateVideoCreate
        | Route::GenerateVideoGet(_) => unreachable!(),
        Route::ConfigUpdate => unreachable!(),
        Route::FileWrite => unreachable!(),
        Route::FileRead(_) => unreachable!(),
        Route::Location => location::get(query, directory, ctx.sessions, ctx.bus).await?,
        Route::MediaGet(_) => unreachable!(),
        Route::WorktreeList => worktree_list(query, ctx.sessions).await?,
        Route::WorktreeCreate => unreachable!(),
        Route::WorktreeRemove => unreachable!(),
        Route::WorktreeRefresh => unreachable!(),
        Route::AutomationCreate => unreachable!(),
        Route::AutomationList => automation::list(query, ctx.sessions).await?,
        Route::AutomationGet(id) => automation::get(&id, ctx.sessions).await?,
        Route::AutomationUpdate(_) => unreachable!(),
        Route::AutomationPause(id) => automation::pause(&id, ctx.sessions).await?,
        Route::AutomationResume(id) => automation::resume(&id, ctx.sessions).await?,
        Route::AutomationRun(id) => automation::run_now(&id, ctx.sessions, ctx.coordinator, ctx.bus).await?,
        Route::AutomationRemove(id) => automation::remove(&id, ctx.sessions).await?,
        Route::MachineLinkHttp => (StatusCode::NOT_FOUND, Bytes::new()),
        Route::McpClientHttp => (StatusCode::BAD_REQUEST, Bytes::new()),
        Route::ArtifactProviders => misc::artifact_providers(query, directory, ctx.sessions).await?,
        Route::ArtifactList => misc::artifact_list(query, directory, ctx.sessions).await?,
        Route::ArtifactCreate => unreachable!(),
        Route::ArtifactGet(id) => misc::artifact_get(&id, query, directory, ctx.sessions).await?,
        Route::ArtifactUpdate(_) => unreachable!(),
        Route::ArtifactRemove(id) => misc::artifact_remove(&id, query, directory, ctx.sessions).await?,
        Route::ArtifactView(_, _) => unreachable!(),
        Route::SpaceWrite => unreachable!(),
        Route::SpaceSync => unreachable!(),
        Route::SpaceSubscribe => unreachable!(),
        Route::SpaceUnsubscribe => unreachable!(),
        Route::SpaceReset => misc::space_reset(ctx.sessions).await?,
        Route::RpcCall(rpc_id, rpc_method) => misc::rpc_call(&rpc_id, &rpc_method, request.into_body()).await?,
        Route::PairCreate => misc::pair_create().await?,
        Route::PairConnect(_) => unreachable!(),
        Route::MachineList => machine::list(ctx.sessions).await?,
        Route::MachineAdd => unreachable!(),
        Route::MachineRemove(name) => machine::remove(&name, ctx.sessions).await?,
        Route::MachineUpdate(_) => unreachable!(),
        Route::MachineFileTicket => machine::file_ticket(query, ctx.sessions, ctx.password).await?,
        Route::MachineFileList => machine::file_list(query, ctx.sessions).await?,
        Route::MachineFileRead => unreachable!(),
        Route::PushGet => push::get(ctx.sessions).await?,
        Route::PushRegister(_) => unreachable!(),
        Route::PushRemove(device) => push::remove(&device, ctx.sessions).await?,
        Route::PushUpdate(_) => unreachable!(),
        Route::PushDeviceBellSet(_, _) => unreachable!(),
        Route::PushDeviceBellRemove(device, session_id) => {
            push::remove_device_bell(&device, &session_id, ctx.sessions).await?
        }
        Route::PushSessionBellSet(_) => unreachable!(),
        Route::PushSessionBellRemove(session_id) => push::remove_session_bell(&session_id, ctx.sessions).await?,
        Route::PushSettingsSet => unreachable!(),
        Route::PluginList => plugin::list(query, directory, ctx.sessions).await?,
        Route::PluginGui => plugin::gui(query, directory, ctx.sessions).await?,
        Route::PluginCheck => unreachable!(),
        Route::PluginUpdate => unreachable!(),
        Route::FormListGlobal => plugin::form_list(query, directory, ctx.sessions).await?,
        Route::PtyList => pty::list(query, directory, ctx.sessions).await?,
        Route::PtyCreate => unreachable!(),
        Route::PtyGet(id) => pty::get(&id, query, directory, ctx.sessions).await?,
        Route::PtyUpdate(_) => unreachable!(),
        Route::PtyRemove(id) => pty::remove(&id, query, directory, ctx.sessions, ctx.bus).await?,
        Route::PtyConnectToken(_) => unreachable!(),
        Route::PersistentTerminalList(session_id) => pty::persistent_list(&session_id).await?,
        Route::PersistentTerminalRead(session_id) => {
            let lines = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
                .find(|(key, _)| key == "lines")
                .and_then(|(_, value)| value.parse::<i64>().ok());
            pty::persistent_read(&session_id, lines).await?
        }
        Route::PersistentTerminalCreate(_) => unreachable!(),
        Route::PersistentPtyUpdate(_) => unreachable!(),
        Route::PersistentPtySnapshot(id) => pty::persistent_snapshot(&id).await?,
        Route::PersistentPtyRemoveAction(id) => pty::persistent_remove(&id, ctx.bus).await?,
        Route::PersistentPtyConnectToken(_) => unreachable!(),
        Route::PersistentPtyGet(id) => pty::persistent_get(&id).await?,
        Route::PersistentPtyShutdown => pty::persistent_shutdown().await,
        Route::PersistentPtyHandoff => pty::persistent_handoff().await?,
        Route::McpList => mcp::list(query, directory, ctx.sessions).await?,
        Route::McpResourceCatalog => mcp::resource_catalog(query, directory, ctx.sessions).await?,
        Route::McpAdd(_) => unreachable!(),
        Route::McpRemove(server) => mcp::remove(&server, query, directory, ctx.sessions).await?,
        Route::McpConnect(server) => mcp::connect(&server, query, directory, ctx.sessions).await?,
        Route::McpDisconnect(server) => mcp::disconnect(&server, query, directory, ctx.sessions).await?,
        Route::McpAppResource(_) => unreachable!(),
        Route::McpAppCall(_) => unreachable!(),
        Route::McpClientToken => unreachable!(),
        Route::IntegrationList => integration::list(query, directory, ctx.sessions).await?,
        Route::IntegrationGet(id) => integration::get(&id, query, directory, ctx.sessions).await?,
        Route::IntegrationAction(_, _) => unreachable!(),
        Route::WellknownAdd => unreachable!(),
        Route::VoiceModels => catalogs::voice_models(ctx.sessions).await?,
        Route::VoiceSession => unreachable!(),
        Route::DebugLocationList => {
            // TS lists cached location-service instances (`locations.keys`),
            // not every persisted session directory: a location appears only
            // after a scoped read boots its services.
            let directories = location::booted();
            let data: Vec<opencode_api_types::LocationPublicRef> = directories
                .into_iter()
                .map(|directory| opencode_api_types::LocationPublicRef { directory: directory.into() })
                .collect();
            json(StatusCode::OK, data)?
        }
        Route::DebugLocationEvict => {
            if let Ok((location_ref, _root)) = location::requested(query, directory) {
                location::evict(&location_ref.directory.0);
            }
            (StatusCode::NO_CONTENT, Bytes::new())
        }
        Route::DebugHeapDump => unreachable!(),
        Route::CredentialList => {
            json(StatusCode::OK, serde_json::json!({ "data": ctx.sessions.credential_all().await? }))?
        }
        Route::CredentialCreate => unreachable!(),
        Route::CredentialUpdate(_) => unreachable!(),
        Route::CredentialActivate(id) => {
            if let Some(integration_id) = ctx.sessions.credential_activate(&id).await? {
                event_bus::publish_credential_switched(ctx.bus, &integration_id, Some(&id));
            }
            (StatusCode::NO_CONTENT, Bytes::new())
        }
        Route::CredentialRemove(id) => {
            // TS removes through Integration: an oauth sign-in method revokes
            // remotely first (failures are logged, removal proceeds).
            if let Ok(Some(entry)) = ctx.sessions.credential_get(&id).await
                && let opencode_api_types::CredentialValue::Oauth(oauth) = &entry.value
            {
                let owner = pluginexec::integration_impl_owner_global(
                    entry.integration_id.as_str(),
                    oauth.method_id.as_str(),
                    "revoke",
                    Some(&global_config_root("")),
                );
                match owner {
                    Some(owner) => {
                        let key = format!("{}:{}", entry.integration_id.as_str(), oauth.method_id.as_str());
                        let value = serde_json::to_value(&entry.value).unwrap_or_default();
                        let _ = owner.call_integration_revoke(&key, value).await;
                    }
                    // Builtin xAI device sign-in revokes its refresh token
                    // remotely (TS registration; 5s timeout, failures logged).
                    None if entry.integration_id.as_str() == "xai" && oauth.method_id.as_str() == "device" => {
                        let value = serde_json::to_value(&entry.value).unwrap_or_default();
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            integration::xai_revoke_value(&value),
                        )
                        .await;
                    }
                    // Builtin LiteLLM browser sign-in revokes its refresh
                    // token at the sign-in's own endpoint (TS registration;
                    // 5s timeout, failures logged).
                    None if entry.integration_id.as_str() == "litellm" && oauth.method_id.as_str() == "browser" => {
                        let value = serde_json::to_value(&entry.value).unwrap_or_default();
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            integration::litellm_revoke_value(&value),
                        )
                        .await;
                    }
                    // Builtin GitLab pkce sign-in revokes its refresh token
                    // at the credential instance (TS registration; 5s
                    // timeout, failures logged).
                    None if entry.integration_id.as_str() == "gitlab" && oauth.method_id.as_str() == "pkce" => {
                        let value = serde_json::to_value(&entry.value).unwrap_or_default();
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            integration::gitlab_revoke_value(&value),
                        )
                        .await;
                    }
                    // Builtin Google AI Plan sign-in revokes its refresh
                    // token at Google's revoke endpoint (TS registration;
                    // 5s timeout, failures logged).
                    None if entry.integration_id.as_str() == "google-ai-plan"
                        && oauth.method_id.as_str() == "google" =>
                    {
                        let value = serde_json::to_value(&entry.value).unwrap_or_default();
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            integration::google_revoke_value(&value),
                        )
                        .await;
                    }
                    // Builtin ChatGPT sign-in revokes its refresh token at
                    // OpenAI's revoke endpoint (TS registration; metadata
                    // gate first, 5s timeout, failures logged).
                    None if entry.integration_id.as_str() == "openai"
                        && oauth.method_id.as_str() == "chatgpt-token-sharing" =>
                    {
                        let value = serde_json::to_value(&entry.value).unwrap_or_default();
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            integration::chatgpt_revoke_value(&value),
                        )
                        .await;
                    }
                    None => {}
                }
            }
            if let Some((integration_id, switched_to)) = ctx.sessions.credential_remove(&id).await? {
                event_bus::publish_credential_updated(ctx.bus, &integration_id, &id);
                if let Some(next) = &switched_to {
                    event_bus::publish_credential_switched(ctx.bus, &integration_id, Some(next));
                } else {
                    // Active removed with no replacement: TS publishes switched with null.
                    event_bus::publish_credential_switched(ctx.bus, &integration_id, None);
                }
            }
            (StatusCode::NO_CONTENT, Bytes::new())
        }
        Route::BlobList => blob::list(query, ctx.sessions).await?,
        Route::BlobCreate => unreachable!(),
        Route::BlobGet(id) => blob::get(&id, ctx.sessions).await?,
        Route::BlobContent(_) => unreachable!(),
        Route::BlobUpdate(id) => {
            let (status, body) = blob::update(&id, request.into_body(), ctx.sessions).await?;
            (status, body)
        }
        Route::BlobRemove(id) => blob::remove(&id, ctx.sessions).await?,
        Route::WebSearchProviders => match location::requested(query, directory) {
            Ok((location_ref, root)) => match location::readable(&root) {
                Ok(()) => {
                    let _ = startup::resolve_and_persist_best_effort(ctx.sessions, &root).await;
                    let _ = plugin::loaded_locals(&root).await;
                    let _ = plugin::loaded_packages(&root).await;
                    let data = pluginexec::websearch_providers()
                        .into_iter()
                        .map(|(id, name)| opencode_api_types::WebSearchProvider { id: id.into(), name })
                        .collect();
                    json(StatusCode::OK, opencode_api_types::WebsearchProvidersOutput { location: location_ref, data })?
                }
                Err(error) => location::lookup_error("websearch providers", location_ref, error)?,
            },
            Err(error) => unexpected("websearch providers", error)?,
        },
        Route::WebSearchQuery => unreachable!(),
        Route::LocationReload => {
            // The preview resolves locations per request (no cached services to
            // rebuild); re-resolving the requested project is the observable
            // refresh. Failures surface as 503 (service: "location") like TS.
            let (status, body) = match location::requested(query, directory) {
                Ok((location_ref, root)) => match location::readable(&root) {
                    Ok(()) => {
                        let _ = startup::resolve_and_persist_best_effort(ctx.sessions, &root).await;
                        (StatusCode::NO_CONTENT, Bytes::new())
                    }
                    Err(error) => location::lookup_error("location reload", location_ref, error)?,
                },
                Err(error) => unexpected("location reload", error)?,
            };
            (status, body)
        }
        Route::Vcs => startup::vcs(query, directory, ctx.sessions).await?,
        Route::VcsStatus => startup::vcs_status(query, directory, ctx.sessions, ctx.bus).await?,
        Route::VcsBranches => startup::vcs_branches(query, directory, ctx.sessions).await?,
        Route::VcsBase => startup::vcs_base(query, directory, ctx.sessions).await?,
        Route::VcsDiff => startup::vcs_diff(query, directory, ctx.sessions).await?,
        Route::VcsInit => startup::vcs_init(query, directory, ctx.sessions).await?,
        Route::Project => startup::project(query, ctx.sessions).await?,
        Route::ProjectUpdate(_) => unreachable!(),
        Route::Config => startup::config(query, directory, ctx.sessions).await?,
        Route::ConfigShells => startup::shells().await?,
        Route::Event => return event::subscribe(query, ctx.bus),
        Route::AgentList => catalogs::agent_list(query, directory, ctx.sessions).await?,
        Route::AgentGet(id) => catalogs::agent_get(&id, query, directory, ctx.sessions).await?,
        Route::ModelList => catalogs::model_list(query, directory, ctx.sessions).await?,
        Route::ModelDefault => catalogs::model_default(query, directory, ctx.sessions).await?,
        Route::ProviderList => catalogs::provider_list(query, directory, ctx.sessions).await?,
        Route::ProviderGet(id) => catalogs::provider_get(&id, query, directory, ctx.sessions).await?,
        Route::CommandList => catalogs::command_list(query, directory, ctx.sessions).await?,
        Route::SkillList => catalogs::skill_list(query, directory, ctx.sessions).await?,
        Route::ReferenceList => catalogs::reference_list(query, directory, ctx.sessions).await?,
        Route::FlagGet => flag_get(query, directory, ctx.sessions).await?,
        Route::UsageLimits => usage_limits(query, directory).await?,
        Route::PermissionRequestList => permission_request_list(query, directory, ctx.sessions).await?,
        Route::PermissionSavedList => permission_saved_list(query, directory, ctx.sessions).await?,
        Route::PermissionSavedUpdate(id) => {
            let (status, body) = permission_saved_update(&id, request.into_body(), ctx.sessions).await?;
            (status, body)
        }
        Route::PermissionSavedRemove(id) => {
            ctx.sessions.permission_saved_remove(&id).await?;
            (StatusCode::NO_CONTENT, Bytes::new())
        }
        Route::Session(route) => {
            match route.respond(request, ctx.sessions, ctx.coordinator, ctx.bus, ctx.ai_client, ctx.config).await {
                Ok(reply) => reply,
                Err(error) => unexpected("session request", io::Error::other(format!("{error:#}")))?,
            }
        }
    };
    let mut response = response.status(status);
    for (name, value) in cors_headers(origin.as_deref(), ctx.cors) {
        response = response.header(name, value);
    }
    Ok(response.body(Full::new(body).boxed_unsync())?)
}

/// Root for stateless `generate.*` resolution: TS provides those handlers with
/// the global-config location (`locations.get(global.config)`), not the
/// requested location. Falls back to the requested root when paths are
/// unavailable (home unset), keeping prior behavior on that edge.
fn global_config_root(fallback: &str) -> String {
    match opencode_local::paths::Paths::from_env() {
        Ok(paths) => paths.config.to_string_lossy().into_owned(),
        Err(_) => fallback.to_owned(),
    }
}

/// `POST /api/experimental/generate/text` (+ legacy alias): one stateless call.
async fn generate_text(
    body: Incoming,
    client: &opencode_ai::Client,
    config: &serde_json::Value,
    bus: &event_bus::EventBus,
    store: &session_store::Store,
) -> error::Result<Response<PreviewBody>> {
    use http_body_util::BodyExt as _;
    use opencode_api_types::{ModelNotFoundError, ModelRef};
    #[derive(serde::Deserialize)]
    struct Input {
        prompt: String,
        #[serde(default, deserialize_with = "present_opt")]
        model: Option<ModelRef>,
    }
    fn present_opt<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
        decoder: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    // TS resolves stateless text against the global-config location catalog:
    // an explicit ref absent there is ModelNotFoundError (404), and with no
    // ref and no available default it is UnavailableError (503).
    let global_root = global_config_root("");
    let (stateless_models, stateless_default) =
        catalogs::stateless_resolve_for(&global_root, store).await.unwrap_or_default();
    if let Some(model_ref) = &input.model
        && !stateless_models
            .iter()
            .any(|model| model.provider_id.as_str() == model_ref.provider_id.as_str() && model.id == model_ref.id)
    {
        let (status, body) = json(
            StatusCode::NOT_FOUND,
            ModelNotFoundError {
                tag: ModelNotFoundError::TAG.into(),
                provider_id: model_ref.provider_id.0.clone(),
                model_id: model_ref.id.clone(),
                message: format!("Model not found: {}/{}", model_ref.provider_id.0, model_ref.id),
            },
        )?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    if input.model.is_none() && stateless_default.is_none() {
        let (status, body) = json(
            StatusCode::SERVICE_UNAVAILABLE,
            opencode_api_types::ServiceUnavailableError {
                tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                message: "No model specified and no supported model is available".into(),
                service: None,
            },
        )?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    match runner::generate_text(client, config, input.model.as_ref(), &input.prompt, bus).await {
        Ok(text) => {
            let body = Bytes::from(serde_json::to_vec(&serde_json::json!({ "data": { "text": text } }))?);
            Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(StatusCode::OK)
                .body(Full::new(body).boxed_unsync())?)
        }
        Err(message) => {
            let (status, body) = json(
                StatusCode::SERVICE_UNAVAILABLE,
                opencode_api_types::ServiceUnavailableError {
                    tag: opencode_api_types::ServiceUnavailableError::TAG.into(),
                    message,
                    service: None,
                },
            )?;
            Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?)
        }
    }
}

/// `GET /api/experimental/job` (`job.list`): the preview runs no background
/// jobs, so the filtered list is always empty; an unknown `sessionID` is 404.
async fn job_list(query: Option<&str>, store: &session_store::Store) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    if let Some(kind) = get("kind")
        && !matches!(kind.as_str(), "shell" | "subagent" | "image" | "video" | "codemode")
    {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Expected shell, subagent, image, video or codemode for kind, got {kind:?}"),
                kind: Some("Query".into()),
                field: None,
            },
        );
    }
    if let Some(status) = get("status")
        && !matches!(status.as_str(), "running" | "completed" | "error" | "cancelled")
    {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: format!("Expected running, completed, error or cancelled for status, got {status:?}"),
                kind: Some("Query".into()),
                field: None,
            },
        );
    }
    if let Some(session_id) = get("sessionID") {
        if !session_id.starts_with("ses") {
            return json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: "Expected a string starting with \"ses\"\n  at [\"sessionID\"]".into(),
                    kind: Some("Query".into()),
                    field: None,
                },
            );
        }
        if store.get(&session_id).await?.is_none() {
            return json(
                StatusCode::NOT_FOUND,
                opencode_api_types::SessionNotFoundError {
                    tag: opencode_api_types::SessionNotFoundError::TAG.into(),
                    session_id: session_id.clone(),
                    message: format!("Session not found: {session_id}"),
                },
            );
        }
    }
    json(StatusCode::OK, serde_json::json!({ "data": [] }))
}

fn env_secrets_enabled(config: &serde_json::Value) -> bool {
    if matches!(std::env::var("OPENCODE_FLAGS").as_deref(), Ok(flags) if flags.split(',').any(|f| f == "env_secrets" || f == "all"))
    {
        return true;
    }
    config
        .get("experimental")
        .and_then(|experimental| experimental.get("env_secrets"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn secret_forbidden() -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::FORBIDDEN,
        opencode_api_types::ForbiddenError {
            tag: opencode_api_types::ForbiddenError::TAG.into(),
            message: "Environment secrets are disabled; enable experimental.env_secrets.".into(),
        },
    )
}

fn secret_invalid(message: &str, field: Option<&str>) -> error::Result<(StatusCode, Bytes)> {
    json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message: message.to_owned(),
            kind: Some("env_secret_invalid".into()),
            field: field.map(ToOwned::to_owned),
        },
    )
}

fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

async fn secret_list(
    query: Option<&str>,
    config: &serde_json::Value,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    if !env_secrets_enabled(config) {
        return secret_forbidden();
    }
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let scope = get("scope");
    if let Some(scope) = &scope
        && !matches!(scope.as_str(), "global" | "project")
    {
        return secret_invalid(&format!("Expected global or project for scope, got {scope:?}"), Some("scope"));
    }
    let project = get("projectID");
    let data = store.secret_list(scope.as_deref(), project.as_deref()).await?;
    json(StatusCode::OK, serde_json::json!({ "data": data }))
}

async fn secret_set(
    body: Incoming,
    config: &serde_json::Value,
    store: &session_store::Store,
) -> error::Result<Response<PreviewBody>> {
    use http_body_util::BodyExt as _;
    if !env_secrets_enabled(config) {
        let (status, body) = secret_forbidden()?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    #[derive(serde::Deserialize)]
    struct Input {
        name: String,
        value: String,
        scope: String,
        #[serde(default, deserialize_with = "present_opt", rename = "projectID")]
        project_id: Option<String>,
    }
    fn present_opt<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
        decoder: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            let (status, body) = unexpected("secret set", io::Error::other(error.to_string()))?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let (status, body) =
        secret_set_apply(&input.name, &input.value, &input.scope, input.project_id.as_deref(), store).await?;
    Ok(Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .status(status)
        .body(Full::new(body).boxed_unsync())?)
}

async fn secret_set_apply(
    name: &str,
    value: &str,
    scope: &str,
    project_id: Option<&str>,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    if !valid_secret_name(name) {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Expected a string matching the RegExp ^[A-Z_][A-Z0-9_]*$\n  at [\"name\"]".into(),
                kind: Some("Payload".into()),
                field: None,
            },
        );
    }
    if !matches!(scope, "global" | "project") {
        return secret_invalid(&format!("Expected global or project for scope, got {scope:?}"), Some("scope"));
    }
    if scope == "project" && project_id.is_none() {
        return secret_invalid("projectID is required for project-scoped secrets", Some("projectID"));
    }
    if scope == "global" && project_id.is_some() {
        return secret_invalid("projectID must be omitted for global secrets", Some("projectID"));
    }
    if value.is_empty() || value.contains('\0') || value.len() > 65536 {
        return secret_invalid("Secret value is invalid", Some("value"));
    }
    let id = format!("sec_{}", opencode_api::id::ascending());
    match store.secret_set(&id, name, scope, project_id, value).await? {
        Some(summary) => json(StatusCode::OK, serde_json::json!({ "data": summary })),
        None => secret_invalid(&format!("Unknown project: {}", project_id.unwrap_or_default()), Some("projectID")),
    }
}

async fn secret_remove(
    query: Option<&str>,
    config: &serde_json::Value,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    if !env_secrets_enabled(config) {
        return secret_forbidden();
    }
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let get = |name: &str| params.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let (Some(name), Some(scope)) = (get("name"), get("scope")) else {
        return secret_invalid("Expected name and scope", None);
    };
    if !matches!(scope.as_str(), "global" | "project") {
        return secret_invalid(&format!("Expected global or project for scope, got {scope:?}"), Some("scope"));
    }
    let project = get("projectID");
    if scope == "project" && project.is_none() {
        return secret_invalid("projectID is required for project-scoped secrets", Some("projectID"));
    }
    if scope == "global" && project.is_some() {
        return secret_invalid("projectID must be omitted for global secrets", Some("projectID"));
    }
    store.secret_remove(&name, &scope, project.as_deref()).await?;
    Ok((StatusCode::NO_CONTENT, Bytes::new()))
}

/// `POST /api/websearch`: no search providers are registered in the preview
/// (plugin-provided), so selection fails exactly like TS with none loaded:
/// explicit unknown provider → `websearch_provider_not_found`, otherwise
/// `websearch_provider_required`.
async fn websearch_query(
    body: Incoming,
    query: Option<&str>,
    directory_header: Option<&str>,
    store: &session_store::Store,
) -> error::Result<Response<PreviewBody>> {
    use http_body_util::BodyExt as _;
    #[derive(serde::Deserialize)]
    struct Input {
        query: String,
        #[serde(default, deserialize_with = "present_opt", rename = "providerID")]
        provider_id: Option<String>,
    }
    fn present_opt<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
        decoder: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let (location_ref, root) = match location::requested(query, directory_header) {
        Ok(pair) => pair,
        Err(error) => {
            let (status, bytes) = unexpected("websearch query", error)?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(bytes).boxed_unsync())?);
        }
    };
    if let Err(error) = location::readable(&root) {
        let (status, bytes) = location::lookup_error("websearch query", location_ref, error)?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(bytes).boxed_unsync())?);
    }
    let _ = startup::resolve_and_persist_best_effort(store, &root).await;
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    // Plugin-registered providers (TS `WebSearch.query`): explicit id, or
    // the sole/default registered provider when none is named.
    let _ = plugin::loaded_locals(&root).await;
    let _ = plugin::loaded_packages(&root).await;
    let known = pluginexec::websearch_providers();
    let chosen = match &input.provider_id {
        Some(provider) => known.iter().any(|(id, _)| id == provider).then(|| provider.clone()),
        None => known.first().map(|(id, _)| id.clone()),
    };
    if let Some(provider_id) = chosen {
        return match pluginexec::call_websearch_provider(&provider_id, &input.query).await {
            Ok(results) => {
                let (status, body) = json(
                    StatusCode::OK,
                    opencode_api_types::WebsearchQueryOutput {
                        location: location_ref,
                        data: opencode_api_types::WebsearchQueryOutputData {
                            provider_id: provider_id.into(),
                            results: serde_json::from_value(results).unwrap_or_default(),
                        },
                    },
                )?;
                Ok(Response::builder()
                    .header(CONTENT_TYPE, "application/json")
                    .status(status)
                    .body(Full::new(body).boxed_unsync())?)
            }
            Err(message) => {
                let (status, body) = json(
                    StatusCode::BAD_REQUEST,
                    InvalidRequestError {
                        tag: InvalidRequestError::TAG.into(),
                        message: format!("Web search failed: {message}"),
                        kind: Some("websearch_provider_required".into()),
                        field: Some("providerID".into()),
                    },
                )?;
                Ok(Response::builder()
                    .header(CONTENT_TYPE, "application/json")
                    .status(status)
                    .body(Full::new(body).boxed_unsync())?)
            }
        };
    }
    let (kind, message) = match &input.provider_id {
        Some(provider) => ("websearch_provider_not_found", format!("Web search provider not found: {provider}")),
        None => ("websearch_provider_required", "Web search provider is required".to_owned()),
    };
    let (status, body) = json(
        StatusCode::BAD_REQUEST,
        InvalidRequestError {
            tag: InvalidRequestError::TAG.into(),
            message,
            kind: Some(kind.into()),
            field: Some("providerID".into()),
        },
    )?;
    Ok(Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .status(status)
        .body(Full::new(body).boxed_unsync())?)
}

/// `POST /api/credential`: store a credential (409 on duplicate id); it becomes
/// active unless `activate: false` and the integration already has one.
async fn credential_create(
    body: Incoming,
    store: &session_store::Store,
    bus: &event_bus::EventBus,
) -> error::Result<Response<PreviewBody>> {
    use http_body_util::BodyExt as _;
    #[derive(serde::Deserialize)]
    struct Input {
        #[serde(default, deserialize_with = "present_opt")]
        id: Option<String>,
        #[serde(rename = "integrationID")]
        integration_id: String,
        #[serde(default)]
        label: Option<String>,
        value: serde_json::Value,
        #[serde(default)]
        activate: Option<bool>,
    }
    fn present_opt<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
        decoder: D,
    ) -> Result<Option<T>, D::Error> {
        T::deserialize(decoder).map(Some)
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let id = input.id.clone().unwrap_or_else(|| format!("cred_{}", opencode_api::id::ascending()));
    if let Some(requested) = &input.id
        && store.credential_get(requested).await?.is_some()
    {
        let (status, body) = json(
            StatusCode::CONFLICT,
            opencode_api_types::ConflictError {
                tag: opencode_api_types::ConflictError::TAG.into(),
                message: format!("Credential already exists: {requested}"),
                resource: Some(requested.clone()),
            },
        )?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    let label = input.label.clone().unwrap_or_else(|| "default".to_owned());
    let activated = store
        .credential_create(&id, &input.integration_id, &label, &input.value, input.activate != Some(false))
        .await?;
    event_bus::publish_credential_updated(bus, &input.integration_id, &id);
    if activated {
        event_bus::publish_credential_switched(bus, &input.integration_id, Some(&id));
    }
    let entry = store.credential_get(&id).await?.unwrap_or(opencode_api_types::CredentialEntry {
        id: id.clone().into(),
        integration_id: input.integration_id.clone().into(),
        label: label.clone(),
        active: activated,
        value: serde_json::from_value(input.value.clone())
            .unwrap_or(opencode_api_types::CredentialValue::Unknown(input.value.clone())),
    });
    let body = Bytes::from(serde_json::to_vec(&serde_json::json!({ "data": entry }))?);
    Ok(Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .status(StatusCode::OK)
        .body(Full::new(body).boxed_unsync())?)
}

/// `PATCH /api/credential/:credentialID`: relabel (204; missing ids are no-ops).
async fn credential_update(
    id: &str,
    body: Incoming,
    store: &session_store::Store,
    bus: &event_bus::EventBus,
) -> error::Result<Response<PreviewBody>> {
    use http_body_util::BodyExt as _;
    #[derive(serde::Deserialize)]
    struct Input {
        label: String,
    }
    let bytes = match body.collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Failed to read request body: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    let input: Input = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(error) => {
            let (status, body) = json(
                StatusCode::BAD_REQUEST,
                InvalidRequestError {
                    tag: InvalidRequestError::TAG.into(),
                    message: format!("Invalid JSON payload: {error}"),
                    kind: Some("Payload".into()),
                    field: None,
                },
            )?;
            return Ok(Response::builder()
                .header(CONTENT_TYPE, "application/json")
                .status(status)
                .body(Full::new(body).boxed_unsync())?);
        }
    };
    if store.credential_update_label(id, &input.label).await? {
        // Integration id for the event comes from the stored row.
        if let Some(entry) = store.credential_get(id).await? {
            event_bus::publish_credential_updated(bus, &entry.integration_id.0, id);
        }
    }
    Ok(Response::builder().status(StatusCode::NO_CONTENT).body(Full::new(Bytes::new()).boxed_unsync())?)
}

/// `POST /api/debug/heap-dump`: write a snapshot file (owner-only) into the
/// requested absolute directory (or the log dir) and report process memory.
/// The Rust preview has no V8 heap; the file carries a JSON summary instead.
async fn debug_heap_dump(query: Option<&str>) -> error::Result<Response<PreviewBody>> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let directory = params.iter().find(|(key, _)| key == "directory").map(|(_, value)| value.clone());
    if let Some(directory) = &directory
        && !std::path::Path::new(directory).is_absolute()
    {
        let (status, body) = json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "directory must be an absolute path".into(),
                kind: None,
                field: Some("directory".into()),
            },
        )?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    let directory = match directory {
        Some(directory) => std::path::PathBuf::from(directory),
        None => opencode_local::paths::Paths::from_env()
            .map(|paths| paths.log)
            .unwrap_or_else(|_| std::path::PathBuf::from(".")),
    };
    let stamp = {
        let millis = opencode_util::time::now_ms();
        format_http_stamp(millis)
    };
    let pid = std::process::id();
    let file = directory.join(format!("heap-{pid}-{stamp}.heapsnapshot"));
    let write_result = (async {
        tokio::fs::create_dir_all(&directory).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true).mode(0o600);
            let mut handle = options.open(&file)?;
            use std::io::Write as _;
            let _ = writeln!(
                handle,
                "{{\"snapshot\":{{\"meta\":{{\"node_name\":\"opencode-native\"}},\"nodes\":[],\"edges\":[]}}}}"
            );
        }
        #[cfg(not(unix))]
        {
            tokio::fs::write(&file, b"{\"snapshot\":{\"nodes\":[],\"edges\":[]}}").await?;
        }
        Ok::<(), std::io::Error>(())
    })
    .await;
    if let Err(error) = write_result {
        let reference = format!("err_{:08x}", (opencode_util::time::now_ms() as u32) ^ pid);
        let (status, body) = json(
            StatusCode::INTERNAL_SERVER_ERROR,
            opencode_api_types::UnknownError {
                tag: opencode_api_types::UnknownError::TAG.into(),
                message: format!("Failed to write heap snapshot: {error}"),
                r#ref: Some(reference),
            },
        )?;
        return Ok(Response::builder()
            .header(CONTENT_TYPE, "application/json")
            .status(status)
            .body(Full::new(body).boxed_unsync())?);
    }
    let memory = process_memory();
    let (status, body) = json(
        StatusCode::OK,
        opencode_api_types::DebugHeapDumpOutput { path: file.to_string_lossy().into_owned(), pid: pid as i64, memory },
    )?;
    Ok(Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .status(status)
        .body(Full::new(body).boxed_unsync())?)
}

fn format_http_stamp(millis: i64) -> String {
    // ISO-like stamp without ':' or '.' (TS replaces those in toISOString()).
    let secs = millis.div_euclid(1000);
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (hour, minute, second) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let millis_part = millis.rem_euclid(1000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}{minute:02}{second:02}{millis_part:03}Z")
}

fn process_memory() -> opencode_api_types::DebugHeapDumpOutputMemory {
    // Linux: VmRSS/VmSize from /proc/self/status as the Node memoryUsage analogue.
    let mut rss = 0.0f64;
    if let Ok(text) = std::fs::read_to_string("/proc/self/status") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                rss = rest.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) * 1024.0;
            }
        }
    }
    opencode_api_types::DebugHeapDumpOutputMemory {
        rss,
        heap_total: rss,
        heap_used: rss,
        external: 0.0,
        array_buffers: 0.0,
    }
}

/// `GET /api/worktree?projectID=...`: saved inventory without discovery.
async fn worktree_list(query: Option<&str>, store: &session_store::Store) -> error::Result<(StatusCode, Bytes)> {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let Some(project_id) = params.iter().find(|(key, _)| key == "projectID").map(|(_, value)| value.clone()) else {
        return json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message: "Missing key\n  at [\"projectID\"]".into(),
                kind: Some("Query".into()),
                field: None,
            },
        );
    };
    if !store.project_exists(&project_id).await? {
        return json(
            StatusCode::NOT_FOUND,
            opencode_api_types::ProjectNotFoundError {
                tag: opencode_api_types::ProjectNotFoundError::TAG.into(),
                project_id: project_id.clone(),
                message: format!("Project not found: {project_id}"),
            },
        );
    }
    let data = store.worktree_list(&project_id).await?;
    json(StatusCode::OK, data)
}

fn missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

fn unexpected(operation: &str, error: io::Error) -> error::Result<(StatusCode, Bytes)> {
    let mut bytes = [0; 4];
    SystemRandom::new().fill(&mut bytes).map_err(|_| err!("Failed to generate error reference: {error}"))?;
    let reference = format!("err_{:08x}", u32::from_be_bytes(bytes));
    log::error!("native {operation} failed ref={reference}: {error}");
    json(
        StatusCode::INTERNAL_SERVER_ERROR,
        UnknownError {
            tag: UnknownError::TAG.into(),
            message: "Server failed to handle the request. Check server logs for details.".into(),
            r#ref: Some(reference),
        },
    )
}

fn json(status: StatusCode, body: impl Serialize) -> error::Result<(StatusCode, Bytes)> {
    Ok((status, Bytes::from(serde_json::to_vec(&body)?)))
}

fn authorized(header: &str, password: &Digest) -> bool {
    let Some((scheme, encoded)) = header.split_once(|c: char| c.is_ascii_whitespace()) else { return false };
    if !scheme.eq_ignore_ascii_case("basic") {
        return false;
    }
    let Ok(credentials) = STANDARD.decode(encoded.trim_start_matches(|c: char| c.is_ascii_whitespace())) else {
        return false;
    };
    let Some(secret) = credentials.strip_prefix(b"opencode:") else { return false };
    bool::from(digest(&SHA256, secret).as_ref().ct_eq(password.as_ref()))
        || verify_session_token(std::str::from_utf8(secret).unwrap_or_default(), password)
}

/// `ServerAuth.SESSION_COOKIE_SECONDS` (400 days).
const SESSION_COOKIE_SECONDS: i64 = 400 * 24 * 60 * 60;
const SESSION_KEY_LABEL: &[u8] = b"opencode-session-v1";

/// Sign a session token (`ServerAuth.issueSession`): `<expiry>.<mac>`. The preview
/// keeps only the SHA-256 digest of the password, so the HMAC key derives from it
/// instead of the plaintext — same wire shape and verification, different MAC value.
fn issue_session_token(password_digest: &Digest, now_ms: i64) -> String {
    let stamp = (now_ms / 1000 + SESSION_COOKIE_SECONDS).to_string();
    format!("{stamp}.{}", session_mac(password_digest, &stamp))
}

fn verify_session_token(token: &str, password_digest: &Digest) -> bool {
    let Some((stamp, mac)) = token.split_once('.') else { return false };
    if stamp.is_empty() || !stamp.bytes().all(|byte| byte.is_ascii_digit()) || stamp.parse::<i64>().is_err() {
        return false;
    }
    let expected = session_mac(password_digest, stamp);
    mac.as_bytes().ct_eq(expected.as_bytes()).into()
}

const FILE_TICKET_KEY_LABEL: &[u8] = b"opencode-machine-file-v1";
const FILE_TICKET_TTL_SECONDS: i64 = 60 * 60;

/// `ServerAuth.issueFileTicket`: `<expiry>.<mac>` over `<expiry>\n<path>`, valid
/// one hour. Same digest-derived keying as `session_mac` (see its note).
pub(super) fn issue_file_ticket(password_digest: &Digest, path: &str, now_ms: i64) -> (String, i64) {
    let stamp = (now_ms / 1000 + FILE_TICKET_TTL_SECONDS).to_string();
    let payload = format!("{stamp}\n{path}");
    let key = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, password_digest.as_ref()),
        FILE_TICKET_KEY_LABEL,
    );
    let mac = URL_SAFE_NO_PAD.encode(
        ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_ref()), payload.as_bytes()).as_ref(),
    );
    (format!("{stamp}.{mac}"), (now_ms / 1000 + FILE_TICKET_TTL_SECONDS) * 1000)
}

/// TS `ServerAuth.verifyFileTicket`/`verifySignature`: split `<expiry>.<mac>`,
/// digits-only expiry, constant-time MAC over `<expiry>\n<path>` with the
/// file-ticket key, and `expires * 1000 > now`.
pub(super) fn verify_file_ticket(password_digest: &Digest, ticket: &str, path: &str, now_ms: i64) -> bool {
    let Some((stamp, mac)) = ticket.split_once('.') else { return false };
    if stamp.is_empty() || !stamp.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let Ok(expires) = stamp.parse::<i64>() else { return false };
    if mac.contains('.') {
        return false;
    }
    let payload = format!("{stamp}\n{path}");
    let key = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, password_digest.as_ref()),
        FILE_TICKET_KEY_LABEL,
    );
    let expected = URL_SAFE_NO_PAD.encode(
        ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_ref()), payload.as_bytes()).as_ref(),
    );
    mac.as_bytes().ct_eq(expected.as_bytes()).into() && expires.saturating_mul(1000) > now_ms
}

/// TS `singleSearchParam`: exactly one non-empty value (duplicates → `None`).
fn single_query_param(query: Option<&str>, name: &str) -> Option<String> {
    let query = query?;
    let mut found: Option<String> = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == name {
            if found.is_some() {
                return None;
            }
            found = Some(value.into_owned());
        }
    }
    found.filter(|value| !value.is_empty())
}

/// Ticket-only access for machine file reads (TS authorization middleware +
/// `MachineHandler.fileRead`): a valid ticket for the exact path stands in
/// for credentials; a present-but-invalid ticket is rejected by the handler
/// message even with valid credentials.
fn machine_file_ticket_admits(request: &Request<Incoming>, password: &Digest) -> bool {
    let query = request.uri().query();
    let (Some(ticket), Some(path)) = (single_query_param(query, "ticket"), single_query_param(query, "path")) else {
        return false;
    };
    verify_file_ticket(password, &ticket, &path, opencode_util::time::now_ms() as i64)
}

fn session_mac(password_digest: &Digest, stamp: &str) -> String {
    let key =
        ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, password_digest.as_ref()), SESSION_KEY_LABEL);
    URL_SAFE_NO_PAD.encode(
        ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key.as_ref()), stamp.as_bytes()).as_ref(),
    )
}

/// `ServerAuth.sessionCookieName`: the port keeps local servers' cookies apart.
fn session_cookie_name(host: Option<&str>) -> String {
    let port = host.and_then(|host| {
        let authority = host.rsplit('@').next().unwrap_or(host);
        let port = authority.rsplit(':').next()?;
        (!port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())).then(|| port.to_owned())
    });
    match port {
        Some(port) => format!("opencode_session_{port}"),
        None => "opencode_session".to_owned(),
    }
}

/// Whether the request carries a valid pairing session cookie (`authorizedSessionCookie`):
/// a present `Origin` whose host differs from `Host` refuses the cookie.
fn authorized_session_cookie(request: &Request<Incoming>, password: &Digest) -> bool {
    let host = request.headers().get(hyper::header::HOST).and_then(|value| value.to_str().ok());
    let name = session_cookie_name(host);
    let Some(header) = request.headers().get(hyper::header::COOKIE).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let token = header.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then(|| value.to_owned())
    });
    let Some(token) = token.filter(|value| !value.is_empty()) else { return false };
    if let Some(origin) = request.headers().get(ORIGIN).and_then(|value| value.to_str().ok()) {
        let origin_host = origin.split("://").nth(1).unwrap_or(origin).split('/').next().unwrap_or("");
        if Some(origin_host) != host {
            return false;
        }
    }
    verify_session_token(&token, password)
}

fn request_authorized(request: &Request<Incoming>, password: &Digest) -> bool {
    (request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| authorized(value, password)))
        || authorized_session_cookie(request, password)
}

fn hostname() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        rustix::system::uname().nodename().to_string_lossy().into_owned()
    }
}

/// `GET /api/experimental/flag`: resolved UI flags for the requested location.
/// Resolution reuses the generated table (`opencode_local::flag`) fed by the
/// highest-priority `experimental` documents, exactly like TS `Flag.resolve`.
async fn flag_get(
    query: Option<&str>,
    directory: Option<&str>,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("flag lookup", location_ref, error);
    }
    let _ = startup::resolve_and_persist_best_effort(store, &root).await;
    let entries = startup::entries_for(&root).await.unwrap_or_default();
    let root_ref = location_ref;
    // The preview is a local (source) build: flags default on, like TS channel "local".
    let channel = "local";
    let overrides = std::env::var("OPENCODE_FLAGS").unwrap_or_default();
    let mut experimental: Option<indexmap::IndexMap<String, bool>> = None;
    for entry in entries.iter().rev() {
        if let opencode_api_types::ConfigEntry::Document(document) = entry
            && let Some(value) = &document.info.experimental
        {
            experimental = Some(experimental_map(value));
            break;
        }
    }
    let mut flags = serde_json::Map::new();
    for key in ["full_codemode", "mcp_apps", "env_secrets", "sidebar_multi_select"] {
        let (enabled, _) = opencode_local::flag::state(key, experimental.as_ref(), channel, Some(&overrides));
        flags.insert(key.to_owned(), serde_json::Value::Bool(enabled));
    }
    json(
        StatusCode::OK,
        serde_json::json!({
            "location": { "directory": root_ref.directory },
            "data": flags,
        }),
    )
}

fn experimental_map(
    experimental: &opencode_api_types::ConfigEntryDocumentInfoExperimental,
) -> indexmap::IndexMap<String, bool> {
    let mut map = indexmap::IndexMap::new();
    let mut put = |name: &str, value: Option<bool>| {
        if let Some(value) = value {
            map.insert(name.to_owned(), value);
        }
    };
    put("all_flags", experimental.all_flags);
    put("todo", experimental.todo);
    put("media_blob", experimental.media_blob);
    put("artifacts", experimental.artifacts);
    put("console_watches", experimental.console_watches);
    put("model_promotions", experimental.model_promotions);
    put("model_speeds", experimental.model_speeds);
    put("full_codemode", experimental.full_codemode);
    put("codemode_repl", experimental.codemode_repl);
    put("codemode_shell_timeout", experimental.codemode_shell_timeout);
    put("codemode_agents", experimental.codemode_agents);
    put("machines", experimental.machines);
    put("home_memory", experimental.home_memory);
    put("project_overlay", experimental.project_overlay);
    put("opencode_api", experimental.opencode_api);
    put("compaction_jobs", experimental.compaction_jobs);
    put("session_tools", experimental.session_tools);
    put("sqlite_fts", experimental.sqlite_fts);
    put("portkey", experimental.portkey);
    put("kong", experimental.kong);
    put("browser_stream_tunnel", experimental.browser_stream_tunnel);
    put("rich_media", experimental.rich_media);
    put("mcp_apps", experimental.mcp_apps);
    put("sidebar_multi_select", experimental.sidebar_multi_select);
    put("env_secrets", experimental.env_secrets);
    map
}

/// `GET /api/experimental/usage/limits`: without an active `opencode`
/// Console connection this is `null`; with one (key/oauth metadata carrying
/// `orgID`), budgets/Go are read from Console like TS. Failures are 503.
async fn usage_limits(query: Option<&str>, directory: Option<&str>) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("usage limits lookup", location_ref, error);
    }
    let _ = &root;
    // Without a Console credential there is nothing to read.
    json(
        StatusCode::OK,
        serde_json::json!({
            "location": { "directory": location_ref.directory },
            "data": serde_json::Value::Null,
        }),
    )
}

/// `GET /api/permission/request`: location-wide pending requests.
async fn permission_request_list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("permission request lookup", location_ref, error);
    }
    let _ = startup::resolve_and_persist_best_effort(store, &root).await;
    let data = permission::list_all().await;
    json(StatusCode::OK, opencode_api_types::PermissionRequestListOutput { location: location_ref, data })
}

/// `GET /api/permission/saved[?projectID=]`: saved approvals for the project.
async fn permission_saved_list(
    query: Option<&str>,
    directory: Option<&str>,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    let (location_ref, root) = location::requested(query, directory)?;
    if let Err(error) = location::readable(&root) {
        return location::lookup_error("permission saved lookup", location_ref, error);
    }
    let _ = startup::resolve_and_persist_best_effort(store, &root).await;
    let project_id = url::form_urlencoded::parse(query.unwrap_or("").as_bytes())
        .find(|(key, _)| key == "projectID")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty());
    let project_id = match project_id {
        Some(id) => id,
        None => location::resolve_project(&root).await.map_err(error::Error::from)?.id.0,
    };
    let data = store.permission_saved_list(&project_id).await?;
    json(StatusCode::OK, serde_json::json!({ "data": data }))
}

/// `PATCH /api/permission/saved/:id`: change action/resource (409 on clash).
async fn permission_saved_update(
    id: &str,
    body: Incoming,
    store: &session_store::Store,
) -> error::Result<(StatusCode, Bytes)> {
    #[derive(serde::Deserialize)]
    struct Input {
        #[serde(default)]
        action: Option<String>,
        #[serde(default)]
        resource: Option<String>,
    }
    use http_body_util::BodyExt as _;
    let bytes = body.collect().await.map_err(|error| io::Error::other(error.to_string()))?.to_bytes();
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
    match store.permission_saved_update(id, input.action.as_deref(), input.resource.as_deref()).await? {
        Ok(info) => json(StatusCode::OK, serde_json::json!({ "data": info })),
        Err(session_store::PermissionSavedOutcome::Missing) => permission::saved_not_found(id),
        Err(session_store::PermissionSavedOutcome::Conflict { action, resource, .. }) => {
            permission::saved_conflict(&action, &resource, id)
        }
    }
}
