// SPDX-License-Identifier: MIT

mod client;
mod mock_shell;

use std::env;
use std::fs;
use std::io::{BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use kylver_core::Size;
use kylver_protocol::automation::{MAX_REPLY_BYTES, MAX_REQUEST_BYTES, read_frame, write_frame};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::{Value, json};
use smithay::backend::input::{ButtonState, KeyState, Keycode};
use smithay::reexports::wayland_server::Display;

use self::client::{AppConnection, DEMO_APP_ID, MappedClient};
use self::mock_shell::{
    GuardedChild, MockShellEnv, MockShellProcess, PrivateBus, spawn_retrying_busy,
};
use crate::ipc::IpcServer;
use crate::state::KylverState;

const TIMEOUT: Duration = Duration::from_secs(12);

struct BrokerLaunch<'a> {
    bin: &'a Path,
    runtime_dir: &'a Path,
    control: &'a Path,
    bus_addr: &'a str,
    socket: &'a Path,
}

struct StopCheck<'a> {
    win_ref: &'a str,
    trigger: &'a str,
    ticket: &'a str,
}

fn locate_binary(env_name: &str, bin_name: &str) -> PathBuf {
    if let Some(explicit) = env::var_os(env_name) {
        return PathBuf::from(explicit);
    }
    let exe = env::current_exe().expect("current_exe");
    for parent in exe.ancestors().skip(1).take(6) {
        let candidate = parent.join(bin_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    let workspace_target = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let fallback = workspace_target.join("debug").join(bin_name);
    if fallback.is_file() {
        return fallback;
    }
    panic!("could not locate {bin_name}; build it or set {env_name}");
}

fn install_exec(src: &Path, dst: &Path) {
    fs::copy(src, dst).expect("copy executable");
    fs::set_permissions(dst, fs::Permissions::from_mode(0o700)).expect("chmod executable");
}

struct CliClient {
    _process: GuardedChild,
    stream: BufReader<UnixStream>,
}

impl CliClient {
    fn connect(cli_bin: &Path, socket: &Path) -> Self {
        let (stream, peer) = UnixStream::pair().expect("stdio pair");
        stream
            .set_read_timeout(Some(TIMEOUT))
            .expect("read_timeout");
        stream
            .set_write_timeout(Some(TIMEOUT))
            .expect("write_timeout");
        let cmd = Command::new(cli_bin)
            .args(["drive", "--stdio", "--socket"])
            .arg(socket)
            .stdin(OwnedFd::from(peer.try_clone().expect("dup stdin")))
            .stdout(OwnedFd::from(peer))
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn kylverctl");
        Self {
            _process: GuardedChild(cmd),
            stream: BufReader::new(stream),
        }
    }

    fn send(&mut self, req: &Value) {
        write_frame(self.stream.get_mut(), req, MAX_REQUEST_BYTES).expect("send frame");
    }

    fn try_recv(&mut self, id: &Value) -> Option<Value> {
        let timeout = Timespec::try_from(Duration::from_millis(5)).expect("timespec");
        if self.stream.buffer().is_empty()
            && poll(
                &mut [PollFd::new(self.stream.get_ref(), PollFlags::IN)],
                Some(&timeout),
            )
            .expect("poll cli")
                == 0
        {
            return None;
        }
        let reply: Value = read_frame(&mut self.stream, MAX_REPLY_BYTES)
            .expect("read frame")
            .expect("reply eof");
        assert_eq!(reply["id"], *id, "mismatched reply id in {reply}");
        Some(reply)
    }
}

struct E2eCluster {
    dir: tempfile::TempDir,
    _bus: PrivateBus,
    shell: MockShellProcess,
    _broker: GuardedChild,
    cli_bin: PathBuf,
    broker_socket: PathBuf,
    display: Display<KylverState>,
    state: KylverState,
    server: IpcServer,
    app: AppConnection,
    window: MappedClient,
}

impl E2eCluster {
    fn start(name: &str, shell_cfg: MockShellEnv, headless_mode: bool) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("kylver-e2e.")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("runtime tempdir");
        let broker_bin = dir.path().join("kylver-broker");
        let cli_bin = dir.path().join("kylverctl");
        let shell_bin = dir.path().join("kylver-shell");
        install_exec(
            &locate_binary("KYLVER_BROKER_BIN", "kylver-broker"),
            &broker_bin,
        );
        install_exec(&locate_binary("KYLVERCTL_BIN", "kylverctl"), &cli_bin);
        install_exec(&env::current_exe().expect("test exe"), &shell_bin);
        symlink(
            env::current_exe().expect("test exe"),
            dir.path().join("kylver"),
        )
        .expect("symlink kylver");

        let bus = PrivateBus::start(dir.path());
        let shell = MockShellProcess::start(&shell_bin, &bus.address, shell_cfg, TIMEOUT);
        let control = dir.path().join("control");
        let (mut display, mut state, server) =
            init_compositor(name, &control, &broker_bin, headless_mode);
        let broker_socket = dir.path().join("kylver-broker.sock");
        let broker = start_broker(BrokerLaunch {
            bin: &broker_bin,
            runtime_dir: dir.path(),
            control: &control,
            bus_addr: &bus.address,
            socket: &broker_socket,
        });
        let mut app = AppConnection::connect(&display);
        let window = app.map_window((&mut display, &mut state), DEMO_APP_ID, (640, 480));
        settle_state(&mut state);
        Self {
            dir,
            _bus: bus,
            shell,
            _broker: broker,
            cli_bin,
            broker_socket,
            display,
            state,
            server,
            app,
            window,
        }
    }

    fn connect_cli(&self) -> CliClient {
        CliClient::connect(&self.cli_bin, &self.broker_socket)
    }

    fn pump(&mut self, present_badge: bool) {
        self.app.pump(&mut self.display, &mut self.state);
        self.server.poll(&mut self.state);
        if present_badge && let Some(epoch) = self.state.broker_badge_epoch() {
            self.state.record_broker_badge_frames(|_| Some(epoch));
            self.server.poll(&mut self.state);
        }
        self.state.process_headless_captures();
        self.server.poll(&mut self.state);
    }

    fn exchange(&mut self, cli: &mut CliClient, req: Value, present_badge: bool) -> Value {
        let id = req["id"].clone();
        cli.send(&req);
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.pump(present_badge);
            if let Some(reply) = cli.try_recv(&id) {
                return reply;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {req}");
        }
    }

    fn trigger_stop(&mut self, trigger: &str) {
        match trigger {
            "super_escape" => {
                assert!(!self.server.intercept_broker_key(
                    &self.state,
                    Keycode::new(125 + 8),
                    KeyState::Pressed,
                    || "kbd0".to_owned(),
                ));
                assert!(self.server.intercept_broker_key(
                    &self.state,
                    Keycode::new(1 + 8),
                    KeyState::Pressed,
                    || "kbd0".to_owned(),
                ));
            }
            "badge_click" => {
                let output = self.state.primary_output().expect("primary output").id;
                let rect = self.state.broker_badge_rect(output, [1280.0, 720.0]);
                self.state.pointer_location = (
                    f64::from(rect.x + rect.width * 0.5),
                    f64::from(rect.y + rect.height * 0.5),
                )
                    .into();
                assert!(self.server.intercept_broker_primary(
                    &self.state,
                    ButtonState::Pressed,
                    || "ptr0".to_owned(),
                ));
            }
            other => unreachable!("unknown stop trigger: {other}"),
        }
        self.server.flush_broker_releases(&mut self.state);
        self.server.poll(&mut self.state);
    }
}

fn settle_state(state: &mut KylverState) {
    let now = state.last_tick;
    for frame in 1..=60 {
        state.tick_animations_at(now + Duration::from_millis(16 * frame));
    }
}

fn init_compositor(
    name: &str,
    control: &Path,
    broker_bin: &Path,
    headless_mode: bool,
) -> (Display<KylverState>, KylverState, IpcServer) {
    let display: Display<KylverState> = Display::new().expect("wayland display");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        headless_mode,
        Some(&layouts_dir),
        None,
        None,
    )
    .expect("compositor state");
    let server = IpcServer::bind_with_broker(control.to_path_buf(), Some(broker_bin))
        .expect("bind ipc server");
    (display, state, server)
}

fn start_broker(spec: BrokerLaunch<'_>) -> GuardedChild {
    let mut cmd = Command::new(spec.bin);
    cmd.env("XDG_RUNTIME_DIR", spec.runtime_dir)
        .env("KYLVER_SOCKET", spec.control)
        .env("DBUS_SESSION_BUS_ADDRESS", spec.bus_addr)
        .stderr(Stdio::null());
    let deadline = Instant::now() + TIMEOUT;
    let mut child = spawn_retrying_busy(&mut cmd, deadline);
    while !spec.socket.exists() {
        assert!(
            child.try_wait().expect("broker status").is_none(),
            "broker exited early"
        );
        assert!(Instant::now() < deadline, "broker startup timeout");
        thread::sleep(Duration::from_millis(5));
    }
    GuardedChild(child)
}

fn assert_zero_grant_hello(hello: &Value) {
    assert_eq!(hello["ok"], true, "{hello}");
    assert_eq!(hello["granted"], json!([]));
    assert_eq!(hello["delivery_modes"], json!([]));
}

fn assert_snapshot_denied(cluster: &mut E2eCluster, cli: &mut CliClient, id: u32) {
    let snap = cluster.exchange(cli, json!({"id":id,"op":"desktop.snapshot"}), false);
    assert_eq!(snap["ok"], false, "expected refusal, got {snap}");
    let code = snap["error"]["code"].as_str().unwrap_or_default();
    assert!(
        matches!(code, "denied" | "revoked"),
        "expected denied/revoked, got {snap}"
    );
}

#[test]
#[ignore = "internal helper invoked as copied kylver-shell binary by live E2E tests"]
fn mock_shell_entry() {
    mock_shell::run_mock_shell_from_env();
}

#[test]
#[ignore = "requires built kylver-broker, kylverctl, and dbus-daemon"]
fn live_e2e_empty_request_grants_nothing_without_prompt() {
    let mut cluster = E2eCluster::start(
        "live-e2e-empty",
        MockShellEnv {
            allow: true,
            ticket: "unused",
        },
        false,
    );
    let mut cli = cluster.connect_cli();
    let hello = cluster.exchange(
        &mut cli,
        json!({"id":1,"op":"hello","version":1,"request":[]}),
        false,
    );
    assert_zero_grant_hello(&hello);
    assert_eq!(cluster.shell.count_event("requested"), 0);
}

#[test]
#[ignore = "requires built kylver-broker, kylverctl, and dbus-daemon"]
fn live_e2e_consent_denied_fails_closed() {
    let mut cluster = E2eCluster::start(
        "live-e2e-denied",
        MockShellEnv {
            allow: false,
            ticket: "",
        },
        false,
    );
    let mut cli = cluster.connect_cli();
    let hello = cluster.exchange(
        &mut cli,
        json!({"id":1,"op":"hello","version":1,"request":["inspect"]}),
        false,
    );
    assert_zero_grant_hello(&hello);
    cluster
        .shell
        .wait_for(|v| v["event"] == "requested", TIMEOUT);
    assert_eq!(cluster.shell.count_event("requested"), 1);
    assert_snapshot_denied(&mut cluster, &mut cli, 2);
}

#[test]
#[ignore = "requires built kylver-broker, kylverctl, and dbus-daemon"]
fn live_e2e_missing_badge_epoch_revokes_ticket_and_fails_closed() {
    let mut cluster = E2eCluster::start(
        "live-e2e-no-badge",
        MockShellEnv {
            allow: true,
            ticket: "t-no-badge",
        },
        true,
    );
    assert!(cluster.state.broker_badge_epoch().is_none());
    let mut cli = cluster.connect_cli();
    let hello = cluster.exchange(
        &mut cli,
        json!({"id":1,"op":"hello","version":1,"request":["inspect"]}),
        false,
    );
    assert_zero_grant_hello(&hello);
    assert!(cluster.state.broker_badge_epoch().is_none());
    assert!(!cluster.state.broker_activity);
    cluster.shell.wait_revoked("t-no-badge", TIMEOUT);
    assert_snapshot_denied(&mut cluster, &mut cli, 2);
}

fn check_manage_and_overview(cluster: &mut E2eCluster, cli: &mut CliClient, win_ref: &str) {
    let floated = cluster.exchange(
        cli,
        json!({"id":3,"op":"window.manage","request_id":"float-1","window":win_ref,"action":"toggle_float"}),
        true,
    );
    assert_eq!(floated["ok"], true, "{floated}");
    assert_eq!(floated["floating"], true, "{floated}");
    assert!(
        cluster
            .state
            .core
            .window(cluster.window.id)
            .expect("mapped window")
            .floating
    );

    let focused = cluster.exchange(
        cli,
        json!({"id":4,"op":"window.manage","request_id":"focus-1","window":win_ref,"action":"focus"}),
        true,
    );
    assert_eq!(focused["ok"], true, "{focused}");

    let opened = cluster.exchange(
        cli,
        json!({"id":5,"op":"desktop.manage","request_id":"ov-open","action":"overview.open"}),
        true,
    );
    assert_eq!(opened["ok"], true, "{opened}");
    assert_eq!(opened["overview_active"], true, "{opened}");
    assert!(cluster.state.core.is_overview_active());

    let filtered = cluster.exchange(
        cli,
        json!({"id":6,"op":"desktop.manage","request_id":"ov-filter","action":"overview.set_filter","filter":"live"}),
        true,
    );
    assert_eq!(filtered["ok"], true, "{filtered}");
    assert_eq!(filtered["overview_filter"], "live", "{filtered}");

    let closed = cluster.exchange(
        cli,
        json!({"id":7,"op":"desktop.manage","request_id":"ov-close","action":"overview.close"}),
        true,
    );
    assert_eq!(closed["ok"], true, "{closed}");
    assert_eq!(closed["overview_active"], false, "{closed}");
    assert!(!cluster.state.core.is_overview_active());

    let power = cluster.exchange(
        cli,
        json!({"id":8,"op":"desktop.manage","request_id":"power-1","action":"poweroff"}),
        true,
    );
    assert_eq!(power["ok"], false, "{power}");
    let power_code = power["error"]["code"].as_str().unwrap_or_default();
    assert!(
        matches!(power_code, "denied" | "invalid_argument" | "unsupported"),
        "unexpected poweroff error code: {power}"
    );
    assert_ne!(power.get("delivered"), Some(&json!(true)), "{power}");
}

fn verify_stop_releases_held_input(
    cluster: &mut E2eCluster,
    cli: &mut CliClient,
    case: StopCheck<'_>,
) {
    let shot = cluster.exchange(
        cli,
        json!({"id":9,"op":"ui.screenshot","window":case.win_ref,"delivery":"inline"}),
        true,
    );
    assert_eq!(
        shot["ok"], false,
        "headless capture must fail closed: {shot}"
    );
    assert_eq!(shot["error"]["code"], "blocked", "{shot}");
    assert!(shot.get("image").is_none(), "no pixels leaked: {shot}");

    cluster.app.app.keys.clear();
    cluster.app.app.pointer_buttons.clear();
    let hold = cluster.exchange(
        cli,
        json!({
            "id":10,
            "op":"input.perform",
            "request_id":"hold-1",
            "ref":case.win_ref,
            "events":[
                {"key":"a","mods":["ctrl"],"action":"down"},
                {"down":272}
            ]
        }),
        true,
    );
    assert_eq!(hold["ok"], true, "{hold}");
    assert_eq!(
        cluster.server.broker_for_test().held_counts_for_test(),
        (2, 1)
    );
    assert_client_input_state(cluster, 1, "press");

    cluster.trigger_stop(case.trigger);
    assert_eq!(
        cluster.server.broker_for_test().held_counts_for_test(),
        (0, 0)
    );
    assert!(!cluster.state.broker_activity);
    assert!(!cluster.server.broker_for_test().shows_badge_for_test());
    assert_client_input_state(cluster, 0, "release");

    assert_snapshot_denied(cluster, cli, 11);
    cluster.shell.wait_revoked(case.ticket, TIMEOUT);
}

fn assert_client_input_state(cluster: &mut E2eCluster, expected: u32, label: &str) {
    for _ in 0..4 {
        cluster.app.pump(&mut cluster.display, &mut cluster.state);
    }
    assert!(
        cluster.app.app.keys.iter().any(|&(_, s)| s == expected),
        "client did not receive key {label}: {:?}",
        cluster.app.app.keys
    );
    assert!(
        cluster
            .app
            .app
            .pointer_buttons
            .iter()
            .any(|&(b, s)| b == 0x110 && s == expected),
        "client did not receive pointer {label}: {:?}",
        cluster.app.app.pointer_buttons
    );
}

#[test]
#[ignore = "requires built kylver-broker, kylverctl, and dbus-daemon"]
fn live_e2e_approved_session_lifecycle_and_stop_revocation() {
    for (trigger, ticket) in [
        ("super_escape", "t-stop-escape"),
        ("badge_click", "t-stop-click"),
    ] {
        let mut cluster = E2eCluster::start(
            &format!("live-e2e-{trigger}"),
            MockShellEnv {
                allow: true,
                ticket,
            },
            false,
        );
        let mut cli = cluster.connect_cli();
        let caps = [
            "inspect",
            "window_manage",
            "desktop_manage",
            "foreground_input",
            "capture",
        ];
        let hello = cluster.exchange(
            &mut cli,
            json!({"id":1,"op":"hello","version":1,"request":caps}),
            true,
        );
        assert_eq!(hello["ok"], true, "{hello}");
        assert_eq!(hello["granted"], json!(caps));
        assert_eq!(hello["delivery_modes"], json!(["handle", "inline", "file"]));

        let snap = cluster.exchange(&mut cli, json!({"id":2,"op":"desktop.snapshot"}), true);
        assert_eq!(snap["ok"], true, "{snap}");
        assert!(snap["structural_revision"].is_u64());
        assert!(!snap["outputs"].as_array().expect("outputs").is_empty());
        let win_entry = snap["windows"]
            .as_array()
            .expect("windows")
            .iter()
            .find(|w| w["app_id"] == DEMO_APP_ID)
            .expect("mapped demo window");
        let win_ref = win_entry["ref"].as_str().expect("win ref").to_owned();

        check_manage_and_overview(&mut cluster, &mut cli, &win_ref);
        verify_stop_releases_held_input(
            &mut cluster,
            &mut cli,
            StopCheck {
                win_ref: &win_ref,
                trigger,
                ticket,
            },
        );
    }
}

#[test]
#[ignore = "requires built kylver-broker, kylverctl, bwrap, and python3"]
fn live_e2e_sandboxed_drive_and_nested_stdio_across_pid_namespace() {
    if !Path::new("/usr/bin/bwrap").is_file() || !Path::new("/usr/bin/python3").is_file() {
        return;
    }
    let cluster = E2eCluster::start(
        "live-e2e-sandbox",
        MockShellEnv {
            allow: false,
            ticket: "",
        },
        false,
    );
    let check = r#"
import json, os, socket
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(5)
    client.connect(os.environ['KYLVER_BROKER_SOCKET'])
    client.sendall((json.dumps({'id': 1, 'op': 'hello', 'version': 1}) + '\n').encode())
    hello = json.loads(client.makefile('rb').readline())
    assert hello['ok'] and hello['isolation'] == 'sandboxed', hello
    assert hello['granted'] == [] and hello['delivery_modes'] == [], hello
"#;
    let out = Command::new(&cluster.cli_bin)
        .env_clear()
        .env("XDG_RUNTIME_DIR", cluster.dir.path())
        .args(["drive", "--sandbox", "--", "/usr/bin/python3", "-c", check])
        .output()
        .expect("sandboxed drive");
    assert!(out.status.success(), "sandboxed drive failed: {out:?}");

    let (mut child_stdin, child) = spawn_nested_kylverctl(&cluster.cli_bin, &cluster.broker_socket);
    writeln!(child_stdin, "{}", json!({"id":1,"op":"hello","version":1})).expect("write hello");
    drop(child_stdin);
    let nested = child.wait_with_output().expect("nested output");
    assert!(nested.status.success(), "nested stdio failed: {nested:?}");
    let reply: Value = serde_json::from_slice(&nested.stdout).expect("nested json");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["granted"], json!([]));
}

fn spawn_nested_kylverctl(
    cli_bin: &Path,
    socket: &Path,
) -> (std::process::ChildStdin, std::process::Child) {
    let mut child = Command::new("/usr/bin/bwrap")
        .env_clear()
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--symlink",
            "usr/bin",
            "/bin",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--perms",
            "0700",
            "--dir",
            "/run/kylver",
            "--ro-bind",
        ])
        .arg(socket)
        .arg("/run/kylver/broker.sock")
        .arg("--ro-bind")
        .arg(cli_bin)
        .arg("/usr/bin/kylverctl")
        .args([
            "--setenv",
            "KYLVER_BROKER_SOCKET",
            "/run/kylver/broker.sock",
            "--",
            "/usr/bin/kylverctl",
            "drive",
            "--stdio",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn nested bwrap kylverctl");
    let stdin = child.stdin.take().expect("nested stdin");
    (stdin, child)
}
