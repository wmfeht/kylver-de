// SPDX-License-Identifier: MIT

use std::fs::{Permissions, set_permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use kylver_protocol::automation::{Limits, MAX_REPLY_BYTES, MAX_REQUEST_BYTES};
use serde_json::{Value, json};

fn command(path: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kylverctl"));
    command
        .env("KYLVER_BROKER_SOCKET", path)
        .env("KYLVER_SOCKET", "/unreachable");
    command
}

fn broker(
    handler: impl FnOnce(&mut BufReader<UnixStream>) + Send + 'static,
) -> (tempfile::TempDir, std::thread::JoinHandle<()>) {
    let dir = tempfile::tempdir().expect("socket directory");
    set_permissions(dir.path(), Permissions::from_mode(0o700)).expect("runtime mode");
    let path = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&path).expect("bind");
    set_permissions(&path, Permissions::from_mode(0o600)).expect("socket mode");
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        handler(&mut BufReader::new(stream));
    });
    (dir, handle)
}

fn line(input: &mut impl BufRead) -> Value {
    let mut buf = String::new();
    input.read_line(&mut buf).expect("frame");
    serde_json::from_str(&buf).expect("JSON")
}

fn hello() -> Value {
    json!({"id":1,"ok":true,"version":1,"session":"s1","limits": Limits::default(),"environment":"live","timing":"realtime","isolation":"local-unconfined","max_outcome_strength":"accepted","granted":[],"expires_in_s":120,"delivery_modes":[]})
}

fn reply(socket: &mut BufReader<UnixStream>, reply: Value) {
    writeln!(socket.get_mut(), "{reply}").expect("reply");
}

fn run_stdio(socket: &Path, input: &[u8]) -> std::process::Output {
    let mut child = command(socket)
        .args(["drive", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input)
        .expect("send");
    child.wait_with_output().expect("wait")
}

fn closed(socket: &mut BufReader<UnixStream>) {
    assert_eq!(socket.read(&mut [0; 1]).expect("EOF"), 0);
}

#[test]
fn flushes_each_reply_preserves_refusal_and_discards_trailing_partial_line() {
    let (dir, server) = broker(|socket| {
        assert_eq!(
            line(socket),
            json!({"id":1,"op":"hello","version":1,"dry_run":true,"journal":true})
        );
        reply(socket, hello());
        let action = line(socket);
        assert_eq!(action["dry_run"], true);
        reply(socket, json!({"id":2,"ok":false,"error":{"code":"denied"}}));
        closed(socket);
    });
    let mut child = command(&dir.path().join("broker.sock"))
        .args(["drive", "--stdio", "--dry-run", "--journal"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start");
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    writeln!(input, "malformed").expect("invalid");
    assert_eq!(line(&mut output)["error"]["code"], "malformed_frame");
    writeln!(
        input,
        "{}",
        json!({"id":1,"op":"hello","version":1,"dry_run":false})
    )
    .expect("hello");
    assert_eq!(line(&mut output), hello());
    writeln!(
        input,
        "{}",
        json!({"id":2,"op":"ui.act","request_id":"go","ref":"b1","action":"click","dry_run":false})
    )
    .expect("action");
    assert_eq!(line(&mut output)["error"]["code"], "denied");
    write!(input, "{}", json!({"id":3,"op":"ui.act"})).expect("partial");
    drop(input);
    assert!(child.wait().expect("wait").success());
    server.join().expect("server");
}

#[test]
fn rejects_incompatible_versions_and_overflow_before_delivery() {
    for (frame, code) in [
        (vec![b' '; MAX_REQUEST_BYTES + 1], "frame_too_large"),
        (
            b"{\"id\":1,\"op\":\"hello\",\"version\":2}\n".to_vec(),
            "unsupported_version",
        ),
    ] {
        let (dir, server) = broker(closed);
        let out = run_stdio(&dir.path().join("broker.sock"), &frame);
        assert!(!out.status.success());
        assert_eq!(line(&mut &out.stdout[..])["error"]["code"], code);
        server.join().expect("server");
    }
}

#[test]
fn ephemeral_verb_uses_explicit_socket_and_no_ambient_compositor() {
    let (dir, server) = broker(|socket| {
        let request = line(socket);
        assert_eq!(request["request"], json!(["audio.inspect"]));
        reply(socket, hello());
        assert_eq!(
            line(socket),
            json!({"id":2,"op":"ui.inspect","scope":"audio.default_output"})
        );
        reply(socket, json!({"id":2,"ok":true,"muted":true}));
    });
    let out = command(Path::new("/unreachable"))
        .args([
            "drive",
            "inspect",
            r#"{"scope":"audio.default_output"}"#,
            "--request",
            "audio.inspect",
            "--socket",
        ])
        .arg(dir.path().join("broker.sock"))
        .output()
        .expect("inspect");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(line(&mut &out.stdout[..])["muted"], true);
    server.join().expect("server");
}

#[test]
fn no_replay_or_reconnect_on_broker_loss() {
    let (dir, server) = broker(|socket| {
        let _ = line(socket);
        reply(socket, hello());
        let action = line(socket);
        assert_eq!(action["op"], "ui.act");
        assert_eq!(action["request_id"], "one-shot");
    });
    let out = command(&dir.path().join("broker.sock"))
        .args([
            "drive",
            "act",
            r#"{"action":"set_muted","ref":"d1","value":true}"#,
        ])
        .output()
        .expect("action");
    assert!(!out.status.success());
    let failure: Value = serde_json::from_slice(&out.stdout).expect("one reply");
    assert_eq!(
        (
            failure["error"]["code"].as_str(),
            failure["status"].as_str(),
            failure["id"].as_i64(),
            failure["request_id"].as_str(),
            failure.get("delivered").is_none(),
        ),
        (
            Some("unavailable"),
            Some("unknown"),
            Some(2),
            Some("one-shot"),
            true
        )
    );
    server.join().expect("server");
}

#[test]
fn stdio_broker_loss_reports_unknown_and_stops_before_queued_action() {
    let (dir, server) = broker(|socket| {
        let _ = line(socket);
        reply(socket, hello());
        assert_eq!(line(socket)["request_id"], "mute-1");
        socket
            .get_mut()
            .shutdown(std::net::Shutdown::Write)
            .expect("disconnect");
        closed(socket);
    });
    let out = run_stdio(
        &dir.path().join("broker.sock"),
        br#"{"id":1,"op":"hello","version":1}
{"id":7,"op":"ui.act","request_id":"mute-1","ref":"d1","action":"set_muted","value":true}
{"id":8,"op":"ui.act","request_id":"mute-2","ref":"d1","action":"set_muted","value":false}
"#,
    );
    assert!(!out.status.success());
    let mut frames = out.stdout.as_slice();
    assert_eq!(line(&mut frames), hello());
    let failure = line(&mut frames);
    assert_eq!(
        (
            failure["error"]["code"].as_str(),
            failure["status"].as_str(),
            failure["id"].as_i64(),
            failure["request_id"].as_str(),
            frames.is_empty(),
        ),
        (
            Some("unavailable"),
            Some("unknown"),
            Some(7),
            Some("mute-1"),
            true
        )
    );
    server.join().expect("server");
}

#[test]
fn rejected_before_transmission_has_no_uncertain_outcome() {
    let (dir, server) = broker(|socket| {
        let _ = line(socket);
        let mut limited = hello();
        limited["limits"]["max_request_bytes"] = json!(24);
        reply(socket, limited);
        closed(socket);
    });
    let out = command(&dir.path().join("broker.sock"))
        .args([
            "drive",
            "act",
            r#"{"request_id":"m1","action":"set_muted","value":true}"#,
        ])
        .output()
        .expect("action");
    assert!(!out.status.success());
    let failure: Value = serde_json::from_slice(&out.stdout).expect("one reply");
    assert_eq!(
        (
            failure["error"]["code"].as_str(),
            failure["request_id"].as_str(),
            failure["delivered"].as_bool(),
            failure.get("status").is_none(),
        ),
        (Some("frame_too_large"), Some("m1"), Some(false), true)
    );
    server.join().expect("server");
}

#[test]
fn one_shot_rejects_an_unbound_mutation_before_delivery() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        reply(socket, hello());
        closed(socket);
    });
    let out = command(&dir.path().join("broker.sock"))
        .args(["drive", "act", r#"{"action":"set_muted","value":true}"#])
        .output()
        .expect("action");
    assert!(!out.status.success());
    let failure: Value = serde_json::from_slice(&out.stdout).expect("one reply");
    assert_eq!(
        (
            failure["error"]["code"].as_str(),
            failure["request_id"].as_str(),
            failure["delivered"].as_bool(),
            failure.get("status").is_none(),
        ),
        (
            Some("invalid_argument"),
            Some("one-shot"),
            Some(false),
            true
        )
    );
    server.join().expect("server");
}

#[test]
fn stdio_validates_the_negotiated_contract_and_recovers() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        reply(socket, hello());
        assert_eq!(
            line(socket),
            json!({"id":5,"op":"desktop.snapshot","require_strength":"accepted"})
        );
        reply(socket, json!({"id":5,"ok":true}));
        closed(socket);
    });
    let out = run_stdio(
        &dir.path().join("broker.sock"),
        br#"{"id":1,"op":"hello","version":1}
{"id":2,"op":"ui.act","action":"click","request_id":"missing-target"}
{"id":3,"op":"ui.find","within":{"surface":"bar"},"key":"private-key"}
{"id":4,"op":"desktop.snapshot","require_strength":"committed"}
{"id":{"secret":"canary"},"op":"ui.act","request_id":"canary\n"}
{"id":5,"op":"desktop.snapshot","require_strength":"accepted"}
"#,
    );
    assert!(out.status.success(), "{out:?}");
    let mut frames = out.stdout.as_slice();
    assert_eq!(line(&mut frames), hello());
    let action = line(&mut frames);
    assert_eq!(
        (
            action["error"]["code"].as_str(),
            action["request_id"].as_str(),
            action["delivered"].as_bool(),
            action.get("status").is_none()
        ),
        (
            Some("invalid_argument"),
            Some("missing-target"),
            Some(false),
            true
        )
    );
    for id in [3, 4] {
        let failure = line(&mut frames);
        assert_eq!(
            (
                failure["id"].as_i64(),
                failure["error"]["code"].as_str(),
                failure.to_string().contains("private-key")
            ),
            (Some(id), Some("unsupported"), false)
        );
    }
    let rejected = line(&mut frames);
    assert_eq!(
        (
            rejected["id"].is_null(),
            rejected["error"]["code"].as_str(),
            rejected.to_string().contains("canary")
        ),
        (true, Some("invalid_argument"), false)
    );
    assert_eq!(line(&mut frames), json!({"id":5,"ok":true}));
    assert!(frames.is_empty());
    server.join().expect("server");
}

#[test]
fn offline_session_accepts_fixture_selectors_and_rendered_strength() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        let mut welcome = hello();
        welcome["environment"] = json!("offline");
        welcome["isolation"] = json!("offline");
        welcome["timing"] = json!("virtual");
        welcome["max_outcome_strength"] = json!("rendered_offline");
        reply(socket, welcome);
        assert_eq!(
            line(socket),
            json!({"id":2,"op":"ui.find","within":{"surface":"bar"},"key":"button","require_strength":"rendered_offline"})
        );
        reply(socket, json!({"id":2,"ok":true,"ref":"b1"}));
        closed(socket);
    });
    let out = command(&dir.path().join("broker.sock"))
        .args([
            "drive",
            "find",
            r#"{"within":{"surface":"bar"},"key":"button","require_strength":"rendered_offline"}"#,
        ])
        .output()
        .expect("find");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(line(&mut &out.stdout[..])["ref"], "b1");
    server.join().expect("server");
}

#[test]
fn doctor_reports_scoped_coverage_and_omits_free_form_extras() {
    let (dir, server) = broker(|socket| {
        assert_eq!(
            line(socket),
            json!({"id":1,"op":"hello","version":1,"client_name":"kylverctl doctor --automation"})
        );
        reply(socket, hello());
        assert_eq!(line(socket), json!({"id":2,"op":"doctor.automation"}));
        let windows: Vec<_>=["complete","frame-only","ambiguous","unreachable"].into_iter().enumerate().map(|(i,coverage)|json!({
            "ref":format!("w{i}"),"app_id":"Chromium","provider":"atspi","coverage":coverage,"bounds_usable":i==0,"paths":["semantic"],"title":"canary"
        })).collect();
        reply(
            socket,
            json!({"id":2,"ok":true,"version":1,"isolation":"local-unconfined","granted":["inspect"],"expires_in_s":30,"atspi_bus":true,"atspi_registry":true,"delivery_modes":["handle"],"max_inline_png_bytes":49152,"private_exports":false,"foreground_input":false,"physical_abort":false,"windows":windows,"secret":"canary"}),
        );
    });
    let out = command(&dir.path().join("broker.sock"))
        .args(["doctor", "--automation", "--strict", "--json"])
        .output()
        .expect("doctor");
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).expect("report");
    let rendered = report.to_string();
    assert_eq!(
        (
            report["overall"].as_str(),
            report["checks"].as_array().expect("checks").len(),
            report["automation"]["compositor_ready"].as_bool(),
            report["automation"]["windows"][2]["coverage"].as_str(),
            rendered.contains("canary"),
            rendered.contains("--force-renderer-accessibility"),
        ),
        (Some("warn"), 6, Some(false), Some("ambiguous"), false, true,)
    );
    server.join().expect("server");
}

#[test]
fn doctor_distinguishes_stopped_service_from_invalid_permissions_and_protocol() {
    let (dir, server) = broker(|socket| {
        let _ = line(socket);
        let mut invalid = hello();
        invalid["version"] = json!(42);
        reply(socket, invalid);
    });
    let path = dir.path().join("broker.sock");
    let doctor = |path: &Path| {
        command(path)
            .args(["doctor", "--automation", "--json"])
            .output()
            .expect("doctor")
    };
    let missing = doctor(&dir.path().join("missing.sock"));
    assert!(missing.status.success());
    set_permissions(&path, Permissions::from_mode(0o666)).expect("public");
    assert!(!doctor(&path).status.success());
    set_permissions(&path, Permissions::from_mode(0o600)).expect("private");
    assert!(!doctor(&path).status.success());
    server.join().expect("server");
}

#[test]
fn closed_broker_terminates_even_while_stdin_is_idle() {
    let (dir, server) = broker(|socket| {
        let _ = line(socket);
        reply(socket, hello());
    });
    let mut child = command(&dir.path().join("broker.sock"))
        .args(["drive", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start");
    let mut input = child.stdin.take().expect("stdin");
    writeln!(input, "{}", json!({"id":1,"op":"hello","version":1})).expect("hello");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    assert_eq!(line(&mut output), hello());
    server.join().expect("server");
    for _ in 0..100 {
        if let Some(status) = child.try_wait().expect("status") {
            assert!(!status.success());
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    panic!("broker loss should close idle session");
}

#[test]
fn mismatched_reply_id_is_fatal() {
    let (dir, server) = broker(|socket| {
        let _ = line(socket);
        let mut mismatch = hello();
        mismatch["id"] = json!(10);
        reply(socket, mismatch);
        closed(socket);
    });
    let out = command(&dir.path().join("broker.sock"))
        .args(["drive", "snapshot"])
        .output()
        .expect("snapshot");
    assert!(!out.status.success());
    assert_eq!(
        line(&mut &out.stdout[..])["error"]["code"],
        "malformed_frame"
    );
    server.join().expect("server");
}

struct SandboxFixture {
    _wayland: UnixListener,
    _bus: UnixListener,
    _control: UnixListener,
    session: UnixListener,
}

fn setup_sandbox_fixture(runtime: &Path) -> SandboxFixture {
    use std::os::unix::fs::DirBuilderExt;
    let endpoint = runtime.join("kylver-agent/agent01234567890123456789");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&endpoint)
        .expect("session directory");
    let path = endpoint.join("broker.sock");
    let session = UnixListener::bind(&path).expect("reserved endpoint");
    set_permissions(&path, Permissions::from_mode(0o600)).expect("private socket");
    std::fs::write(runtime.join("canary"), "private").expect("home canary");
    SandboxFixture {
        _wayland: UnixListener::bind(runtime.join("wayland")).expect("wayland"),
        _bus: UnixListener::bind(runtime.join("bus")).expect("bus"),
        _control: UnixListener::bind(runtime.join("control")).expect("control"),
        session,
    }
}

const SANDBOX_PROBE_SCRIPT: &str = r#"
import os, socket, sys
for key in ['HOME','KYLVER_SOCKET','WAYLAND_DISPLAY','DBUS_SESSION_BUS_ADDRESS','XDG_RUNTIME_DIR','DISPLAY']:
    assert key not in os.environ, key
for file in ['canary','wayland','bus','control','broker.sock']:
    assert not os.path.exists(os.path.join(sys.argv[1],file)), file
for name in ('wayland', 'control', 'bus'):
    with socket.socket(socket.AF_UNIX) as denied:
        try:
            denied.connect(os.path.join(sys.argv[1], name))
        except (FileNotFoundError, PermissionError):
            pass
        else:
            raise AssertionError(name)
for fd in os.listdir('/proc/self/fd'):
    if int(fd) > 2:
        try:
            os.fstat(int(fd))
        except OSError:
            continue
        raise AssertionError('extra descriptor '+fd)
assert sys.argv[2] == '--socket'
assert os.stat("/run/kylver").st_mode & 0o777 == 0o700
client = socket.socket(socket.AF_UNIX)
client.connect(os.environ['KYLVER_BROKER_SOCKET'])
client.sendall(b'private channel')
"#;

#[test]
fn sandbox_launcher_mounts_only_the_reserved_endpoint() {
    if !Path::new("/usr/bin/bwrap").exists() || !Path::new("/usr/bin/python3").exists() {
        return;
    }
    let (dir, server) = broker(|owner| {
        assert_eq!(line(owner), json!({"op":"sandbox.open","version":1,"id":1}));
        let session = "agent01234567890123456789";
        reply(
            owner,
            json!({"version":1,"ok":true,"id":1,"session":session}),
        );
        closed(owner);
    });
    let runtime = dir.path();
    let fixture = setup_sandbox_fixture(runtime);
    let inherit = r#"
import os, sys
canary = os.open(os.path.join(os.environ['HOME'], 'canary'), os.O_RDONLY)
os.set_inheritable(canary, True)
os.execv(sys.argv[1], sys.argv[1:])
"#;
    let result = Command::new("/usr/bin/python3")
        .args(["-c", inherit, env!("CARGO_BIN_EXE_kylverctl")])
        .env("KYLVER_BROKER_SOCKET", runtime.join("broker.sock"))
        .env("HOME", runtime)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("WAYLAND_DISPLAY", runtime.join("wayland"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/bus", runtime.display()),
        )
        .env("KYLVER_SOCKET", runtime.join("control"))
        .env("DISPLAY", ":42")
        .args([
            "drive",
            "--sandbox",
            "--",
            "/usr/bin/python3",
            "-c",
            SANDBOX_PROBE_SCRIPT,
        ])
        .arg(runtime)
        .arg("--socket")
        .output()
        .expect("launch");
    assert!(result.status.success(), "{result:?}");
    server.join().expect("server");
    fixture.session.set_nonblocking(true).expect("nonblocking");
    let (mut peer, _) = fixture.session.accept().expect("client");
    let mut bytes = String::new();
    peer.read_to_string(&mut bytes).expect("message");
    assert_eq!(bytes, "private channel");
}

fn bwrap_kylverctl_stdio(socket: &Path) -> std::process::Child {
    let args = [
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
    ];
    Command::new("/usr/bin/bwrap")
        .env_clear()
        .args(args)
        .arg(socket)
        .arg("/run/kylver/broker.sock")
        .arg("--ro-bind")
        .arg(env!("CARGO_BIN_EXE_kylverctl"))
        .arg("/usr/bin/kylverctl")
        .args([
            "--setenv",
            "KYLVER_BROKER_SOCKET",
            "/run/kylver/broker.sock",
        ])
        .args(["--", "/usr/bin/kylverctl", "drive", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sandboxed kylverctl")
}

#[test]
fn nested_kylverctl_stdio_succeeds_across_pid_namespace() {
    if !Path::new("/usr/bin/bwrap").exists() {
        return;
    }
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket), json!({"id":1,"op":"hello","version":1}));
        let mut welcome = hello();
        welcome["isolation"] = json!("sandboxed");
        welcome["granted"] = json!([]);
        reply(socket, welcome);
        closed(socket);
    });
    let mut child = bwrap_kylverctl_stdio(&dir.path().join("broker.sock"));
    let req = json!({"id":1,"op":"hello","version":1});
    writeln!(child.stdin.take().expect("stdin"), "{req}").expect("write hello");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "{out:?}");
    let welcome = line(&mut &out.stdout[..]);
    assert_eq!(
        (
            welcome["ok"].as_bool(),
            welcome["isolation"].as_str(),
            &welcome["granted"]
        ),
        (Some(true), Some("sandboxed"), &json!([]))
    );
    server.join().expect("server");
}

#[test]
fn sandbox_launcher_rejects_unsafe_session_identifiers() {
    let (dir, server) = broker(|owner| {
        assert_eq!(line(owner)["op"], "sandbox.open");
        reply(
            owner,
            json!({"ok":true,"id":1,"version":1,"session":"../another"}),
        );
        closed(owner);
    });
    let result = command(&dir.path().join("broker.sock"))
        .args(["drive", "--sandbox", "--", "/usr/bin/true"])
        .output()
        .expect("run");
    assert!(!result.status.success());
    server.join().expect("server");
}

#[test]
fn sandbox_launcher_refuses_ambient_descriptors_on_stdio() {
    let (dir, server) = broker(closed);
    let (private, _peer) = UnixStream::pair().expect("private test socket");
    let result = command(&dir.path().join("broker.sock"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(private)))
        .args(["drive", "--sandbox", "--", "/usr/bin/true"])
        .output()
        .expect("run");
    assert!(!result.status.success());
    server.join().expect("server");
}

#[test]
fn doctor_distinguishes_a_listening_fixture_from_live_coverage() {
    for mode in ["offline", "isolated"] {
        let (dir, server) = broker(move |socket| {
            assert_eq!(
                line(socket),
                json!({"id":1,"op":"hello","version":1,"client_name":"kylverctl doctor --automation"})
            );
            let mut welcome = hello();
            welcome["environment"] = json!(mode);
            welcome["isolation"] = json!(mode);
            welcome["session"] = json!("driver-probe");
            if welcome["environment"] == "offline" {
                welcome["timing"] = json!("virtual");
            }
            reply(socket, welcome);
            closed(socket);
        });
        let out = command(&dir.path().join("broker.sock"))
            .args(["doctor", "--automation", "--json", "--strict"])
            .output()
            .expect("probe");
        server.join().expect("no second message");
        assert!(out.status.success(), "{out:?}");
        let report: Value = serde_json::from_slice(&out.stdout).expect("report");
        let summary = report["checks"][0]["summary"].as_str().expect("summary");
        assert_eq!(
            (
                report["overall"].as_str(),
                report["checks"][0]["id"].as_str(),
                summary.contains(mode),
                report.get("automation").is_none(),
            ),
            (Some("pass"), Some("automation.fixture"), true, true)
        );
    }
}

#[test]
fn session_clock_refuses_a_handshake_that_silently_changes_timing() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["timing"], "hybrid");
        let mut response = hello();
        response["environment"] = json!("isolated");
        response["isolation"] = json!("isolated");
        reply(socket, response);
        closed(socket);
    });
    let mut child = command(&dir.path().join("broker.sock"))
        .args(["drive", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    writeln!(
        child.stdin.take().expect("stdin"),
        "{}",
        json!({"id":1,"op":"hello","version":1,"timing":"hybrid"})
    )
    .expect("write");
    let out = child.wait_with_output().expect("wait");
    assert!(!out.status.success());
    assert_eq!(
        line(&mut &out.stdout[..])["error"]["code"],
        "malformed_frame"
    );
    server.join().expect("server");
}

fn hello_with_extension() -> Value {
    let mut welcome = hello();
    welcome["server_extension"] = json!({"features":["future.flag"]});
    welcome
}

fn padded_reply(id: Value, total_bytes: usize) -> Value {
    let base = json!({"id":id,"ok":true,"pad":""});
    let overhead = base.to_string().len() + 1;
    let mut value = base;
    value["pad"] = json!("x".repeat(total_bytes - overhead));
    value
}

fn cargo_stdout(args: &[&str]) -> String {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo).args(args).output().expect("run cargo");
    assert!(
        output.status.success(),
        "cargo {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8 output")
}

fn cargo_tree_packages(args: &[&str]) -> Vec<String> {
    let mut cmd_args = vec![
        "tree",
        "--offline",
        "--locked",
        "--manifest-path",
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
        "-e",
        "normal",
        "--prefix",
        "none",
    ];
    cmd_args.extend_from_slice(args);
    cargo_stdout(&cmd_args)
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
}

fn assert_kylverctl_protocol_dependency_minimal() {
    let metadata: Value = serde_json::from_str(&cargo_stdout(&[
        "metadata",
        "--offline",
        "--locked",
        "--no-deps",
        "--format-version",
        "1",
        "--manifest-path",
        concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"),
    ]))
    .expect("parse cargo metadata");
    let pkg = metadata["packages"]
        .as_array()
        .and_then(|pkgs| pkgs.iter().find(|pkg| pkg["name"] == "kylverctl"))
        .expect("kylverctl package in metadata");
    let deps: Vec<_> = pkg["dependencies"]
        .as_array()
        .expect("package dependencies")
        .iter()
        .filter(|dep| dep["name"] == "kylver-protocol" && dep["kind"].is_null())
        .collect();
    assert!(!deps.is_empty(), "kylver-protocol normal dependency");
    for dep in deps {
        assert_eq!(
            dep["uses_default_features"].as_bool(),
            Some(false),
            "kylverctl must disable default features on kylver-protocol"
        );
        let enabled = dep["features"].as_array().expect("dependency features");
        assert!(
            enabled.is_empty(),
            "kylverctl must not enable protocol features: {enabled:?}"
        );
    }
}

fn assert_stdio_compat_replies(stdout: &[u8]) {
    let mut frames = stdout;
    assert_eq!(line(&mut frames), hello_with_extension());
    let null_err = line(&mut frames);
    assert_eq!(
        (null_err["error"]["code"].as_str(), null_err["id"].as_i64()),
        (Some("invalid_argument"), Some(2))
    );
    let shot = line(&mut frames);
    assert_eq!(shot["future_field"], json!({"version":2}));
    assert!(shot["control_map"].get("content_size_px").is_none());
    let act_err = line(&mut frames);
    assert_eq!(
        (
            act_err["error"]["code"].as_str(),
            act_err["error"]["details"]["revision"].as_i64(),
            act_err["server_hint"].as_str(),
        ),
        (Some("stale_target"), Some(9), Some("refresh"))
    );
    assert_eq!(line(&mut frames)["extra"], true);
    let fatal = line(&mut frames);
    assert_eq!(fatal["error"]["code"], "revoked");
    assert!(frames.is_empty());
}

#[test]
fn stdio_preserves_additive_fields_error_envelopes_and_recovers_from_non_fatal_errors() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        reply(socket, hello_with_extension());
        assert_eq!(line(socket)["op"], "ui.screenshot");
        reply(
            socket,
            json!({
                "id":2,"ok":true,"capture":"c1",
                "control_map":{"capture":"c1","marks":[]},
                "future_field":{"version":2}
            }),
        );
        assert_eq!(line(socket)["op"], "ui.act");
        reply(
            socket,
            json!({
                "id":3,"ok":false,
                "error":{"code":"stale_target","message":"changed","details":{"revision":9}},
                "request_id":"a1","status":"rejected","server_hint":"refresh"
            }),
        );
        assert_eq!(line(socket)["op"], "desktop.snapshot");
        reply(socket, json!({"id":4,"ok":true,"cursor":1,"extra":true}));
        assert_eq!(line(socket)["op"], "ui.wait");
        reply(
            socket,
            json!({"id":5,"ok":false,"error":{"code":"revoked","message":"session ended"}}),
        );
        closed(socket);
    });
    let out = run_stdio(
        &dir.path().join("broker.sock"),
        br#"{"id":1,"op":"hello","version":1}
{"id":2,"op":"ui.screenshot","annotate":null}
{"id":2,"op":"ui.screenshot"}
{"id":3,"op":"ui.act","request_id":"a1","ref":"b1","action":"click"}
{"id":4,"op":"desktop.snapshot"}
{"id":5,"op":"ui.wait","until":{"settled":true}}
"#,
    );
    assert!(!out.status.success());
    assert_stdio_compat_replies(&out.stdout);
    server.join().expect("server");
}

#[test]
fn one_shot_preserves_additive_fields_and_detailed_error_envelopes() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        reply(socket, hello_with_extension());
        assert_eq!(line(socket)["op"], "ui.inspect");
        reply(
            socket,
            json!({
                "id":2,"ok":false,
                "error":{"code":"not_found","message":"missing","details":{"scope":"bar"}},
                "additive_envelope":"kept"
            }),
        );
        closed(socket);
    });
    let out = command(&dir.path().join("broker.sock"))
        .args(["drive", "inspect", r#"{"scope":"bar"}"#])
        .output()
        .expect("inspect");
    assert!(!out.status.success());
    let reply = line(&mut &out.stdout[..]);
    assert_eq!(
        (
            reply["error"]["code"].as_str(),
            reply["error"]["message"].as_str(),
            reply["error"]["details"]["scope"].as_str(),
            reply["additive_envelope"].as_str(),
        ),
        (
            Some("not_found"),
            Some("missing"),
            Some("bar"),
            Some("kept"),
        )
    );
    server.join().expect("server");
}

#[test]
fn stdio_and_one_shot_enforce_exact_request_and_reply_frame_limits() {
    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        reply(socket, hello());
        let max_req = line(socket);
        assert_eq!(max_req.to_string().len() + 1, MAX_REQUEST_BYTES);
        reply(socket, padded_reply(json!(2), MAX_REPLY_BYTES));
        assert_eq!(line(socket)["op"], "desktop.snapshot");
        reply(socket, padded_reply(json!(3), MAX_REPLY_BYTES + 1));
        closed(socket);
    });
    let base_req =
        json!({"id":2,"op":"ui.find","within":{"surface":"bar"},"role":"button","name":""});
    let req_cap = MAX_REQUEST_BYTES - (base_req.to_string().len() + 1);
    let mut max_req = base_req;
    max_req["name"] = json!("n".repeat(req_cap));

    let payload = format!(
        "{}\n{max_req}\n{}\n",
        json!({"id":1,"op":"hello","version":1}),
        json!({"id":3,"op":"desktop.snapshot"})
    );
    let out = run_stdio(&dir.path().join("broker.sock"), payload.as_bytes());
    assert!(!out.status.success());
    let mut frames = out.stdout.as_slice();
    assert_eq!(line(&mut frames), hello());
    let exact = line(&mut frames);
    assert_eq!(exact.to_string().len() + 1, MAX_REPLY_BYTES);
    assert_eq!(line(&mut frames)["error"]["code"], "frame_too_large");
    assert!(frames.is_empty());
    server.join().expect("server");

    let (dir, server) = broker(|socket| {
        assert_eq!(line(socket)["op"], "hello");
        reply(socket, hello());
        assert_eq!(line(socket)["op"], "desktop.snapshot");
        reply(socket, padded_reply(json!(2), MAX_REPLY_BYTES + 1));
        closed(socket);
    });
    let out = command(&dir.path().join("broker.sock"))
        .args(["drive", "snapshot"])
        .output()
        .expect("snapshot");
    assert!(!out.status.success());
    assert_eq!(
        line(&mut &out.stdout[..])["error"]["code"],
        "frame_too_large"
    );
    server.join().expect("server");
}

#[test]
fn cli_and_default_protocol_preserve_dependency_boundaries() {
    assert_kylverctl_protocol_dependency_minimal();
    let forbidden = [
        "tokio",
        "zbus",
        "kylver-dev-driver",
        "kylver-shell-harness",
        "kylver-shell-ui",
        "wayland-client",
        "wayland-server",
        "wayland-protocols",
        "wayland-backend",
        "wayland-scanner",
        "wayland-sys",
        "smithay",
    ];
    for (label, args) in [
        ("kylverctl", &["-p", "kylverctl"][..]),
        (
            "kylver-protocol (default features)",
            &["-p", "kylver-protocol"][..],
        ),
    ] {
        let deps = cargo_tree_packages(args);
        let hits: Vec<_> = forbidden
            .iter()
            .copied()
            .filter(|name| deps.iter().any(|dep| dep == name))
            .collect();
        assert!(
            hits.is_empty(),
            "{label} pulled forbidden dependencies: {hits:?}"
        );
    }
}
