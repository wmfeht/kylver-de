// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::UnixListener;

use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole as ServerRole;

use super::*;

fn send(scene: &Scene, client: &UnixStream, decision: &UnixStream) -> bool {
    let shell = &scene.state.shell;
    let panel = shell.panels().next().expect("bar");
    shell.request_panel_consent(panel, client.as_fd(), decision.as_fd())
}

#[test]
fn panel_consent_routes_identity_and_decision_to_the_same_v14_bar_owner() {
    let mut scene = Scene::with_version(14);
    let path = scene._dir.path().join("client");
    let listener = UnixListener::bind(&path).expect("listener");
    let _caller = UnixStream::connect(&path).expect("connect");
    let (client, _) = listener.accept().expect("accept");
    let (mut reader, decision) = UnixStream::pair().expect("pair");
    assert!(!send(&Scene::with_version(12), &client, &decision));
    assert!(!send(&Scene::with_version(13), &client, &decision));
    assert!(send(&scene, &client, &decision));
    scene.pump_bar();
    let [(id, identity, channel)] = std::mem::take(&mut scene.shell.2.consents)
        .try_into()
        .expect("one consent");
    assert_eq!(id, scene.bar_surface_id);
    let addr = UnixStream::from(identity).local_addr().expect("address");
    assert_eq!(addr.as_pathname(), Some(path.as_path()));
    UnixStream::from(channel).write_all(&[0]).expect("deny");
    reader.set_nonblocking(true).expect("nonblocking");
    let mut byte = [255];
    reader.read_exact(&mut byte).expect("decision");
    assert_eq!(byte, [0]);

    let original = scene.state.shell.managers[0].1.clone();
    let _replacement = connect_client(&mut scene.display, &mut scene.state, 14);
    assert!(!send(&scene, &client, &decision));
    scene.state.shell.remove_manager(&original);
    assert!(!send(&scene, &client, &decision));
}

#[test]
fn panel_consent_rejects_hidden_protected_and_non_bar_panels() {
    let mut scene = Scene::with_version(14);
    let (client, decision) = UnixStream::pair().expect("pair");
    scene.panel_mut().role = ServerRole::Launcher;
    assert!(!send(&scene, &client, &decision));
    scene.panel_mut().role = ServerRole::Bar;
    scene.panel_mut().visible = false;
    assert!(!send(&scene, &client, &decision));
    scene.panel_mut().visible = true;
    scene.panel_mut().protection.request(true);
    assert!(!send(&scene, &client, &decision));
}
