// SPDX-License-Identifier: MIT

use super::*;
use crate::shell_protocol::tests::hdr::{MappedApp, map_wayland_toplevel};

mod launcher;
mod updates;
mod xwayland;

const FIXED: &str = "focused_window";
const UPDATES: &str = "focused_window_updates";

fn settle(scene: &mut Scene) {
    let now = scene.state.last_tick;
    for frame in 1..=120 {
        scene
            .state
            .tick_animations_at(now + Duration::from_millis(frame * 16));
    }
}

fn focus_app(scene: &mut Scene) -> MappedApp {
    let app = map_wayland_toplevel(
        &mut scene.display,
        &mut scene.state,
        "fixture.private",
        "Secret title",
    );
    scene
        .state
        .dispatch(Action::FocusWindow { id: app.window_id });
    settle(scene);
    assert_eq!(scene.state.core.focused_window(), Some(app.window_id));
    app
}

struct Prompt {
    demo: Inspection,
    cli: Cli,
    decision: UnixStream,
    app: MappedApp,
    _broker: Process,
    dir: tempfile::TempDir,
}

impl Prompt {
    fn open() -> Self {
        Self::open_for(15, FIXED)
    }

    fn open_for(version: u32, alias: &str) -> Self {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("runtime");
        let mut demo = Inspection::with_version(version);
        let app = focus_app(&mut demo.scene);
        let broker = start_broker(&mut demo, dir.path(), Target::Window);
        let mut cli = connect(dir.path());
        cli.denied(json!({"id":11,"op":"ui.inspect","scope":"status_bar"}));
        cli.send(&snapshot(2, alias));
        let decision = wait_for_prompt(&mut demo.scene, &cli, alias);
        Self {
            demo,
            cli,
            decision,
            app,
            _broker: broker,
            dir,
        }
    }

    fn approve(&mut self) -> Value {
        approve_window(&mut self.demo, &mut self.cli, &mut self.decision)
    }
}

fn approve_window(demo: &mut Inspection, cli: &mut Cli, decision: &mut UnixStream) -> Value {
    demo.show();
    answer(decision, true);
    demo.scene.poll();
    assert!(!demo.scene.state.broker_activity);
    cli.pending();
    demo.hide();
    let scene = &mut demo.scene;
    let epoch = scene.state.broker_badge_epoch().expect("STOP badge");
    let first = scene.state.primary_output().expect("primary").id;
    scene
        .state
        .record_broker_badge_frames(|id| (id == first).then_some(epoch));
    scene.poll();
    cli.pending();
    scene.state.record_broker_badge_frames(|_| Some(epoch));
    scene.poll();
    assert!(scene.state.broker_badge_presented());
    let reply = cli.receive(&json!(2));
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(scene.shell.2.observations.is_empty());
    reply
}

enum Backend {
    Native,
    Xwayland,
}

fn wait_for_prompt(scene: &mut Scene, cli: &Cli, alias: &str) -> UnixStream {
    wait_for_window(scene, cli, alias, Backend::Native)
}

fn wait_for_window(scene: &mut Scene, cli: &Cli, alias: &str, backend: Backend) -> UnixStream {
    let deadline = Instant::now() + TIMEOUT;
    let shell = loop {
        let shell = &mut scene.shell.2;
        let pending = shell.window_consents.len()
            + shell.window_updates_consents.len()
            + shell.xwayland_window_consents.len()
            + shell.xwayland_window_updates_consents.len();
        if pending > 0 {
            assert_eq!(pending, 1);
            assert!(shell.consents.is_empty() && shell.launcher_consents.is_empty());
            break shell;
        }
        assert!(Instant::now() < deadline, "window consent event");
        scene.poll();
        scene.pump_bar();
        thread::sleep(Duration::from_millis(2));
    };
    let queue = match (backend, alias) {
        (Backend::Native, FIXED) => &mut shell.window_consents,
        (Backend::Native, UPDATES) => &mut shell.window_updates_consents,
        (Backend::Xwayland, FIXED) => &mut shell.xwayland_window_consents,
        (Backend::Xwayland, UPDATES) => &mut shell.xwayland_window_updates_consents,
        _ => panic!("unknown alias"),
    };
    let [(id, client, decision)] = std::mem::take(queue)
        .try_into()
        .expect("one window consent");
    assert_eq!(id, scene.bar_surface_id);
    let caller = socket_peercred(&client).expect("CLI credentials");
    assert_eq!(
        caller.pid.as_raw_nonzero().unsigned_abs().get(),
        cli.process.0.id()
    );
    UnixStream::from(decision)
}

fn answer(decision: &mut UnixStream, allow: bool) {
    decision
        .write_all(&[u8::from(allow)])
        .expect("mock decision");
    decision
        .shutdown(std::net::Shutdown::Write)
        .expect("close decision");
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_requires_all_stop_receipts_and_binds_one_caller() {
    let mut prompt = Prompt::open();
    let first = prompt.approve();
    let surface = first["surface"].as_str().expect("opaque surface");
    let window = first["window"].as_str().expect("opaque window");
    assert!(surface.starts_with('s'));
    assert!(window.starts_with('w'));
    assert_ne!(window, format!("w{}", prompt.app.window_id.0));
    assert_eq!(first["focused_window"], window);
    assert!(first["cursor"].is_u64());
    let text = first.to_string();
    for secret in [
        "fixture.private",
        "Secret title",
        "app_id",
        "title",
        "window_id",
        "output_id",
        "grant",
    ] {
        assert!(!text.contains(secret), "{text}");
    }
    let mut other = connect(prompt.dir.path());
    other.denied(snapshot(2, surface));
    let cli = &mut prompt.cli;
    cli.denied(snapshot(2, "focused_window"));
    cli.denied(snapshot(3, "other"));
    cli.denied(json!({"id":4,"op":"ui.inspect","scope":surface}));
    let mut delta = snapshot(5, surface);
    delta["changes_since"] = first["cursor"].clone();
    let compact = cli.request(delta);
    assert_eq!(compact["ok"], true);
    assert_eq!(compact["unchanged"], true);
    assert_eq!(compact["surface"], surface);
    assert_eq!(compact["cursor"], first["cursor"]);
    assert!(compact.get("window").is_none());
    prompt.demo.stop();
    prompt.demo.scene.poll();
    assert!(!prompt.demo.scene.state.broker_activity);
    cli.denied(snapshot(6, surface));
    cli.denied(snapshot(7, "focused_window"));
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_refuses_denial_and_approval_without_a_protected_commit() {
    for allow in [false, true] {
        let mut prompt = Prompt::open();
        if !allow {
            prompt.demo.show();
        }
        answer(&mut prompt.decision, allow);
        prompt.demo.scene.poll();
        refused(&prompt.cli.receive(&json!(2)));
        prompt.demo.hide();
        assert!(!prompt.demo.scene.state.broker_activity);
        prompt.cli.denied(snapshot(3, "focused_window"));
    }
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_cancels_pending_decision_on_cli_disconnect() {
    let mut prompt = Prompt::open();
    prompt.demo.show();
    drop(prompt.cli);
    prompt
        .decision
        .set_read_timeout(Some(TIMEOUT))
        .expect("timeout");
    prompt.demo.scene.poll();
    assert_eq!(prompt.decision.read(&mut [0]).expect("closed"), 0);
    prompt.demo.hide();
    assert!(!prompt.demo.scene.state.broker_activity);
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_window_refuses_same_named_replacement_during_approval() {
    for restore_focus in [false, true] {
        let mut prompt = Prompt::open();
        prompt.demo.show();
        let scene = &mut prompt.demo.scene;
        let replacement = focus_app(scene);
        assert_ne!(replacement.window_id, prompt.app.window_id);
        if restore_focus {
            scene.state.dispatch(Action::FocusWindow {
                id: prompt.app.window_id,
            });
            assert_eq!(
                scene.state.core.focused_window(),
                Some(prompt.app.window_id)
            );
        }
        answer(&mut prompt.decision, true);
        scene.poll();
        prompt.demo.hide();
        refused(&prompt.cli.receive(&json!(2)));
        assert!(!prompt.demo.scene.state.broker_activity);
        prompt.cli.denied(snapshot(3, "focused_window"));
    }
}

#[test]
fn broker_scene_window_readiness_requires_a_focused_window_and_capable_shell() {
    for version in [14, 15, 16, 17, 18] {
        let mut demo = Inspection::with_version(version);
        let scene = &mut demo.scene;
        scene.server.enable_window_consent_for_test();
        assert!(probe(&mut scene.server, &mut scene.state).is_empty());
        let _app = focus_app(scene);
        let expected = if version >= 15 { READY } else { &[] };
        assert_eq!(probe(&mut scene.server, &mut scene.state), expected);
    }
}
