// SPDX-License-Identifier: MIT

use std::io::{BufReader, ErrorKind, Read, Write};
use std::time::Instant;

use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::broker::scene::{
    Event, FRAME_BYTES, HANDSHAKE, InspectPanel, VERSION, path,
};
use smithay::reexports::wayland_server::Display;
use wayland_client::{Connection, EventQueue};

use super::super::hdr::HdrShellClient;
use super::*;

struct Scene {
    _dir: tempfile::TempDir,
    server: IpcServer,
    state: KylverState,
    display: Display<KylverState>,
    shell: (Connection, EventQueue<HdrShellClient>, HdrShellClient),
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
        let (dir, mut display, mut state, ..) = make_hdr_state("broker-scene");
        let server = trusted_server(dir.path());
        let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 10);
        let panel = mount_panel(
            &client,
            &queue.handle(),
            "bar",
            PanelRole::Bar,
            PanelLayer::Bar,
        );
        panel.set_geometry(12, 34, 320, 30);
        panel.set_visible(1);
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
            scope,
        }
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
        assert_eq!(scene.scope, self.scope);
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
