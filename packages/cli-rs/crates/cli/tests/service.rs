//! Runs service and pairing commands with an isolated home, channel and fake server binary.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Command, Output};

use opencode_service::ts_command::write_script;

const SERVICE: &str = r#"
import { appendFile, rename, writeFile } from "node:fs/promises"
const [registration, log] = process.argv.slice(2)
const urls = (process.env.FAKE_URLS ?? "").split(",").filter(Boolean)
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  async fetch(request) {
    const path = new URL(request.url).pathname
    await appendFile(log, `${process.pid} ${request.method} ${path}\n`)
    if (path === "/api/info")
      return Response.json({ version: "fake", pid: process.pid, urls: [...urls, server.url.origin], paths: { tmp: "/tmp" } })
    if (path === "/api/experimental/persistent-pty/shutdown") return new Response(null, { status: 204 })
    if (path === "/api/pair") return Response.json({ code: "CODE7", expires_in: 300 })
    if (path === "/api/config") return Response.json([])
    return new Response(null, { status: 404 })
  },
})
process.on("SIGTERM", async () => {
  await appendFile(log, `${process.pid} SIGTERM\n`)
  process.exit(0)
})
await writeFile(registration + ".tmp", JSON.stringify({ id: crypto.randomUUID(), version: "fake", url: server.url.origin, pid: process.pid, password: "private" }))
await rename(registration + ".tmp", registration)
"#;

const TUNNEL_API: &str = r#"
const tunnelId = process.env.FAKE_TUNNEL_ID ?? "t1"
const hostname = process.env.FAKE_TUNNEL_HOSTNAME ?? "t1.tunnel.test"
const failCreate = process.env.FAKE_TUNNEL_FAIL_CREATE === "1"
const server = Bun.serve({
  port: 0,
  async fetch(request) {
    const url = new URL(request.url)
    if (url.pathname === "/api/tunnel" && request.method === "POST") {
      if (failCreate) return new Response(JSON.stringify({ _tag: "Error", message: "tunnel failed" }), { status: 400 })
      return Response.json({ tunnel: { id: tunnelId, hostname }, token: "tok123" })
    }
    const cert = url.pathname.match(/^\/api\/tunnel\/([^/]+)\/certificate$/)
    if (cert && request.method === "POST") return Response.json({ id: cert[1], state: { type: "issuing" } })
    if (cert && request.method === "GET")
      return Response.json({ id: cert[1], state: { type: "ready", certificate: "CERT", chain: "", expiry: "2099-01-01T00:00:00.000Z" } })
    if (url.pathname.endsWith("/connect")) {
      const upgraded = server.upgrade(request, { data: {} })
      if (upgraded) return
      return new Response("upgrade failed", { status: 400 })
    }
    return new Response("not found", { status: 404 })
  },
  websocket: {
    message(ws, message) {
      try {
        const value = JSON.parse(typeof message === "string" ? message : "")
        if (value.type === "attach")
          ws.send(JSON.stringify({ type: "attached", session: "sess1", routes: value.routes ?? [], heartbeat_ms: 15000, idle_timeout_ms: 45000 }))
      } catch {}
    },
  },
})
console.log(server.url.origin)
"#;

struct Sandbox {
    root: opencode_util::temp::TempDir,
    tunnel_api: std::sync::OnceLock<String>,
}

impl Sandbox {
    fn new() -> Option<Self> {
        if Command::new("bun").arg("--version").output().is_err() {
            assert!(
                std::env::var_os("OPENCODE_RS_REQUIRE_TS").is_none(),
                "OPENCODE_RS_REQUIRE_TS is set, but skipped: bun is not on PATH"
            );
            eprintln!("skipped: bun is not on PATH");
            return None;
        }
        let sandbox = Self { root: opencode_util::temp::tempdir().unwrap(), tunnel_api: std::sync::OnceLock::new() };
        for dir in ["home", "state/opencode", "config/opencode", "data", "cache", "work"] {
            std::fs::create_dir_all(sandbox.path(dir)).unwrap();
        }
        // Each sandbox binds its own free port: tests run in parallel and the
        // `local` channel default would collide.
        std::fs::write(sandbox.path("config/opencode/service-local.json"), format!("{{\"port\":{}}}\n", free_port()))
            .unwrap();
        std::fs::write(sandbox.path("service.ts"), SERVICE).unwrap();
        let script = format!(
            r#"#!/bin/sh
echo "$*" >> '{log}'
case "$*" in
  "serve --service") exec bun '{service}' '{registration}' '{log}' ;;
  *) exit 9 ;;
esac
"#,
            log = sandbox.path("log").display(),
            service = sandbox.path("service.ts").display(),
            registration = sandbox.path("state/opencode/service-local.json").display(),
        );
        write_script(&sandbox.path("opencode-ts"), &script);
        Some(sandbox)
    }

    fn path(&self, part: &str) -> PathBuf {
        self.root.path().join(part)
    }

    /// Starts the fake OpenTunnel API once and returns its base URL.
    fn tunnel_api(&self) -> &str {
        self.tunnel_api.get_or_init(|| {
            use std::io::{BufRead, BufReader};
            use std::process::Stdio;
            std::fs::write(self.path("tunnel.ts"), TUNNEL_API).unwrap();
            let mut child = Command::new("bun")
                .arg(self.path("tunnel.ts"))
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("fake tunnel api starts");
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            // Detach the child: it serves for the sandbox's lifetime and is
            // killed with the sandbox's processes on drop (its cmdline names
            // this sandbox's root).
            std::mem::forget(child);
            line.trim().to_owned()
        })
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-native"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("OPENCODE_CONFIG_DIR", self.path("config/opencode"))
            .env("OPENCODE_CHANNEL", "local")
            .env("OPENCODE_CLI_NAME", "opencode")
            .env("OPENCODE_TS_BIN", self.path("opencode-ts"))
            .env("OPENTUNNEL_API", self.tunnel_api())
            .current_dir(self.path("work"));
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap_or_else(|error| panic!("opencode-native {args:?}: {error}"))
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    fn registration(&self) -> Option<serde_json::Value> {
        let text = std::fs::read_to_string(self.path("state/opencode/service-local.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn config(&self) -> serde_json::Value {
        let text =
            std::fs::read_to_string(self.path("config/opencode/service-local.json")).unwrap_or_else(|_| "{}".into());
        serde_json::from_str(&text).unwrap()
    }

    // Waits for a second startup attempt a `service start` left to end. A start slower than the pool's spawn delay
    // starts one; it exits once the registered service answers, but one still starting when that service stops binds
    // the port and registers in its place.
    fn settle(&self) {
        let Some(registration) = self.registration() else { return };
        let registered = pid(&registration);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while self.serving().into_iter().any(|service| service != registered) {
            assert!(std::time::Instant::now() < deadline, "a second startup attempt is still running");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    // PIDs of this sandbox's `serve --service` processes: the environment of the TypeScript service names its home,
    // and only a `bun` process can be one (`/proc` exists on Linux; elsewhere none are seen).
    fn serving(&self) -> Vec<u64> {
        let home = format!("HOME={}", self.path("home").display());
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<u64>().ok()?;
                let comm = std::fs::read_to_string(entry.path().join("comm")).ok()?;
                (comm.trim_end() == "bun").then_some(pid)
            })
            .filter(|pid| {
                let environ = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
                environ.split(|byte| *byte == 0).any(|item| item == home.as_bytes())
            })
            .filter(|pid| {
                let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let args: Vec<&[u8]> = cmdline.split(|byte| *byte == 0).filter(|arg| !arg.is_empty()).collect();
                args.windows(2).any(|pair| pair[0] == b"serve" && pair[1] == b"--service")
            })
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let needle = self.root.path().as_os_str().as_encoded_bytes().to_vec();
        for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|pid| pid.parse::<i32>().ok()) else { continue };
            let named = std::fs::read(entry.path().join("cmdline"))
                .is_ok_and(|cmdline| cmdline.windows(needle.len()).any(|window| window == needle.as_slice()));
            if named && let Some(pid) = rustix::process::Pid::from_raw(pid) {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn pid(registration: &serde_json::Value) -> u64 {
    registration["pid"].as_u64().unwrap()
}

#[test]
fn start_status_stop_and_restart() {
    let Some(sandbox) = Sandbox::new() else { return };
    let status = sandbox.run(&["service", "status"], &[]);
    assert_eq!(text(&status.stdout), "stopped\n");

    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let first = sandbox.registration().unwrap();
    assert_eq!(text(&start.stdout), format!("{}\n", first["url"].as_str().unwrap()));
    // A second start reuses the running service (same pid).
    let again = sandbox.run(&["service", "start"], &[]);
    assert_eq!(again.stdout, start.stdout);
    assert_eq!(pid(&sandbox.registration().unwrap()), pid(&first));
    assert_eq!(text(&sandbox.run(&["service", "status"], &[]).stdout), text(&start.stdout));

    // Restart: SIGTERM, then a new service. No explicit terminal shutdown: the daemon stops with its owner.
    let restart = sandbox.run(&["service", "restart"], &[]);
    assert!(restart.status.success(), "{}", text(&restart.stderr));
    let second = sandbox.registration().unwrap();
    assert_ne!(pid(&second), pid(&first));
    assert_eq!(text(&restart.stdout), format!("{}\n", second["url"].as_str().unwrap()));

    let stop = sandbox.run(&["service", "stop"], &[]);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert_eq!(text(&stop.stdout), "");
    assert!(sandbox.registration().is_none());
    assert_eq!(text(&sandbox.run(&["service", "status"], &[]).stdout), "stopped\n");
}

#[test]
fn invalid_service_config_is_not_overwritten_while_status_and_stop_still_work() {
    let Some(sandbox) = Sandbox::new() else { return };
    let start = sandbox.run(&["service", "start"], &[]);
    assert!(start.status.success(), "{}", text(&start.stderr));
    let url = text(&start.stdout);
    let registration_before = std::fs::read_to_string(sandbox.path("state/opencode/service-local.json")).unwrap();

    let file = sandbox.path("config/opencode/service-local.json");
    let raw = "{\"hostname\":\"127.0.0.1\",\"port\":\"4096\",\"password\":\"keep-me\",\"env\":{\"KEEP\":\"1\"}}\n";
    std::fs::write(&file, raw).unwrap();

    for args in [
        &["service", "get"][..],
        &["service", "get", "password"][..],
        &["service", "set", "port", "4097"][..],
        &["service", "set", "remote", "true"][..],
        &["service", "unset", "port"][..],
        &["service", "start"][..],
        &["service", "restart"][..],
    ] {
        let output = sandbox.run(args, &[]);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let stderr = text(&output.stderr);
        assert!(
            stderr.contains(&format!("ServiceConfig.InvalidError: Invalid service config at {}", file.display())),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains(r#"["port"]"#), "{args:?}: {stderr}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw, "{args:?}");
        assert_eq!(
            std::fs::read_to_string(sandbox.path("state/opencode/service-local.json")).unwrap(),
            registration_before,
            "{args:?}"
        );
    }

    let status = sandbox.run(&["service", "status"], &[]);
    assert!(status.status.success(), "{}", text(&status.stderr));
    assert_eq!(text(&status.stdout), url);

    let stop = sandbox.run(&["service", "stop"], &[]);
    assert!(stop.status.success(), "{}", text(&stop.stderr));
    assert!(sandbox.registration().is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
}

#[test]
fn set_stops_the_service_without_ending_terminals() {
    let Some(sandbox) = Sandbox::new() else { return };
    assert!(sandbox.run(&["service", "start"], &[]).status.success());
    // `set disabled false` does not stop the service.
    assert!(sandbox.run(&["service", "set", "disabled", "false"], &[]).status.success());
    assert!(sandbox.registration().is_some());
    let set = sandbox.run(&["service", "set", "port", "5000"], &[]);
    assert!(set.status.success(), "{}", text(&set.stderr));
    assert!(sandbox.registration().is_none());
    let config = sandbox.config();
    assert_eq!(config["disabled"], serde_json::json!(false));
    assert_eq!(config["port"], serde_json::json!(5000));
    assert!(config["password"].as_str().is_some_and(|password| !password.is_empty()));
}

#[test]
fn set_remote_true_creates_the_tunnel_natively() {
    let Some(sandbox) = Sandbox::new() else { return };
    let set = sandbox.run(&["service", "set", "remote", "true"], &[]);
    assert!(set.status.success(), "{}", text(&set.stderr));
    // Rust-only: no TS delegation line in the fake binary's log.
    assert!(!sandbox.log().contains("service set remote true"));
    assert_eq!(text(&sandbox.run(&["service", "get", "remote"], &[]).stdout), "true\n");
    assert!(sandbox.config()["remote"]["route"].as_str().is_some_and(|route| !route.is_empty()));
    assert!(sandbox.path("data/opentunnel/default/tunnel.json").exists());
}

#[test]
fn pair_remote_enables_remote_access_and_waits_for_the_tunnel() {
    let Some(sandbox) = Sandbox::new() else { return };
    let pair = sandbox.run(&["pair", "--remote", "--yes"], &[]);
    assert!(pair.status.success(), "{}", text(&pair.stderr));
    let stdout = text(&pair.stdout);
    // `--yes` still shows the warning, then the tunnel link with its QR code.
    assert!(stdout.contains("This will expose your OpenCode server to the internet."), "{stdout}");
    assert!(stdout.contains("expire in"), "{stdout}");
    assert!(stdout.contains("/auth/connect/"), "{stdout}");
    assert!(stdout.contains("t1.tunnel.test"), "{stdout}");
    assert!(!stdout.contains("127.0.0.1"), "{stdout}");
    // Rust-only: the fake TS binary was never asked to enable remote access.
    assert!(!sandbox.log().contains("service set remote true"));
    let config = sandbox.config();
    assert_eq!(config["remoteAccepted"], serde_json::json!(true));
    assert!(config["remote"]["route"].as_str().is_some_and(|route| route.len() == 16));
    // Accepted once: a second pair does not ask, and remote access is already on.
    let again = sandbox.run(&["pair", "--remote"], &[]);
    assert!(again.status.success(), "{}", text(&again.stderr));
    assert!(!text(&again.stdout).contains("This will expose"));
}

#[test]
fn pair_prints_links_and_the_ssh_hint() {
    let Some(sandbox) = Sandbox::new() else { return };
    let pair = sandbox.run(&["pair"], &[]);
    assert!(pair.status.success(), "{}", text(&pair.stderr));
    let url = sandbox.registration().unwrap()["url"].as_str().unwrap().to_owned();
    let port = url.rsplit(':').next().unwrap();
    let stdout = text(&pair.stdout);
    assert!(stdout.contains("Open a link to connect. Links work once and expire in"), "{stdout}");
    assert!(stdout.contains(&format!("{url}/auth/connect/")), "{stdout}");
    assert!(
        text(&pair.stderr).contains(&format!("  ssh -L {port}:127.0.0.1:{port} <host>\n")),
        "{}",
        text(&pair.stderr)
    );
}

// Interop with the real TS CLI from source, in the same sandbox: a service TS started is seen, stopped, and
// restarted by Rust, and the other way round. The TS CLI runs under `env -i` with only the sandbox's variables,
// on a free port from its service config. Needs a TS checkout with `node_modules` (`OPENCODE_TS_ROOT`, else this
// repository); without one the test passes with a note.
#[test]
fn interop_with_a_typescript_service() {
    let root = std::env::var_os("OPENCODE_TS_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../..")));
    if !root.join("node_modules").is_dir() || !root.join("packages/cli/src/index.ts").is_file() {
        assert!(
            std::env::var_os("OPENCODE_RS_REQUIRE_TS").is_none(),
            "OPENCODE_RS_REQUIRE_TS is set, but skipped: no TypeScript checkout with node_modules; set OPENCODE_TS_ROOT"
        );
        eprintln!("skipped: no TypeScript checkout with node_modules; set OPENCODE_TS_ROOT");
        return;
    }
    let Some(sandbox) = Sandbox::new() else { return };
    let vars = [
        ("HOME", "home"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_CACHE_HOME", "cache"),
        ("OPENCODE_CONFIG_DIR", "config/opencode"),
    ]
    .map(|(name, dir)| format!("{name}='{}'", sandbox.path(dir).display()))
    .join(" ");
    let wrapper = sandbox.path("opencode-ts-source");
    write_script(
        &wrapper,
        &format!(
            "#!/bin/sh\ncd '{}/packages/cli' || exit 1\nexec env -i PATH=\"$PATH\" {vars} OPENCODE_DISABLE_MODELS_FETCH=1 OPENCODE_DISABLE_AUTOUPDATE=1 bun run --silent src/index.ts \"$@\"\n",
            root.display()
        ),
    );
    let port = free_port();
    std::fs::write(sandbox.path("config/opencode/service-local.json"), format!("{{\"port\":{port}}}\n")).unwrap();
    let ts = |args: &[&str]| {
        let output = Command::new(&wrapper).args(args).output().unwrap();
        assert!(output.status.success(), "ts {args:?}: {}", text(&output.stderr));
        text(&output.stdout)
    };
    let ts_bin = wrapper.to_str().unwrap();
    let rs = |args: &[&str]| {
        let output = sandbox.run(args, &[("OPENCODE_TS_BIN", ts_bin)]);
        assert!(output.status.success(), "rs {args:?}: {}", text(&output.stderr));
        text(&output.stdout)
    };
    let url = format!("http://127.0.0.1:{port}\n");

    assert_eq!(ts(&["service", "start"]), url);
    // The TypeScript start is the one that may have left a second attempt; now the service is the only one.
    sandbox.settle();
    let started = pid(&sandbox.registration().unwrap());
    assert_eq!(rs(&["service", "status"]), url);
    assert_eq!(rs(&["service", "stop"]), "");
    assert_eq!(ts(&["service", "status"]), "stopped\n");
    assert!(!std::path::Path::new(&format!("/proc/{started}")).exists());
    eprintln!("ts start, rs stop: pid {started} stopped");

    assert_eq!(rs(&["service", "start"]), url);
    let rust_started = pid(&sandbox.registration().unwrap());
    assert_eq!(ts(&["service", "status"]), url);
    assert_eq!(rs(&["service", "restart"]), url);
    let restarted = pid(&sandbox.registration().unwrap());
    assert_ne!(restarted, rust_started);
    assert_eq!(ts(&["service", "status"]), url);
    eprintln!("rs start: pid {rust_started}; rs restart: pid {restarted}; ts status: {}", url.trim());

    let moved = free_port();
    assert_eq!(rs(&["service", "set", "port", &moved.to_string()]), "");
    assert_eq!(ts(&["service", "status"]), "stopped\n");
    assert_eq!(ts(&["service", "get", "port"]), format!("{moved}\n"));
    assert_eq!(ts(&["service", "set", "hostname", "127.0.0.1"]), "");
    assert_eq!(rs(&["service", "get"]), ts(&["service", "get"]));
    assert_eq!(rs(&["service", "get", "password"]), ts(&["service", "get", "password"]));

    assert_eq!(rs(&["service", "start"]), format!("http://127.0.0.1:{moved}\n"));
    assert_eq!(ts(&["service", "stop"]), "");
    assert_eq!(rs(&["service", "status"]), "stopped\n");
    eprintln!("rs set port {moved}, ts get port, rs start there, ts stop: ok");
}

/// A free port on 127.0.0.1 for a service that binds it later, below the kernel's ephemeral range: a port of that range
/// goes to any port-0 listener or outgoing connection on the machine, and may be taken before the service starts.
/// Never one given before in this process.
fn free_port() -> u16 {
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    let range = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap_or_default();
    let below = range.split_whitespace().next().and_then(|first| first.parse().ok()).filter(|&first| first > 10_000);
    let below: u16 = below.unwrap_or(32_768);
    loop {
        let random = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0);
        let port = 10_000 + (random % u64::from(below - 10_000)) as u16;
        let mut given = GIVEN.lock().unwrap();
        if !given.contains(&port) && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            given.push(port);
            return port;
        }
    }
}
