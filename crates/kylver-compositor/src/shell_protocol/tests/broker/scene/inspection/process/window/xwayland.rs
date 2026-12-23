// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use kylver_protocol::ipc::SceneTarget;
use smithay::reexports::x11rb::{
    self, COPY_FROM_PARENT,
    connection::Connection as _,
    protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, PropMode, WindowClass},
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use super::*;
use crate::{focus::FocusTarget, xwayland::XWaylandHost};

struct Desktop {
    demo: Inspection,
    host: XWaylandHost,
    client: RustConnection,
    root: u32,
    xid: u32,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.host.shutdown(&mut self.demo.scene.state);
    }
}

fn pump_x11(scene: &mut Scene, host: &mut XWaylandHost, ready: impl Fn(&KylverState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(&scene.state) {
        assert!(Instant::now() < deadline, "private XWayland timed out");
        scene
            .display
            .dispatch_clients(&mut scene.state)
            .expect("dispatch");
        host.dispatch(&mut scene.state);
        scene.display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(5));
    }
}

impl Desktop {
    fn open(version: u32) -> Self {
        let mut demo = Inspection::with_version(version);
        let scene = &mut demo.scene;
        scene.state.suppress_activation_env = true;
        let mut host = XWaylandHost::start(&mut scene.state).expect("start private XWayland");
        pump_x11(scene, &mut host, |s| s.xwayland_display.is_some());
        let name = scene.state.xwayland_display.as_deref().expect("display");
        let (client, screen) = x11rb::connect(Some(name)).expect("private display");
        let root = client.setup().roots[screen].root;
        let xid = client.generate_id().expect("XID");
        Self {
            demo,
            host,
            client,
            root,
            xid,
        }
    }

    fn map(&mut self) -> WindowId {
        self.map_window(self.xid)
    }

    fn map_window(&mut self, xid: u32) -> WindowId {
        let client = &self.client;
        client
            .create_window(
                0,
                xid,
                self.root,
                0,
                0,
                480,
                320,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::default().background_pixel(0x123456),
            )
            .expect("create");
        for (atom, value) in [
            (AtomEnum::WM_NAME, "Secret title"),
            (AtomEnum::WM_CLASS, "instance\0fixture.private\0"),
        ] {
            client
                .change_property8(
                    PropMode::REPLACE,
                    xid,
                    atom,
                    AtomEnum::STRING,
                    value.as_bytes(),
                )
                .expect("property");
        }
        client.map_window(xid).expect("map");
        client.flush().expect("flush");
        let scene = &mut self.demo.scene;
        pump_x11(scene, &mut self.host, |s| {
            s.x11_to_window
                .get(&xid)
                .is_some_and(|id| s.windows[id].wl_surface().is_some())
        });
        settle(scene);
        let state = &scene.state;
        let id = state.x11_to_window[&xid];
        let x11 = state.windows[&id].as_x11().expect("managed");
        assert_eq!(x11.title(), "Secret title");
        assert_eq!(x11.class(), "fixture.private");
        assert_eq!(state.core.focused_window(), Some(id));
        assert_eq!(
            state.keyboard.current_focus(),
            Some(FocusTarget::X11(x11.clone()))
        );
        id
    }

    fn replace(&mut self, id: WindowId) -> WindowId {
        let xid = self.xid;
        self.client.destroy_window(xid).expect("destroy");
        self.client.flush().expect("flush");
        pump_x11(&mut self.demo.scene, &mut self.host, |s| {
            !s.x11_to_window.contains_key(&xid)
        });
        let replacement = self.map();
        assert_ne!(replacement, id);
        replacement
    }
}

#[test]
fn broker_scene_xwayland_readiness_requires_the_current_server_and_explicit_mode() {
    if !Path::new("/usr/bin/Xwayland").exists() {
        return;
    }
    let mut desktop = Desktop::open(18);
    desktop.map();
    let scene = &mut desktop.demo.scene;
    scene.server.enable_xwayland_window_consent_for_test();
    assert_eq!(probe(&mut scene.server, &mut scene.state), READY);
    let client = scene.state.xwayland_client.take().expect("XWayland client");
    assert!(probe(&mut scene.server, &mut scene.state).is_empty());
    scene.state.xwayland_client = Some(client);
    assert_eq!(probe(&mut scene.server, &mut scene.state), READY);
    let _native = focus_app(scene);
    assert!(probe(&mut scene.server, &mut scene.state).is_empty());
}

impl Desktop {
    fn broker(&mut self, target: Target) -> (tempfile::TempDir, Process) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("runtime");
        let broker = start_broker(&mut self.demo, dir.path(), target);
        (dir, broker)
    }

    fn request(&mut self, dir: &Path, alias: &str) -> (Cli, UnixStream) {
        let mut cli = connect(dir);
        cli.send(&snapshot(2, alias));
        let decision = wait_for_window(&mut self.demo.scene, &cli, alias, Backend::Xwayland);
        (cli, decision)
    }

    fn approve(&mut self, dir: &Path, alias: &str) -> (Cli, Value) {
        let (mut cli, mut decision) = self.request(dir, alias);
        let first = approve_window(&mut self.demo, &mut cli, &mut decision);
        self.check_snapshot(&first);
        (cli, first)
    }

    fn check_snapshot(&self, view: &Value) {
        let state = &self.demo.scene.state;
        let id = state.x11_to_window[&self.xid];
        let snapshot = state.compositor_snapshot();
        let summary = snapshot
            .windows
            .iter()
            .find(|w| w.id == id.0)
            .expect("managed window");
        let target = Some(SceneTarget::Window { window_id: id.0 });
        assert!(summary.focused);
        assert_eq!(snapshot.keyboard_owner, target);
        let surface = view["surface"].as_str().expect("surface");
        let window = view["window"].as_str().expect("window");
        assert!(surface.starts_with('s') && window.starts_with('w'));
        assert_ne!(window, format!("w{}", id.0));
        assert_ne!(window, format!("w{}", self.xid));
        assert!(view["cursor"].is_u64());
        let input = json!({"kind":"window","surface":surface,"ref":window});
        let scale = state.primary_output().expect("primary").info.scale_120;
        assert_eq!(
            view,
            &json!({
                "id": view["id"], "ok": true, "cursor": view["cursor"],
                "surface": surface, "window": window, "focused_window": window,
                "structural_revision": snapshot.structural_revision,
                "bounds_logical": summary.geometry, "scale_120": scale,
                "keyboard_owner": input, "pointer_target": (snapshot.pointer_target == target).then_some(&input),
                "blocking_modal": null, "selected_item": null,
            })
        );
    }

    fn check_revoked(&mut self, cli: &mut Cli, surface: &str) {
        let scene = &mut self.demo.scene;
        scene.poll();
        assert!(!scene.state.broker_activity);
        cli.denied(snapshot(7, surface));
        cli.denied(snapshot(8, UPDATES));
    }
}

#[test]
#[ignore = "run mise run test-panel-inspection with Xwayland installed"]
fn panel_process_xwayland_replacement_needs_fresh_consent_despite_identical_xid() {
    let mut desktop = Desktop::open(18);
    let peer = desktop.client.generate_id().expect("peer XID");
    let other = desktop.map_window(peer);
    let original = desktop.map();
    let windows = desktop.demo.scene.state.window_summaries();
    let bounds = |id: WindowId| {
        windows
            .iter()
            .find(|w| w.id == id.0)
            .expect("mapped")
            .geometry
    };
    assert_ne!(bounds(other), bounds(original));
    let (dir, _broker) = desktop.broker(Target::Xwayland);
    let (mut cli, first) = desktop.approve(dir.path(), FIXED);
    let surface = first["surface"].as_str().expect("surface");
    cli.denied(snapshot(3, UPDATES));
    assert_eq!(cli.request(snapshot(4, surface))["window"], first["window"]);

    // The old XID is destroyed and reused on the same connection between broker polls.
    let replacement = desktop.replace(original);
    desktop.check_revoked(&mut cli, surface);
    let (mut fresh, second) = desktop.approve(dir.path(), UPDATES);
    let current = second["surface"].as_str().expect("replacement surface");
    assert_ne!(current, surface);
    assert_ne!(second["window"], first["window"]);
    fresh.denied(snapshot(3, surface));

    let scene = &mut desktop.demo.scene;
    scene
        .state
        .dispatch(Action::ToggleFloating { id: replacement });
    settle(scene);
    fresh.send(&snapshot(4, current));
    let changed = receive(scene, &mut fresh, 4);
    updates::assert_fresh(&second, &changed);
    desktop.check_snapshot(&changed);
    assert_ne!(changed["bounds_logical"], second["bounds_logical"]);
    desktop.replace(replacement);
    desktop.check_revoked(&mut fresh, current);
}

#[test]
#[ignore = "run mise run test-panel-inspection with Xwayland installed"]
fn panel_process_xwayland_revokes_on_replacement_during_prompt_and_lost_association() {
    let mut desktop = Desktop::open(18);
    let original = desktop.map();
    let (dir, _broker) = desktop.broker(Target::Xwayland);
    let (mut cli, mut decision) = desktop.request(dir.path(), UPDATES);
    desktop.demo.show();
    let replacement = desktop.replace(original);
    answer(&mut decision, true);
    desktop.demo.scene.poll();
    desktop.demo.hide();
    refused(&cli.receive(&json!(2)));
    assert!(!desktop.demo.scene.state.broker_activity);

    let (mut fresh, first) = desktop.approve(dir.path(), UPDATES);
    let state = &mut desktop.demo.scene.state;
    let surface = state.windows[&replacement]
        .wl_surface()
        .expect("associated surface");
    assert_eq!(
        state.surface_to_window.remove(&surface.id()),
        Some(replacement)
    );
    desktop.check_revoked(&mut fresh, first["surface"].as_str().expect("surface"));
}

#[test]
#[ignore = "run mise run test-panel-inspection with Xwayland installed"]
fn panel_process_xwayland_has_no_native_or_legacy_fallback() {
    for (version, target) in [(17, Target::Xwayland), (18, Target::Window)] {
        let mut desktop = Desktop::open(version);
        desktop.map();
        let (dir, _broker) = desktop.broker(target);
        let scene = &mut desktop.demo.scene;
        assert!(probe(&mut scene.server, &mut scene.state).is_empty());
        for alias in [FIXED, UPDATES] {
            let mut cli = connect(dir.path());
            cli.send(&snapshot(2, alias));
            refused(&receive(scene, &mut cli, 2));
            scene.pump_bar();
            let shell = &scene.shell.2;
            assert!(shell.window_consents.is_empty() && shell.window_updates_consents.is_empty());
            assert!(
                shell.xwayland_window_consents.is_empty()
                    && shell.xwayland_window_updates_consents.is_empty()
            );
            assert!(!scene.state.broker_activity);
        }
    }
}
