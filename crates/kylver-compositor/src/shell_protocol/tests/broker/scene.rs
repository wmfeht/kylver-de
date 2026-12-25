// SPDX-License-Identifier: MIT

#[cfg(debug_assertions)]
mod activity;
mod badge;
mod bar;
mod consent;
mod coverage;
#[cfg(debug_assertions)]
mod inspection;
mod observation;
mod routing;

use std::io::{BufReader, ErrorKind, Read, Write};
use std::time::Instant;

use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::broker::scene::{
    Event, FRAME_BYTES, HANDSHAKE, InspectPanel, VERSION, path,
};
use kylver_protocol::wayland::client::kylver_shell_panel_v1::KylverShellPanelV1;
use smithay::reexports::wayland_server::{Display, Resource};
use wayland_client::{Connection, EventQueue, Proxy};

use super::super::hdr::HdrShellClient;
use super::*;

struct Scene {
    _dir: tempfile::TempDir,
    server: IpcServer,
    state: KylverState,
    display: Display<KylverState>,
    shell: (Connection, EventQueue<HdrShellClient>, HdrShellClient),
    bar: KylverShellPanelV1,
    bar_surface_id: u32,
    scope: InspectPanel,
}

fn open(server: &IpcServer) -> UnixStream {
    let peer = UnixStream::connect(path(server.socket_path())).expect("channel");
    peer.set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    peer
}

fn event(peer: &UnixStream) -> Event {
    read_frame(&mut BufReader::new(peer), FRAME_BYTES)
        .expect("valid frame")
        .expect("event")
}

impl Scene {
    fn new() -> Self {
        Self::with_version(10)
    }

    fn with_version(version: u32) -> Self {
        let (dir, mut display, mut state, ..) = make_hdr_state("broker-scene");
        let server = trusted_server(dir.path());
        let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, version);
        let qh = queue.handle();
        let compositor = client.compositor.as_ref().expect("compositor");
        let manager = client.manager.as_ref().expect("manager");
        let surface = compositor.create_surface(&qh, ());
        let bar = manager.create_panel(
            &surface,
            None,
            PanelRole::Bar,
            PanelLayer::Bar,
            "bar".to_owned(),
            &qh,
            (),
        );
        bar.set_geometry(12, 34, 320, 30);
        bar.set_visible(1);
        pump(
            (&mut display, &mut state),
            (&conn, &mut queue, &mut client),
            4,
        );
        let panel = state
            .shell
            .panels()
            .find(|p| p.panel_key == "bar")
            .expect("bar");
        let scope = InspectPanel {
            version: VERSION,
            grant: 9.try_into().expect("nonzero"),
            panel: panel.id.0.try_into().expect("nonzero"),
        };
        Self {
            _dir: dir,
            server,
            state,
            display,
            shell: (conn, queue, client),
            bar,
            bar_surface_id: surface.id().protocol_id(),
            scope,
        }
    }

    fn commit_bar(&mut self, seq: u32) {
        self.bar.commit_frame(0, seq, 0, 0, 0, 2048, 128, 0, 255, 0);
        self.pump_bar();
    }

    fn pump_bar(&mut self) {
        let (conn, queue, client) = &mut self.shell;
        pump(
            (&mut self.display, &mut self.state),
            (conn, queue, client),
            4,
        );
    }

    fn panel_mut(&mut self) -> &mut crate::shell_protocol::ShellPanelRecord {
        self.state
            .shell
            .panel_mut(kylver_gpu::PanelId(self.scope.panel.get()))
            .expect("panel")
    }

    fn grant(&mut self) {
        self.server.grant_panel_for_test(
            &self.state,
            self.scope,
            Instant::now() + Duration::from_secs(5),
        );
    }

    fn poll(&mut self) {
        self.server.poll(&mut self.state);
    }

    fn inspect(&mut self, scope: InspectPanel) -> UnixStream {
        let mut peer = open(&self.server);
        write_frame(&mut peer, &scope, FRAME_BYTES).expect("send");
        self.poll();
        peer
    }

    fn subscribe(&mut self) -> UnixStream {
        self.grant();
        let peer = self.inspect(self.scope);
        let Event::Panel(scene) = event(&peer) else {
            panic!("no scene");
        };
        let panel = self
            .state
            .shell
            .panel(kylver_gpu::PanelId(self.scope.panel.get()))
            .expect("panel");
        assert_eq!(scene.scope, self.scope);
        assert_eq!(scene.wl_surface_id, panel.surface.id().protocol_id());
        assert_eq!(
            scene.output_id,
            u64::from(self.state.core.focused_output().0)
        );
        assert_eq!(
            scene.output_epoch,
            u64::from(self.state.output_management.serial())
        );
        assert_eq!(scene.origin_logical, [12, 34]);
        assert_eq!(scene.size_logical, [320, 30]);
        assert_eq!(scene.structural_revision, self.state.structural_revision);
        assert_eq!(
            scene.shell_generation,
            self.state.shell.manager_connect_seq()
        );
        peer
    }

    fn protect(&mut self) {
        let (conn, queue, client) = &mut self.shell;
        let modal = mount_panel(
            client,
            &queue.handle(),
            "private",
            PanelRole::Modal,
            PanelLayer::Overlay,
        );
        modal.set_protected(1);
        modal.set_visible(1);
        pump(
            (&mut self.display, &mut self.state),
            (conn, queue, client),
            4,
        );
        assert!(self.state.capture_blocked());
    }
}

fn revoked(mut peer: UnixStream) {
    let mut bytes = Vec::new();
    peer.read_to_end(&mut bytes).expect("closed");
    assert_eq!(bytes, b"{\"event\":\"revoked\"}\n");
}

#[cfg(debug_assertions)]
#[test]
fn broker_scene_panel_readiness_requires_a_committed_idle_bar_and_consent_manager() {
    for version in [12, 13, 14] {
        let mut scene = Scene::with_version(version);
        scene.server.enable_panel_consent_for_test();
        let _modal = mount_panel(
            &scene.shell.2,
            &scene.shell.1.handle(),
            "luau-modal",
            PanelRole::Modal,
            PanelLayer::Overlay,
        );
        let output = scene.state.primary_output().expect("output").id;
        let bar = scene.panel_mut();
        bar.output_id = Some(output);
        bar.output_name = Some("DP-1".into());
        bar.panel_key = "bar:DP-1".into();
        scene.pump_bar();
        assert!(probe(&mut scene.server, &mut scene.state).is_empty());

        scene.commit_bar(1);
        let expected = if version == 14 { READY } else { &[] };
        assert_eq!(probe(&mut scene.server, &mut scene.state), expected);
        scene.state.track_renderer_buffers = true;
        scene.commit_bar(2);
        assert!(probe(&mut scene.server, &mut scene.state).is_empty());
        scene.state.track_renderer_buffers = false;
        scene.commit_bar(3);
        assert_eq!(probe(&mut scene.server, &mut scene.state), expected);
    }
}

#[test]
fn broker_scene_requires_an_exact_single_use_panel_lease() {
    let mut scene = Scene::new();
    revoked(scene.inspect(scene.scope));
    scene.grant();
    let mut scope = scene.scope;
    scope.panel = 37.try_into().expect("panel");
    revoked(scene.inspect(scope));
    let peer = scene.inspect(scene.scope);
    assert!(matches!(event(&peer), Event::Panel(_)));
    revoked(scene.inspect(scene.scope));
    drop(peer);
    scene.poll();
    assert!(!scene.server.has_active_io());
    scene
        .server
        .grant_panel_for_test(&scene.state, scene.scope, Instant::now());
    revoked(scene.inspect(scene.scope));
}

#[test]
fn broker_scene_revokes_on_frame_or_geometry_change_without_structural_change() {
    let mut scene = Scene::new();
    let revision = scene.state.structural_revision;
    scene.commit_bar(3);
    let peer = scene.subscribe();
    scene.commit_bar(4);
    scene.poll();
    revoked(peer);

    let peer = scene.subscribe();
    scene.panel_mut().geometry.x += 1;
    scene.poll();
    revoked(peer);
    assert_eq!(scene.state.structural_revision, revision);
}

#[test]
fn broker_scene_refuses_pending_replacements_before_renderer_ingestion() {
    let mut scene = Scene::new();
    scene.commit_bar(1);
    let peer = scene.subscribe();
    scene.state.track_renderer_buffers = true;
    scene.commit_bar(2);
    let panel = scene.panel_mut();
    assert_eq!(panel.last_frame_seq, Some(1));
    assert_eq!(panel.pending_commit.map(|meta| meta.frame_seq), Some(2));
    scene.poll();
    revoked(peer);

    scene.grant();
    revoked(scene.inspect(scene.scope));

    scene.state.track_renderer_buffers = false;
    scene.commit_bar(3);
    scene.grant();
    let peer = scene.inspect(scene.scope);
    let Event::Panel(panel) = event(&peer) else {
        panic!("no committed scene");
    };
    assert_eq!(panel.last_frame_seq, Some(3));
}

#[test]
fn broker_scene_revokes_on_output_reconfiguration_and_refuses_stale_panel_scale() {
    let mut scene = Scene::new();
    let peer = scene.subscribe();
    let id = scene.state.core.focused_output();
    scene
        .state
        .outputs
        .get_mut(id)
        .expect("output")
        .info
        .transform = 2;
    scene.state.sync_output_management();
    scene.poll();
    revoked(peer);

    scene
        .state
        .outputs
        .get_mut(id)
        .expect("output")
        .info
        .scale_120 += 30;
    scene.grant();
    revoked(scene.inspect(scene.scope));
}

#[test]
fn broker_scene_refuses_panels_from_a_different_manager_client() {
    let mut scene = Scene::new();
    let original = scene.state.shell.managers[0].1.clone();
    let _replacement = connect_client(&mut scene.display, &mut scene.state, 10);
    scene.state.shell.remove_manager(&original);
    assert!(scene.state.shell.supports_protection());
    assert!(scene.panel_mut().surface.is_alive());
    scene.grant();
    revoked(scene.inspect(scene.scope));
}

#[test]
fn broker_scene_revokes_on_lock_protection_and_shell_exit() {
    let mut scene = Scene::new();
    let peer = scene.subscribe();
    scene.state.dispatch(Action::LockSession);
    scene.poll();
    revoked(peer);
    revoked(scene.inspect(scene.scope));

    let mut scene = Scene::new();
    let peer = scene.subscribe();
    scene.protect();
    scene.poll();
    revoked(peer);
    scene.grant();
    revoked(scene.inspect(scene.scope));

    let mut scene = Scene::new();
    let peer = scene.subscribe();
    drop(scene.shell);
    scene
        .display
        .dispatch_clients(&mut scene.state)
        .expect("disconnect");
    scene.server.poll(&mut scene.state);
    revoked(peer);
}

#[test]
fn broker_scene_suppresses_partial_request_after_protection() {
    let mut scene = Scene::new();
    scene.grant();
    let mut peer = open(&scene.server);
    let msg = serde_json::to_vec(&scene.scope).expect("scope");
    peer.write_all(&msg).expect("partial");
    scene.poll();
    assert!(scene.server.has_active_io());
    scene.protect();
    peer.write_all(b"\n").expect("delimiter");
    scene.poll();
    revoked(peer);
}

fn closed(mut stream: UnixStream) {
    match stream.read(&mut [0]) {
        Ok(0) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("unexpected bytes {other:?}"),
    }
}

#[test]
fn broker_scene_refuses_malformed_and_untrusted_clients_and_bounds_stalls() {
    let mut scene = Scene::new();
    let mut other = IpcServer::bind_with_broker(
        scene._dir.path().join("other"),
        Some(Path::new("/usr/bin/false")),
    )
    .expect("server");
    other.grant_panel_for_test(&scene.state, scene.scope, Instant::now() + HANDSHAKE);
    let mut peer = open(&other);
    write_frame(&mut peer, &scene.scope, FRAME_BYTES).expect("send");
    other.poll(&mut scene.state);
    closed(peer);

    scene.grant();
    for input in [
        b"{}\n".as_slice(),
        b"{\"panel\":1,\"grant\":9,\"version\":1,\"extra\":true}\n",
        b"{\"panel\":1,\"grant\":9,\"version\":1,\"version\":1}\n",
        &[b'x'; FRAME_BYTES],
    ] {
        let mut stream = open(&scene.server);
        stream.write_all(input).expect("send");
        scene.poll();
        closed(stream);
    }
    let stalled = open(&scene.server);
    scene.poll();
    assert!(scene.server.has_active_io());
    assert_eq!(probe(&mut scene.server, &mut scene.state), READY);
    std::thread::sleep(HANDSHAKE);
    scene.poll();
    closed(stalled);
    assert!(!scene.server.has_active_io());
    let socket = path(scene.server.socket_path());
    drop(scene);
    assert!(!socket.exists());
}

mod stop {
    use super::*;
    use crate::backend::nested::{NestedEvent, NestedInputAdapter};
    use winit::{
        event::ElementState::{self, Pressed, Released},
        keyboard::{
            KeyCode::{self, Escape, SuperLeft, SuperRight},
            PhysicalKey,
        },
    };

    fn key(scene: &mut Scene, key: KeyCode, transition: ElementState) -> bool {
        let mut adapter = NestedInputAdapter::new(800, 600, false);
        let Some(NestedEvent::Input(input)) = adapter.translate_keyboard_input(
            PhysicalKey::Code(key),
            transition,
            false,
            false,
            5000,
        ) else {
            panic!("expected a keyboard event")
        };
        scene.server.intercept_broker_stop(&scene.state, &input)
    }

    #[test]
    fn broker_scene_stop_tracks_super_and_escape_per_keyboard() {
        use smithay::backend::input::KeyState;
        let mut scene = Scene::new();
        let peer = scene.subscribe();
        let mut send = |keyboard: &str, code: u32, transition| {
            scene
                .server
                .intercept_broker_key(&scene.state, (code + 8).into(), transition, || {
                    keyboard.to_owned()
                })
        };
        const SUPER: u32 = 125;
        const ESC: u32 = 1;
        assert!(!send("event1", SUPER, KeyState::Pressed));
        assert!(!send("event2", SUPER, KeyState::Pressed));
        assert!(!send("event1", SUPER, KeyState::Released));
        assert!(send("event2", ESC, KeyState::Pressed));
        revoked(peer);
        assert!(!send("event1", ESC, KeyState::Pressed));
        assert!(!send("event1", ESC, KeyState::Released));
        assert!(send("event2", ESC, KeyState::Released));
        assert!(!send("event2", SUPER, KeyState::Released));
        assert!(!send("event2", ESC, KeyState::Pressed));
        assert!(!send("event2", ESC, KeyState::Released));
    }

    #[test]
    fn broker_scene_stop_forgets_removed_keyboard_before_id_reuse() {
        use crate::backend::nested::{NestedInputBackend, NestedInputDevice};
        use smithay::backend::input::InputEvent;

        let mut scene = Scene::new();
        let peer = scene.subscribe();
        assert!(!key(&mut scene, SuperLeft, Pressed));
        let removed = InputEvent::<NestedInputBackend>::DeviceRemoved {
            device: NestedInputDevice,
        };
        assert!(!scene.server.intercept_broker_stop(&scene.state, &removed));
        revoked(peer);

        let _fresh = scene.subscribe();
        assert!(!key(&mut scene, Escape, Pressed));
        assert!(!key(&mut scene, Escape, Released));
        assert!(scene.server.has_active_io());
    }

    #[test]
    fn broker_scene_stop_revokes_watch_before_next_poll_and_swallows_release() {
        let mut scene = Scene::new();
        let peer = scene.subscribe();
        assert!(!key(&mut scene, SuperLeft, Pressed));
        assert!(key(&mut scene, Escape, Pressed));
        revoked(peer);
        assert!(!scene.server.has_active_io());
        assert!(key(&mut scene, Escape, Pressed));
        assert!(!key(&mut scene, SuperLeft, Released));
        assert!(key(&mut scene, Escape, Released));
        assert!(!key(&mut scene, Escape, Pressed));
        assert!(!key(&mut scene, Escape, Released));
        revoked(scene.inspect(scene.scope));
    }

    #[test]
    fn broker_scene_stop_closes_partial_readers_and_spends_unclaimed_lease() {
        let mut scene = Scene::new();
        scene.grant();
        let mut peer = open(&scene.server);
        peer.write_all(b"{").expect("partial");
        scene.poll();
        assert!(scene.server.has_active_io());
        assert!(!key(&mut scene, SuperRight, Pressed));
        assert!(key(&mut scene, Escape, Pressed));
        closed(peer);
        assert!(!scene.server.has_active_io());
        revoked(scene.inspect(scene.scope));
        assert!(key(&mut scene, Escape, Released));
        assert!(!key(&mut scene, Escape, Pressed));
    }

    #[test]
    fn broker_scene_stop_handles_interrupted_release() {
        for released in [true, false] {
            let mut scene = Scene::new();
            scene.grant();
            assert!(!key(&mut scene, SuperLeft, Pressed));
            assert!(key(&mut scene, Escape, Pressed));
            scene.server.suspend_broker(&scene.state);
            if released {
                assert!(key(&mut scene, Escape, Released));
            }
            assert!(!key(&mut scene, Escape, Pressed));
            assert!(!key(&mut scene, Escape, Released));
        }
    }

    #[test]
    fn broker_scene_stop_passes_through_inactive_chords_and_plain_escape() {
        let mut scene = Scene::new();
        assert!(!key(&mut scene, SuperRight, Pressed));
        assert!(!key(&mut scene, Escape, Pressed));
        assert!(!key(&mut scene, Escape, Released));
        assert!(!key(&mut scene, SuperRight, Released));
        let peer = scene.subscribe();
        assert!(!key(&mut scene, Escape, Pressed));
        assert!(!key(&mut scene, Escape, Released));
        scene.poll();
        assert!(scene.server.has_active_io());
        assert!(!key(&mut scene, SuperLeft, Pressed));
        scene.server.suspend_broker(&scene.state);
        revoked(peer);
        revoked(scene.inspect(scene.scope));
        let _fresh = scene.subscribe();
        assert!(!key(&mut scene, Escape, Pressed));
        assert!(scene.server.has_active_io());
    }
}

#[test]
fn broker_scene_badge_tracks_access_without_exposing_partial_requests() {
    let mut scene = Scene::new();
    let peer = open(&scene.server);
    scene.poll();
    assert!(!scene.state.broker_activity);
    drop(peer);
    scene.grant();
    assert!(scene.server.needs_poll(&scene.state));
    assert!(scene.server.poll(&mut scene.state));
    assert!(scene.state.broker_activity);
    assert!(!scene.server.poll(&mut scene.state));
    let peer = scene.inspect(scene.scope);
    assert!(matches!(event(&peer), Event::Panel(_)));
    assert!(scene.state.broker_activity);
    scene.server.suspend_broker(&scene.state);
    revoked(peer);
    assert!(!scene.server.has_active_io());
    assert!(scene.server.needs_poll(&scene.state));
    assert!(scene.server.poll(&mut scene.state));
    assert!(!scene.state.broker_activity);
    assert!(!scene.server.needs_poll(&scene.state));
    let peer = scene.subscribe();
    drop(peer);
    assert!(scene.server.poll(&mut scene.state));
    assert!(!scene.state.broker_activity);
}
