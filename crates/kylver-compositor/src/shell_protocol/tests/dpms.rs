// SPDX-License-Identifier: MIT

use super::*;

use kylver_protocol::wayland::client::kylver_shell_manager_v1::DpmsMode as ClientDpmsMode;

#[derive(Default)]
struct V4Client {
    manager: Option<ClientManager>,
    dpms_events: Vec<(String, bool)>,
    lock_events: Vec<(bool, bool)>,
    snapshot_events: usize,
}

delegate_dispatch!(V4Client: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for V4Client {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            self.manager = Some(registry.bind::<ClientManager, _, _>(name, version.min(4), qh, ()));
        }
    }
}

delegate_dispatch!(V4Client: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for V4Client {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::DpmsChanged {
                output_name,
                powered,
            } => self.dpms_events.push((output_name, powered != 0)),
            ClientManagerEvent::LockStateChanged { locked, secure } => {
                self.lock_events.push((locked != 0, secure != 0));
            }
            ClientManagerEvent::StateSnapshot { .. }
            | ClientManagerEvent::StateSnapshotFd { .. } => {
                self.snapshot_events += 1;
            }
            _ => {}
        }
    }
}

#[test]
fn manager_v4_deduplicates_dpms_trims_output_name_and_delivers_initial_lock_state_on_bind() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shell-v4-dedup-test".to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _handle = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(cli).expect("connect shell");
    let mut queue = conn.new_event_queue::<V4Client>();
    let qh = queue.handle();
    let mut client = V4Client::default();
    let _reg = conn.display().get_registry(&qh, ());

    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    let mgr = client.manager.clone().expect("v4 manager");

    // Repeated identical SetDpms(Off) with whitespace-padded output_name must trim to "DP-1"
    // and emit only ONE dpms_changed event.
    mgr.set_dpms(ClientDpmsMode::Off, "  DP-1  ".to_owned());
    mgr.set_dpms(ClientDpmsMode::Off, "DP-1".to_owned());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(client.dpms_events, vec![("DP-1".to_owned(), false)]);

    // Repeated identical SetDpms(On) must also emit only ONE dpms_changed event.
    mgr.set_dpms(ClientDpmsMode::On, "DP-1".to_owned());
    mgr.set_dpms(ClientDpmsMode::On, "  DP-1\t".to_owned());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    assert_eq!(
        client.dpms_events,
        vec![("DP-1".to_owned(), false), ("DP-1".to_owned(), true)]
    );

    // Lock the session, then bind a second v4 shell client -> must immediately receive initial
    // lock_state_changed(true, false) upon bind.
    state.dispatch(kylver_core::Action::LockSession);
    let (srv2, cli2) = UnixStream::pair().expect("socket pair 2");
    let _handle2 = display
        .handle()
        .insert_client(srv2, Arc::new(ClientState::trusted_shell()))
        .expect("insert second trusted shell");
    let conn2 = Connection::from_socket(cli2).expect("connect second shell");
    let mut queue2 = conn2.new_event_queue::<V4Client>();
    let qh2 = queue2.handle();
    let mut client2 = V4Client::default();
    let _reg2 = conn2.display().get_registry(&qh2, ());
    pump(
        (&mut display, &mut state),
        (&conn2, &mut queue2, &mut client2),
        4,
    );

    assert_eq!(
        client2.lock_events,
        vec![(true, false)],
        "v4 manager binding while locked must immediately receive initial lock_state_changed"
    );
}

fn setup_v4_shell_test(
    socket_name: &str,
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    wayland_client::EventQueue<V4Client>,
    V4Client,
) {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        socket_name.to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let _handle = display
        .handle()
        .insert_client(srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let conn = Connection::from_socket(cli).expect("connect shell");
    let mut queue = conn.new_event_queue::<V4Client>();
    let qh = queue.handle();
    let mut client = V4Client::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    (display, state, conn, queue, client)
}

#[test]
fn power_housekeeping_noop_actions_do_not_bump_revision_flood_snapshots_or_force_redraw() {
    use kylver_core::{Action, InputWakeKind};

    let (mut display, mut state, conn, mut queue, mut client) =
        setup_v4_shell_test("kylver-power-input-noop-test");
    assert!(client.manager.is_some());
    assert!(client.snapshot_events >= 1);

    client.snapshot_events = 0;
    client.dpms_events.clear();
    state.needs_redraw = false;
    state.decorations_dirty = false;
    let struct_rev = state.structural_revision;
    let state_rev = state.state_revision;

    for action in [
        Action::PowerUserInput(InputWakeKind::Pointer),
        Action::PowerUserInput(InputWakeKind::Keyboard),
        Action::AdvanceSuspendBarrier {
            locked_frame_submitted: false,
            timed_out: false,
        },
    ] {
        state.dispatch(action);
    }
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    assert_eq!(
        (
            state.structural_revision,
            state.state_revision,
            state.needs_redraw,
            state.decorations_dirty,
            client.snapshot_events,
        ),
        (struct_rev, state_rev, false, false, 0)
    );
    assert!(client.dpms_events.is_empty());
}

#[test]
fn power_user_input_while_dpms_off_wakes_and_notifies_shell_without_structural_bump() {
    use kylver_core::{Action, DpmsMode, InputWakeKind};

    let (mut display, mut state, conn, mut queue, mut client) =
        setup_v4_shell_test("kylver-power-input-wake-test");
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );
    client.snapshot_events = 0;
    client.dpms_events.clear();
    state.needs_redraw = false;
    let rev_before_wake = state.structural_revision;

    state.dispatch(Action::PowerUserInput(InputWakeKind::Pointer));
    pump(
        (&mut display, &mut state),
        (&conn, &mut queue, &mut client),
        4,
    );

    assert_eq!(
        (
            state.core.is_dpms_on(),
            state.needs_redraw,
            state.structural_revision,
            client.snapshot_events,
        ),
        (true, true, rev_before_wake, 1)
    );
    assert_eq!(client.dpms_events, vec![("kylver-0".to_owned(), true)]);
}
