// SPDX-License-Identifier: MIT

use super::*;

struct ExtHarness {
    server_client_id: ClientId,
    conn: Connection,
    queue: EventQueue<ExtClientState>,
    qh: QueueHandle<ExtClientState>,
    state: ExtClientState,
}

impl ExtHarness {
    fn connect(display: &mut Display<KylverState>, client_state: ClientState) -> Self {
        Self::connect_with_data(display, Arc::new(client_state))
    }

    fn connect_with_data(
        display: &mut Display<KylverState>,
        client_data: Arc<dyn ClientData>,
    ) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        let server_client = display
            .handle()
            .insert_client(server_sock, client_data)
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("client connection");
        let queue = conn.new_event_queue::<ExtClientState>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        Self {
            server_client_id: server_client.id(),
            conn,
            queue,
            qh,
            state: ExtClientState::default(),
        }
    }

    fn flush_and_read(&mut self) {
        let _ = self.conn.flush();
        if let Some(guard) = self.conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.queue.dispatch_pending(&mut self.state);
    }
}

fn pump_pair(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    clients: &mut [&mut ExtHarness],
    rounds: usize,
) {
    for _ in 0..rounds {
        for c in clients.iter_mut() {
            c.flush_and_read();
        }
        pump_server(display, state);
        for c in clients.iter_mut() {
            c.flush_and_read();
        }
    }
}

impl ExtHarness {
    fn bind_device(&mut self, manager: &str, seat: &str) {
        self.state.device = Some(self.state.manager.as_ref().expect(manager).get_data_device(
            self.state.seat.as_ref().expect(seat),
            &self.qh,
            (),
        ));
    }

    fn select(&self, mimes: &[&str], manager: &str, device: &str) -> ExtDataControlSourceV1 {
        let src = self
            .state
            .manager
            .as_ref()
            .expect(manager)
            .create_data_source(&self.qh, ());
        for mime in mimes {
            src.offer((*mime).to_owned());
        }
        self.state
            .device
            .as_ref()
            .expect(device)
            .set_selection(Some(&src));
        src
    }

    fn select_primary(&self, manager: &str, device: &str) -> ExtDataControlSourceV1 {
        let src = self
            .state
            .manager
            .as_ref()
            .expect(manager)
            .create_data_source(&self.qh, ());
        src.offer("text/plain".to_owned());
        self.state
            .device
            .as_ref()
            .expect(device)
            .set_primary_selection(Some(&src));
        src
    }
}

fn receive_ext_offer_obj(
    server: (&mut Display<KylverState>, &mut KylverState),
    client: &mut ExtHarness,
    offer: &ExtDataControlOfferV1,
    mime: &str,
) -> Vec<u8> {
    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    offer.receive(mime.to_owned(), write_fd.as_fd());
    drop(write_fd);
    client.flush_and_read();
    pump_server(server.0, server.1);

    let mut file = std::fs::File::from(read_fd);
    let mut out = Vec::new();
    file.read_to_end(&mut out).expect("read pasted bytes");
    out
}

fn receive_ext_offer(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut ExtHarness,
    mime: &str,
) -> Vec<u8> {
    let offer = client
        .state
        .current_selection
        .clone()
        .expect("client has active selection offer");
    receive_ext_offer_obj((display, state), client, &offer, mime)
}

#[test]
fn sandboxed_and_non_client_state_clients_cannot_see_data_control_globals() {
    struct NonClientStateData;
    impl ClientData for NonClientStateData {}

    let (mut display, mut state) = new_test_compositor();

    let mut regular = ExtHarness::connect(&mut display, ClientState::default());
    let mut sandboxed = ExtHarness::connect(
        &mut display,
        ClientState::sandboxed(SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Untrusted".to_owned()),
            instance_id: Some("inst-1".to_owned()),
            creator_client_id: regular.server_client_id.clone(),
        }),
    );
    let mut without_client_state =
        ExtHarness::connect_with_data(&mut display, Arc::new(NonClientStateData));

    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut regular, &mut sandboxed, &mut without_client_state],
        4,
    );

    assert!(
        regular
            .state
            .globals
            .iter()
            .any(|g| g == "ext_data_control_manager_v1"),
        "unsandboxed client must see ext_data_control_manager_v1"
    );
    assert!(
        regular
            .state
            .globals
            .iter()
            .any(|g| g == "zwlr_data_control_manager_v1"),
        "unsandboxed client must see zwlr_data_control_manager_v1"
    );
    for (label, client) in [
        ("sandboxed", &sandboxed),
        ("without ClientState", &without_client_state),
    ] {
        assert!(
            !client
                .state
                .globals
                .iter()
                .any(|g| g == "ext_data_control_manager_v1"),
            "{label} client must NOT see ext_data_control_manager_v1"
        );
        assert!(
            !client
                .state
                .globals
                .iter()
                .any(|g| g == "zwlr_data_control_manager_v1"),
            "{label} client must NOT see zwlr_data_control_manager_v1"
        );
    }
}

fn wait_for_snapshot(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    clients: &mut [&mut ExtHarness],
    expected: &[u8],
) {
    for _ in 0..20 {
        pump_pair(display, state, clients, 1);
        if state.clipboard_persistence.cached_bytes() == expected.len() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn ext_data_control_persists_clipboard_across_owner_disconnect_and_respects_clear_and_secrets() {
    let (mut display, mut state) = new_test_compositor();

    let mut owner = ExtHarness::connect(&mut display, ClientState::default());
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

    owner.bind_device("owner manager", "owner seat");
    watcher.bind_device("watcher manager", "watcher seat");
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

    // 1. Owner copies "persisted-across-exit" via ext-data-control-v1.
    owner.state.source_payloads.insert(
        "text/plain;charset=utf-8".to_owned(),
        b"persisted-across-exit".to_vec(),
    );
    let _src = owner.select(
        &["text/plain;charset=utf-8"],
        "owner manager",
        "owner device",
    );

    // Pump so compositor initiates eager snapshot, owner serves bytes, and worker ingests them.
    wait_for_snapshot(
        &mut display,
        &mut state,
        &mut [&mut owner, &mut watcher],
        b"persisted-across-exit",
    );
    assert_eq!(
        state.clipboard_persistence.cached_bytes(),
        b"persisted-across-exit".len(),
        "eager snapshot must cache non-sensitive payload while owner is alive"
    );

    // 2. Owner disconnects abruptly!
    drop(owner);
    for _ in 0..10 {
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 1);
        if current_data_device_selection_userdata(&state.seat).is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        matches!(
            current_data_device_selection_userdata(&state.seat).as_deref(),
            Some(SelectionOrigin::CompositorPersisted(_))
        ),
        "compositor must promote cached snapshot upon owner disconnect"
    );

    // Watcher pastes persisted bytes even though owner is gone.
    let pasted = receive_ext_offer(
        &mut display,
        &mut state,
        &mut watcher,
        "text/plain;charset=utf-8",
    );
    assert_eq!(pasted, b"persisted-across-exit");

    check_live_clear(&mut display, &mut state, &mut watcher);
    check_sensitive_disconnect(&mut display, &mut state, &mut watcher);
}

fn check_live_clear(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    watcher: &mut ExtHarness,
) {
    // 3. Explicit `set_selection(None)` by a live client MUST clear without resurrection.
    let mut live_clearer = ExtHarness::connect(display, ClientState::default());
    pump_pair(display, state, &mut [&mut live_clearer, watcher], 4);
    live_clearer.bind_device("clearer manager", "clearer seat");
    pump_pair(display, state, &mut [&mut live_clearer, watcher], 3);
    live_clearer
        .state
        .device
        .as_ref()
        .expect("clearer device")
        .set_selection(None);
    pump_pair(display, state, &mut [&mut live_clearer, watcher], 4);
    assert!(watcher.state.current_selection.is_none());
    assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
    // Dropping live_clearer MUST NOT resurrect the explicitly cleared clipboard.
    drop(live_clearer);
    pump_pair(display, state, &mut [watcher], 4);
    assert!(watcher.state.current_selection.is_none());
    assert!(current_data_device_selection_userdata(&state.seat).is_none());
}

fn check_sensitive_disconnect(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    watcher: &mut ExtHarness,
) {
    // 4. Sensitive (`x-kde-passwordManagerHint`) selection MUST NEVER be snapshotted or
    //    persisted on disconnect.
    let mut pw_mgr = ExtHarness::connect(display, ClientState::default());
    pump_pair(display, state, &mut [&mut pw_mgr, watcher], 4);
    pw_mgr.bind_device("pw manager", "pw seat");
    pump_pair(display, state, &mut [&mut pw_mgr, watcher], 3);
    pw_mgr
        .state
        .source_payloads
        .insert("text/plain".to_owned(), b"hunter2-secret".to_vec());
    let _pw_src = pw_mgr.select(
        &["text/plain", PASSWORD_MANAGER_HINT_MIME],
        "pw manager",
        "pw device",
    );

    for _ in 0..8 {
        pump_pair(display, state, &mut [&mut pw_mgr, watcher], 1);
        thread::sleep(Duration::from_millis(5));
    }
    assert!(state.clipboard_persistence.is_active_source_sensitive());
    assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
    assert_eq!(
        pw_mgr.state.send_requests, 0,
        "compositor must NEVER call send() on a sensitive clipboard source"
    );

    drop(pw_mgr);
    pump_pair(display, state, &mut [watcher], 5);
    assert!(
        current_data_device_selection_userdata(&state.seat).is_none(),
        "sensitive selection must NEVER be promoted on disconnect"
    );
    assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
}

#[test]
fn owner_disconnect_while_snapshot_in_flight_promotes_unless_superseded() {
    // Case A: Owner disconnects while snapshot pipe is still open, then writer finishes ->
    // MUST promote on snapshot completion.
    let (mut display, mut state) = new_test_compositor();
    let mut owner = ExtHarness::connect(&mut display, ClientState::default());
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    owner.state.defer_send_fds = true;
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

    owner.bind_device("owner manager", "owner seat");
    watcher.bind_device("watcher manager", "watcher seat");
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

    let _src = owner.select(&["text/plain"], "owner manager", "owner device");
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 3);
    assert_eq!(owner.state.deferred_sends.len(), 1);
    let (_, deferred_fd) = owner.state.deferred_sends.remove(0);

    // Disconnect owner BEFORE writing to deferred_fd.
    drop(owner);
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 2);
    assert!(current_data_device_selection_userdata(&state.seat).is_none());

    // Now complete the in-flight snapshot pipe -> compositor MUST promote automatically!
    {
        let mut file = std::fs::File::from(deferred_fd);
        file.write_all(b"in-flight-promoted").expect("write");
    }
    for _ in 0..20 {
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 1);
        if current_data_device_selection_userdata(&state.seat).is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(
        current_data_device_selection_userdata(&state.seat).as_deref(),
        Some(SelectionOrigin::CompositorPersisted(_))
    ));
    let pasted = receive_ext_offer(&mut display, &mut state, &mut watcher, "text/plain");
    assert_eq!(pasted, b"in-flight-promoted");

    check_superseded_snapshot(&mut display, &mut state, &mut watcher);
}

fn check_superseded_snapshot(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    watcher: &mut ExtHarness,
) {
    // Case B: Owner disconnects while snapshot is in flight, AND a newer selection supersedes
    // it before the old pipe completes -> old snapshot MUST NOT overwrite the newer selection.
    let mut owner2 = ExtHarness::connect(display, ClientState::default());
    owner2.state.defer_send_fds = true;
    pump_pair(display, state, &mut [&mut owner2, watcher], 4);
    owner2.bind_device("owner2 manager", "owner2 seat");
    pump_pair(display, state, &mut [&mut owner2, watcher], 3);

    let _src2 = owner2.select(&["text/plain"], "owner2 manager", "owner2 device");
    pump_pair(display, state, &mut [&mut owner2, watcher], 3);
    let (_, stale_fd) = owner2.state.deferred_sends.remove(0);

    drop(owner2);
    pump_pair(display, state, &mut [watcher], 2);

    // Supersede with a newer compositor-published selection before stale_fd finishes.
    assert!(
        state.publish_compositor_clipboard(vec![("text/plain".to_owned(), b"newer-wins".to_vec())])
    );
    let newer_gen = state.clipboard_persistence.generation();

    {
        let mut file = std::fs::File::from(stale_fd);
        let _ = file.write_all(b"stale-loser");
    }
    for _ in 0..10 {
        pump_pair(display, state, &mut [watcher], 1);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        current_data_device_selection_userdata(&state.seat).as_deref(),
        Some(&SelectionOrigin::CompositorPersisted(newer_gen))
    );
    let pasted2 = receive_ext_offer(display, state, watcher, "text/plain");
    assert_eq!(pasted2, b"newer-wins");
}

#[test]
fn locked_session_blocks_wire_offers_and_persisted_receive_and_restores_non_sensitive() {
    let (mut display, mut state) = new_test_compositor();
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);
    watcher.bind_device("watcher manager", "watcher seat");
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 3);

    // Publish non-sensitive PNG before locking and save a handle to the pre-lock offer.
    let png = b"\x89PNG\r\n\x1a\nclip".to_vec();
    assert!(state.publish_compositor_clipboard(vec![("image/png".to_owned(), png.clone())]));
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 3);
    let pre_lock_offer = watcher
        .state
        .current_selection
        .clone()
        .expect("watcher holds pre-lock offer");

    // Lock session: watcher MUST immediately receive `selection(None)`.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 3);
    assert!(
        watcher.state.current_selection.is_none(),
        "locking session must clear active data-control selection offers"
    );

    // Calling `receive()` on the previously-held CompositorPersisted offer while locked MUST
    // return 0 bytes!
    let locked_paste = receive_ext_offer_obj(
        (&mut display, &mut state),
        &mut watcher,
        &pre_lock_offer,
        "image/png",
    );
    assert!(
        locked_paste.is_empty(),
        "receive() on a held CompositorPersisted offer while locked must return 0 bytes"
    );

    // Attempting `set_selection` via ext-data-control-v1 while locked MUST emit ZERO new
    // `data_offer` or `selection` events to watchers and MUST cancel the requester's source.
    let offers_before = watcher.state.data_offer_events;
    let selections_before = watcher.state.selection_events;
    let cancels_before = watcher.state.cancelled_sources;

    let _locked_src = watcher.select(&["text/plain"], "watcher manager", "watcher device");
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);

    assert_no_locked_offers(&watcher, offers_before, selections_before);
    assert_eq!(
        watcher.state.cancelled_sources,
        cancels_before + 1,
        "locked ext_data_control.set_selection must immediately cancel requester source"
    );
    assert!(watcher.state.current_selection.is_none());

    // Unlocking restores the pre-lock non-sensitive PNG selection.
    state.dispatch(Action::SessionUnlocked);
    assert!(!state.core.is_locked());
    pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);
    assert!(watcher.state.current_selection.is_some());
    let pasted = receive_ext_offer(&mut display, &mut state, &mut watcher, "image/png");
    assert_eq!(pasted, png);
}

fn assert_no_locked_offers(watcher: &ExtHarness, offers_before: usize, selections_before: usize) {
    assert_eq!(
        watcher.state.data_offer_events, offers_before,
        "locked ext_data_control.set_selection must emit ZERO data_offer events"
    );
    assert_eq!(
        watcher.state.selection_events, selections_before,
        "locked ext_data_control.set_selection must emit ZERO selection events"
    );
}

#[test]
fn unrelated_client_disconnect_keeps_live_owner_active_with_zero_spurious_send_probes() {
    let (mut display, mut state) = new_test_compositor();

    let mut owner = ExtHarness::connect(&mut display, ClientState::default());
    let mut bystander = ExtHarness::connect(&mut display, ClientState::default());
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner, &mut bystander, &mut watcher],
        4,
    );

    owner.bind_device("owner manager", "owner seat");
    watcher.bind_device("watcher manager", "watcher seat");
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner, &mut bystander, &mut watcher],
        4,
    );

    owner
        .state
        .source_payloads
        .insert("text/plain".to_owned(), b"still-alive-owner".to_vec());
    let _src = owner.select(&["text/plain"], "owner manager", "owner device");

    wait_for_snapshot(
        &mut display,
        &mut state,
        &mut [&mut owner, &mut bystander, &mut watcher],
        b"still-alive-owner",
    );
    assert_eq!(
        state.clipboard_persistence.cached_bytes(),
        b"still-alive-owner".len()
    );
    let sends_before_bystander_drop = owner.state.send_requests;

    // Disconnect an UNRELATED bystander client: the live owner MUST remain active, MUST NOT
    // be cancelled, and MUST receive ZERO spurious `send()` probe requests!
    drop(bystander);
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 5);

    assert!(
        current_data_device_selection_userdata(&state.seat).is_none(),
        "disconnecting an unrelated client must not replace a live clipboard owner"
    );
    assert_eq!(
        owner.state.cancelled_sources, 0,
        "live clipboard owner source must not be cancelled when another client disconnects"
    );
    assert_eq!(
        owner.state.send_requests, sends_before_bystander_drop,
        "disconnecting a bystander client must emit ZERO spurious send() probes to the live owner"
    );
}

#[test]
fn locked_session_wipes_sensitive_selection_and_preserves_sensitive_taint_across_unlock() {
    let (mut display, mut state) = new_test_compositor();
    let mut pw_mgr = ExtHarness::connect(&mut display, ClientState::default());
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut pw_mgr, &mut watcher],
        4,
    );

    pw_mgr.bind_device("pw manager", "pw seat");
    watcher.bind_device("watcher manager", "watcher seat");
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut pw_mgr, &mut watcher],
        3,
    );

    pw_mgr
        .state
        .source_payloads
        .insert("text/plain".to_owned(), b"top-secret-pass".to_vec());
    let _src = pw_mgr.select(
        &["text/plain", PASSWORD_MANAGER_HINT_MIME],
        "pw manager",
        "pw device",
    );
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut pw_mgr, &mut watcher],
        4,
    );
    assert!(state.clipboard_persistence.is_active_source_sensitive());

    // Lock then unlock: sensitive selection MUST be cleared on lock, MUST NOT restore, and
    // MUST preserve `is_active_source_sensitive() == true` across lock/unlock until replaced
    // by a subsequent unlocked non-sensitive selection.
    state.dispatch(Action::LockSession);
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut pw_mgr, &mut watcher],
        3,
    );
    assert!(watcher.state.current_selection.is_none());
    assert!(
        state.clipboard_persistence.is_active_source_sensitive(),
        "sensitive taint must be preserved when locking"
    );

    state.dispatch(Action::SessionUnlocked);
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut pw_mgr, &mut watcher],
        3,
    );
    assert!(
        watcher.state.current_selection.is_none(),
        "sensitive pre-lock selection must never be restored after unlock"
    );
    assert!(
        state.clipboard_persistence.is_active_source_sensitive(),
        "sensitive taint must persist after unlock until replaced by a non-sensitive selection"
    );
    assert_eq!(state.clipboard_persistence.cached_bytes(), 0);

    replace_sensitive_selection(&mut state);
}

fn replace_sensitive_selection(state: &mut KylverState) {
    // Subsequent unlocked non-sensitive publication clears sensitive taint cleanly.
    assert!(state.publish_compositor_clipboard(vec![(
        "text/plain".to_owned(),
        b"normal-after-unlock".to_vec()
    )]));
    assert!(!state.clipboard_persistence.is_active_source_sensitive());
}

#[test]
fn ext_data_control_live_source_destroy_clears_selection_without_resurrecting() {
    let (mut display, mut state) = new_test_compositor();
    let mut owner = ExtHarness::connect(&mut display, ClientState::default());
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

    owner.bind_device("owner manager", "owner seat");
    watcher.bind_device("watcher manager", "watcher seat");
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

    // Owner sets a non-sensitive selection and answers eager snapshot.
    owner
        .state
        .source_payloads
        .insert("text/plain".to_owned(), b"explicit-destroy-test".to_vec());
    let src = owner.select(&["text/plain"], "owner manager", "owner device");

    wait_for_snapshot(
        &mut display,
        &mut state,
        &mut [&mut owner, &mut watcher],
        b"explicit-destroy-test",
    );
    assert!(watcher.state.current_selection.is_some());
    assert_eq!(
        state.clipboard_persistence.cached_bytes(),
        b"explicit-destroy-test".len()
    );

    // Still-connected owner explicitly destroys its source: compositor MUST immediately clear
    // the selection and cache rather than promoting/resurrecting a destroyed source.
    src.destroy();
    pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);
    assert!(
        watcher.state.current_selection.is_none(),
        "destroying active source while connected must send selection(None) to watchers"
    );
    assert!(
        current_data_device_selection_userdata(&state.seat).is_none(),
        "explicit source destroy while connected must not promote CompositorPersisted"
    );
    assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
}

#[test]
fn ext_data_control_primary_selection_clears_on_disconnect_and_destroy_and_respects_takeover() {
    let (mut display, mut state) = new_test_compositor();
    let mut owner_a = ExtHarness::connect(&mut display, ClientState::default());
    let mut owner_b = ExtHarness::connect(&mut display, ClientState::default());
    let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner_a, &mut owner_b, &mut watcher],
        4,
    );

    for client in [&mut owner_a, &mut owner_b, &mut watcher] {
        client.bind_device("manager", "seat");
    }
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner_a, &mut owner_b, &mut watcher],
        4,
    );

    // 1. Live owner_a sets primary selection, then explicitly destroys its source -> cleared!
    let src_a1 = owner_a.select_primary("owner_a manager", "owner_a device");
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner_a, &mut owner_b, &mut watcher],
        4,
    );
    assert!(watcher.state.current_primary_selection.is_some());

    src_a1.destroy();
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner_a, &mut owner_b, &mut watcher],
        4,
    );
    assert!(
        watcher.state.current_primary_selection.is_none(),
        "destroying active primary source must immediately emit primary_selection(None)"
    );

    // 2. owner_a sets primary selection again, then disconnects -> cleared!
    let src_a2 = owner_a.select_primary("owner_a manager", "owner_a device");
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner_a, &mut owner_b, &mut watcher],
        4,
    );
    assert!(watcher.state.current_primary_selection.is_some());

    drop(src_a2);
    drop(owner_a);
    pump_pair(
        &mut display,
        &mut state,
        &mut [&mut owner_b, &mut watcher],
        4,
    );
    assert!(
        watcher.state.current_primary_selection.is_none(),
        "disconnecting primary selection owner must immediately emit primary_selection(None)"
    );

    check_primary_takeover(&mut display, &mut state, owner_b, &mut watcher);
}

fn check_primary_takeover(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    mut owner_b: ExtHarness,
    watcher: &mut ExtHarness,
) {
    use smithay::wayland::selection::primary_selection::set_primary_selection;
    // 3. owner_b sets primary selection, then server-side/external selection takes over,
    //    then owner_b disconnects -> server-side selection MUST NOT be cleared!
    let src_b = owner_b.select_primary("owner_b manager", "owner_b device");
    pump_pair(display, state, &mut [&mut owner_b, watcher], 4);
    assert!(watcher.state.current_primary_selection.is_some());

    state
        .clipboard_persistence
        .on_external_primary_selection_taken_over();
    set_primary_selection(
        &state.display_handle,
        &state.seat,
        vec!["text/plain".to_owned()],
        SelectionOrigin::CompositorPersisted(999),
    );
    pump_pair(display, state, &mut [&mut owner_b, watcher], 4);
    assert!(watcher.state.current_primary_selection.is_some());

    drop(src_b);
    drop(owner_b);
    pump_pair(display, state, &mut [watcher], 4);
    assert!(
        watcher.state.current_primary_selection.is_some(),
        "disconnecting superseded primary owner must not clear external/server-side primary selection"
    );
    assert_eq!(
        current_primary_selection_userdata(&state.seat).as_deref(),
        Some(&SelectionOrigin::CompositorPersisted(999))
    );
}
