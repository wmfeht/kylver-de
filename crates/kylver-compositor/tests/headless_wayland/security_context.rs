// SPDX-License-Identifier: MIT

use super::*;

use std::os::unix::net::UnixListener;

use kylver_compositor::backend::headless::Relocation;

use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

#[derive(Default)]
struct SecClient {
    globals: HashSet<String>,
    security_ctx_mgr: Option<WpSecurityContextManagerV1>,
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
}

dispatch!(SecClient, wl_registry::WlRegistry, () => on_wl_registry(proxy, queue));

fn on_wl_registry(
    state: &mut SecClient,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<SecClient>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wp_security_context_manager_v1" => {
                state.security_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_compositor" => {
                state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "xdg_wm_base" => {
                state.wm_base = Some(registry.bind(name, version.min(3), qh, ()));
            }
            _ => {}
        }
        state.globals.insert(interface);
    }
}

wayland_client::delegate_noop!(SecClient: ignore WpSecurityContextManagerV1);
wayland_client::delegate_noop!(SecClient: ignore WpSecurityContextV1);
wayland_client::delegate_noop!(SecClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(SecClient: ignore wl_surface::WlSurface);

dispatch!(SecClient, xdg_wm_base::XdgWmBase, () => pong(proxy));

dispatch!(SecClient, xdg_surface::XdgSurface, () => on_xdg_surface(proxy));

fn on_xdg_surface(
    state: &mut SecClient,
    event: xdg_surface::Event,
    xdg_surface: &xdg_surface::XdgSurface,
) {
    if let xdg_surface::Event::Configure { serial } = event {
        xdg_surface.ack_configure(serial);
        state.configured = true;
    }
}

wayland_client::delegate_noop!(SecClient: ignore xdg_toplevel::XdgToplevel);

#[test]
fn security_context_isolates_sandboxed_client_from_privileged_globals() {
    let harness = TestHarness::start(Size::new(1280, 720));

    // 1. Regular non-sandboxed client sees privileged desktop globals & wp_security_context_manager_v1,
    //    but NOT kylver_shell_manager_v1.
    let reg_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect regular client");
    let reg_conn = Connection::from_socket(reg_stream).expect("regular Wayland conn");
    let mut reg_queue = reg_conn.new_event_queue::<SecClient>();
    let reg_qh = reg_queue.handle();
    let _reg_registry = reg_conn.display().get_registry(&reg_qh, ());
    let mut reg_client = SecClient::default();
    reg_queue
        .roundtrip(&mut reg_client)
        .expect("regular client roundtrip");

    check_regular_globals(&reg_client);

    // 2. Trusted shell client sees BOTH kylver_shell_manager_v1 and wp_security_context_manager_v1.
    let shell_cli = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let shell_conn = Connection::from_socket(shell_cli).expect("trusted shell conn");
    let mut shell_queue = shell_conn.new_event_queue::<SecClient>();
    let shell_qh = shell_queue.handle();
    let _shell_registry = shell_conn.display().get_registry(&shell_qh, ());
    let mut shell_client = SecClient::default();
    shell_queue
        .roundtrip(&mut shell_client)
        .expect("trusted shell roundtrip");
    assert!(shell_client.globals.contains("kylver_shell_manager_v1"));
    assert!(
        shell_client
            .globals
            .contains("wp_security_context_manager_v1")
    );

    let sbx_sock_path = harness.tmp.path().join("sandbox-flatpak.sock");
    let close_write = sandbox_listener(
        &sbx_sock_path,
        &mut reg_queue,
        &mut reg_client,
        ["flatpak", "org.example.SandboxedApp", "inst-1"],
    );

    // 4. Sandboxed client connects through the security-context socket and enumerates globals.
    let sbx_stream = UnixStream::connect(&sbx_sock_path).expect("connect sandboxed client");
    let sbx_conn = Connection::from_socket(sbx_stream).expect("sandboxed Wayland conn");
    let mut sbx_queue = sbx_conn.new_event_queue::<SecClient>();
    let sbx_qh = sbx_queue.handle();
    let _sbx_registry = sbx_conn.display().get_registry(&sbx_qh, ());
    let mut sbx_client = SecClient::default();
    sbx_queue
        .roundtrip(&mut sbx_client)
        .expect("sandboxed client registry roundtrip");

    check_sandbox_globals(&sbx_client);
    map_sandbox_window(&mut sbx_queue, &mut sbx_client, &sbx_qh);

    // Dropping `close_fd` write end signals HUP to the compositor's `GuardedSecurityContextSource`,
    // unregistering and closing the listener socket so new connections fail.
    drop(close_write);
    wait_for_listener_close(&sbx_sock_path);

    harness
        .handle
        .stop()
        .expect("clean security context shutdown");
}

fn check_regular_globals(reg_client: &SecClient) {
    assert!(
        reg_client
            .globals
            .contains("wp_security_context_manager_v1")
    );
    assert!(reg_client.globals.contains("zwlr_screencopy_manager_v1"));
    assert!(reg_client.globals.contains("zwlr_output_manager_v1"));
    assert!(reg_client.globals.contains("zwlr_gamma_control_manager_v1"));
    assert!(reg_client.globals.contains("ext_session_lock_manager_v1"));
    assert!(!reg_client.globals.contains("kylver_shell_manager_v1"));
}

fn sandbox_listener(
    path: &Path,
    reg_queue: &mut EventQueue<SecClient>,
    reg_client: &mut SecClient,
    [engine, app, instance]: [&str; 3],
) -> UnixStream {
    let sbx_listener = UnixListener::bind(path).expect("bind sandbox listener");
    let (close_read, close_write) = UnixStream::pair().expect("close_fd pair");

    let mgr = reg_client
        .security_ctx_mgr
        .as_ref()
        .expect("wp_security_context_manager_v1 bound");
    let sec_ctx = mgr.create_listener(
        sbx_listener.as_fd(),
        close_read.as_fd(),
        &reg_queue.handle(),
        (),
    );
    sec_ctx.set_sandbox_engine(engine.to_owned());
    sec_ctx.set_app_id(app.to_owned());
    sec_ctx.set_instance_id(instance.to_owned());
    sec_ctx.commit();
    sec_ctx.destroy();
    reg_queue
        .roundtrip(reg_client)
        .expect("commit security context roundtrip");
    // Drop our copy of the listener & read end; compositor now owns the duplicated fds.
    drop(sbx_listener);
    drop(close_read);
    close_write
}

fn security_manager(socket: &Path) -> (EventQueue<SecClient>, SecClient) {
    let conn =
        Connection::from_socket(UnixStream::connect(socket).expect("connect")).expect("Wayland");
    let mut queue = conn.new_event_queue::<SecClient>();
    let _registry = conn.display().get_registry(&queue.handle(), ());
    let mut manager = SecClient::default();
    queue.roundtrip(&mut manager).expect("registry");
    (queue, manager)
}

#[test]
fn application_slots_follow_the_window_client_context() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let socket = harness.handle.socket_path();
    let (mut queue, mut manager) = security_manager(socket);
    let engine = "kylver-dev-driver";
    let app = "org.kylver.DevelopmentApplication";
    let mut windows = Vec::new();
    for (context, expected) in [
        (None, None),
        (Some([engine, app, "3"]), Some(3)),
        (Some(["other", app, "3"]), None),
        (Some([engine, "other", "2"]), None),
        (Some([engine, app, "02"]), None),
        (Some([engine, app, "4"]), None),
        (Some([engine, app, "2"]), Some(2)),
        (Some([engine, app, "1"]), Some(1)),
    ] {
        let path = harness.tmp.path().join(format!("{}.sock", windows.len()));
        let listener = context.map(|id| sandbox_listener(&path, &mut queue, &mut manager, id));
        let mut session = Session::connect(if listener.is_some() { &path } else { socket });
        let window = session.map(1);
        window.toplevel.set_app_id(app.to_owned());
        window.toplevel.set_title("1".to_owned());
        session.sync("commit matching application labels");
        let scene = harness.handle.compositor_snapshot().expect("snapshot");
        assert_eq!(scene.windows.len(), windows.len() + 1);
        let id = WindowId(scene.focused_window_id.expect("focus new window"));
        windows.push((id, session, window, expected));
    }
    for (id, mut session, window, expected) in windows {
        assert_eq!(
            harness.handle.application_slot(id).expect("query"),
            expected
        );
        window.destroy();
        session.sync("destroy");
        assert_eq!(harness.handle.application_slot(id).expect("removed"), None);
    }
}

fn map_focused(
    session: &mut Session,
    host: &HeadlessHandle,
    tag: u32,
) -> (ManagedTestWindow, WindowId) {
    let window = session.map(tag);
    session.sync("map toplevel");
    let scene = host.compositor_snapshot().expect("snapshot");
    (
        window,
        WindowId(scene.focused_window_id.expect("focused window")),
    )
}

fn dialog_clients(harness: &TestHarness) -> (Session, Session) {
    let (mut queue, mut manager) = security_manager(harness.handle.socket_path());
    let path = harness.tmp.path().join("dialogs.sock");
    let _listener = sandbox_listener(
        &path,
        &mut queue,
        &mut manager,
        [
            "kylver-dev-driver",
            "org.kylver.DevelopmentApplication",
            "2",
        ],
    );
    (Session::connect(&path), Session::connect(&path))
}

#[test]
fn relocate_rejects_application_claiming_fixture_name() {
    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let (mut app, _other) = dialog_clients(&harness);
    let (window, id) = map_focused(&mut app, &harness.handle, 1);
    window.toplevel.set_app_id("org.kylver.Fixture1".to_owned());
    window.surface.commit();
    app.sync("set fixture label");
    let scene = harness.handle.compositor_snapshot().expect("snapshot");
    assert_eq!(scene.windows[0].app_id, "org.kylver.Fixture1");
    assert!(
        !harness
            .handle
            .relocate_window(
                id,
                scene.structural_revision,
                Relocation::Workspace(2),
                false
            )
            .expect("relocate")
    );
    window.destroy();
    app.sync("destroy");
}

fn role(session: &Session, child: &ManagedTestWindow) -> XdgDialogV1 {
    session
        .state
        .dialog_manager
        .as_ref()
        .expect("xdg_wm_dialog_v1")
        .get_xdg_dialog(&child.toplevel, &session.qh, ())
}

#[test]
fn relocate_rechecks_modal_and_overview_blockers() {
    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let host = &harness.handle;
    let mut session = harness.connect();
    let (parent, id) = map_focused(&mut session, host, 1);
    parent.toplevel.set_app_id("org.kylver.Fixture1".to_owned());
    parent.surface.commit();
    let child = session.map(2);
    child.toplevel.set_parent(Some(&parent.toplevel));
    let role = role(&session, &child);
    let can_move = || {
        let scene = host.compositor_snapshot().expect("snapshot");
        host.relocate_window(
            id,
            scene.structural_revision,
            Relocation::Workspace(2),
            true,
        )
        .expect("validate relocation")
    };
    session.sync("map child");
    assert!(can_move());
    role.set_modal();
    session.sync("set modal");
    assert!(!can_move());
    role.unset_modal();
    session.sync("clear modal");
    assert!(can_move());
    host.send_key_chord(KeyChord::parse("Mod+O").expect("overview binding"))
        .expect("enter overview");
    assert!(!can_move());
    role.destroy();
    child.destroy();
    parent.destroy();
    session.try_roundtrip();
}

#[test]
fn dialog_owner_rejects_a_foreign_parent_in_the_same_slot() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let host = &harness.handle;
    let (mut first, mut second) = dialog_clients(&harness);
    let (parent, root) = map_focused(&mut first, host, 1);
    let _exported = first
        .state
        .exporter
        .as_ref()
        .expect("exporter")
        .export_toplevel(&parent.surface, &first.qh, ());
    first.sync("export");
    let handle = first.state.exported_handle.take().expect("handle");
    let (child, dialog) = map_focused(&mut second, host, 1);
    let imported = second
        .state
        .importer
        .as_ref()
        .expect("importer")
        .import_toplevel(handle, &second.qh, ());
    imported.set_parent_of(&child.surface);
    role(&second, &child).set_modal();
    second.sync("set foreign modal");
    let scene = host.compositor_snapshot().expect("snapshot");
    assert!(
        scene
            .windows
            .iter()
            .any(|w| w.id == dialog.0 && w.modal_parent == Some(root.0))
    );
    assert_eq!(host.application_slot(root).expect("parent"), Some(2));
    assert_eq!(host.application_slot(dialog).expect("child"), Some(2));
    assert_eq!(host.dialog_owner(dialog, root).expect("query"), None);
}

#[test]
fn dialog_owner_tracks_the_live_modal_parent_only() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let host = &harness.handle;
    let (mut session, _other) = dialog_clients(&harness);
    let (parent, root) = map_focused(&mut session, host, 1);
    let (_sibling, sibling) = map_focused(&mut session, host, 2);
    let (child, dialog) = map_focused(&mut session, host, 3);
    let role = role(&session, &child);
    child.toplevel.set_parent(Some(&parent.toplevel));
    session.sync("set parent");
    let owner = |dialog, root| host.dialog_owner(dialog, root).expect("dialog query");
    assert_eq!(owner(dialog, root), None);
    role.set_modal();
    session.sync("set modal");
    assert_eq!(owner(dialog, root), Some(2));
    for wrong in [sibling, dialog, WindowId(u64::MAX)] {
        assert_eq!(owner(dialog, wrong), None);
    }
    assert_eq!(owner(root, dialog), None);
    role.unset_modal();
    session.sync("unset modal");
    assert_eq!(owner(dialog, root), None);
    role.set_modal();
    session.sync("restore modal");
    assert_eq!(owner(dialog, root), Some(2));
    parent.destroy();
    session.sync("remove parent");
    assert_eq!(owner(dialog, root), None);
    role.destroy();
    child.destroy();
    session.sync("remove dialog");
    assert_eq!(owner(dialog, root), None);
}

fn check_sandbox_globals(sbx_client: &SecClient) {
    // Privileged globals MUST be hidden from sandboxed clients.
    for forbidden in [
        "wp_security_context_manager_v1",
        "kylver_shell_manager_v1",
        "zwlr_screencopy_manager_v1",
        "zwlr_output_manager_v1",
        "zwlr_gamma_control_manager_v1",
        "ext_session_lock_manager_v1",
    ] {
        assert!(
            !sbx_client.globals.contains(forbidden),
            "sandboxed client must NOT see privileged global {forbidden}, saw: {:?}",
            sbx_client.globals
        );
    }

    // Standard unprivileged desktop globals MUST remain visible.
    for allowed in [
        "wl_compositor",
        "xdg_wm_base",
        "xdg_activation_v1",
        "wl_data_device_manager",
        "kylver_rune_surface_manager_v1",
    ] {
        assert!(
            sbx_client.globals.contains(allowed),
            "sandboxed client must still see standard global {allowed}"
        );
    }
}

fn map_sandbox_window(
    sbx_queue: &mut EventQueue<SecClient>,
    sbx_client: &mut SecClient,
    sbx_qh: &QueueHandle<SecClient>,
) {
    // Sandboxed client can map a normal xdg_toplevel window cleanly.
    let surface = sbx_client
        .compositor
        .as_ref()
        .expect("sandbox wl_compositor")
        .create_surface(sbx_qh, ());
    let xdg_surface = sbx_client
        .wm_base
        .as_ref()
        .expect("sandbox xdg_wm_base")
        .get_xdg_surface(&surface, sbx_qh, ());
    let toplevel = xdg_surface.get_toplevel(sbx_qh, ());
    surface.commit();
    sbx_queue
        .roundtrip(sbx_client)
        .expect("sandbox xdg_toplevel configure roundtrip");
    assert!(
        sbx_client.configured,
        "sandboxed client xdg_toplevel must receive configure"
    );

    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    let _ = sbx_queue.roundtrip(sbx_client);
}

fn wait_for_listener_close(sbx_sock_path: &Path) {
    let close_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if UnixStream::connect(sbx_sock_path).is_err() {
            break;
        }
        assert!(
            Instant::now() < close_deadline,
            "security-context listener socket must close after close_fd HUP"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
