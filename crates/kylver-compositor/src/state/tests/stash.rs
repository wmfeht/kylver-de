use super::*;

#[test]
fn wayland_toplevel_stash_suspend_single_resume_configure_and_wake_before_close() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-wayland-stash-suspend-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init state");

    let (srv, cli) = UnixStream::pair().expect("pair");
    let _server_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<DesktopProtoClient>();
    let qh = queue.handle();
    let mut client = DesktopProtoClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let surf = compositor.create_surface(&qh, ());
    let xdg_surf = wm_base.get_xdg_surface(&surf, &qh, ());
    let _toplevel = xdg_surf.get_toplevel(&qh, ());
    surf.commit();
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);

    let win_id = *state.windows.keys().next().expect("toplevel registered");
    let suspended_code = u32::from(xdg_toplevel::State::Suspended);
    let activated_code = u32::from(xdg_toplevel::State::Activated);
    assert!(!client.last_states.contains(&suspended_code));
    assert!(client.last_states.contains(&activated_code));

    // 1. Stash sends xdg_toplevel::State::Suspended and clears Activated.
    state.dispatch(Action::StashFocused);
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(state.core.is_window_stashed(win_id));
    assert!(
        client.last_states.contains(&suspended_code),
        "stashing must advertise xdg_toplevel::State::Suspended"
    );
    assert!(
        !client.last_states.contains(&activated_code),
        "stashing must clear xdg_toplevel::State::Activated"
    );

    // 2. Unstash sends a SINGLE combined configure (clearing Suspended + restoring Activated),
    //    never a redundant intermediate configure.
    let cfg_before_unstash = client.configure_count;
    state.dispatch(Action::UnstashWindow {
        id: win_id,
        target_workspace: 1,
    });
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert_eq!(
        client.configure_count,
        cfg_before_unstash + 1,
        "unstashing must coalesce ResumeStashedWindow and ConfigureWindow into one configure"
    );
    assert!(!client.last_states.contains(&suspended_code));
    assert!(client.last_states.contains(&activated_code));

    // 3. Re-stash and close_window: clears State::Suspended before sending xdg_toplevel::close!
    state.dispatch(Action::StashFocused);
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(client.last_states.contains(&suspended_code));

    let cfg_before_close = client.configure_count;
    assert!(state.close_window(win_id));
    pump_desktop_proto(&mut display, &mut state, &conn, &mut queue, &mut client);
    assert!(
        client.configure_count > cfg_before_close,
        "closing a stashed Wayland window must emit a wake configure clearing Suspended"
    );
    assert!(
        !client.last_states.contains(&suspended_code),
        "closing a stashed Wayland window must clear xdg_toplevel::State::Suspended first"
    );
}

#[test]
fn overview_close_save_changes_modal_rescue_unstashes_parent_and_focuses_dialog_via_set_parent_and_activation()
 {
    use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
    use wayland_protocols::xdg::{
        activation::v1::client::{
            xdg_activation_token_v1::{self, XdgActivationTokenV1},
            xdg_activation_v1::{self, XdgActivationV1},
        },
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    #[derive(Default)]
    struct RescueClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        activation: Option<XdgActivationV1>,
        tokens: Vec<String>,
    }

    impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for RescueClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "xdg_activation_v1" => {
                        state.activation = Some(registry.bind(name, 1, qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl wayland_client::Dispatch<wl_compositor::WlCompositor, ()> for RescueClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<wl_surface::WlSurface, ()> for RescueClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<xdg_wm_base::XdgWmBase, ()> for RescueClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            ev: xdg_wm_base::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl wayland_client::Dispatch<xdg_surface::XdgSurface, ()> for RescueClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            ev: xdg_surface::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                surf.ack_configure(serial);
            }
        }
    }
    impl wayland_client::Dispatch<xdg_toplevel::XdgToplevel, ()> for RescueClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<XdgActivationV1, ()> for RescueClient {
        fn event(
            _: &mut Self,
            _: &XdgActivationV1,
            _: xdg_activation_v1::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<XdgActivationTokenV1, ()> for RescueClient {
        fn event(
            state: &mut Self,
            _: &XdgActivationTokenV1,
            ev: xdg_activation_token_v1::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let xdg_activation_token_v1::Event::Done { token } = ev {
                state.tokens.push(token);
            }
        }
    }

    let pump_rescue = |display: &mut Display<KylverState>,
                       state: &mut KylverState,
                       conn: &wayland_client::Connection,
                       queue: &mut wayland_client::EventQueue<RescueClient>,
                       client: &mut RescueClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(client);
        }
    };

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-close-rescue-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (srv, cli) = std::os::unix::net::UnixStream::pair().expect("socketpair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = wayland_client::Connection::from_socket(cli).expect("connect");
    let mut queue = conn.new_event_queue::<RescueClient>();
    let qh = queue.handle();
    let mut client = RescueClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let activation = client.activation.clone().expect("xdg_activation_v1");

    // --- Scenario A: Stashed window responds to overview close with a `set_parent` modal ---
    let parent_surf = compositor.create_surface(&qh, ());
    let parent_xdg = wm_base.get_xdg_surface(&parent_surf, &qh, ());
    let parent_tl = parent_xdg.get_toplevel(&qh, ());
    parent_surf.commit();
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    let parent_id = *state.windows.keys().next().expect("parent window");
    state.dispatch(Action::StashFocused);
    assert!(state.core.is_window_stashed(parent_id));

    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert!(state.close_window(parent_id));
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    // Client opens a "Save changes?" transient child with `xdg_toplevel::set_parent`.
    let modal_surf = compositor.create_surface(&qh, ());
    let modal_xdg = wm_base.get_xdg_surface(&modal_surf, &qh, ());
    let modal_tl = modal_xdg.get_toplevel(&qh, ());
    modal_tl.set_parent(Some(&parent_tl));
    modal_surf.commit();
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    let modal_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("modal window");
    assert!(
        !state.core.is_overview_active(),
        "close-triggered Save Changes modal must exit overview automatically"
    );
    assert!(
        !state.core.is_window_stashed(parent_id),
        "parent window must be unstashed automatically when rescuing its Save Changes modal"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(modal_id),
        "Save Changes modal dialog must receive focus immediately"
    );

    // --- Scenario B: Off-workspace window on WS 2 responds to overview close via xdg_activation_v1 ---
    state.dispatch(Action::SwitchWorkspace(2));
    let doc_surf = compositor.create_surface(&qh, ());
    let doc_xdg = wm_base.get_xdg_surface(&doc_surf, &qh, ());
    let _doc_tl = doc_xdg.get_toplevel(&qh, ());
    doc_surf.commit();
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    let doc_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id && id != modal_id)
        .expect("doc window on WS 2");
    assert_eq!(state.core.window(doc_id).expect("doc").workspace, 2);

    // Switch back to WS 1, open overview, and close the off-workspace WS 2 window.
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert!(state.close_window(doc_id));
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    // Client fires an unserialed xdg_activation_v1 request on `doc_surf`.
    let tok_obj = activation.get_activation_token(&qh, ());
    tok_obj.commit();
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);
    let token_str = client.tokens.pop().expect("activation token");
    activation.activate(token_str, &doc_surf);
    pump_rescue(&mut display, &mut state, &conn, &mut queue, &mut client);

    assert!(
        !state.core.is_overview_active(),
        "close-triggered xdg_activation_v1 rescue must exit overview"
    );
    assert_eq!(
        state.core.active_workspace(),
        2,
        "overview rescue must land directly on the closed window's workspace"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(doc_id),
        "rescued off-workspace window must receive focus"
    );
}

#[test]
fn stash_hybrid_freeze_sync_activity_snapshot_explicit_sync_and_second_window_thaw_e2e() {
    use kylver_protocol::ipc::ActivitySnapshot;
    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
        self as ClientShellMgrMod, KylverShellManagerV1 as ClientShellMgr,
    };
    use std::os::fd::BorrowedFd;
    use std::sync::Mutex as StdMutex;
    use wayland_client::protocol::wl_registry;

    struct RecordingFreezer {
        unit_for_pid: HashMap<u32, String>,
        frozen: Arc<StdMutex<Vec<String>>>,
        thawed: Arc<StdMutex<Vec<String>>>,
    }

    impl crate::stash::UnitFreezer for RecordingFreezer {
        fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
            self.unit_for_pid.get(&pid).cloned()
        }
        fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
            self.frozen.lock().expect("lock").push(unit.to_owned());
            Ok(())
        }
        fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
            self.thawed.lock().expect("lock").push(unit.to_owned());
            Ok(())
        }
    }

    #[derive(Default)]
    struct ShellV6Client {
        manager: Option<ClientShellMgr>,
    }

    impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for ShellV6Client {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
                && interface == "kylver_shell_manager_v1"
            {
                assert_eq!(version, 6, "compositor must advertise kylver_shell_v1 v6");
                state.manager = Some(registry.bind(name, 6, qh, ()));
            }
        }
    }
    impl wayland_client::Dispatch<ClientShellMgr, ()> for ShellV6Client {
        fn event(
            _: &mut Self,
            _: &ClientShellMgr,
            _: ClientShellMgrMod::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-stash-v6-e2e-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let frozen_log = Arc::new(StdMutex::new(Vec::new()));
    let thawed_log = Arc::new(StdMutex::new(Vec::new()));
    let my_pid = std::process::id();
    let mut unit_for_pid = HashMap::new();
    unit_for_pid.insert(my_pid, "app-editor-1.scope".to_owned());
    state.stash.set_freezer(Box::new(RecordingFreezer {
        unit_for_pid,
        frozen: Arc::clone(&frozen_log),
        thawed: Arc::clone(&thawed_log),
    }));

    // Connect trusted shell client (v6) and regular app client.
    let (srv_sh, cli_sh) = std::os::unix::net::UnixStream::pair().expect("shell pair");
    display
        .handle()
        .insert_client(srv_sh, Arc::new(ClientState::trusted_shell()))
        .expect("insert shell");
    let conn_sh = wayland_client::Connection::from_socket(cli_sh).expect("shell conn");
    let mut q_sh = conn_sh.new_event_queue::<ShellV6Client>();
    let qh_sh = q_sh.handle();
    let mut shell_client = ShellV6Client::default();
    let _reg_sh = conn_sh.display().get_registry(&qh_sh, ());

    let (srv_app, cli_app) = std::os::unix::net::UnixStream::pair().expect("app pair");
    display
        .handle()
        .insert_client(srv_app, Arc::new(ClientState::default()))
        .expect("insert app");
    let conn_app = wayland_client::Connection::from_socket(cli_app).expect("app conn");
    let mut q_app = conn_app.new_event_queue::<DesktopProtoClient>();
    let qh_app = q_app.handle();
    let mut app_client = DesktopProtoClient::default();
    let _reg_app = conn_app.display().get_registry(&qh_app, ());

    let pump_both = |display: &mut Display<KylverState>,
                     state: &mut KylverState,
                     conn_sh: &wayland_client::Connection,
                     q_sh: &mut wayland_client::EventQueue<ShellV6Client>,
                     shell_client: &mut ShellV6Client,
                     conn_app: &wayland_client::Connection,
                     q_app: &mut wayland_client::EventQueue<DesktopProtoClient>,
                     app_client: &mut DesktopProtoClient| {
        for _ in 0..4 {
            let _ = conn_sh.flush();
            let _ = conn_app.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(g) = conn_sh.prepare_read() {
                let _ = g.read();
            }
            let _ = q_sh.dispatch_pending(shell_client);
            if let Some(g) = conn_app.prepare_read() {
                let _ = g.read();
            }
            let _ = q_app.dispatch_pending(app_client);
        }
    };

    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );

    let shell_mgr = shell_client.manager.clone().expect("shell v6 manager");
    let compositor = app_client.compositor.clone().expect("wl_compositor");
    let wm_base = app_client.wm_base.clone().expect("xdg_wm_base");

    // Map app window 1 with non-terminal app_id.
    let s1 = compositor.create_surface(&qh_app, ());
    let x1 = wm_base.get_xdg_surface(&s1, &qh_app, ());
    let t1 = x1.get_toplevel(&qh_app, ());
    t1.set_app_id("org.example.editor".to_owned());
    s1.commit();
    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );
    let w1 = *state.windows.keys().next().expect("w1");

    // 1. Before shell sends sync_activity_snapshot, fail-safe holds freeze!
    assert!(!state.stash.is_activity_snapshot_fresh());
    state.dispatch(Action::StashFocused);
    assert!(state.core.is_window_stashed(w1));
    assert!(!state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
    assert!(frozen_log.lock().expect("lock").is_empty());

    // 2. Shell sends empty sync_activity_snapshot over kylver_shell_v1 v6, while explicit sync
    //    acquire is unsignaled -> freeze defers until explicit sync signals!
    state.test_unsignaled_sync_windows.insert(w1);
    shell_mgr
        .sync_activity_snapshot(serde_json::to_string(&ActivitySnapshot::default()).expect("json"));
    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );
    assert!(state.stash.is_activity_snapshot_fresh());
    let t_due = Instant::now() + Duration::from_secs(2);
    assert!(!state.tick_stash_suspend(t_due));
    assert!(frozen_log.lock().expect("lock").is_empty());
    assert!(
        state
            .next_stash_freeze_deadline(t_due)
            .is_some_and(|d| d >= Duration::from_millis(crate::stash::FREEZE_DEFER_POLL_MS)),
        "explicit-sync deferral must reschedule >= 50ms later to avoid 100% CPU spin"
    );

    // Explicit sync signals -> after 50ms defer poll window, tick freezes w1's isolated scope!
    state.test_unsignaled_sync_windows.remove(&w1);
    assert!(
        state.tick_stash_suspend(t_due + Duration::from_millis(crate::stash::FREEZE_DEFER_POLL_MS))
    );
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );
    assert!(!state.should_ping_window(w1));
    assert_eq!(
        frozen_log.lock().expect("lock").as_slice(),
        &["app-editor-1.scope".to_owned()]
    );

    // 3. Shell pushes active_media_pids containing client's kernel-verified PID ->
    //    immediate ThawUnit + StashedExempt + clears State::Suspended!
    shell_mgr.sync_activity_snapshot(
        serde_json::to_string(&ActivitySnapshot {
            active_media_pids: vec![my_pid],
            active_media_app_names: Vec::new(),
            dbus_service_pids: Vec::new(),
        })
        .expect("json"),
    );
    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::StashedExempt
    );
    assert_eq!(thawed_log.lock().expect("lock").len(), 1);
    assert!(state.should_ping_window(w1));

    // 4. Media stops -> re-freezes after grace; then mapping a 2nd window in the same scope
    //    immediately calls ThawUnit and downgrades w1 to WaylandSuspended!
    shell_mgr
        .sync_activity_snapshot(serde_json::to_string(&ActivitySnapshot::default()).expect("json"));
    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );
    assert!(state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );

    let s2 = compositor.create_surface(&qh_app, ());
    let x2 = wm_base.get_xdg_surface(&s2, &qh_app, ());
    let _t2 = x2.get_toplevel(&qh_app, ());
    s2.commit();
    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::WaylandSuspended,
        "mapping a 2nd window in a frozen scope must immediately thaw & downgrade to WaylandSuspended"
    );
    assert_eq!(thawed_log.lock().expect("lock").len(), 2);

    // 5. Shell destroys its manager -> activity snapshot immediately becomes stale (fail-safe).
    shell_mgr.destroy();
    pump_both(
        &mut display,
        &mut state,
        &conn_sh,
        &mut q_sh,
        &mut shell_client,
        &conn_app,
        &mut q_app,
        &mut app_client,
    );
    assert!(
        !state.stash.is_activity_snapshot_fresh(),
        "disconnecting kylver-shell must mark activity snapshot stale to hold new FreezeUnit calls"
    );
}

#[test]
fn stash_per_client_flush_backpressure_and_exact_selection_owner_tracking_and_takeover() {
    use kylver_protocol::ipc::ActivitySnapshot;
    use std::os::fd::BorrowedFd;
    use std::sync::Mutex as StdMutex;
    use wayland_client::protocol::{
        wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
        wl_registry, wl_seat, wl_surface,
    };
    use wayland_protocols::wp::primary_selection::zv1::client::{
        zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
        zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
        zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
    };
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

    struct RecordingFreezer {
        unit_for_pid: HashMap<u32, String>,
        frozen: Arc<StdMutex<Vec<String>>>,
        thawed: Arc<StdMutex<Vec<String>>>,
    }

    impl crate::stash::UnitFreezer for RecordingFreezer {
        fn resolve_unit_for_pidfd(&self, _pidfd: BorrowedFd<'_>, pid: u32) -> Option<String> {
            self.unit_for_pid.get(&pid).cloned()
        }
        fn resolve_unit_for_activity_pid(&self, _pid: u32) -> Option<String> {
            None
        }
        fn freeze_unit(&mut self, unit: &str) -> Result<(), String> {
            self.frozen.lock().expect("lock").push(unit.to_owned());
            Ok(())
        }
        fn thaw_unit(&mut self, unit: &str) -> Result<(), String> {
            self.thawed.lock().expect("lock").push(unit.to_owned());
            Ok(())
        }
    }

    #[derive(Default)]
    struct SelectionAppClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        data_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
        primary_mgr: Option<ZwpPrimarySelectionDeviceManagerV1>,
    }

    impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for SelectionAppClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(reg.bind(name, version.min(8), qh, ()));
                    }
                    "wl_data_device_manager" => {
                        state.data_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                    }
                    "zwp_primary_selection_device_manager_v1" => {
                        state.primary_mgr = Some(reg.bind(name, 1, qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    macro_rules! noop_sel_dispatch {
        ($($ty:ty),* $(,)?) => {
            $(
                impl wayland_client::Dispatch<$ty, ()> for SelectionAppClient {
                    fn event(
                        _: &mut Self,
                        _: &$ty,
                        _: <$ty as wayland_client::Proxy>::Event,
                        _: &(),
                        _: &wayland_client::Connection,
                        _: &wayland_client::QueueHandle<Self>,
                    ) {
                    }
                }
            )*
        };
    }
    noop_sel_dispatch!(
        wl_compositor::WlCompositor,
        wl_surface::WlSurface,
        wl_seat::WlSeat,
        wl_data_device_manager::WlDataDeviceManager,
        wl_data_source::WlDataSource,
        wl_data_offer::WlDataOffer,
        ZwpPrimarySelectionDeviceManagerV1,
        ZwpPrimarySelectionSourceV1,
        ZwpPrimarySelectionOfferV1,
        xdg_toplevel::XdgToplevel,
    );
    impl wayland_client::Dispatch<wl_data_device::WlDataDevice, ()> for SelectionAppClient {
        fn event(
            _: &mut Self,
            _: &wl_data_device::WlDataDevice,
            _: wl_data_device::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
        wayland_client::event_created_child!(SelectionAppClient, wl_data_device::WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
        ]);
    }
    impl wayland_client::Dispatch<ZwpPrimarySelectionDeviceV1, ()> for SelectionAppClient {
        fn event(
            _: &mut Self,
            _: &ZwpPrimarySelectionDeviceV1,
            _: zwp_primary_selection_device_v1::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
        wayland_client::event_created_child!(SelectionAppClient, ZwpPrimarySelectionDeviceV1, [
            zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (ZwpPrimarySelectionOfferV1, ()),
        ]);
    }
    impl wayland_client::Dispatch<xdg_wm_base::XdgWmBase, ()> for SelectionAppClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            ev: xdg_wm_base::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }
    impl wayland_client::Dispatch<xdg_surface::XdgSurface, ()> for SelectionAppClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            ev: xdg_surface::Event,
            _: &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = ev {
                surf.ack_configure(serial);
            }
        }
    }

    let pump_sel = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &wayland_client::Connection,
                    q: &mut wayland_client::EventQueue<SelectionAppClient>,
                    c: &mut SelectionAppClient| {
        for _ in 0..4 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = state.flush_display_clients(display);
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            let _ = q.dispatch_pending(c);
        }
    };

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-sel-backpressure-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let frozen_log = Arc::new(StdMutex::new(Vec::new()));
    let thawed_log = Arc::new(StdMutex::new(Vec::new()));
    let my_pid = std::process::id();
    let mut unit_for_pid = HashMap::new();
    unit_for_pid.insert(my_pid, "app-notes-1.scope".to_owned());
    state.stash.set_freezer(Box::new(RecordingFreezer {
        unit_for_pid,
        frozen: Arc::clone(&frozen_log),
        thawed: Arc::clone(&thawed_log),
    }));
    state.on_shell_activity_snapshot(ActivitySnapshot::default());

    let (srv, cli) = std::os::unix::net::UnixStream::pair().expect("pair");
    let srv_client = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let client_id = srv_client.id();
    let conn = wayland_client::Connection::from_socket(cli).expect("conn");
    let mut q = conn.new_event_queue::<SelectionAppClient>();
    let qh = q.handle();
    let mut client = SelectionAppClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);

    let compositor = client.compositor.clone().expect("compositor");
    let wm_base = client.wm_base.clone().expect("wm_base");
    let seat = client.seat.clone().expect("seat");
    let data_mgr = client.data_mgr.clone().expect("data_mgr");
    let primary_mgr = client.primary_mgr.clone().expect("primary_mgr");

    let surf = compositor.create_surface(&qh, ());
    let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    tl.set_app_id("org.example.notes".to_owned());
    surf.commit();
    pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);
    let w1 = *state.windows.keys().next().expect("w1");

    // 1. Client sets BOTH clipboard and primary selection via native Wayland devices.
    let data_dev = data_mgr.get_data_device(&seat, &qh, ());
    let data_src = data_mgr.create_data_source(&qh, ());
    data_src.offer("text/plain;charset=utf-8".to_owned());
    data_dev.set_selection(Some(&data_src), 1);

    let prim_dev = primary_mgr.get_device(&seat, &qh, ());
    let prim_src = primary_mgr.create_source(&qh, ());
    prim_src.offer("text/plain;charset=utf-8".to_owned());
    prim_dev.set_selection(Some(&prim_src), 2);
    pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);

    assert_eq!(state.clipboard_owner_client, Some(client_id.clone()));
    assert_eq!(
        state.primary_selection_owner_client,
        Some(client_id.clone())
    );

    // Stash w1: selection ownership blocks FreezeUnit.
    state.dispatch(Action::StashFocused);
    assert!(!state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
    assert!(frozen_log.lock().expect("lock").is_empty());

    // 2. Compositor takeover (`publish_compositor_clipboard`) clears `clipboard_owner_client`!
    assert!(state.publish_compositor_clipboard(vec![(
        "text/plain".to_owned(),
        b"compositor-takeover".to_vec()
    )]));
    assert_eq!(state.clipboard_owner_client, None);
    // Primary selection is still owned by client -> still holds freeze.
    assert!(!state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
    assert!(frozen_log.lock().expect("lock").is_empty());

    // Destroy primary selection source -> now w1 becomes freeze-eligible and freezes after grace!
    prim_src.destroy();
    pump_sel(&mut display, &mut state, &conn, &mut q, &mut client);
    assert_eq!(state.primary_selection_owner_client, None);
    assert!(state.tick_stash_suspend(Instant::now() + Duration::from_secs(2)));
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );

    // 3. Per-client `WouldBlock` backpressure thaw: 2 ticks (< threshold) stay frozen,
    //    a clean `flush_display_clients` resets the counter, then 3 consecutive `WouldBlock`
    //    ticks proactively thaw w1 to `WaylandSuspended`!
    state.on_frozen_client_flush_would_block(&client_id);
    state.on_frozen_client_flush_would_block(&client_id);
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );
    state
        .flush_display_clients(&mut display)
        .expect("clean flush resets per-client backpressure streak");
    state.on_frozen_client_flush_would_block(&client_id);
    state.on_frozen_client_flush_would_block(&client_id);
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );
    state.on_frozen_client_flush_would_block(&client_id);
    assert_eq!(
        state.core.window(w1).expect("w1").stash_suspend_state,
        StashSuspendState::WaylandSuspended,
        "3 consecutive per-client WouldBlock flushes must proactively thaw frozen client"
    );
    assert_eq!(thawed_log.lock().expect("lock").len(), 1);
}
