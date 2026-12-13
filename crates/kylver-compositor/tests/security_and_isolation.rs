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
    BackendKind, CompositorConfig, ShellOwnershipMode,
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
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::security_context::v1::client::{
        wp_security_context_manager_v1::{self, WpSecurityContextManagerV1},
        wp_security_context_v1::{self, WpSecurityContextV1},
    },
    xdg::{
        activation::v1::client::{
            xdg_activation_token_v1::{self, XdgActivationTokenV1},
            xdg_activation_v1::{self, XdgActivationV1},
        },
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    },
};

// ---------------------------------------------------------------------------
// Registry enumeration & `wp_security_context_v1` host client
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RegistryClient {
    globals: HashSet<String>,
    security_ctx_mgr: Option<WpSecurityContextManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for RegistryClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            if interface == "wp_security_context_manager_v1" && state.security_ctx_mgr.is_none() {
                state.security_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            state.globals.insert(interface);
        }
    }
}

impl Dispatch<WpSecurityContextManagerV1, ()> for RegistryClient {
    fn event(
        _: &mut Self,
        _: &WpSecurityContextManagerV1,
        _: wp_security_context_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpSecurityContextV1, ()> for RegistryClient {
    fn event(
        _: &mut Self,
        _: &WpSecurityContextV1,
        _: wp_security_context_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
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

    // 5. Closing `close_fd` tears down the sandbox listener cleanly without affecting the host.
    drop(close_write_fd);
    host_q
        .roundtrip(&mut host)
        .expect("host stays healthy after close_fd HUP");
    handle.stop().expect("stop headless compositor");
}

// ---------------------------------------------------------------------------
// `xdg_activation_v1` client harness
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ActivationClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    activation: Option<XdgActivationV1>,
    pending_configure: Option<u32>,
    last_button_serial: Option<u32>,
    tokens: Vec<String>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ActivationClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "xdg_activation_v1" => {
                    state.activation = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm::WlShm, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for ActivationClient {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            state.pending_configure = Some(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        _: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for ActivationClient {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { .. } = ev
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for ActivationClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = ev
        {
            state.last_button_serial = Some(serial);
        }
    }
}

impl Dispatch<XdgActivationV1, ()> for ActivationClient {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: xdg_activation_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for ActivationClient {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        ev: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = ev {
            state.tokens.push(token);
        }
    }
}

struct ActWindow {
    surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

fn map_act_window_headless(
    queue: &mut EventQueue<ActivationClient>,
    state: &mut ActivationClient,
    title: &str,
) -> ActWindow {
    let qh = queue.handle();
    let comp = state.compositor.clone().expect("wl_compositor");
    let shm = state.shm.clone().expect("wl_shm");
    let wm = state.wm_base.clone().expect("xdg_wm_base");

    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.to_owned());
    surface.commit();

    let deadline = Instant::now() + Duration::from_secs(3);
    while state.pending_configure.is_none() && Instant::now() < deadline {
        queue.roundtrip(state).expect("configure roundtrip");
    }
    let serial = state.pending_configure.take().expect("initial configure");

    let fd = rustix::fs::memfd_create("kylver-act-win", MemfdFlags::CLOEXEC).expect("memfd");
    let mut memfd = File::from(fd);
    let stride = 128 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 128) as usize])
        .expect("write shm");
    let pool = shm.create_pool(memfd.as_fd(), stride * 128, &qh, ());
    let buffer = pool.create_buffer(0, 128, 128, stride, wl_shm::Format::Argb8888, &qh, ());

    xdg_surface.ack_configure(serial);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    queue.roundtrip(state).expect("map commit roundtrip");

    ActWindow {
        surface,
        _xdg_surface: xdg_surface,
        _toplevel: toplevel,
        _pool: pool,
        _buffer: buffer,
        _memfd: memfd,
    }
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
    let mut q_a = conn_a.new_event_queue::<ActivationClient>();
    let qh_a = q_a.handle();
    let _reg_a = conn_a.display().get_registry(&qh_a, ());
    let mut client_a = ActivationClient::default();
    q_a.roundtrip(&mut client_a).expect("A registry");
    let win_a = map_act_window_headless(&mut q_a, &mut client_a, "win-ws1");

    let snap1 = handle.compositor_snapshot().expect("snapshot 1");
    let id_a = snap1.focused_window_id.expect("win A focused on ws 1");
    assert_eq!(snap1.active_workspace, 1);

    // Switch to workspace 2 and map Client B's window there.
    let sw2 = send_request(&control_sock, &ControlRequest::SwitchWorkspace { id: 2 })
        .expect("switch ws 2");
    assert!(sw2.is_ok(), "switch ws 2 failed: {sw2:?}");

    let conn_b =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect B"))
            .expect("conn B");
    let mut q_b = conn_b.new_event_queue::<ActivationClient>();
    let qh_b = q_b.handle();
    let _reg_b = conn_b.display().get_registry(&qh_b, ());
    let mut client_b = ActivationClient::default();
    q_b.roundtrip(&mut client_b).expect("B registry");
    let win_b = map_act_window_headless(&mut q_b, &mut client_b, "win-ws2");

    let snap2 = handle.compositor_snapshot().expect("snapshot 2");
    let id_b = snap2.focused_window_id.expect("win B focused on ws 2");
    assert_ne!(id_a, id_b);
    assert_eq!(snap2.active_workspace, 2);

    // Switch back to workspace 1 so Window A is focused and Window B is hidden on workspace 2.
    let sw1 = send_request(&control_sock, &ControlRequest::SwitchWorkspace { id: 1 })
        .expect("switch ws 1");
    assert!(sw1.is_ok());
    let snap_ws1 = handle.compositor_snapshot().expect("snapshot ws 1");
    assert_eq!(snap_ws1.active_workspace, 1);
    assert_eq!(snap_ws1.focused_window_id, Some(id_a));

    // (a) Background Client B requests activation WITHOUT a valid recent input serial ->
    //     MUST be rejected: workspace stays 1, focus stays A, Window B + Workspace 2 become urgent!
    let act_b = client_b
        .activation
        .as_ref()
        .expect("xdg_activation_v1 B")
        .clone();
    let tok_unauth = act_b.get_activation_token(&qh_b, ());
    tok_unauth.set_surface(&win_b.surface);
    tok_unauth.commit();
    q_b.roundtrip(&mut client_b).expect("unauth token done");
    let unauth_str = client_b.tokens.pop().expect("unauth token string");

    act_b.activate(unauth_str, &win_b.surface);
    q_b.roundtrip(&mut client_b).expect("unauth activate");

    let snap_rejected = handle.compositor_snapshot().expect("snapshot after reject");
    assert_eq!(
        snap_rejected.active_workspace, 1,
        "unvalidated activation MUST NOT switch workspace"
    );
    assert_eq!(
        snap_rejected.focused_window_id,
        Some(id_a),
        "unvalidated activation MUST NOT steal focus"
    );
    let win_b_snap = snap_rejected
        .windows
        .iter()
        .find(|w| w.id == id_b)
        .expect("window B in snapshot");
    assert!(
        win_b_snap.urgent,
        "rejected activation target window MUST become urgent"
    );
    let ws2_snap = snap_rejected
        .workspaces
        .iter()
        .find(|ws| ws.id == 2)
        .expect("workspace 2 in snapshot");
    assert!(
        ws2_snap.urgent,
        "workspace containing urgent window MUST report urgent == true"
    );

    // (b) Focusing Window B clears `urgent` on both the window and its workspace.
    let focus_b = send_request(&control_sock, &ControlRequest::WindowFocus { id: id_b })
        .expect("focus window B");
    assert!(focus_b.is_ok(), "focus window B failed: {focus_b:?}");
    let snap_cleared = handle.compositor_snapshot().expect("snapshot after focus");
    assert_eq!(snap_cleared.focused_window_id, Some(id_b));
    assert!(
        !snap_cleared
            .windows
            .iter()
            .find(|w| w.id == id_b)
            .expect("win B")
            .urgent,
        "focusing window B MUST clear urgent"
    );
    assert!(
        !snap_cleared
            .workspaces
            .iter()
            .find(|ws| ws.id == 2)
            .expect("ws 2")
            .urgent,
        "workspace 2 urgent flag MUST clear once window B is focused"
    );

    // (c) Return to workspace 1, click Window A to get a real recent seat input serial, mint
    //     a token from focused Client A with that serial, and hand it to Client B -> switches
    //     cleanly to workspace 2 and focuses Window B!
    let sw1_again = send_request(&control_sock, &ControlRequest::SwitchWorkspace { id: 1 })
        .expect("switch back to ws 1");
    assert!(sw1_again.is_ok());

    let poses = handle.window_poses().expect("window poses");
    let pose_a = poses.iter().find(|p| p.id.0 == id_a).expect("pose A");
    let cx = f64::from(pose_a.desired.rect.x + pose_a.desired.rect.width * 0.5);
    let cy = f64::from(pose_a.desired.rect.y + pose_a.desired.rect.height * 0.5);
    handle.send_pointer_motion(cx, cy).expect("pointer motion");
    handle.send_pointer_button(0x110, true).expect("press");
    handle.send_pointer_button(0x110, false).expect("release");

    let serial_dl = Instant::now() + Duration::from_secs(2);
    while client_a.last_button_serial.is_none() && Instant::now() < serial_dl {
        q_a.roundtrip(&mut client_a).expect("wait button serial");
    }
    let valid_serial = client_a
        .last_button_serial
        .expect("Client A must receive real pointer button press serial");

    let act_a = client_a
        .activation
        .as_ref()
        .expect("xdg_activation_v1 A")
        .clone();
    let tok_valid = act_a.get_activation_token(&qh_a, ());
    tok_valid.set_serial(valid_serial, client_a.seat.as_ref().expect("seat A"));
    tok_valid.set_surface(&win_a.surface);
    tok_valid.commit();
    q_a.roundtrip(&mut client_a).expect("valid token done");
    let valid_str = client_a.tokens.pop().expect("valid token string");

    act_b.activate(valid_str, &win_b.surface);
    q_b.roundtrip(&mut client_b).expect("valid activate");

    let snap_activated = handle
        .compositor_snapshot()
        .expect("snapshot after valid activation");
    assert_eq!(
        snap_activated.active_workspace, 2,
        "valid recent-serial token MUST switch to target workspace 2"
    );
    assert_eq!(
        snap_activated.focused_window_id,
        Some(id_b),
        "valid recent-serial token MUST focus target Window B"
    );
    assert!(
        !snap_activated
            .windows
            .iter()
            .find(|w| w.id == id_b)
            .expect("win B")
            .urgent,
        "valid activation must not mark target urgent"
    );

    handle.stop().expect("stop headless compositor");
}

fn pump_act_pair(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    clients: &mut [(
        &Connection,
        &mut EventQueue<ActivationClient>,
        &mut ActivationClient,
    )],
) {
    for _ in 0..4 {
        for (conn, _, _) in clients.iter() {
            let _ = conn.flush();
        }
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
        for (_, queue, client) in clients.iter_mut() {
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(*client).expect("dispatch pending");
        }
    }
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
    let mut q_a = conn_a.new_event_queue::<ActivationClient>();
    let qh_a = q_a.handle();
    let _reg_a = conn_a.display().get_registry(&qh_a, ());
    let mut c_a = ActivationClient::default();

    let (srv_b, cli_b) = UnixStream::pair().expect("pair B");
    display
        .handle()
        .insert_client(srv_b, Arc::new(ClientState::default()))
        .expect("insert B");
    let conn_b = Connection::from_socket(cli_b).expect("conn B");
    let mut q_b = conn_b.new_event_queue::<ActivationClient>();
    let qh_b = q_b.handle();
    let _reg_b = conn_b.display().get_registry(&qh_b, ());
    let mut c_b = ActivationClient::default();

    pump_act_pair(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a), (&conn_b, &mut q_b, &mut c_b)],
    );

    // Map Window A on workspace 1.
    let surf_a = c_a
        .compositor
        .as_ref()
        .expect("comp A")
        .create_surface(&qh_a, ());
    let xdg_a = c_a
        .wm_base
        .as_ref()
        .expect("wm A")
        .get_xdg_surface(&surf_a, &qh_a, ());
    let _tl_a = xdg_a.get_toplevel(&qh_a, ());
    surf_a.commit();
    pump_act_pair(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a)],
    );
    let w1 = state.core.focused_window().expect("w1 mapped");

    // Map Window B on workspace 2.
    state.dispatch(Action::SwitchWorkspace(2));
    let surf_b = c_b
        .compositor
        .as_ref()
        .expect("comp B")
        .create_surface(&qh_b, ());
    let xdg_b = c_b
        .wm_base
        .as_ref()
        .expect("wm B")
        .get_xdg_surface(&surf_b, &qh_b, ());
    let _tl_b = xdg_b.get_toplevel(&qh_b, ());
    surf_b.commit();
    pump_act_pair(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    let w2 = state.core.focused_window().expect("w2 mapped");
    assert_ne!(w1, w2);

    // Return to workspace 1 (Window A focused).
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(w1));

    // (c2) Compositor external token switches workspace to 2 and focuses Window B cleanly!
    let ext_token = state.mint_external_activation_token(Some("org.example.Launched".to_owned()));
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(ext_token, &surf_b);
    pump_act_pair(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2));
    assert!(!state.core.window(w2).expect("w2").urgent);

    // (d) Token older than 10 s (`MAX_ACTIVATION_TOKEN_AGE`) is rejected as stale ->
    //     workspace stays 1, focus stays w1, and w2 + workspace 2 become urgent!
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w1 });
    let expired_ts = Instant::now()
        .checked_sub(MAX_ACTIVATION_TOKEN_AGE + Duration::from_secs(2))
        .expect("backdated timestamp");
    let stale_data = XdgActivationTokenData {
        timestamp: expired_ts,
        ..XdgActivationTokenData::default()
    };
    let (stale_tok, _) = state.xdg_activation_state.create_external_token(stale_data);
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(stale_tok.as_str().to_owned(), &surf_b);
    pump_act_pair(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );

    assert_eq!(
        state.core.active_workspace(),
        1,
        "stale (> 10 s) token MUST NOT switch workspace"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w1),
        "stale (> 10 s) token MUST NOT steal focus"
    );
    assert!(
        state.core.window(w2).expect("w2").urgent,
        "stale token denial must mark target window urgent"
    );
    assert!(
        state.core.workspace_has_urgent(2),
        "workspace 2 must reflect urgent target window"
    );
}

// ---------------------------------------------------------------------------
// Hardened `IpcServer` socket permissions, symlink refusal, and `SO_PEERCRED`
// ---------------------------------------------------------------------------

#[test]
fn ipc_server_enforces_0600_socket_0700_fallback_dir_refuses_symlinks_and_verifies_same_uid_ping() {
    let dir = tempfile::tempdir().expect("tempdir");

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
