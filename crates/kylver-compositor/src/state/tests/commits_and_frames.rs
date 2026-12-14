use super::*;

#[test]
fn commit_filtering_ignores_empty_and_inactive_workspace_commits() {
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::reexports::wayland_protocols::xdg::shell::client::{
        xdg_surface, xdg_toplevel, xdg_wm_base,
    };
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_buffer, wl_callback, wl_compositor, wl_registry,
            wl_shm::{self, Format as ShmFormat},
            wl_shm_pool, wl_surface,
        },
    };

    #[derive(Default)]
    struct CommitClient {
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        frame_done_count: usize,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for CommitClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            (): &(),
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
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "wl_shm" => {
                        state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for CommitClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for CommitClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_callback::WlCallback, ()> for CommitClient {
        fn event(
            state: &mut Self,
            _: &wl_callback::WlCallback,
            ev: wl_callback::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(ev, wl_callback::Event::Done { .. }) {
                state.frame_done_count += 1;
            }
        }
    }
    impl Dispatch<wl_shm::WlShm, ()> for CommitClient {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_shm_pool::WlShmPool, ()> for CommitClient {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_buffer::WlBuffer, ()> for CommitClient {
        fn event(
            _: &mut Self,
            _: &wl_buffer::WlBuffer,
            _: wl_buffer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CommitClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            ev: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for CommitClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            ev: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for CommitClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-commit-filter-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
    let _server_client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert_client");
    let conn = Connection::from_socket(client_sock).expect("client conn");
    let mut eq = conn.new_event_queue::<CommitClient>();
    let qh = eq.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut cstate = CommitClient::default();

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<CommitClient>,
                cstate: &mut CommitClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = eq.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(cstate);
        }
    };

    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    let compositor = cstate.compositor.clone().expect("wl_compositor");
    let shm = cstate.shm.clone().expect("wl_shm");
    let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

    let memfd = memfd_create(c"kylver-commit-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let file = std::fs::File::from(memfd);
    file.set_len(256 * 256 * 4).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), 256 * 256 * 4, &qh, ());
    let buf = pool.create_buffer(0, 256, 256, 256 * 4, ShmFormat::Argb8888, &qh, ());

    let surf = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
    let _toplevel = xdg.get_toplevel(&qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(0, 0, 256, 256);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

    // Initial buffer attach on active workspace 1 marks redraw dirty.
    assert!(state.take_needs_redraw());

    // 1. Frame-callback-only commit (no buffer, no damage) must NOT mark needs_redraw!
    let _cb1 = surf.frame(&qh, ());
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    assert!(
        !state.take_needs_redraw(),
        "frame-callback-only commit on visible surface must not trigger redraw"
    );
    assert!(state.has_visible_pending_frame_callbacks());
    assert!(!state.has_inactive_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    assert_eq!(cstate.frame_done_count, 1);

    // 2. Real damage commit on visible surface DOES mark needs_redraw.
    surf.damage_buffer(0, 0, 16, 16);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    assert!(
        state.take_needs_redraw(),
        "damaged commit on visible surface must trigger redraw"
    );

    // 3. Switch to workspace 2 (window stays on workspace 1 -> inactive).
    state.dispatch(Action::SwitchWorkspace(2));
    // Snap the workspace slide immediately so workspace 1 is genuinely hidden.
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert!(!state.reconciler.is_workspace_sliding());
    let _ = state.take_needs_redraw();
    let _ = state.take_inactive_sync_commit();

    // New buffer + damage + frame callback on inactive workspace 1 must NOT trigger redraw,
    // MUST flag inactive_sync_commit, and MUST only show up under inactive frame callbacks.
    let _cb2 = surf.frame(&qh, ());
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(0, 0, 256, 256);
    surf.commit();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    assert!(
        !state.take_needs_redraw(),
        "commit on inactive workspace must not trigger active-output redraw"
    );
    assert!(
        state.take_inactive_sync_commit(),
        "new-buffer commit on inactive workspace must flag inactive_sync_commit"
    );
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());
    state.send_inactive_frame_callbacks();
    pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
    assert_eq!(cstate.frame_done_count, 2);
    assert!(!state.has_inactive_pending_frame_callbacks());
}

#[test]
fn inactive_workspace_toplevel_capture_exempts_frame_callback_throttling() {
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    use rustix::fs::{MemfdFlags, memfd_create};
    use smithay::reexports::wayland_protocols::{
        ext::{
            foreign_toplevel_list::v1::client::{
                ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
                ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
            },
            image_capture_source::v1::client::{
                ext_foreign_toplevel_image_capture_source_manager_v1::{
                    self, ExtForeignToplevelImageCaptureSourceManagerV1,
                },
                ext_image_capture_source_v1,
            },
            image_copy_capture::v1::client::{
                ext_image_copy_capture_cursor_session_v1,
                ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                ext_image_copy_capture_session_v1,
            },
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_buffer, wl_callback, wl_compositor, wl_pointer, wl_registry, wl_seat,
            wl_shm::{self, Format as ShmFormat},
            wl_shm_pool, wl_surface,
        },
    };

    #[derive(Default)]
    struct TestClient {
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        foreign_list: Option<ExtForeignToplevelListV1>,
        toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
        copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
        handles: Vec<(Option<ExtForeignToplevelHandleV1>, String)>,
        frame_done_counts: [usize; 2],
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for TestClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            (): &(),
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
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "wl_shm" => {
                        state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                    }
                    "wl_seat" => {
                        let seat: wl_seat::WlSeat = reg.bind(name, version.min(7), qh, ());
                        state.pointer = Some(seat.get_pointer(qh, ()));
                        state.seat = Some(seat);
                    }
                    "ext_foreign_toplevel_list_v1" => {
                        state.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                        state.toplevel_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "ext_image_copy_capture_manager_v1" => {
                        state.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_callback::WlCallback, usize> for TestClient {
        fn event(
            state: &mut Self,
            _: &wl_callback::WlCallback,
            ev: wl_callback::Event,
            slot: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(ev, wl_callback::Event::Done { .. }) {
                state.frame_done_counts[*slot] += 1;
            }
        }
    }
    impl Dispatch<wl_shm::WlShm, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_shm_pool::WlShmPool, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_buffer::WlBuffer, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_buffer::WlBuffer,
            _: wl_buffer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_seat::WlSeat, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_seat::WlSeat,
            _: wl_seat::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_pointer::WlPointer, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &wl_pointer::WlPointer,
            _: wl_pointer::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for TestClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            ev: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for TestClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            ev: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ExtForeignToplevelListV1, ()> for TestClient {
        fn event(
            state: &mut Self,
            _: &ExtForeignToplevelListV1,
            ev: ext_foreign_toplevel_list_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
                state.handles.push((Some(toplevel), String::new()));
            }
        }

        wayland_client::event_created_child!(TestClient, ExtForeignToplevelListV1, [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]);
    }
    impl Dispatch<ExtForeignToplevelHandleV1, ()> for TestClient {
        fn event(
            state: &mut Self,
            proxy: &ExtForeignToplevelHandleV1,
            ev: ext_foreign_toplevel_handle_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_foreign_toplevel_handle_v1::Event::Title { title } = ev
                && let Some(entry) = state
                    .handles
                    .iter_mut()
                    .find(|(h, _)| h.as_ref() == Some(proxy))
            {
                entry.1 = title;
            }
        }
    }
    impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &ExtForeignToplevelImageCaptureSourceManagerV1,
            _: ext_foreign_toplevel_image_capture_source_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ext_image_capture_source_v1::ExtImageCaptureSourceV1, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
            _: ext_image_capture_source_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &ExtImageCopyCaptureManagerV1,
            _: ext_image_copy_capture_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()> for TestClient {
        fn event(
            _: &mut Self,
            _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
            _: ext_image_copy_capture_session_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1, ()>
        for TestClient
    {
        fn event(
            _: &mut Self,
            _: &ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
            _: ext_image_copy_capture_cursor_session_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-capture-pacing-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    let pump = |display: &mut Display<KylverState>,
                state: &mut KylverState,
                conn: &Connection,
                eq: &mut wayland_client::EventQueue<TestClient>,
                cstate: &mut TestClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = eq.prepare_read() {
                let _ = guard.read();
            }
            let _ = eq.dispatch_pending(cstate);
        }
    };

    // Connect app client with two toplevel windows on workspace 1.
    let (app_server_sock, app_client_sock) = UnixStream::pair().expect("socketpair");
    let _app_server_client = display
        .handle()
        .insert_client(app_server_sock, Arc::new(ClientState::default()))
        .expect("insert app client");
    let app_conn = Connection::from_socket(app_client_sock).expect("app conn");
    let mut app_eq = app_conn.new_event_queue::<TestClient>();
    let app_qh = app_eq.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app_state = TestClient::default();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );

    let compositor = app_state.compositor.clone().expect("wl_compositor");
    let shm = app_state.shm.clone().expect("wl_shm");
    let wm_base = app_state.wm_base.clone().expect("xdg_wm_base");

    let memfd = memfd_create(c"kylver-cap-pace-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let file = std::fs::File::from(memfd);
    file.set_len(128 * 128 * 4).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), 128 * 128 * 4, &app_qh, ());
    let buf = pool.create_buffer(0, 128, 128, 128 * 4, ShmFormat::Argb8888, &app_qh, ());

    let surf_a = compositor.create_surface(&app_qh, ());
    let xdg_a = wm_base.get_xdg_surface(&surf_a, &app_qh, ());
    let tl_a = xdg_a.get_toplevel(&app_qh, ());
    tl_a.set_title("captured-win".to_owned());
    surf_a.attach(Some(&buf), 0, 0);
    surf_a.damage_buffer(0, 0, 128, 128);
    surf_a.commit();

    let surf_b = compositor.create_surface(&app_qh, ());
    let xdg_b = wm_base.get_xdg_surface(&surf_b, &app_qh, ());
    let tl_b = xdg_b.get_toplevel(&app_qh, ());
    tl_b.set_title("uncaptured-win".to_owned());
    surf_b.attach(Some(&buf), 0, 0);
    surf_b.damage_buffer(0, 0, 128, 128);
    surf_b.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );

    let win_a = *state
        .windows
        .keys()
        .find(|&&id| {
            state
                .core
                .window(id)
                .is_some_and(|w| w.title == "captured-win")
        })
        .expect("win_a");
    let win_b = *state
        .windows
        .keys()
        .find(|&&id| {
            state
                .core
                .window(id)
                .is_some_and(|w| w.title == "uncaptured-win")
        })
        .expect("win_b");

    // Switch to workspace 2 so both windows are on inactive workspace 1.
    state.dispatch(Action::SwitchWorkspace(2));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert!(!state.is_window_visible(win_a));
    assert!(!state.is_window_visible(win_b));

    // Connect capture client.
    let (cap_server_sock, cap_client_sock) = UnixStream::pair().expect("socketpair");
    let _cap_server_client = display
        .handle()
        .insert_client(cap_server_sock, Arc::new(ClientState::default()))
        .expect("insert cap client");
    let cap_conn = Connection::from_socket(cap_client_sock).expect("cap conn");
    let mut cap_eq = cap_conn.new_event_queue::<TestClient>();
    let cap_qh = cap_eq.handle();
    let _cap_reg = cap_conn.display().get_registry(&cap_qh, ());
    let mut cap_state = TestClient::default();
    pump(
        &mut display,
        &mut state,
        &cap_conn,
        &mut cap_eq,
        &mut cap_state,
    );

    let handle_a = cap_state
        .handles
        .iter()
        .find(|(_, title)| title == "captured-win")
        .and_then(|(h, _)| h.clone())
        .expect("foreign handle for win_a");
    let src_a = cap_state
        .toplevel_source_mgr
        .clone()
        .expect("toplevel_source_mgr")
        .create_source(&handle_a, &cap_qh, ());
    let copy_mgr = cap_state.copy_mgr.clone().expect("copy_mgr");
    let pointer = cap_state.pointer.clone().expect("pointer");

    // 1. Without a content capture session, both inactive windows are throttled.
    let _cb_a0 = surf_a.frame(&app_qh, 0);
    surf_a.commit();
    let _cb_b0 = surf_b.frame(&app_qh, 1);
    surf_b.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert!(!state.is_window_actively_captured(win_a));
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());

    // 2. A pointer-cursor-only capture session must NOT exempt the toplevel from throttling.
    let cur_sess = copy_mgr.create_pointer_cursor_session(&src_a, &pointer, &cap_qh, ());
    let cur_inner = cur_sess.get_capture_session(&cap_qh, ());
    pump(
        &mut display,
        &mut state,
        &cap_conn,
        &mut cap_eq,
        &mut cap_state,
    );
    assert!(
        !state.is_window_actively_captured(win_a),
        "cursor-only capture session must not unthrottle toplevel frame callbacks"
    );
    assert!(!state.has_visible_pending_frame_callbacks());
    cur_inner.destroy();
    cur_sess.destroy();
    pump(
        &mut display,
        &mut state,
        &cap_conn,
        &mut cap_eq,
        &mut cap_state,
    );

    // 3. Starting an active content toplevel capture session on win_a immediately exempts
    //    win_a while keeping sibling uncaptured win_b throttled.
    let sess_a = copy_mgr.create_session(
        &src_a,
        ext_image_copy_capture_manager_v1::Options::empty(),
        &cap_qh,
        (),
    );
    pump(
        &mut display,
        &mut state,
        &cap_conn,
        &mut cap_eq,
        &mut cap_state,
    );
    assert!(state.is_window_actively_captured(win_a));
    assert!(!state.is_window_actively_captured(win_b));
    assert!(!state.should_hide_x11_window(win_a));
    assert!(state.should_hide_x11_window(win_b));
    assert!(state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());

    state.send_visible_frame_callbacks();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert_eq!(
        app_state.frame_done_counts[0], 1,
        "captured inactive window must receive active-cadence frame callback"
    );
    assert_eq!(
        app_state.frame_done_counts[1], 0,
        "uncaptured sibling on inactive workspace must remain throttled"
    );
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());

    // 4. Locking the session suppresses active pacing of captured inactive windows; unlocking
    //    restores it while the capture session remains alive.
    let _cb_a_lock = surf_a.frame(&app_qh, 0);
    surf_a.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    state.dispatch(Action::LockSession);
    assert!(!state.is_window_actively_captured(win_a));
    assert!(!state.has_visible_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert_eq!(app_state.frame_done_counts[0], 1);
    state.dispatch(Action::SessionUnlocked);
    assert!(state.is_window_actively_captured(win_a));
    assert!(state.has_visible_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert_eq!(app_state.frame_done_counts[0], 2);

    // 5. Destroying the capture session immediately resumes 1 FPS throttling for win_a.
    sess_a.destroy();
    pump(
        &mut display,
        &mut state,
        &cap_conn,
        &mut cap_eq,
        &mut cap_state,
    );
    assert!(!state.is_window_actively_captured(win_a));
    assert!(state.should_hide_x11_window(win_a));
    let _cb_a_after_destroy = surf_a.frame(&app_qh, 0);
    surf_a.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());
    state.send_inactive_frame_callbacks();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert_eq!(app_state.frame_done_counts[0], 3);
    assert_eq!(app_state.frame_done_counts[1], 1);

    // 6. Client disconnect without explicit destroy() also immediately resumes throttling.
    {
        let (dc_server_sock, dc_client_sock) = UnixStream::pair().expect("socketpair");
        let _dc_server_client = display
            .handle()
            .insert_client(dc_server_sock, Arc::new(ClientState::default()))
            .expect("insert dc client");
        let dc_conn = Connection::from_socket(dc_client_sock).expect("dc conn");
        let mut dc_eq = dc_conn.new_event_queue::<TestClient>();
        let dc_qh = dc_eq.handle();
        let _dc_reg = dc_conn.display().get_registry(&dc_qh, ());
        let mut dc_state = TestClient::default();
        pump(
            &mut display,
            &mut state,
            &dc_conn,
            &mut dc_eq,
            &mut dc_state,
        );
        let dc_handle_a = dc_state
            .handles
            .iter()
            .find(|(_, title)| title == "captured-win")
            .and_then(|(h, _)| h.clone())
            .expect("dc foreign handle for win_a");
        let dc_src = dc_state
            .toplevel_source_mgr
            .clone()
            .expect("dc toplevel_source_mgr")
            .create_source(&dc_handle_a, &dc_qh, ());
        let _dc_sess = dc_state
            .copy_mgr
            .clone()
            .expect("dc copy_mgr")
            .create_session(
                &dc_src,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &dc_qh,
                (),
            );
        pump(
            &mut display,
            &mut state,
            &dc_conn,
            &mut dc_eq,
            &mut dc_state,
        );
        assert!(state.is_window_actively_captured(win_a));
    }
    for _ in 0..4 {
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
    }
    assert!(
        !state.is_window_actively_captured(win_a),
        "disconnecting capture client must immediately resume inactive-workspace throttling"
    );

    // 7. Native single-window recording also exempts the targeted inactive window until stop.
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let rec_path = tmp_dir
        .path()
        .join("win-rec.mp4")
        .to_string_lossy()
        .into_owned();
    state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: win_a.0 },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 30,
            save_path: Some(rec_path),
        })
        .expect("start single-window recording");
    assert!(state.is_window_actively_captured(win_a));
    assert!(!state.is_window_actively_captured(win_b));
    let _cb_a_rec = surf_a.frame(&app_qh, 0);
    surf_a.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert!(state.has_visible_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert_eq!(app_state.frame_done_counts[0], 4);

    state
        .execute_capture_action(CaptureAction::RecordStop)
        .expect("stop single-window recording");
    assert!(!state.is_window_actively_captured(win_a));
    let _cb_a_post_rec = surf_a.frame(&app_qh, 0);
    surf_a.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_eq,
        &mut app_state,
    );
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());
}
