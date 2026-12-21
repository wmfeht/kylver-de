// SPDX-License-Identifier: MIT

//! End-to-end integration tests for `wp_security_context_v1` sandbox global isolation,
//! `xdg_activation_v1` focus-stealing prevention & urgency semantics, and hardened `IpcServer`
//! Unix domain socket permissions, symlink refusal, and `SO_PEERCRED` peer UID verification.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::Write,
    os::{
        fd::AsFd,
        unix::{
            fs::{MetadataExt, PermissionsExt, symlink},
            net::{UnixListener, UnixStream},
        },
    },
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, ShellOwnershipMode,
    ipc::IpcServer,
    spawn_headless,
    state::{ClientState, KylverState, MAX_ACTIVATION_TOKEN_AGE},
};
use kylver_core::{Action, Size};
use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, send_request, socket_path_for_display, verify_peer_uid,
};
use rustix::fs::MemfdFlags;
use smithay::{
    reexports::{
        rustix::pipe::{PipeFlags, pipe_with},
        wayland_server::Display,
    },
    wayland::xdg_activation::XdgActivationTokenData,
};
use std::path::Path;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::security_context::v1::client::{
        wp_security_context_manager_v1::WpSecurityContextManagerV1,
        wp_security_context_v1::WpSecurityContextV1,
    },
    xdg::{
        activation::v1::client::{
            xdg_activation_token_v1::{self, XdgActivationTokenV1},
            xdg_activation_v1::XdgActivationV1,
        },
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    },
};

#[path = "security_and_isolation/activation.rs"]
mod activation;
use activation::*;

// Registry and activation clients use unit data and never need the connection.
struct TestDispatch;

trait HandleEvent<I: Proxy>: Sized {
    fn handle(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);
}

impl<I: Proxy, C: Dispatch<I, ()> + HandleEvent<I>> Dispatch<I, (), C> for TestDispatch {
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(proxy, event, qh);
    }
}

// ---------------------------------------------------------------------------
// Registry enumeration & `wp_security_context_v1` host client
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RegistryClient {
    globals: HashSet<String>,
    security_ctx_mgr: Option<WpSecurityContextManagerV1>,
}

delegate_dispatch!(RegistryClient: [wl_registry::WlRegistry: ()] => TestDispatch);
impl HandleEvent<wl_registry::WlRegistry> for RegistryClient {
    fn handle(
        &mut self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            if interface == "wp_security_context_manager_v1" && self.security_ctx_mgr.is_none() {
                self.security_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            self.globals.insert(interface);
        }
    }
}

delegate_noop!(RegistryClient: ignore WpSecurityContextManagerV1);

delegate_noop!(RegistryClient: ignore WpSecurityContextV1);

fn assert_host_globals(host: &RegistryClient) {
    assert!(
        !host.globals.contains("kylver_shell_manager_v1"),
        "regular unsandboxed client must never see kylver_shell_manager_v1"
    );
    let privileged_desktop_globals = [
        "wp_security_context_manager_v1",
        "ext_data_control_manager_v1",
        "zwlr_data_control_manager_v1",
        "zwlr_screencopy_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "ext_image_copy_capture_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
    ];
    for expected_global in privileged_desktop_globals {
        assert!(
            host.globals.contains(expected_global),
            "unsandboxed host client should see {expected_global}; got {:?}",
            host.globals
        );
    }
}

fn assert_sandbox_globals(sandboxed: &RegistryClient) {
    let forbidden_for_sandbox = [
        "kylver_shell_manager_v1",
        "wp_security_context_manager_v1",
        "ext_data_control_manager_v1",
        "zwlr_data_control_manager_v1",
        "zwlr_screencopy_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "ext_image_copy_capture_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "zwp_input_method_manager_v2",
        "zwp_virtual_keyboard_manager_v1",
        "ext_session_lock_manager_v1",
        "zwlr_output_manager_v1",
        "zwlr_gamma_control_manager_v1",
    ];
    for restricted in forbidden_for_sandbox {
        assert!(
            !sandboxed.globals.contains(restricted),
            "sandboxed client must NOT see restricted global `{restricted}` (saw: {:?})",
            sandboxed.globals
        );
    }

    let required_standard_globals = [
        "wl_compositor",
        "xdg_wm_base",
        "wl_data_device_manager",
        "wp_presentation",
        "zwp_text_input_manager_v3",
        "wl_shm",
        "wl_seat",
        "wl_output",
    ];
    for standard in required_standard_globals {
        assert!(
            sandboxed.globals.contains(standard),
            "sandboxed client must still see standard global `{standard}` (saw: {:?})",
            sandboxed.globals
        );
    }
}
#[test]
fn wp_security_context_v1_sandboxed_client_sees_zero_restricted_globals_and_all_standard_globals() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-sec-ctx.sock");
    let sandbox_sock = dir.path().join("flatpak-sandbox.sock");

    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Verify trusted shell sees `kylver_shell_manager_v1`.
    let shell_conn =
        Connection::from_socket(handle.connect_trusted_shell().expect("trusted shell"))
            .expect("shell conn");
    let mut shell_q = shell_conn.new_event_queue::<RegistryClient>();
    let shell_qh = shell_q.handle();
    let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
    let mut shell_probe = RegistryClient::default();
    shell_q.roundtrip(&mut shell_probe).expect("shell probe");
    assert!(
        shell_probe.globals.contains("kylver_shell_manager_v1"),
        "trusted shell must see kylver_shell_manager_v1"
    );

    // 2. Connect unsandboxed host launcher client (e.g. flatpak portal) and verify it sees
    //    privileged desktop globals (including `wp_security_context_manager_v1`), NOT shell global.
    let host_conn =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect host"))
            .expect("host conn");
    let mut host_q = host_conn.new_event_queue::<RegistryClient>();
    let host_qh = host_q.handle();
    let _host_reg = host_conn.display().get_registry(&host_qh, ());
    let mut host = RegistryClient::default();
    host_q.roundtrip(&mut host).expect("host probe");

    assert_host_globals(&host);
    // 3. Create a real `wp_security_context_v1` sandboxed listener socket.
    let listener = UnixListener::bind(&sandbox_sock).expect("bind sandbox listener");
    let (close_read_fd, close_write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("close_fd pipe");
    let sec_mgr = host
        .security_ctx_mgr
        .as_ref()
        .expect("wp_security_context_manager_v1 bound");
    let ctx = sec_mgr.create_listener(listener.as_fd(), close_read_fd.as_fd(), &host_qh, ());
    ctx.set_sandbox_engine("flatpak".to_owned());
    ctx.set_app_id("org.example.Untrusted".to_owned());
    ctx.set_instance_id("inst-01".to_owned());
    ctx.commit();
    ctx.destroy();
    drop(listener);
    drop(close_read_fd);
    host_q
        .roundtrip(&mut host)
        .expect("commit security context");

    // 4. Connect a sandboxed Wayland client through the sandbox listener socket and enumerate
    //    its advertised `wl_registry` globals.
    let sbx_stream = UnixStream::connect(&sandbox_sock).expect("connect via sandbox socket");
    let sbx_conn = Connection::from_socket(sbx_stream).expect("sandbox Wayland conn");
    let mut sbx_q = sbx_conn.new_event_queue::<RegistryClient>();
    let sbx_qh = sbx_q.handle();
    let _sbx_reg = sbx_conn.display().get_registry(&sbx_qh, ());
    let mut sandboxed = RegistryClient::default();
    sbx_q
        .roundtrip(&mut sandboxed)
        .expect("sandboxed registry roundtrip");

    assert_sandbox_globals(&sandboxed);
    // 5. Closing `close_fd` tears down the sandbox listener cleanly without affecting the host.
    drop(close_write_fd);
    host_q
        .roundtrip(&mut host)
        .expect("host stays healthy after close_fd HUP");
    handle.stop().expect("stop headless compositor");
}

#[test]
fn xdg_activation_v1_rejects_unvalidated_sets_urgent_clears_on_focus_and_accepts_valid_serial() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-act-live.sock");
    let control_sock = dir.path().join("kylver-act-ctl.sock");

    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        control_socket: Some(control_sock.clone()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // Connect Client A on workspace 1.
    let conn_a =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect A"))
            .expect("conn A");
    let mut a = ActivationPeer::new(conn_a);
    let win_a = a.map("A registry", "win-ws1");
    let snap1 = handle.compositor_snapshot().expect("snapshot 1");
    let id_a = snap1.focused_window_id.expect("win A focused on ws 1");
    assert_eq!(snap1.outputs[0].active_workspace, 1);

    // Switch to workspace 2 and map Client B's window there.
    let sw2 = send_request(
        &control_sock,
        &ControlRequest::SwitchWorkspace {
            id: 2,
            output: None,
        },
    )
    .expect("switch ws 2");
    assert!(sw2.is_ok(), "switch ws 2 failed: {sw2:?}");

    let conn_b =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect B"))
            .expect("conn B");
    let mut b = ActivationPeer::new(conn_b);
    let win_b = b.map("B registry", "win-ws2");
    let snap2 = handle.compositor_snapshot().expect("snapshot 2");
    let id_b = snap2.focused_window_id.expect("win B focused on ws 2");
    assert_ne!(id_a, id_b);
    assert_eq!(snap2.outputs[0].active_workspace, 2);

    // Switch back to workspace 1 so Window A is focused and Window B is hidden on workspace 2.
    let sw1 = send_request(
        &control_sock,
        &ControlRequest::SwitchWorkspace {
            id: 1,
            output: None,
        },
    )
    .expect("switch ws 1");
    assert!(sw1.is_ok());
    let snap_ws1 = handle.compositor_snapshot().expect("snapshot ws 1");
    assert_eq!(snap_ws1.outputs[0].active_workspace, 1);
    assert_eq!(snap_ws1.focused_window_id, Some(id_a));

    // (a) Background Client B requests activation WITHOUT a valid recent input serial ->
    //     MUST be rejected: workspace stays 1, focus stays A, Window B + Workspace 2 become urgent!
    let act_b = b.request_unvalidated(&win_b);
    assert_rejected(&handle, id_a, id_b);
    focus_and_check_urgency(&handle, &control_sock, id_b);
    // (c) Return to workspace 1, click Window A to get a real recent seat input serial, mint
    //     a token from focused Client A with that serial, and hand it to Client B -> switches
    //     cleanly to workspace 2 and focuses Window B!
    let sw1_again = send_request(
        &control_sock,
        &ControlRequest::SwitchWorkspace {
            id: 1,
            output: None,
        },
    )
    .expect("switch back to ws 1");
    assert!(sw1_again.is_ok());

    click_window(&handle, id_a);
    let valid_str = a.recent_token(&win_a);
    act_b.activate(valid_str, &win_b.surface);
    b.finish_activation();

    assert_activated(&handle, id_b);
    handle.stop().expect("stop headless compositor");
}

#[test]
fn xdg_activation_v1_external_token_focuses_and_stale_token_over_10s_is_rejected() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-act-stale".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;

    let (srv_a, cli_a) = UnixStream::pair().expect("pair A");
    display
        .handle()
        .insert_client(srv_a, Arc::new(ClientState::default()))
        .expect("insert A");
    let conn_a = Connection::from_socket(cli_a).expect("conn A");
    let mut a = ActivationPeer::new(conn_a);
    let (srv_b, cli_b) = UnixStream::pair().expect("pair B");
    display
        .handle()
        .insert_client(srv_b, Arc::new(ClientState::default()))
        .expect("insert B");
    let conn_b = Connection::from_socket(cli_b).expect("conn B");
    let mut b = ActivationPeer::new(conn_b);
    pump_act_pair(&mut display, &mut state, &mut [&mut a, &mut b]);
    let (_surf_a, _xdg_a, _tl_a) = a.commit_toplevel("comp A", "wm A");
    pump_act_pair(&mut display, &mut state, &mut [&mut a]);
    let w1 = state.core.focused_window().expect("w1 mapped");

    // Map Window B on workspace 2.
    state.dispatch(Action::SwitchWorkspace(2));
    let (surf_b, _xdg_b, _tl_b) = b.commit_toplevel("comp B", "wm B");
    pump_act_pair(&mut display, &mut state, &mut [&mut b]);
    let w2 = state.core.focused_window().expect("w2 mapped");
    assert_ne!(w1, w2);

    // Return to workspace 1 (Window A focused).
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));

    // (c2) Compositor external token switches workspace to 2 and focuses Window B cleanly!
    let ext_token = state.mint_external_activation_token(Some("org.example.Launched".to_owned()));
    b.activate(ext_token, &surf_b);
    pump_act_pair(&mut display, &mut state, &mut [&mut b]);
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2));
    assert!(!state.core.window(w2).expect("w2").urgent);

    // (d) Token older than 10 s (`MAX_ACTIVATION_TOKEN_AGE`) is rejected as stale ->
    //     workspace stays 1, focus stays w1, and w2 + workspace 2 become urgent!
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    let stale_tok = stale_token(&mut state);
    b.activate(stale_tok, &surf_b);
    pump_act_pair(&mut display, &mut state, &mut [&mut b]);
    assert_stale_rejected(&state, w1, w2);
}
// ---------------------------------------------------------------------------
// Hardened `IpcServer` socket permissions, symlink refusal, and `SO_PEERCRED`
// ---------------------------------------------------------------------------

fn check_private_socket(dir: &tempfile::TempDir) {
    // 1. Fresh private parent directory created by `IpcServer::bind` must have mode 0o700,
    //    and bound socket must have mode strictly 0o600.
    let nested_dir = dir.path().join("private-runtime");
    let nested_sock = nested_dir.join("kylver-test.sock");
    let server = IpcServer::bind(nested_sock.clone()).expect("bind IpcServer");
    let dir_mode = fs::symlink_metadata(&nested_dir)
        .expect("nested dir metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        dir_mode, 0o700,
        "private IPC runtime directory mode must be strictly 0o700, got {dir_mode:#o}"
    );
    let sock_mode = fs::symlink_metadata(&nested_sock)
        .expect("socket metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        sock_mode, 0o600,
        "bound IPC socket mode must be strictly 0o600, got {sock_mode:#o}"
    );
    drop(server);
}

fn check_fallback_socket() {
    // 2. Private fallback runtime directory resolved when `XDG_RUNTIME_DIR` is absent
    //    (`socket_path_for_display(None, ...)`) must be created with mode strictly 0o700
    //    and its bound socket must be mode 0o600.
    let fallback_display = format!("wayland-wp057-sec-{}", std::process::id());
    let fallback_sock = socket_path_for_display(None, Some(&fallback_display));
    let fallback_server = IpcServer::bind(fallback_sock.clone()).expect("bind fallback IpcServer");
    let fallback_parent = fallback_sock.parent().expect("fallback parent dir");
    let fallback_dir_meta = fs::symlink_metadata(fallback_parent).expect("fallback dir meta");
    assert_eq!(
        fallback_dir_meta.mode() & 0o777,
        0o700,
        "private fallback directory {} must have mode 0o700",
        fallback_parent.display()
    );
    assert_eq!(
        fallback_dir_meta.uid(),
        rustix::process::geteuid().as_raw(),
        "private fallback directory must be owned by current effective UID"
    );
    let fallback_sock_mode = fs::symlink_metadata(&fallback_sock)
        .expect("fallback sock meta")
        .mode()
        & 0o777;
    assert_eq!(
        fallback_sock_mode, 0o600,
        "fallback IPC socket must have mode 0o600"
    );
    drop(fallback_server);
}

fn check_symlink_refusal(dir: &tempfile::TempDir) {
    // 3. Symlink at socket path MUST be refused without modifying or unlinking the decoy target.
    let decoy = dir.path().join("important-decoy.txt");
    fs::write(&decoy, b"do-not-delete").expect("write decoy");
    let symlink_sock = dir.path().join("symlink-ipc.sock");
    symlink(&decoy, &symlink_sock).expect("create socket symlink");
    let symlink_err = IpcServer::bind(symlink_sock.clone());
    assert!(
        symlink_err.is_err(),
        "IpcServer::bind MUST refuse a symlink at the socket path"
    );
    assert_eq!(
        fs::read(&decoy).expect("decoy must remain intact"),
        b"do-not-delete"
    );
    assert!(
        fs::symlink_metadata(&symlink_sock)
            .expect("symlink must not be unlinked")
            .file_type()
            .is_symlink()
    );

    // 4. Symlink as parent directory MUST also be refused.
    let real_parent = dir.path().join("real-parent");
    fs::create_dir(&real_parent).expect("create real parent");
    let symlink_parent = dir.path().join("symlink-parent");
    symlink(&real_parent, &symlink_parent).expect("create parent symlink");
    let parent_symlink_err = IpcServer::bind(symlink_parent.join("kylver.sock"));
    assert!(
        parent_symlink_err.is_err(),
        "IpcServer::bind MUST refuse a symlink parent directory"
    );
}
#[test]
fn ipc_server_enforces_0600_socket_0700_fallback_dir_refuses_symlinks_and_verifies_same_uid_ping() {
    let dir = tempfile::tempdir().expect("tempdir");

    check_private_socket(&dir);
    check_fallback_socket();
    check_symlink_refusal(&dir);
    // 5. Direct `verify_peer_uid` succeeds for a same-UID Unix socket pair, and live
    //    `ControlRequest::Ping` succeeds through `IpcServer`'s `verify_peer_uid` accept gate!
    let (peer_a, _peer_b) = UnixStream::pair().expect("unix stream pair");
    let verified_uid = verify_peer_uid(&peer_a).expect("same-UID peer must pass SO_PEERCRED");
    assert_eq!(verified_uid, rustix::process::geteuid().as_raw());

    let live_sock = dir.path().join("live-ipc-ping.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(
            dir.path()
                .join("live-wl-ping.sock")
                .to_string_lossy()
                .into_owned(),
        ),
        control_socket: Some(live_sock.clone()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor with IPC");

    let live_mode = fs::symlink_metadata(&live_sock)
        .expect("live socket metadata")
        .mode()
        & 0o777;
    assert_eq!(
        live_mode, 0o600,
        "live compositor control socket must be 0o600"
    );

    let pong = send_request(&live_sock, &ControlRequest::Ping).expect("send Ping");
    assert!(
        matches!(pong, ControlResponse::Ok { .. }),
        "same-UID Ping must succeed through verify_peer_uid, got {pong:?}"
    );

    handle.stop().expect("stop headless compositor");
}
