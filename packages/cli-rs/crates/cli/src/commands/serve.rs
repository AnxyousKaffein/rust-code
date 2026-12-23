use std::io::ErrorKind;
use std::time::Duration;

use opencode_util::error;

use super::Context;
use crate::args::ServeArgs;

#[cfg(feature = "native-stdio-preview")]
mod preview;

#[cfg(feature = "native-stdio-preview")]
pub fn run(_context: &Context, args: &ServeArgs) -> error::Result<()> {
    if args.service && args.stdio {
        opencode_util::bail!("--service and --stdio cannot be combined");
    }
    if args.service {
        return service(args);
    }
    if args.stdio {
        // TS stdio mode: lease on stdin, JSON ready line on stdout. Hostname,
        // port and CORS are honored exactly like the foreground mode; without
        // a port the bind scans from 4096 (see `preview::serve_from`).
        let hostname = args.hostname.clone().unwrap_or_else(|| "127.0.0.1".into());
        let port = args.port.map(|port| u16::try_from(port).unwrap_or(0)).unwrap_or(0);
        return super::client::block_on(preview::serve(preview::Options {
            addr: (hostname, port),
            password_plain: None,
            cors: args.cors.clone(),
            lease_stdin: true,
            registration: None,
            tunnel: None,
            foreground: false,
        }))?;
    }
    // Foreground (`serve` with no mode flags): binds, prints the listening
    // line (and the generated password when none came from the environment),
    // and stays until SIGINT/SIGTERM — TS `ServerProcess.run` default mode.
    let hostname = args.hostname.clone().unwrap_or_else(|| "127.0.0.1".into());
    let port = args.port.map(|port| u16::try_from(port).unwrap_or(0)).unwrap_or(0);
    super::client::block_on(preview::serve(preview::Options {
        addr: (hostname, port),
        password_plain: None,
        cors: args.cors.clone(),
        lease_stdin: false,
        registration: None,
        tunnel: None,
        foreground: true,
    }))?
}

/// The managed service (`serve --service`): registers in the state directory, persists its
/// password, and stays until stopped. Mirrors the TypeScript server process: chdir to home,
/// incumbent check, address-in-use retry, registration on listen, signal-driven shutdown.
#[cfg(feature = "native-stdio-preview")]
fn service(args: &ServeArgs) -> error::Result<()> {
    let paths = opencode_local::paths::Paths::from_env()?;
    // A sandbox may deny $HOME; the service then keeps the cwd it was launched from.
    if let Err(error) = std::env::set_current_dir(&paths.home) {
        log::warn!("failed to change service directory to home: {error}");
    }
    let channels = opencode_local::channel::Channels::from_env();
    let files = opencode_local::registration::Files::new(&paths, &channels.channel);
    files.migrate(&channels.channel, crate::help::VERSION);
    let config = opencode_local::service_config::ServiceConfig::new(&paths, &channels.channel);
    let info = config.read()?;
    // The saved environment applies from here on (runtime variables), minus the state directory.
    if let Some(env) = opencode_local::service_config::process_env(info.env.as_ref()) {
        for (name, value) in env {
            // SAFETY: no other thread runs yet; handlers start their runtimes after this.
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var(name, value);
            }
        }
    }
    let hostname = args.hostname.clone().or_else(|| info.hostname.clone()).unwrap_or_else(|| "127.0.0.1".into());
    let port = args
        .port
        .map(|port| u16::try_from(port).unwrap_or(0))
        .or(info.port)
        .unwrap_or_else(|| opencode_local::channel::default_port(&channels.channel, cfg!(windows)));
    let url = service_url(&hostname, port);

    let transport: std::sync::Arc<dyn opencode_api::transport::Transport> =
        std::sync::Arc::new(opencode_api::transport::Reqwest::default());
    let incumbent = |transport: &std::sync::Arc<dyn opencode_api::transport::Transport>| {
        let file = files.file.clone();
        let url = url.clone();
        let transport = transport.clone();
        async move {
            let Some(mut registration) = opencode_local::registration::read(&file) else { return false };
            registration.url = url;
            let probed =
                opencode_service::probe::probe(transport.as_ref(), &registration, Duration::from_secs(2)).await;
            probed.service.is_some_and(|service| service.compatible && service.version.is_some())
        }
    };

    super::client::block_on(async {
        if incumbent(&transport).await {
            return Ok(());
        }
        let password = info.password.clone().unwrap_or_else(generate_password);
        if password.is_empty() {
            opencode_util::bail!("Missing server password");
        }
        let persist_password = info.password.is_none();
        let cors = if args.cors.is_empty() { info.cors.clone().unwrap_or_default() } else { args.cors.clone() };
        let addr = (hostname.clone(), port);
        let registration = preview::Registration {
            file: files.file.clone(),
            id: opencode_local::id::v4(),
            persist_password,
            config: Some(config.clone()),
        };
        let tunnel = info
            .remote
            .as_ref()
            .map(|remote| preview::TunnelSpec { route: remote.route.clone(), target: tunnel_target(&hostname, port) });
        match preview::serve(preview::Options {
            addr: addr.clone(),
            password_plain: Some(password),
            cors: cors.clone(),
            lease_stdin: false,
            registration: Some(registration),
            tunnel,
            foreground: false,
        })
        .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                if addr_in_use(&error) {
                    let retry = Retry {
                        transport: transport.clone(),
                        file: files.file.clone(),
                        url: url.clone(),
                        hostname: hostname.clone(),
                        port,
                        config: config.clone(),
                        cors: cors.clone(),
                        tunnel: info.remote.as_ref().map(|remote| preview::TunnelSpec {
                            route: remote.route.clone(),
                            target: tunnel_target(&hostname, port),
                        }),
                    };
                    bind_with_incumbent(retry).await
                } else {
                    Err(error)
                }
            }
        }
    })?
}

/// What the bind retry needs.
#[cfg(feature = "native-stdio-preview")]
struct Retry {
    transport: std::sync::Arc<dyn opencode_api::transport::Transport>,
    file: std::path::PathBuf,
    url: String,
    hostname: String,
    port: u16,
    config: opencode_local::service_config::ServiceConfig,
    cors: Vec<String>,
    tunnel: Option<preview::TunnelSpec>,
}

/// First bind failed with `AddrInUse`: re-check the incumbent, retry the bind, and fail with the
/// managed-service message once the deadline passes. Mirrors the TypeScript `launch` catch.
#[cfg(feature = "native-stdio-preview")]
async fn bind_with_incumbent(retry: Retry) -> error::Result<()> {
    let deadline = std::time::Instant::now() + bind_timeout();
    loop {
        if incumbent_found(&retry.transport, &retry.file, &retry.url).await {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        if std::time::Instant::now() >= deadline {
            break;
        }
        let info = retry.config.read()?;
        let password = info.password.clone().unwrap_or_else(generate_password);
        let registration = preview::Registration {
            file: retry.file.clone(),
            id: opencode_local::id::v4(),
            persist_password: info.password.is_none(),
            config: Some(retry.config.clone()),
        };
        match preview::serve(preview::Options {
            addr: (retry.hostname.clone(), retry.port),
            password_plain: Some(password),
            cors: retry.cors.clone(),
            lease_stdin: false,
            registration: Some(registration),
            tunnel: retry.tunnel.clone(),
            foreground: false,
        })
        .await
        {
            Ok(()) => return Ok(()),
            Err(error) => {
                if addr_in_use(&error) {
                    continue;
                }
                return Err(error);
            }
        }
    }
    let owner = port_owner::describe(retry.port, &retry.hostname);
    opencode_util::bail!(
        "Managed service port {} on {} is already in use by {}. Configure another port with `opencode service set port <port>` and start the service again.",
        retry.port,
        retry.hostname,
        owner.as_deref().unwrap_or("another process")
    )
}

#[cfg(feature = "native-stdio-preview")]
fn addr_in_use(error: &error::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::AddrInUse)
        || format!("{error:#}").contains("Address already in use")
}

#[cfg(feature = "native-stdio-preview")]
async fn incumbent_found(
    transport: &std::sync::Arc<dyn opencode_api::transport::Transport>,
    file: &std::path::Path,
    url: &str,
) -> bool {
    let Some(mut registration) = opencode_local::registration::read(file) else { return false };
    registration.url = url.to_owned();
    let probed = opencode_service::probe::probe(transport.as_ref(), &registration, Duration::from_secs(2)).await;
    probed.service.is_some_and(|service| service.compatible && service.version.is_some())
}

/// `OPENCODE_SERVICE_BIND_TIMEOUT_MS` under `OPENCODE_TEST_HOME`, else TS's 15 seconds.
#[cfg(feature = "native-stdio-preview")]
fn bind_timeout() -> Duration {
    if std::env::var_os("OPENCODE_TEST_HOME").is_some()
        && let Ok(ms) = std::env::var("OPENCODE_SERVICE_BIND_TIMEOUT_MS").map(|value| value.parse::<u64>())
        && let Ok(ms) = ms
        && ms > 0
    {
        return Duration::from_millis(ms);
    }
    Duration::from_secs(15)
}

#[cfg(feature = "native-stdio-preview")]
fn generate_password() -> String {
    use base64::Engine as _;
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0; 32];
    let _ = SystemRandom::new().fill(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The tunnel target: a wildcard bind is reached over loopback (as TS does).
#[cfg(feature = "native-stdio-preview")]
fn tunnel_target(hostname: &str, port: u16) -> String {
    if hostname == "0.0.0.0" || hostname == "::" {
        format!("127.0.0.1:{port}")
    } else if hostname.contains(':') {
        format!("[{hostname}]:{port}")
    } else {
        format!("{hostname}:{port}")
    }
}

#[cfg(feature = "native-stdio-preview")]
fn service_url(hostname: &str, port: u16) -> String {
    if hostname.contains(':') { format!("http://[{hostname}]:{port}") } else { format!("http://{hostname}:{port}") }
}

/// Names the process listening on a TCP port (best effort), as the TS `PortOwner.describe` does.
#[cfg(feature = "native-stdio-preview")]
mod port_owner {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    pub(super) fn describe(port: u16, hostname: &str) -> Option<String> {
        if cfg!(windows) {
            return None;
        }
        let output = run("lsof", &["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpn"], Duration::from_secs(1))?;
        let pid = listeners(&output).into_iter().find(|(_, address)| matches(address, hostname)).map(|(pid, _)| pid)?;
        let command = run("ps", &["-o", "command=", "-p", &pid], Duration::from_secs(1))
            .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        if command.is_empty() {
            return Some(format!("PID {pid}"));
        }
        Some(if command.chars().count() > 200 {
            format!("PID {pid} ({}\u{2026})", command.chars().take(199).collect::<String>())
        } else {
            format!("PID {pid} ({command})")
        })
    }

    fn run(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let started = std::time::Instant::now();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait_with_output());
        });
        match receiver.recv_timeout(timeout) {
            Ok(Ok(output)) if output.status.success() && started.elapsed() <= timeout => {
                Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
            }
            _ => None,
        }
    }

    fn listeners(output: &str) -> Vec<(String, String)> {
        let mut found = Vec::new();
        let mut pid: Option<String> = None;
        for line in output.lines() {
            if let Some(rest) = line.strip_prefix('p') {
                pid = rest.bytes().all(|b| b.is_ascii_digit()).then(|| rest.to_owned());
            }
            if let Some(rest) = line.strip_prefix('n')
                && let Some(current) = &pid
                && let Some(index) = rest.rfind(':')
            {
                let address = &rest[..index];
                let address = address.strip_prefix('[').and_then(|text| text.strip_suffix(']')).unwrap_or(address);
                found.push((current.clone(), address.to_owned()));
            }
        }
        found
    }

    fn matches(address: &str, hostname: &str) -> bool {
        let host = hostname.strip_prefix('[').and_then(|text| text.strip_suffix(']')).unwrap_or(hostname);
        if host != hostname && !host.contains(':') {
            return true;
        }
        if host.parse::<std::net::IpAddr>().is_err() || host == "0.0.0.0" || host == "::" {
            return true;
        }
        address == "*" || address == host
    }
}

#[cfg(not(feature = "native-stdio-preview"))]
pub fn run(_context: &Context, _args: &ServeArgs) -> error::Result<()> {
    // Rust-only: the preview server is the serve implementation. Building without
    // `native-stdio-preview` leaves no server to run, and this binary never falls
    // back to the TypeScript binary.
    crate::telemetry::flush();
    opencode_util::bail!("This build has no native server (rebuild with the `native-stdio-preview` feature)")
}
