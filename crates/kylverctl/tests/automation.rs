// SPDX-License-Identifier: MIT

use std::fs::{Permissions, set_permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use kylver_protocol::automation::{Limits, MAX_REQUEST_BYTES};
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
        let mut child = command(&dir.path().join("broker.sock"))
            .args(["drive", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(&frame)
            .expect("send");
        let out = child.wait_with_output().expect("wait");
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
    assert_eq!(failure["error"]["code"], "unavailable");
    assert_eq!(failure["status"], "unknown");
    assert_eq!(failure["id"], 2);
    assert_eq!(failure["request_id"], "one-shot");
    assert!(failure.get("delivered").is_none());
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
    let mut child = command(&dir.path().join("broker.sock"))
        .args(["drive", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"{"id":1,"op":"hello","version":1}
{"id":7,"op":"ui.act","request_id":"mute-1","ref":"d1","action":"set_muted","value":true}
{"id":8,"op":"ui.act","request_id":"mute-2","ref":"d1","action":"set_muted","value":false}
"#,
        )
        .expect("send");
    let out = child.wait_with_output().expect("wait");
    assert!(!out.status.success());
    let mut frames = out.stdout.as_slice();
    assert_eq!(line(&mut frames), hello());
    let failure = line(&mut frames);
    assert_eq!(failure["error"]["code"], "unavailable");
    assert_eq!(failure["status"], "unknown");
    assert_eq!(failure["id"], 7);
    assert_eq!(failure["request_id"], "mute-1");
    assert!(frames.is_empty());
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
    assert_eq!(failure["error"]["code"], "frame_too_large");
    assert_eq!(failure["request_id"], "m1");
    assert_eq!(failure["delivered"], false);
    assert!(failure.get("status").is_none());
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
    assert_eq!(failure["error"]["code"], "invalid_argument");
    assert_eq!(failure["request_id"], "one-shot");
    assert_eq!(failure["delivered"], false);
    assert!(failure.get("status").is_none());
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
    let mut child = command(&dir.path().join("broker.sock"))
        .args(["drive", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            br#"{"id":1,"op":"hello","version":1}
{"id":2,"op":"ui.act","action":"click","request_id":"missing-target"}
{"id":3,"op":"ui.find","within":{"surface":"bar"},"key":"private-key"}
{"id":4,"op":"desktop.snapshot","require_strength":"committed"}
{"id":{"secret":"canary"},"op":"ui.act","request_id":"canary\n"}
{"id":5,"op":"desktop.snapshot","require_strength":"accepted"}
"#,
        )
        .expect("requests");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "{out:?}");
    let mut frames = out.stdout.as_slice();
    assert_eq!(line(&mut frames), hello());
    let action = line(&mut frames);
    assert_eq!(action["error"]["code"], "invalid_argument");
    assert_eq!(action["request_id"], "missing-target");
    assert_eq!(action["delivered"], false);
    assert!(action.get("status").is_none());
    for id in [3, 4] {
        let failure = line(&mut frames);
        assert_eq!(failure["id"], id);
        assert_eq!(failure["error"]["code"], "unsupported");
        assert!(!failure.to_string().contains("private-key"));
    }
    let rejected = line(&mut frames);
    assert!(rejected["id"].is_null());
    assert_eq!(rejected["error"]["code"], "invalid_argument");
    assert!(!rejected.to_string().contains("canary"));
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
    assert_eq!(report["overall"], "warn");
    assert_eq!(report["checks"].as_array().expect("checks").len(), 6);
    assert_eq!(report["automation"]["compositor_ready"], false);
    assert_eq!(report["automation"]["windows"][2]["coverage"], "ambiguous");
    assert!(!report.to_string().contains("canary"));
    assert!(
        report
            .to_string()
            .contains("--force-renderer-accessibility")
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
    let endpoint = runtime.join("kylver-agent/agent01234567890123456789");
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&endpoint)
        .expect("session directory");
    let path = endpoint.join("broker.sock");
    let session = UnixListener::bind(&path).expect("reserved endpoint");
    set_permissions(&path, Permissions::from_mode(0o600)).expect("private socket");
    std::fs::write(runtime.join("canary"), "private").expect("home canary");
    let _wayland = UnixListener::bind(runtime.join("wayland")).expect("wayland");
    let _bus = UnixListener::bind(runtime.join("bus")).expect("bus");
    let _control = UnixListener::bind(runtime.join("control")).expect("control");

    let script = r#"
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
        .args(["drive", "--sandbox", "--", "/usr/bin/python3", "-c", script])
        .arg(runtime)
        .arg("--socket")
        .output()
        .expect("launch");
    assert!(result.status.success(), "{result:?}");
    server.join().expect("server");
    session.set_nonblocking(true).expect("nonblocking");
    let (mut peer, _) = session.accept().expect("client");
    let mut bytes = String::new();
    peer.read_to_string(&mut bytes).expect("message");
    assert_eq!(bytes, "private channel");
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
        assert_eq!(report["overall"], "pass");
        assert_eq!(report["checks"][0]["id"], "automation.fixture");
        assert!(
            report["checks"][0]["summary"]
                .as_str()
                .expect("summary")
                .contains(mode)
        );
        assert!(report.get("automation").is_none());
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
