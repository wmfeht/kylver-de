// SPDX-License-Identifier: MIT

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use std::{env, fs};

use kylver_core::Action;
use kylver_protocol::{
    ipc::broker::{READY, readiness_path},
    wayland::client::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};

use super::{
    KylverState, Path, UnixStream,
    hdr::{connect_client, make_hdr_state, mount_panel},
    pump,
};
use crate::ipc::IpcServer;

fn probe(server: &mut IpcServer, state: &mut KylverState) -> Vec<u8> {
    let path = readiness_path(server.socket_path());
    let mut peer = UnixStream::connect(path).expect("connect");
    peer.set_read_timeout(Some(Duration::from_secs(1)))
        .expect("timeout");
    server.poll(state);
    let mut reply = Vec::new();
    peer.read_to_end(&mut reply)
        .expect("end of readiness signal");
    reply
}

fn trusted_server(dir: &Path) -> IpcServer {
    let binary = env::current_exe().expect("test binary");
    let control = dir.join("control");
    let server = IpcServer::bind_with_broker(control.clone(), Some(&binary)).expect("bind server");
    assert_eq!(server.poll_fds().expect("wakeup sources").len(), 4);
    let meta = fs::metadata(readiness_path(&control)).expect("probe socket");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let live_meta =
        fs::metadata(kylver_protocol::ipc::broker::live::path(&control)).expect("live socket");
    assert_eq!(live_meta.permissions().mode() & 0o777, 0o600);
    server
}

#[test]
fn broker_readiness_requires_executable_and_current_trusted_shell() {
    let (dir, mut display, mut state, ..) = make_hdr_state("broker-identity");
    let mut server = trusted_server(dir.path());
    assert!(probe(&mut server, &mut state).is_empty());
    let shell = connect_client(&mut display, &mut state, 10);
    assert_eq!(probe(&mut server, &mut state), READY);

    let mut denied =
        IpcServer::bind_with_broker(dir.path().join("other"), Some(Path::new("/usr/bin/false")))
            .expect("other server");
    assert!(probe(&mut denied, &mut state).is_empty());

    drop(shell);
    display.dispatch_clients(&mut state).expect("disconnect");
    assert!(!state.shell.is_connected());
    assert!(probe(&mut server, &mut state).is_empty());
    let _legacy = connect_client(&mut display, &mut state, 9);
    assert!(state.shell.is_connected());
    assert!(probe(&mut server, &mut state).is_empty());
    let path = readiness_path(server.socket_path());
    drop(server);
    assert!(!path.exists());
}

#[test]
fn broker_readiness_withholds_signal_during_protection_and_lock() {
    let (dir, mut display, mut state, ..) = make_hdr_state("broker-privacy");
    let mut server = trusted_server(dir.path());
    let (conn, mut queue, mut client) = connect_client(&mut display, &mut state, 10);
    let modal = mount_panel(
        &client,
        &queue.handle(),
        "luau-modal",
        PanelRole::Modal,
        PanelLayer::Overlay,
    );
    assert_eq!(probe(&mut server, &mut state), READY);
    modal.set_protected(1);
    modal.set_visible(1);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert!(state.capture_blocked());
    assert!(probe(&mut server, &mut state).is_empty());
    modal.set_visible(0);
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(probe(&mut server, &mut state), READY);
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    assert!(probe(&mut server, &mut state).is_empty());
}

mod live_e2e;
mod process;
mod scene;
mod session;
#[cfg(debug_assertions)]
mod window;
