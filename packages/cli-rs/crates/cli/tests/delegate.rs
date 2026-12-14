//! The fake delegated CLI records arguments, stdio and exit status without installing or removing anything.
#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use opencode_service::ts_command::write_script;

const FAKE: &str = r#"#!/bin/sh
printf '%s\n' "$@" > "$DELEGATE_DIR/args"
echo "$$" > "$DELEGATE_DIR/pid"
echo "print-logs=$OPENCODE_PRINT_LOGS token=$OSC7577_TOKEN" > "$DELEGATE_DIR/env"
cat
echo "to stderr" >&2
exit "${DELEGATE_EXIT:-0}"
"#;

struct Fake {
    dir: opencode_util::temp::TempDir,
}

impl Fake {
    fn new() -> Self {
        let dir = opencode_util::temp::tempdir().unwrap();
        let bin = dir.path().join("opencode");
        write_script(&bin, FAKE);
        Self { dir }
    }

    fn run(&self, args: &[&str], stdin: &str, exit: u8) -> (Output, u32) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_opencode-native"))
            .args(args)
            .env("OPENCODE_TS_BIN", self.dir.path().join("opencode"))
            .env("XDG_DATA_HOME", self.dir.path())
            .env("DELEGATE_DIR", self.dir.path())
            .env("DELEGATE_EXIT", exit.to_string())
            .env_remove("OPENCODE_PRINT_LOGS")
            .env("OSC7577_TOKEN", "dummy-token-replace-me")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        (child.wait_with_output().unwrap(), pid)
    }
}

#[test]
fn service_set_remote_never_delegates_to_typescript() {
    // Rust-only: `service set remote true` creates the tunnel natively and never
    // starts the TS binary named by OPENCODE_TS_BIN (the fake records nothing).
    let fake = Fake::new();
    let (output, _) = fake.run(&["service", "set", "remote", "true"], "", 0);
    assert!(!Path::new(&fake.dir.path().join("args")).exists(), "the TS binary ran: {output:?}");
}

#[test]
fn service_set_remote_keeps_the_process_exit_code() {
    // Without an OpenTunnel API the native ensure fails with exit 1 and the fake
    // is never started; no child stdio is involved any more.
    let fake = Fake::new();
    let (output, _) = fake.run(&["--print-logs", "service", "set", "remote", "true"], "", 7);
    assert_eq!(output.status.code(), Some(1));
    assert!(!Path::new(&fake.dir.path().join("args")).exists());
}

#[test]
fn adding_a_tui_package_says_how_opencode_native_loads_it() {
    // A TUI-only package pre-installed in the npm cache: `plugin add` records it in
    // cli.json natively and reports whether this build loads it.
    let dir = opencode_util::temp::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let config = dir.path().join("config");
    let pkg = cache.join("npm/opencode-pulse-ticker@0.2.1/100/node_modules/opencode-pulse-ticker");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{ "name": "opencode-pulse-ticker", "version": "0.2.1", "exports": { "./tui": "./tui.js" } }"#,
    )
    .unwrap();
    std::fs::write(pkg.join("tui.js"), "export default {}\n").unwrap();
    let root = cache.join("npm/opencode-pulse-ticker@0.2.1/100");
    std::fs::write(root.join("package.json"), r#"{ "dependencies": { "opencode-pulse-ticker": "0.2.1" } }"#).unwrap();
    std::fs::write(config.join("cli.json"), r#"{ "plugins": ["old-tui@1.0.0"] }"#).unwrap();

    let run = |js: Option<&str>| {
        std::fs::write(config.join("cli.json"), r#"{ "plugins": ["old-tui@1.0.0"] }"#).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_opencode-native"));
        command
            .args(["plugin", "add", "opencode-pulse-ticker@0.2.1"])
            .env("OPENCODE_CONFIG_DIR", &config)
            .env("XDG_CACHE_HOME", &cache)
            .env("XDG_DATA_HOME", dir.path())
            .env_remove("OPENCODE_PLUGIN_JS");
        if let Some(js) = js {
            command.env("OPENCODE_PLUGIN_JS", js);
        }
        command.output().unwrap()
    };
    let installed = "TUI plugin \"opencode-pulse-ticker@0.2.1\" installed";
    // A build without the `ts` feature never loads it, whatever the variable says (ts-feature).
    #[cfg(not(feature = "ts"))]
    for js in [None, Some("1"), Some("0")] {
        let output = run(js);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stdout.lines();
        assert!(output.status.success() && lines.next().is_some_and(|line| line.starts_with(installed)), "{stdout}");
        let warning = lines.next().unwrap_or_default();
        assert!(
            warning.starts_with(
                "opencode-native will not load TUI plugin \"opencode-pulse-ticker@0.2.1\": this build has no \
                 TypeScript plugin support"
            ),
            "{stdout}"
        );
        assert_eq!(lines.next(), None);
    }
    #[cfg(feature = "ts")]
    for off in ["0", "false", "off"] {
        let output = run(Some(off));
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stdout.lines();
        assert!(lines.next().is_some_and(|line| line.starts_with(installed)));
        let warning = lines.next().unwrap_or_default();
        assert!(
            warning.starts_with(
                "opencode-native loads TUI plugin \"opencode-pulse-ticker@0.2.1\" on its JS host, which \
                 OPENCODE_PLUGIN_JS turns off: unset it"
            ),
            "{stdout}"
        );
        assert_eq!(lines.next(), None);
    }
    #[cfg(feature = "ts")]
    for on in [None, Some("1")] {
        let output = run(on);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.lines().count() == 1 && stdout.starts_with(installed), "{stdout}");
    }
}

#[test]
fn usage_errors_and_bare_plugin_never_start_the_binary() {
    let fake = Fake::new();
    let (output, _) = fake.run(&["upgrade", "--method", "apt"], "", 0);
    assert_eq!(output.status.code(), Some(1));
    let (output, _) = fake.run(&["plugin"], "", 0);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Manage plugins"));
    assert!(!Path::new(&fake.dir.path().join("args")).exists());
}

// Expected (D01-upgrade): `upgrade` runs no `opencode`, beside it, on `PATH` or in `OPENCODE_TS_BIN`, and exits 1
// here: it refuses `--method`, and this source build says to rebuild it. Its flags keep their errors.
#[test]
fn upgrade_runs_no_opencode() {
    let separate = Fake::new();
    let install = Install::new();
    let client = install.path().join("opencode-native");
    // A hard link, as the client finds what is beside its own real path; a copy where the link cannot be made.
    std::fs::hard_link(env!("CARGO_BIN_EXE_opencode-native"), &client)
        .or_else(|_| std::fs::copy(env!("CARGO_BIN_EXE_opencode-native"), &client).map(drop))
        .unwrap();
    // It records into `bundled`, the separate install into `args`, both in `DELEGATE_DIR`.
    write_script(&install.path().join("opencode"), &FAKE.replace("/args", "/bundled"));
    let run = |client: &Path, args: &[&str], ts_bin: bool, path: bool| {
        let mut command = Command::new(client);
        command
            .args(args)
            .env("XDG_DATA_HOME", separate.dir.path())
            .env("DELEGATE_DIR", install.path())
            .env("PATH", if path { std::env::join_paths([separate.dir.path()]).unwrap() } else { "".into() })
            .env_remove("OPENCODE_TS_BIN");
        if ts_bin {
            command.env("OPENCODE_TS_BIN", separate.dir.path().join("opencode"));
        }
        let output = command.output().unwrap();
        let ran = ["bundled", "args"].map(|name| install.path().join(name).exists());
        assert_eq!(ran, [false, false], "an opencode ran for {args:?}");
        output
    };
    let method = "Error: opencode-native updates from its own releases and takes no --method; `opencode upgrade \
                  --method` updates a separate TypeScript install\n";
    let source = "Error: This opencode-native is a development build (local); rebuild it to update it\n";
    let rows: [(&Path, &[&str], bool, bool, &str); 4] = [
        // Bundled, with a separate install in both lookups too.
        (&client, &["upgrade", "v1.2.3", "-m", "npm"], true, true, method),
        (&client, &["update", "--method=brew"], true, true, method),
        // `PATH` alone and `OPENCODE_TS_BIN` alone, with nothing beside the binary.
        (Path::new(env!("CARGO_BIN_EXE_opencode-native")), &["upgrade"], false, true, source),
        (Path::new(env!("CARGO_BIN_EXE_opencode-native")), &["upgrade"], true, false, source),
    ];
    for (client, args, ts_bin, path, expected) in rows {
        let output = run(client, args, ts_bin, path);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            expected,
            "{args:?}, OPENCODE_TS_BIN {ts_bin}, PATH {path}"
        );
        assert!(output.stdout.is_empty(), "{output:?}");
    }
    // A flag's error comes first, as in TS.
    let output = run(&client, &["upgrade", "--method", "apt"], true, true);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("apt") && !stderr.contains("opencode-native is"), "{stderr}");
}

/// A new directory in cargo's target directory, on the file system of the test binaries, so they hard-link there.
struct Install(std::path::PathBuf);

impl Install {
    fn new() -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("upgrade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn uninstall_runs_natively_without_a_typescript_binary() {
    let data = opencode_util::temp::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_opencode-native"))
        .args(["uninstall", "--dry-run"])
        .env("OPENCODE_TS_BIN", "/nonexistent/opencode")
        .env("XDG_DATA_HOME", data.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Uninstall OpenCode") && stdout.contains("Dry run"), "{stdout}");
}

// Ctrl+C reaches the whole foreground group and the CLI exits 130 after its
// teardown; the remote-access setup runs in this process now (no TS child to
// wait for), so an interrupt during `service set remote true` exits 130 too.
#[test]
fn an_interrupt_during_remote_setup_exits_130() {
    use std::os::unix::process::CommandExt;
    let dir = opencode_util::temp::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_opencode-native"))
        .args(["service", "set", "remote", "true"])
        .env("OPENCODE_TS_BIN", "/nonexistent/opencode")
        .env("OPENTUNNEL_API", "http://127.0.0.1:1")
        .env("HOME", dir.path())
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let group = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
    rustix::process::kill_process_group(group, rustix::process::Signal::INT).unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(130));
}
