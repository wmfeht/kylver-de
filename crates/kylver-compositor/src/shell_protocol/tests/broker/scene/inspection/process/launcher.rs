// SPDX-License-Identifier: MIT

use super::*;
use crate::focus::FocusTarget;
use kylver_protocol::automation::ControlState;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::KeyboardInteractivity;

fn inspect(id: u32, surface: &str) -> Value {
    json!({"id":id,"op":"ui.inspect","scope":surface})
}

fn mount_launcher(scene: &mut Scene) -> KylverShellPanelV1 {
    let (_, queue, client) = &scene.shell;
    let launcher = mount_panel(
        client,
        &queue.handle(),
        "launcher",
        PanelRole::Launcher,
        PanelLayer::Overlay,
    );
    launcher.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    launcher.set_visible(1);
    launcher.commit_frame(0, 1, 0, 0, 0, 2048, 128, 0, 255, 0);
    scene.pump_bar();
    launcher
}

fn launcher_panel(scene: &Scene) -> &crate::shell_protocol::ShellPanelRecord {
    scene
        .state
        .shell
        .panels()
        .find(|p| p.panel_key == "launcher")
        .expect("launcher")
}

fn launcher_prompt(scene: &mut Scene, cli: &Cli) -> UnixStream {
    let deadline = Instant::now() + TIMEOUT;
    while scene.shell.2.launcher_consents.is_empty() {
        assert!(Instant::now() < deadline, "launcher consent event");
        scene.poll();
        scene.pump_bar();
        thread::sleep(Duration::from_millis(2));
    }
    let shell = &mut scene.shell.2;
    assert!(shell.consents.is_empty());
    assert!(shell.window_consents.is_empty());
    assert!(shell.window_updates_consents.is_empty());
    let [(id, client, decision)] = std::mem::take(&mut shell.launcher_consents)
        .try_into()
        .expect("one launcher consent");
    assert_eq!(id, scene.bar_surface_id);
    let caller = socket_peercred(&client).expect("CLI credentials");
    assert_eq!(
        caller.pid.as_raw_nonzero().unsigned_abs().get(),
        cli.process.0.id()
    );
    UnixStream::from(decision)
}

fn results(two: bool) -> Vec<PanelNode> {
    let mut nodes = vec![
        button("Private search query"),
        PanelNode {
            node: 2,
            role: "option".into(),
            name: None,
            name_status: NameStatus::Redacted,
            actions: vec![],
            ..button("hidden")
        },
    ];
    if two {
        nodes.push(PanelNode {
            node: 3,
            role: "option".into(),
            bounds_logical: [2., 40., 80., 20.],
            states: vec![ControlState::Focused],
            ..button("Private first result")
        });
    }
    nodes.push(PanelNode {
        node: 4,
        role: "option".into(),
        bounds_logical: [2., if two { 80. } else { 40. }, 80., 20.],
        states: vec![ControlState::Selected, ControlState::Expanded],
        ..button("Private selected result")
    });
    nodes
}

struct Launcher {
    demo: Inspection,
    panel: KylverShellPanelV1,
    surface_id: u32,
    cli: Cli,
    _broker: Process,
    dir: tempfile::TempDir,
}

impl Launcher {
    fn open(version: u32) -> Self {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("runtime");
        let mut demo = Inspection::with_version(version);
        let panel = mount_launcher(&mut demo.scene);
        let surface_id = launcher_panel(&demo.scene).surface.id().protocol_id();
        assert_ne!(surface_id, demo.scene.bar_surface_id);
        demo.modal
            .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        let broker = start_broker(&mut demo, dir.path(), Target::Launcher);
        let mut cli = connect(dir.path());
        cli.denied(inspect(11, "status_bar"));
        cli.denied(snapshot(12, "focused_window_updates"));
        cli.send(&inspect(2, "launcher"));
        Self {
            demo,
            panel,
            surface_id,
            cli,
            _broker: broker,
            dir,
        }
    }

    fn approve(&mut self) -> Value {
        let decision = launcher_prompt(&mut self.demo.scene, &self.cli);
        self.demo.approve_decision(decision);
        self.demo.scene.set_pointer(None);
        self.cli.pending();
        let socket = self.demo.present_for(self.surface_id);
        self.send_frame(socket, 2, results(true));
        let view = self.cli.receive(&json!(2));
        assert_eq!(view["ok"], true, "{view}");
        assert_ne!(view["surface"], "launcher");
        view
    }

    fn send_frame(&mut self, socket: UnixDatagram, seq: u32, nodes: Vec<PanelNode>) {
        self.panel
            .commit_frame(0, seq, 0, 0, 0, 2048, 128, 0, 255, 0);
        self.demo.scene.pump_bar();
        let mut tree = self.demo.scene.tree(seq);
        tree.wl_surface_id = self.surface_id;
        tree.size_logical = [1920, 1080];
        tree.semantic_revision = u64::from(seq);
        tree.nodes = nodes;
        socket
            .send(&observation::encode(&tree))
            .expect("launcher tree");
        self.demo.scene.poll();
    }

    fn refresh(&mut self, seq: u32, nodes: Vec<PanelNode>) {
        self.demo.scene.poll();
        self.demo.scene.pump_bar();
        let socket = self.demo.take_observation_for(self.surface_id);
        self.send_frame(socket, seq, nodes);
    }
}

fn check_selection(cli: &mut Cli, id: u32, view: &Value, count: usize, pointer: bool) -> Value {
    assert_eq!(view["ok"], true, "{view}");
    let surface = view["surface"].as_str().expect("opaque surface");
    let controls = view["controls"].as_array().expect("rows");
    assert_eq!(controls.len(), count);
    assert!(!view.to_string().contains("Private"));
    for control in controls {
        assert_eq!(control["role"], "option");
        assert_eq!(control["name_status"], "missing");
        assert!(control["name"].is_null());
        assert_eq!(control["actions"], json!([]));
        assert!(control["ref"].is_string());
    }
    if count == 2 {
        assert_eq!(controls[0]["states"], json!([]));
    }
    let selected = &controls[count - 1];
    assert_eq!(selected["states"], json!(["selected"]));
    let scene = cli.request(snapshot(id, surface));
    assert_eq!(scene["ok"], true, "{scene}");
    assert_eq!(scene["selected_item"], selected["ref"]);
    assert_eq!(scene["frame_id"], view["frame_id"]);
    assert_eq!(scene.get("focused_window"), Some(&Value::Null));
    let owner = json!({"kind":"panel","surface":surface,"ref":surface});
    assert_eq!(scene["keyboard_owner"], owner);
    assert_eq!(
        scene["pointer_target"],
        if pointer { owner } else { Value::Null }
    );
    scene
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_launcher_follows_selection_through_hover_and_removal() {
    let mut launcher = Launcher::open(17);
    let first = launcher.approve();
    let surface = first["surface"].as_str().expect("opaque surface");
    check_selection(&mut launcher.cli, 3, &first, 2, false);

    let target = FocusTarget::ShellPanel(launcher_panel(&launcher.demo.scene).surface.clone());
    launcher.demo.scene.set_pointer(Some(target));
    launcher.refresh(3, results(true));
    let hover = launcher.cli.request(inspect(4, surface));
    let hovered = check_selection(&mut launcher.cli, 5, &hover, 2, true);
    assert_ne!(first["frame_id"], hover["frame_id"]);
    assert_eq!(
        first["controls"][1]["bounds_logical"],
        hover["controls"][1]["bounds_logical"]
    );

    launcher.demo.scene.state.structural_revision += 1;
    launcher.refresh(4, results(false));
    let latest = launcher.cli.request(inspect(6, surface));
    let changed = check_selection(&mut launcher.cli, 7, &latest, 1, true);
    assert_eq!(
        latest["structural_revision"],
        launcher.demo.scene.state.structural_revision
    );
    assert_ne!(latest["structural_revision"], hover["structural_revision"]);
    assert_ne!(changed["cursor"], hovered["cursor"]);
    assert_ne!(changed["selected_item"], hovered["selected_item"]);
    assert_eq!(
        latest["controls"][0]["bounds_logical"],
        hover["controls"][0]["bounds_logical"]
    );
    launcher.demo.stop();
    launcher.demo.scene.poll();
    assert!(!launcher.demo.scene.state.broker_activity);
    launcher.cli.denied(snapshot(8, surface));
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_launcher_approval_is_private_and_ends_on_hide_even_if_reopened() {
    let mut launcher = Launcher::open(17);
    let first = launcher.approve();
    let surface = first["surface"].as_str().expect("opaque surface");
    connect(launcher.dir.path()).denied(snapshot(2, surface));
    launcher.cli.denied(inspect(3, "status_bar"));
    launcher.cli.denied(snapshot(4, "focused_window"));
    check_selection(&mut launcher.cli, 5, &first, 2, false);
    launcher.panel.set_visible(0);
    launcher.panel.set_visible(1);
    launcher.demo.scene.pump_bar();
    assert!(launcher_panel(&launcher.demo.scene).visible);
    launcher.demo.scene.poll();
    assert!(!launcher.demo.scene.state.broker_activity);
    launcher.cli.denied(snapshot(6, surface));
}

#[test]
fn broker_scene_launcher_readiness_requires_visible_launcher_and_v17() {
    for version in [16, 17, 18] {
        let mut demo = Inspection::with_version(version);
        let scene = &mut demo.scene;
        scene.server.enable_launcher_consent_for_test();
        assert!(probe(&mut scene.server, &mut scene.state).is_empty());
        let launcher = mount_launcher(scene);
        let expected = if version >= 17 { READY } else { &[] };
        assert_eq!(probe(&mut scene.server, &mut scene.state), expected);
        launcher.set_visible(0);
        scene.pump_bar();
        assert!(probe(&mut scene.server, &mut scene.state).is_empty());
    }
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_launcher_refuses_v16_without_a_fallback_prompt() {
    let mut launcher = Launcher::open(16);
    let scene = &mut launcher.demo.scene;
    refused(&receive(scene, &mut launcher.cli, 2));
    scene.pump_bar();
    let shell = &scene.shell.2;
    assert!(shell.consents.is_empty());
    assert!(shell.window_consents.is_empty());
    assert!(shell.window_updates_consents.is_empty());
    assert!(shell.launcher_consents.is_empty());
    assert!(shell.observations.is_empty());
    assert!(!scene.state.broker_activity);
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_launcher_denial_prevents_observation_and_retry() {
    let mut launcher = Launcher::open(17);
    let mut decision = launcher_prompt(&mut launcher.demo.scene, &launcher.cli);
    launcher.demo.show();
    decision.write_all(&[0]).expect("mock denial");
    drop(decision);
    launcher.demo.scene.poll();
    refused(&launcher.cli.receive(&json!(2)));
    launcher.demo.hide();
    launcher.cli.denied(inspect(3, "launcher"));
    assert!(launcher.demo.scene.shell.2.observations.is_empty());
    assert!(!launcher.demo.scene.state.broker_activity);
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_launcher_limits_reads_across_refreshes_and_rejects_actions() {
    let mut launcher = Launcher::open(17);
    let first = launcher.approve();
    let surface = first["surface"].as_str().expect("opaque surface");
    let selected = &first["controls"][1];
    let mutation = launcher.cli.request(json!({
        "id":13,"op":"ui.act","ref":selected["ref"],"action":"click",
        "request_id":"one","expected_revision":selected["revision"]
    }));
    refused(&mutation);
    assert_eq!(mutation["delivered"], false);
    for id in 3..=9 {
        if id == 6 {
            launcher.demo.scene.state.structural_revision += 1;
            launcher.refresh(3, results(false));
        }
        let reply = launcher.cli.request(snapshot(id, surface));
        assert_eq!(reply["ok"], true, "{reply}");
        assert!(reply["selected_item"].is_string());
        assert_eq!(reply["selected_item"] == selected["ref"], id < 6);
    }
    launcher.cli.denied(snapshot(10, surface));
    launcher.demo.scene.poll();
    assert!(!launcher.demo.scene.state.broker_activity);
}
