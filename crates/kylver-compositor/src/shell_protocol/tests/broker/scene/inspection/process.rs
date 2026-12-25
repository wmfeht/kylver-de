// SPDX-License-Identifier: MIT

use std::os::fd::OwnedFd;
use std::os::unix::fs::symlink;
use std::process::{Child, Command};
use std::thread;

use kylver_protocol::automation::{MAX_REPLY_BYTES, MAX_REQUEST_BYTES, NameStatus};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::sockopt::socket_peercred;
use serde_json::{Value, json};

use super::*;

mod launcher;
mod routing;
mod updates;
mod window;

const TIMEOUT: Duration = Duration::from_secs(3);

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

enum Target {
    Bar,
    Launcher,
    Window,
    Xwayland,
}

fn start_broker(demo: &mut Inspection, dir: &Path, target: Target) -> Process {
    let binary = dir.join("kylver-broker");
    let source = env::var_os("KYLVER_BROKER_BIN").expect("run mise run test-panel-inspection");
    fs::copy(source, &binary).expect("copy broker");
    symlink(
        env::current_exe().expect("test compositor"),
        dir.join("kylver"),
    )
    .expect("sibling");
    let control = dir.join("control");
    demo.scene.server = IpcServer::bind_with_broker(control.clone(), Some(&binary)).expect("IPC");
    let mode = match target {
        Target::Bar => {
            demo.scene.server.enable_panel_consent_for_test();
            "--demo-panel-inspection"
        }
        Target::Launcher => {
            demo.scene.server.enable_launcher_consent_for_test();
            "--demo-launcher-inspection"
        }
        Target::Xwayland => {
            demo.scene.server.enable_xwayland_window_consent_for_test();
            "--demo-window-inspection"
        }
        Target::Window => {
            demo.scene.server.enable_window_consent_for_test();
            "--demo-window-inspection"
        }
    };
    let mut command = Command::new(binary);
    command
        .arg(mode)
        .env("XDG_RUNTIME_DIR", dir)
        .env("KYLVER_SOCKET", control);
    let deadline = Instant::now() + TIMEOUT;
    let mut broker = Process(spawn_retrying_busy(&mut command, deadline));
    while !dir.join("kylver-broker.sock").exists() {
        assert!(broker.0.try_wait().expect("broker status").is_none());
        assert!(Instant::now() < deadline, "broker startup");
        thread::sleep(Duration::from_millis(5));
    }
    broker
}

// Parallel tests may fork while fs::copy still holds the writable fd, causing transient ETXTBSY.
fn spawn_retrying_busy(command: &mut Command, deadline: Instant) -> Child {
    loop {
        match command.spawn() {
            Ok(child) => return child,
            Err(err)
                if err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("broker: {err:?}"),
        }
    }
}

struct Cli {
    process: Process,
    stream: BufReader<UnixStream>,
}

impl Cli {
    fn connect(dir: &Path) -> Self {
        let (stream, peer) = UnixStream::pair().expect("stdio");
        stream
            .set_read_timeout(Some(TIMEOUT))
            .expect("read timeout");
        stream
            .set_write_timeout(Some(TIMEOUT))
            .expect("write timeout");
        let cli = env::var_os("KYLVERCTL_BIN").expect("run mise run test-panel-inspection");
        let process = Process(
            Command::new(cli)
                .args(["drive", "--stdio", "--socket"])
                .arg(dir.join("kylver-broker.sock"))
                .stdin(OwnedFd::from(peer.try_clone().expect("stdin")))
                .stdout(OwnedFd::from(peer))
                .spawn()
                .expect("CLI"),
        );
        Self {
            process,
            stream: BufReader::new(stream),
        }
    }

    fn send(&mut self, request: &Value) {
        write_frame(self.stream.get_mut(), request, MAX_REQUEST_BYTES).expect("send");
    }

    fn receive(&mut self, id: &Value) -> Value {
        let reply: Value = read_frame(&mut self.stream, MAX_REPLY_BYTES)
            .expect("frame")
            .expect("reply");
        assert_eq!(reply["id"], *id);
        reply
    }

    fn request(&mut self, request: Value) -> Value {
        self.send(&request);
        self.receive(&request["id"])
    }

    fn denied(&mut self, request: Value) {
        let reply = self.request(request);
        refused(&reply);
    }

    fn pending(&self) {
        let timeout = Timespec::try_from(Duration::from_millis(80)).expect("short wait");
        assert!(self.stream.buffer().is_empty());
        assert_eq!(
            poll(
                &mut [PollFd::new(self.stream.get_ref(), PollFlags::IN)],
                Some(&timeout)
            ),
            Ok(0)
        );
    }
}

fn snapshot(id: u32, surface: &str) -> Value {
    json!({"id":id,"op":"desktop.snapshot","scope":surface})
}

fn connect(dir: &Path) -> Cli {
    let mut cli = Cli::connect(dir);
    let hello = cli.request(json!({"id":1,"op":"hello","version":1,"request":["inspect"]}));
    assert_eq!(hello["granted"], json!([]));
    cli
}

fn receive(scene: &mut Scene, cli: &mut Cli, id: u32) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    let timeout = Timespec::try_from(Duration::from_millis(2)).expect("poll interval");
    loop {
        scene.poll();
        if poll(
            &mut [PollFd::new(cli.stream.get_ref(), PollFlags::IN)],
            Some(&timeout),
        )
        .expect("CLI poll")
            != 0
        {
            return cli.receive(&json!(id));
        }
        assert!(Instant::now() < deadline, "no CLI reply for {id}");
    }
}

fn refused(reply: &Value) {
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["code"], "denied", "{reply}");
    assert!(
        reply
            .as_object()
            .expect("reply")
            .keys()
            .all(|key| matches!(key.as_str(), "ok" | "id" | "error" | "delivered"))
    );
}

fn button(name: &str) -> PanelNode {
    PanelNode {
        node: 1,
        depth: 1,
        role: "button".into(),
        name: Some(name.into()),
        name_status: NameStatus::Ok,
        bounds_logical: [2., 2., 80., 20.],
        states: vec![],
        actions: vec!["click".into()],
    }
}

fn read_bar(cli: &mut Cli, demo: &mut Inspection) -> Value {
    cli.send(&json!({"id":2,"op":"ui.inspect","scope":"status_bar"}));
    let deadline = Instant::now() + TIMEOUT;
    while demo.scene.shell.2.consents.is_empty() {
        assert!(Instant::now() < deadline, "consent event");
        demo.scene.poll();
        demo.scene.pump_bar();
        thread::sleep(Duration::from_millis(2));
    }
    let caller = socket_peercred(&demo.scene.shell.2.consents[0].1).expect("accepted CLI");
    assert_eq!(
        caller.pid.as_raw_nonzero().unsigned_abs().get(),
        cli.process.0.id()
    );
    demo.approve();
    cli.pending();
    let reply = demo.present();
    demo.send_tree(&reply, vec![button("Check panel")]);
    let first = cli.receive(&json!(2));
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["controls"][0]["name"], "Check panel");
    assert_eq!(first["controls"][0]["actions"], json!([]));
    first
}

fn with_approved_bar(test: impl FnOnce(&mut Cli, &mut Inspection, Value)) {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .expect("runtime");
    let mut demo = Inspection::new();
    let _broker = start_broker(&mut demo, dir.path(), Target::Bar);
    let mut cli = connect(dir.path());
    let first = read_bar(&mut cli, &mut demo);
    test(&mut cli, &mut demo, first);
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_cli_and_broker_observe_one_mock_approved_frame_until_stop() {
    with_approved_bar(check_static_bar);
}

fn check_static_bar(cli: &mut Cli, demo: &mut Inspection, first: Value) {
    let surface = first["surface"].as_str().expect("opaque surface");
    assert_ne!(surface, "status_bar");
    let button = first["controls"][0]["ref"].as_str().expect("button");
    let snapshot = json!({"id":3,"op":"desktop.snapshot","scope":surface});
    let scene = cli.request(snapshot.clone());
    let found = cli.request(json!({"id":4,"op":"ui.find","within":{"surface":surface},"name":"Check panel","role":"button"}));
    assert_eq!(found["ref"], button);
    let stable =
        cli.request(json!({"id":5,"op":"ui.wait","until":{"surface":surface,"stable_ms":20}}));
    assert_eq!(stable["stable_ms"], 20);
    for reply in [scene, found, stable] {
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["frame_id"], first["frame_id"]);
        assert_eq!(reply["surface"], surface);
    }
    cli.denied(json!({"id":6,"op":"ui.inspect","scope":"other"}));
    cli.denied(json!({"id":7,"op":"ui.screenshot","surface":surface,"delivery":"handle"}));
    let mutation = cli.request(json!({"id":8,"op":"ui.act","ref":button,"action":"activate","request_id":"one","expected_revision":first["controls"][0]["revision"]}));
    refused(&mutation);
    assert_eq!(mutation["delivered"], false);
    cli.send(&json!({"id":9,"op":"ui.wait","until":{"surface":surface,"stable_ms":5000}}));
    cli.pending();
    demo.stop();
    refused(&cli.receive(&json!(9)));
    cli.denied(snapshot);
    cli.denied(json!({"id":10,"op":"ui.inspect","ref":button}));
    cli.denied(json!({"id":11,"op":"ui.inspect","scope":surface}));
    demo.scene.poll();
    assert!(!demo.scene.state.broker_activity);
}
