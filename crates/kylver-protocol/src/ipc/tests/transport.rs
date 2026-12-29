// SPDX-License-Identifier: MIT

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::thread;

use super::*;

#[test]
fn socket_path_for_display_formats_cleanly() {
    let dir = Path::new("/run/user/1000");
    for (display, name) in [
        (Some("wayland-1"), "kylver-wayland-1.sock"),
        (None, "kylver.sock"),
        (Some(""), "kylver.sock"),
        (Some("nested/wayland-2"), "kylver-nested_wayland-2.sock"),
    ] {
        assert_eq!(socket_path_for_display(Some(dir), display), dir.join(name));
    }
}

#[test]
fn missing_or_blank_runtime_dir_uses_private_uid_fallback() {
    let fallback = std::env::temp_dir().join("kylver-runtime-1042");
    for (dir, display, name) in [
        (None, Some("wayland-0"), "kylver-wayland-0.sock"),
        (Some(Path::new("")), None, "kylver.sock"),
        (
            Some(Path::new("   ")),
            Some("wayland-0"),
            "kylver-wayland-0.sock",
        ),
    ] {
        assert_eq!(
            socket_path_for_display_with_uid(dir, display, 1042),
            fallback.join(name)
        );
    }
    assert_eq!(
        socket_path_for_display(None, Some("wayland-0")),
        private_fallback_runtime_dir().join("kylver-wayland-0.sock")
    );
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("path metadata")
        .permissions()
        .mode()
        & 0o777
}

fn stale_socket(root: &Path) -> PathBuf {
    let nested_dir = root.join("nested");
    let sock_path = nested_dir.join("kylver-test.sock");

    // Plant a stale Unix socket (listener bound then dropped) and ensure bind_listener replaces it.
    fs::create_dir_all(&nested_dir).expect("create parent");
    {
        let _stale = UnixListener::bind(&sock_path).expect("bind stale socket");
    }
    assert!(
        fs::symlink_metadata(&sock_path)
            .expect("stale socket metadata")
            .file_type()
            .is_socket()
    );

    sock_path
}

#[test]
fn unix_socket_round_trip_and_stale_socket_cleanup() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let sock_path = stale_socket(temp.path());
    let listener = bind_listener(&sock_path).expect("bind after stale cleanup");
    assert_eq!(
        mode(&sock_path),
        0o600,
        "bound IPC socket must be mode 0600"
    );

    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept client");
        let uid = verify_peer_uid(&stream).expect("same-UID peer must pass SO_PEERCRED");
        assert_eq!(uid, rustix::process::geteuid().as_raw());
        let req = read_request(&stream).expect("read request");
        assert_eq!(
            req,
            ControlRequest::SwitchWorkspace {
                id: 4,
                output: None,
            }
        );
        write_response(&mut stream, &ControlResponse::ok("switched")).expect("write response");
    });

    let resp = send_request(
        &sock_path,
        &ControlRequest::SwitchWorkspace {
            id: 4,
            output: None,
        },
    )
    .expect("send request");
    assert_eq!(resp, ControlResponse::ok("switched"));
    assert!(resp.is_ok());

    server.join().expect("server thread finished");
}

#[test]
fn bind_listener_enforces_0700_new_parent_and_0600_socket_modes() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let new_parent = temp.path().join("fresh-runtime");
    let sock_path = new_parent.join("kylver.sock");

    let _listener = bind_listener(&sock_path).expect("bind in newly created dir");
    let dir_mode = mode(&new_parent);
    let sock_mode = mode(&sock_path);
    assert_eq!(
        dir_mode, 0o700,
        "newly created parent dir must be mode 0700"
    );
    assert_eq!(sock_mode, 0o600, "bound socket must be mode 0600");

    check_staged_socket(temp.path());
}

fn check_staged_socket(root: &Path) {
    let shared_dir = root.join("shared-dir");
    fs::create_dir(&shared_dir).expect("create shared dir");
    fs::set_permissions(&shared_dir, fs::Permissions::from_mode(0o755))
        .expect("chmod 0755 shared dir");
    let shared_sock = shared_dir.join("kylver-shared.sock");
    let shared_listener = bind_listener(&shared_sock).expect("bind in 0755 dir");
    let shared_mode = mode(&shared_sock);
    assert_eq!(
        shared_mode, 0o600,
        "renamed staged socket must be mode 0600"
    );
    // Ensure the temporary 0700 staging directory was removed cleanly after rename.
    let entries: Vec<_> = fs::read_dir(&shared_dir)
        .expect("read shared dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .collect();
    assert_eq!(
        entries,
        vec![std::ffi::OsString::from("kylver-shared.sock")]
    );
    // Ensure connections to the renamed socket still reach the bound listener.
    let _client = UnixStream::connect(&shared_sock).expect("connect to staged socket");
    let (accepted, _) = shared_listener.accept().expect("accept staged connection");
    assert_eq!(
        verify_peer_uid(&accepted).expect("staged peercred"),
        rustix::process::geteuid().as_raw()
    );
}

#[track_caller]
fn assert_bind_error(socket: &Path, kind: ErrorKind) {
    let Err(IpcError::Bind { path, source }) = bind_listener(socket) else {
        panic!("expected bind failure at {}", socket.display());
    };
    assert_eq!(path, socket);
    assert_eq!(source.kind(), kind);
}

#[test]
fn bind_listener_refuses_regular_file_and_symlinks() {
    let temp = tempfile::tempdir().expect("create tempdir");

    // Regular file at socket path must NOT be unlinked or overwritten.
    let regular_path = temp.path().join("regular.sock");
    fs::write(&regular_path, b"do-not-delete").expect("write regular file");
    assert_bind_error(&regular_path, ErrorKind::InvalidInput);
    assert_eq!(
        fs::read(&regular_path).expect("regular file intact"),
        b"do-not-delete"
    );

    // Symlink at socket path (even dangling) must be refused.
    let symlink_path = temp.path().join("link.sock");
    std::os::unix::fs::symlink(temp.path().join("nonexistent-target"), &symlink_path)
        .expect("create dangling symlink");
    assert_bind_error(&symlink_path, ErrorKind::InvalidInput);
    assert!(
        fs::symlink_metadata(&symlink_path)
            .expect("symlink intact")
            .file_type()
            .is_symlink()
    );

    // Symlink as parent directory must be refused.
    let real_dir = temp.path().join("real-dir");
    fs::create_dir(&real_dir).expect("create real dir");
    let parent_link = temp.path().join("link-dir");
    std::os::unix::fs::symlink(&real_dir, &parent_link).expect("create parent symlink");
    let under_link = parent_link.join("kylver.sock");
    assert_bind_error(&under_link, ErrorKind::InvalidInput);
}

#[test]
fn verify_peer_uid_accepts_same_uid_and_rejects_mismatch() {
    let (client, server) = UnixStream::pair().expect("unix stream pair");
    let my_uid = rustix::process::geteuid().as_raw();
    assert_eq!(verify_peer_uid(&server).expect("server peercred"), my_uid);
    assert_eq!(verify_peer_uid(&client).expect("client peercred"), my_uid);

    let mismatch_uid = my_uid.wrapping_add(1);
    assert!(matches!(
        check_peer_uid(mismatch_uid, my_uid),
        Err(IpcError::UnauthorizedPeer {
            peer_uid,
            expected_uid,
        }) if peer_uid == mismatch_uid && expected_uid == my_uid
    ));
}

#[test]
fn bind_listener_refuses_to_clobber_active_socket() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let sock_path = temp.path().join("active.sock");
    let _active = bind_listener(&sock_path).expect("bind active listener");

    assert_bind_error(&sock_path, ErrorKind::AddrInUse);
}

#[test]
fn ipc_error_paths_cover_missing_socket_and_eof() {
    let temp = tempfile::tempdir().expect("tempdir");
    let missing = temp.path().join("does-not-exist.sock");
    assert!(matches!(
        send_request(&missing, &ControlRequest::Ping),
        Err(IpcError::Connect { .. })
    ));

    let (client, server) = UnixStream::pair().expect("unix stream pair");
    drop(client);
    assert!(matches!(
        read_request(&server),
        Err(IpcError::InvalidFrame { .. })
    ));
}

#[test]
fn sd_notify_delivers_datagram_to_socket_path() {
    let temp = tempfile::tempdir().expect("tempdir");
    let notify_path = temp.path().join("notify.sock");
    let receiver = UnixDatagram::bind(&notify_path).expect("bind notify datagram");
    receiver
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("set read timeout");

    sd_notify_to(notify_path.as_os_str(), "READY=1\nSTATUS=kylver ready");

    let mut buf = [0_u8; 64];
    let n = receiver.recv(&mut buf).expect("recv notify datagram");
    assert_eq!(&buf[..n], b"READY=1\nSTATUS=kylver ready");

    let status_payload = format_sd_notify_status("xwayland ready on :0");
    sd_notify_to(notify_path.as_os_str(), &status_payload);
    let n = receiver.recv(&mut buf).expect("recv status datagram");
    assert_eq!(&buf[..n], b"STATUS=xwayland ready on :0");
}

#[test]
fn sync_requests_use_extended_client_read_timeout() {
    for request in [
        ControlRequest::Ping,
        ControlRequest::Status,
        ControlRequest::ShellRestart { wait: false },
    ] {
        assert_eq!(request_read_timeout(&request), IO_TIMEOUT);
    }
    assert_eq!(
        request_read_timeout(&ControlRequest::ShellRestart { wait: true }),
        SYNC_IO_TIMEOUT
    );
    assert_eq!(
        request_read_timeout(&ControlRequest::Sync {
            command: SyncCommand::Run {
                target: None,
                force: false,
            },
        }),
        SYNC_IO_TIMEOUT
    );
    assert_eq!(
        request_read_timeout(&ControlRequest::Diagnostics),
        SYNC_IO_TIMEOUT
    );
    assert_eq!(SYNC_IO_TIMEOUT, Duration::from_secs(15));
    for action in [
        "bluetooth-pair",
        "bluetooth-connect",
        "bluetooth-remove",
        "bluetooth-cancel-pairing",
    ] {
        assert_eq!(
            request_read_timeout(&ControlRequest::ShellDispatch {
                target: "settings".to_owned(),
                action: action.to_owned(),
                args: vec!["AA:BB:CC:DD:EE:FF".to_owned()],
            }),
            SYNC_IO_TIMEOUT,
            "expected extended read timeout for {action}"
        );
    }
    for (target, action) in [
        ("settings", "bluetooth-status"),
        ("launcher", "bluetooth-pair"),
    ] {
        assert_eq!(
            request_read_timeout(&ControlRequest::ShellDispatch {
                target: target.to_owned(),
                action: action.to_owned(),
                args: Vec::new(),
            }),
            IO_TIMEOUT,
            "expected default read timeout for {target}/{action}"
        );
    }
}
