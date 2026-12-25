// SPDX-License-Identifier: MIT

#[cfg(debug_assertions)]
#[path = "socket/panel.rs"]
mod panel;
#[cfg(debug_assertions)]
#[path = "socket/scene.rs"]
mod scene;
#[cfg(debug_assertions)]
#[path = "socket/window.rs"]
mod window;

use std::fs::{self, Permissions};
use std::io::{BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{MAX_REPLY_BYTES, MAX_REQUEST_BYTES, read_frame, write_frame};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_kylver-broker");

struct Broker {
    child: Child,
    directory: tempfile::TempDir,
    _bin_dir: Option<tempfile::TempDir>,
}

impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Broker {
    fn start() -> Self {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .expect("runtime");
        let child = Command::new(BIN)
            .env("XDG_RUNTIME_DIR", directory.path())
            .env("KYLVER_SOCKET", directory.path().join("control.sock"))
            .env("XDG_STATE_HOME", directory.path())
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent/kylver-test-no-bus",
            )
            .spawn()
            .expect("start broker");
        Self {
            child,
            directory,
            _bin_dir: None,
        }
    }

    fn connect(&self) -> Client {
        let socket = self.directory.path().join("kylver-broker.sock");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(stream) = UnixStream::connect(&socket) {
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .expect("timeout");
                return Client(BufReader::new(stream));
            }
            assert!(Instant::now() < deadline, "broker failed to bind");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn journal(&self) -> PathBuf {
        self.directory.path().join("kylver-broker/journal.jsonl")
    }
}

struct Client(BufReader<UnixStream>);

impl Client {
    fn request(&mut self, value: Value) -> Value {
        write_frame(self.0.get_mut(), &value, MAX_REQUEST_BYTES).expect("send request");
        self.receive()
    }

    fn receive(&mut self) -> Value {
        read_frame(&mut self.0, MAX_REPLY_BYTES)
            .expect("reply")
            .expect("connected")
    }

    fn closed(&mut self) {
        assert!(
            read_frame::<Value>(&mut self.0, MAX_REPLY_BYTES)
                .expect("read")
                .is_none()
        );
    }
}

#[test]
fn sessions_never_accept_self_grants_or_scenario_commands() {
    let broker = Broker::start();
    let mut client = broker.connect();
    let hello =
        json!({"id":1, "op":"hello", "version":1, "request":["inspect","foreground_input"]});
    let session = client.request(hello.clone());
    assert_eq!(
        (
            session["environment"].as_str(),
            session["isolation"].as_str(),
            &session["granted"],
            fs::metadata(broker.directory.path().join("kylver-broker.sock"))
                .expect("bound")
                .permissions()
                .mode()
                & 0o777,
        ),
        (Some("live"), Some("local-unconfined"), &json!([]), 0o600,)
    );
    for op in [
        "desktop.snapshot",
        "ui.inspect",
        "ui.act",
        "ui.screenshot",
        "image.read",
        "window.manage",
        "desktop.manage",
        "input.perform",
        "sequence",
    ] {
        let denied = client.request(json!({"op":op,"id":2, "granted":["inspect"],"dry_run":true}));
        assert_eq!(denied["error"]["code"], "denied");
    }
    for command in [
        json!({"scenario":"unsafe", "host":"offline"}),
        json!({"id":3, "op":"tick"}),
        json!({"id":4, "op":"input.perform","route":"compositor"}),
        json!({"id":5,"op":"harness.replay"}),
        json!({"id":6,"op":"ui.inspect","fixture":"rich"}),
    ] {
        assert_eq!(client.request(command)["error"]["code"], "unsupported");
    }
    assert_eq!(client.request(hello.clone())["error"]["code"], "denied");
    let mut other = broker.connect();
    assert_eq!(
        other.request(json!({"op":"ui.inspect","id":1}))["error"]["code"],
        "denied"
    );
    assert_ne!(other.request(hello)["session"], session["session"]);
    assert!(!broker.journal().exists());
}

fn check_journal_clear_and_symlink_safety(broker: &Broker, client: &mut Client) {
    let path = broker.journal();
    let status = Command::new(BIN)
        .arg("--clear-journal")
        .env("XDG_STATE_HOME", broker.directory.path())
        .status()
        .expect("clear");
    assert!(status.success() && !path.exists());
    let sentinel = broker.directory.path().join("sentinel");
    fs::write(&sentinel, "intact").expect("sentinel");
    symlink(&sentinel, &path).expect("journal symlink");
    let report = client.request(json!({"id":7,"op":"doctor.automation"}));
    assert_eq!(
        (
            report["ok"].as_bool(),
            report["journal_error"].as_bool(),
            fs::read_to_string(sentinel).expect("read").as_str()
        ),
        (Some(true), Some(true), "intact")
    );
}

#[test]
fn journal_only_records_allowed_metadata_and_rehearsal_cannot_be_weakened() {
    let broker = Broker::start();
    let mut client = broker.connect();
    let hello = json!({"id":1,"op":"hello","version":1,"journal":true,"dry_run":true,"client_name":"CANARY"});
    assert_eq!(client.request(hello)["ok"], true);
    let readiness = client.request(json!({"id":2,"op":"doctor.automation"}));
    assert_eq!(
        (
            &readiness["windows"],
            readiness["atspi_bus"].as_bool(),
            readiness["compositor_ready"].as_bool(),
            readiness["foreground_input"].as_bool(),
            readiness["physical_abort"].as_bool(),
        ),
        (
            &json!([]),
            Some(false),
            Some(false),
            Some(false),
            Some(false)
        )
    );
    let action = json!({"id":3,"op":"ui.act","request_id":"CANARY","ref":"CANARY","dry_run":false,"action":"set_muted","value":true});
    let refused = client.request(action.clone());
    assert_eq!(
        (
            refused["delivered"].as_bool(),
            refused["error"]["code"].as_str(),
            refused.to_string().contains("CANARY"),
        ),
        (Some(false), Some("denied"), false)
    );
    assert_eq!(client.request(action), refused);
    let conflict = client.request(json!({"id":5,"op":"input.perform","request_id":"CANARY","ref":"CANARY","events":[{"text":"CANARY"}]}));
    assert_eq!(conflict["error"]["code"], "request_conflict");
    let path = broker.journal();
    assert_eq!(
        path.metadata().expect("journal").permissions().mode() & 0o777,
        0o600
    );
    let lines = fs::read_to_string(&path).expect("journal");
    assert!(!lines.contains("CANARY"));
    let entries: Vec<Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).expect("entry"))
        .collect();
    assert_eq!(
        (
            entries.len(),
            entries[0]["kind"].as_str(),
            entries[1]["kind"].as_str(),
            entries[1]["dry_run"].as_bool(),
            entries[3]["reason"].as_str(),
        ),
        (
            4,
            Some("observe"),
            Some("refuse"),
            Some(true),
            Some("request_conflict")
        )
    );
    check_journal_clear_and_symlink_safety(&broker, &mut client);
}

#[test]
fn malformed_frames_are_recoverable_and_fatal_errors_close_the_session() {
    let broker = Broker::start();
    let mut client = broker.connect();
    client
        .0
        .get_mut()
        .write_all(b"{broken}\n")
        .expect("write malformed");
    assert_eq!(client.receive()["error"]["code"], "malformed_frame");
    let unsupported = client.request(json!({"op":"hello","id":1,"version":0}));
    assert_eq!(unsupported["error"]["code"], "unsupported_version");
    client.closed();
    let mut client = broker.connect();
    client
        .0
        .get_mut()
        .write_all(&vec![b' '; MAX_REQUEST_BYTES + 1])
        .expect("oversized");
    assert_eq!(client.receive()["error"]["code"], "frame_too_large");
    client.closed();
    let mut client = broker.connect();
    client
        .0
        .get_mut()
        .write_all(br#"{"op":"hello","id":1,"version":1}"#)
        .expect("partial");
    client.0.get_mut().shutdown(Shutdown::Write).expect("eof");
    client.closed();
}

#[test]
fn journal_records_early_refusals_for_recognized_operations_only() {
    let broker = Broker::start();
    let mut client = broker.connect();
    let hello = json!({"id":1, "op":"hello", "version":1, "journal":true});
    assert_eq!(client.request(hello.clone())["ok"], true);
    let scenario = json!({"id":"CANARY","op":"ui.inspect","fixture":"CANARY","dry_run":true});
    assert_eq!(client.request(scenario)["error"]["code"], "unsupported");
    let missing_id = json!({"op":"ui.act","request_id":"CANARY"});
    assert_eq!(
        client.request(missing_id)["error"]["code"],
        "invalid_argument"
    );
    assert_eq!(client.request(hello)["error"]["code"], "denied");
    let unknown = json!({"id":2,"op":"CANARY"});
    assert_eq!(client.request(unknown)["error"]["code"], "unsupported");

    let lines = fs::read_to_string(broker.journal()).expect("journal");
    assert!(!lines.contains("CANARY"));
    let entries: Vec<Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).expect("entry"))
        .collect();
    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|entry| entry["kind"] == "refuse"));
    let summary: Vec<_> = entries
        .iter()
        .map(|e| {
            (
                e["op"].as_str(),
                e["reason"].as_str(),
                e["dry_run"].as_bool(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (Some("ui.inspect"), Some("unsupported"), Some(true)),
            (Some("ui.act"), Some("invalid_argument"), Some(false)),
            (Some("hello"), Some("denied"), Some(false)),
        ]
    );
}

fn reserve(broker: &Broker) -> (Client, PathBuf, Value) {
    let mut owner = broker.connect();
    let reply = owner.request(json!({"id":1,"op":"sandbox.open","version":1}));
    let id = reply["session"].as_str().expect("reserved session");
    let path = broker.directory.path().join("kylver-agent").join(id);
    for (file, mode) in [(&path, 0o700), (&path.join("broker.sock"), 0o600)] {
        assert_eq!(
            file.metadata().expect("private").permissions().mode() & 0o777,
            mode
        );
    }
    (owner, path, reply["session"].clone())
}

fn wait_for_removal(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while path.exists() {
        assert!(Instant::now() < deadline, "leaked session");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn sandbox_owner_disconnect_retires_unused_endpoint() {
    let broker = Broker::start();
    let (owner, path, _) = reserve(&broker);
    drop(owner);
    wait_for_removal(&path);
}

#[test]
fn sandbox_endpoint_is_single_use_and_bound_to_launcher() {
    let broker = Broker::start();
    let (owner, path, id) = reserve(&broker);
    let socket = path.join("broker.sock");
    let stream = UnixStream::connect(&socket).expect("session");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let mut child = Client(BufReader::new(stream));
    let mint = json!({"id":1,"op":"sandbox.open","version":1});
    assert_eq!(child.request(mint)["error"]["code"], "unsupported");
    assert_eq!(
        child.request(json!({"id":2,"op":"hello","version":1,"journal":true}))["error"]["code"],
        "denied"
    );
    let hello = child.request(json!({"id":3,"op":"hello","version":1,"request":["inspect"]}));
    assert_eq!(
        (
            &hello["session"],
            &hello["granted"],
            hello["isolation"].as_str(),
            child.request(json!({"id":4,"op":"ui.inspect"}))["error"]["code"].as_str(),
        ),
        (&id, &json!([]), Some("local-unconfined"), Some("denied"))
    );
    assert!(UnixStream::connect(socket).is_err());
    assert!(!path.exists());
    drop(owner);
    child.closed();
}

fn sandbox_tools_available(cli: &std::path::Path) -> bool {
    cli.is_file()
        && std::path::Path::new("/usr/bin/bwrap").is_file()
        && std::path::Path::new("/usr/bin/python3").is_file()
}

#[test]
fn sandbox_verifies_kylverctl_child_without_granting_access() {
    let cli = std::path::Path::new(BIN).with_file_name("kylverctl");
    if !sandbox_tools_available(&cli) {
        return;
    }
    let broker = Broker::start();
    drop(broker.connect());
    let check = r#"
import json, os, socket
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(5)
    client.connect(os.environ['KYLVER_BROKER_SOCKET'])
    stream=client.makefile("rb")
    def ask(**fields):
        client.sendall((json.dumps(fields)+"\n").encode())
        return json.loads(stream.readline())
    hello=ask(id=1, op='hello', version=1, request=['foreground_input', 'inspect'])
    doctor=ask(id=2, op='doctor.automation')
    for response in [hello, doctor]:
        assert response['ok'] and response['isolation']=='sandboxed', response
        assert response['granted']==[]
    assert not doctor['foreground_input']
    assert ask(id=3, op='input.perform',request_id='test',ref='w1',events=[{'click':True}])['error']['code']=='denied'
"#;
    let result = Command::new(cli)
        .env_clear()
        .env("XDG_RUNTIME_DIR", broker.directory.path())
        .args(["drive", "--sandbox", "--", "/usr/bin/python3", "-c", check])
        .output()
        .expect("private launch");
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn sandbox_denies_home_and_ambient_sockets() {
    let cli = std::path::Path::new(BIN).with_file_name("kylverctl");
    if !sandbox_tools_available(&cli) {
        return;
    }
    let broker = Broker::start();
    drop(broker.connect());
    let home = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .expect("home");
    let canary = home.path().join("secret");
    fs::write(&canary, "private").expect("canary");
    let wayland_path = broker.directory.path().join("wayland-0");
    let bus_path = broker.directory.path().join("bus");
    let control_path = broker.directory.path().join("control.sock");
    let _wayland = std::os::unix::net::UnixListener::bind(&wayland_path).expect("wayland");
    let _bus = std::os::unix::net::UnixListener::bind(&bus_path).expect("bus");
    let _control = std::os::unix::net::UnixListener::bind(&control_path).expect("control");
    let check = r#"
import json, os, socket, sys
for key in ('HOME', 'XDG_RUNTIME_DIR', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS', 'KYLVER_SOCKET', 'DISPLAY'):
    assert key not in os.environ, key
try:
    open(sys.argv[1], 'rb')
except (FileNotFoundError, PermissionError):
    pass
else:
    raise AssertionError('home canary accessible')
for target in sys.argv[2:]:
    with socket.socket(socket.AF_UNIX) as sock:
        try:
            sock.connect(target)
        except (FileNotFoundError, PermissionError):
            pass
        else:
            raise AssertionError('ambient socket accessible: ' + target)
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(5)
    client.connect(os.environ['KYLVER_BROKER_SOCKET'])
    client.sendall((json.dumps({'id': 1, 'op': 'hello', 'version': 1}) + '\n').encode())
    hello = json.loads(client.makefile('rb').readline())
    assert hello['ok'] and hello['isolation'] == 'sandboxed' and hello['granted'] == [], hello
"#;
    let result = Command::new(cli)
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_RUNTIME_DIR", broker.directory.path())
        .env("WAYLAND_DISPLAY", &wayland_path)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", bus_path.display()),
        )
        .env("KYLVER_SOCKET", &control_path)
        .env("DISPLAY", ":99")
        .args(["drive", "--sandbox", "--", "/usr/bin/python3", "-c", check])
        .arg(&canary)
        .arg(&wayland_path)
        .arg(&bus_path)
        .arg(&control_path)
        .output()
        .expect("isolated launch");
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn session_clock_live_broker_accepts_only_realtime_and_retains_zero_grants() {
    let broker = Broker::start();
    let mut client = broker.connect();
    for mode in ["virtual", "hybrid"] {
        let request = json!({"id":1,"op":"hello","version":1,"timing":mode});
        assert_eq!(client.request(request)["error"]["code"], "unsupported");
    }
    let reply = client.request(
        json!({"id":2,"op":"hello","version":1,"timing":"realtime","request":["inspect"]}),
    );
    assert_eq!(reply["timing"], "realtime");
    assert_eq!(reply["granted"], json!([]));
}

#[test]
fn typed_broker_preflights_commands_before_authorization_and_history() {
    let broker = Broker::start();
    let mut client = broker.connect();
    let bad =
        client.request(json!({"op":"hello","id":1,"version":1,"require_strength":"accepted"}));
    assert_eq!(bad["error"]["code"], "invalid_argument");
    let hello = client.request(json!({"op":"hello","id":2,"version":1,"request":["inspect"]}));
    assert_eq!(hello["granted"], json!([]));
    assert_eq!(hello["max_outcome_strength"], "accepted");

    for bad in [
        json!({"op":"doctor.automation","id":3,"require_strength":"accepted"}),
        json!({"op":"desktop.snapshot","id":4,"max_items":129}),
        json!({"op":"ui.inspect","id":5,"ref":"w","scope":"audio.default_output"}),
        json!({"op":"ui.wait","id":6,"until":{"settled":true},"timeout_ms":15001}),
        json!({"op":"ui.act","id":7,"ref":"w","request_id":"reuse","action":"set_muted","value":1}),
        json!({"op":"input.perform","id":8,"request_id":"reuse"}),
        json!({"op":"ui.screenshot","id":9,"scope":"w","annotate":{"mode":"accessibility","max_marks":0}}),
        json!({"op":"window.manage","id":10,"action":"focus","request_id":"reuse"}),
        json!({"op":"desktop.manage","id":11,"action":"overview.open","request_id":"reuse","window":"w"}),
        json!({"op":"image.read","id":12,"handle":"h","offset":0,"max_bytes":49153}),
        json!({"op":"ui.inspect","id":13,"require_strength":"unknown"}),
    ] {
        let reply = client.request(bad.clone());
        assert_eq!(reply["id"], bad["id"]);
        assert_eq!(reply["error"]["code"], "invalid_argument", "{bad}");
    }
    for unsupported in [
        json!({"op":"ui.find","id":14,"within":{"surface":"w"},"key":"offline-only"}),
        json!({"op":"sequence","id":15,"request_id":"reuse","steps":[
            {"op":"input.perform","route":"compositor","ref":"w","events":[{"click":true}]}
        ]}),
        json!({"op":"ui.act","id":16,"request_id":"reuse","ref":"w","action":"click","require_strength":"applied"}),
    ] {
        let reply = client.request(unsupported);
        assert_eq!(reply["error"]["code"], "unsupported");
    }
    let mut action = json!({"op":"ui.act","id":17,"request_id":"reuse","ref":"w","action":"click"});
    let first = client.request(action.clone());
    assert_eq!(first["error"]["code"], "denied");
    assert_eq!(first["delivered"], false);
    action["id"] = json!(18);
    assert_eq!(client.request(action.clone())["error"]["code"], "denied");
    action["require_strength"] = json!("accepted");
    assert_eq!(client.request(action)["error"]["code"], "request_conflict");
}
