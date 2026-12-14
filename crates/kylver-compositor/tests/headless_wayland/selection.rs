use super::*;

fn bind_clipboard(a: &mut Session, b: &mut Session) {
    a.bind_keyboard("seat A");
    a.state.data_device = Some(
        a.state
            .data_device_manager
            .as_ref()
            .expect("ddm A")
            .get_data_device(a.state.seat.as_ref().expect("seat A"), &a.qh, ()),
    );
    b.bind_keyboard("seat B");
    b.state.data_device = Some(
        b.state
            .data_device_manager
            .as_ref()
            .expect("ddm B")
            .get_data_device(b.state.seat.as_ref().expect("seat B"), &b.qh, ()),
    );
}

fn take_clipboard(
    a: &mut Session,
    message: &str,
) -> (ManagedTestWindow, wl_data_source::WlDataSource) {
    let win_a = a.map(1);
    a.wait(|s| s.keyboard_entered && s.last_keyboard_enter_serial.is_some());
    let serial_a = a.state.last_keyboard_enter_serial.expect("serial A");

    let source_a = a
        .state
        .data_device_manager
        .as_ref()
        .expect("ddm A")
        .create_data_source(&a.qh, ());
    source_a.offer("text/plain".to_owned());
    a.state
        .data_device
        .as_ref()
        .expect("dd A")
        .set_selection(Some(&source_a), serial_a);
    a.sync(message);
    (win_a, source_a)
}

fn receive_clipboard(b: &mut Session) -> ManagedTestWindow {
    let win_b = b.map(2);
    b.wait(|s| s.clipboard_selection_events.last() == Some(&true));
    win_b
}

#[test]
fn clipboard_selection_cleared_when_owner_disconnects() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut a = harness.connect();
    let mut b = harness.connect();

    bind_clipboard(&mut a, &mut b);
    // 1. Client A maps a window, takes keyboard focus, and sets clipboard selection.
    let (win_a, source_a) = take_clipboard(&mut a, "roundtrip A set_selection");
    // 2. Client B maps a window, takes focus, and receives the selection offer.
    let win_b = receive_clipboard(&mut b);
    assert!(b.state.clipboard_selection_offer.is_some());

    // 3. Client A disconnects abruptly (socket shut down & resources dropped).
    drop(source_a);
    drop(win_a);
    drop(a.queue);
    drop(a.state);
    drop(a.conn);

    // 4. Client B must promptly receive wl_data_device.selection(None).
    b.wait(|s| s.clipboard_selection_events.last() == Some(&false));
    assert!(
        b.state.clipboard_selection_offer.is_none(),
        "Client B must receive wl_data_device.selection(None) when owner disconnects; events={:?}",
        b.state.clipboard_selection_events
    );

    win_b.destroy();
    b.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn clipboard_selection_cleared_when_live_owner_destroys_data_source() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut a = harness.connect();
    let mut b = harness.connect();

    // Even when Client A answers eager snapshot sends with a non-empty payload,
    // explicitly destroying wl_data_source while still connected must clear the selection
    // rather than leaving a dead offer or resurrecting a destroyed source.
    a.state.dnd_payload_to_send = Some("live-client-copied".to_owned());
    bind_clipboard(&mut a, &mut b);
    let (win_a, source_a) = take_clipboard(&mut a, "roundtrip A set_selection");
    // Pump A once more so it handles any eager snapshot `send` event.
    std::thread::sleep(Duration::from_millis(25));
    a.sync("roundtrip A snapshot");

    let win_b = receive_clipboard(&mut b);
    // Client A stays connected, but explicitly destroys its wl_data_source.
    source_a.destroy();
    a.sync("roundtrip A destroy source");

    b.wait(|s| s.clipboard_selection_events.last() == Some(&false));
    assert!(
        b.state.clipboard_selection_offer.is_none(),
        "Client B must receive wl_data_device.selection(None) when owner destroys wl_data_source; events={:?}",
        b.state.clipboard_selection_events
    );

    win_a.destroy();
    win_b.destroy();
    a.try_roundtrip();
    b.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn clipboard_selection_not_cleared_when_superseded_owner_disconnects() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut a = harness.connect();
    let mut b = harness.connect();

    bind_clipboard(&mut a, &mut b);
    let (win_a, source_a) = take_clipboard(&mut a, "roundtrip A");
    // Client B maps, takes focus, and takes over clipboard ownership.
    let win_b = b.map(2);
    b.wait(|s| s.keyboard_entered && s.last_keyboard_enter_serial.is_some());
    let serial_b = b.state.last_keyboard_enter_serial.expect("serial B");

    let source_b = b
        .state
        .data_device_manager
        .as_ref()
        .expect("ddm B")
        .create_data_source(&b.qh, ());
    source_b.offer("text/plain".to_owned());
    b.state
        .data_device
        .as_ref()
        .expect("dd B")
        .set_selection(Some(&source_b), serial_b);
    b.sync("roundtrip B takeover");
    b.wait(|s| s.clipboard_selection_events.last() == Some(&true));
    let events_before_a_exit = b.state.clipboard_selection_events.len();

    // Previous owner A disconnects.
    drop(source_a);
    drop(win_a);
    drop(a.queue);
    drop(a.state);
    drop(a.conn);

    // Wait a few event-loop ticks and verify Client B's clipboard was NOT cleared.
    std::thread::sleep(Duration::from_millis(80));
    b.sync("roundtrip B after A exit");
    assert_eq!(
        b.state.clipboard_selection_events.len(),
        events_before_a_exit,
        "disconnecting superseded owner A must not emit selection(None) to B; events={:?}",
        b.state.clipboard_selection_events
    );
    assert!(b.state.clipboard_selection_offer.is_some());

    source_b.destroy();
    win_b.destroy();
    b.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn primary_selection_cleared_on_owner_disconnect_and_source_destroy_but_not_after_takeover() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut a = harness.connect();
    let mut b = harness.connect();

    bind_primary(&mut a, "seat A", "psm A");
    bind_primary(&mut b, "seat B", "psm B");
    let (win_a, win_b) = check_source_destroy(&mut a, &mut b);
    let source_a2 = restore_primary(&harness, &mut a, &mut b);
    // Disconnect A -> B must receive primary selection(None).
    drop(source_a2);
    drop(win_a);
    drop(a.queue);
    drop(a.state);
    drop(a.conn);

    b.wait(|s| s.primary_selection_events.last() == Some(&false));
    assert!(
        b.state.primary_selection_offer.is_none(),
        "Client B must receive primary selection(None) when owner disconnects; events={:?}",
        b.state.primary_selection_events
    );

    check_primary_takeover(&harness, &mut b);
    win_b.destroy();
    b.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

fn bind_primary(session: &mut Session, seat: &str, manager: &str) {
    session.bind_keyboard(seat);
    let primary = session
        .state
        .primary_selection_manager
        .as_ref()
        .expect(manager);
    let seat = session.state.seat.as_ref().expect(seat);
    session.state.primary_selection_device = Some(primary.get_device(seat, &session.qh, ()));
}

fn check_source_destroy(
    a: &mut Session,
    b: &mut Session,
) -> (ManagedTestWindow, ManagedTestWindow) {
    // 1. Client A maps, takes focus, sets primary selection source_a1.
    let win_a = a.map(1);
    a.wait(|s| s.keyboard_entered && s.last_keyboard_enter_serial.is_some());
    let serial_a = a.state.last_keyboard_enter_serial.expect("serial A");

    let source_a1 = set_primary(a, serial_a, "psm A", "psd A");
    a.sync("roundtrip A primary1");

    // 2. Client B maps, takes focus, receives primary selection offer.
    let win_b = b.map(2);
    b.wait(|s| s.primary_selection_events.last() == Some(&true));

    // 3. Client A explicitly destroys source_a1 while still connected -> B receives selection(None).
    source_a1.destroy();
    a.sync("roundtrip A destroy primary1");
    b.wait(|s| s.primary_selection_events.last() == Some(&false));
    assert!(
        b.state.primary_selection_offer.is_none(),
        "Client B must receive primary selection(None) when owner destroys source; events={:?}",
        b.state.primary_selection_events
    );
    (win_a, win_b)
}

fn restore_primary(
    harness: &TestHarness,
    a: &mut Session,
    b: &mut Session,
) -> zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1 {
    // 4. Focus back to A via Mod+Tab, set source_a2, then focus B via Mod+Tab
    //    and disconnect A -> B receives primary selection(None).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Tab").expect("parse Mod+Tab"))
        .expect("focus A via Mod+Tab");
    a.wait(|s| s.keyboard_entered);
    // Drain Client B's keyboard Leave before focusing back onto B.
    b.wait(|s| !s.keyboard_entered);
    let serial_a2 = a.state.last_keyboard_enter_serial.expect("serial A2");

    let source_a2 = set_primary(a, serial_a2, "psm A", "psd A");
    a.sync("roundtrip A primary2");

    // Focus B via Mod+Tab.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Tab").expect("parse Mod+Tab"))
        .expect("focus B via Mod+Tab");
    b.wait(|s| s.keyboard_entered && s.primary_selection_events.last() == Some(&true));
    source_a2
}

fn check_primary_takeover(harness: &TestHarness, b: &mut Session) {
    // 5. Connect Client C, C takes primary, then B takes over primary, then C disconnects ->
    //    B's primary selection must NOT be cleared.
    let mut c = harness.connect();
    bind_primary(&mut c, "seat C", "psm C");
    let win_c = c.map(3);
    c.wait(|s| s.keyboard_entered && s.last_keyboard_enter_serial.is_some());
    let serial_c = c.state.last_keyboard_enter_serial.expect("serial C");
    let source_c = set_primary(&c, serial_c, "psm C", "psd C");
    c.sync("roundtrip C primary");
    // Drain Client B's keyboard Leave (from C mapping and taking focus) before focusing B.
    b.wait(|s| !s.keyboard_entered);
    let source_b = take_primary_from_c(harness, b);
    let primary_events_before_c_exit = b.state.primary_selection_events.len();

    drop(source_c);
    drop(win_c);
    drop(c.queue);
    drop(c.state);
    drop(c.conn);

    std::thread::sleep(Duration::from_millis(80));
    b.sync("roundtrip B after C exit");
    assert_eq!(
        b.state.primary_selection_events.len(),
        primary_events_before_c_exit,
        "disconnecting superseded primary owner C must not clear B's primary selection; events={:?}",
        b.state.primary_selection_events
    );
    assert!(b.state.primary_selection_offer.is_some());

    source_b.destroy();
}

fn take_primary_from_c(
    harness: &TestHarness,
    b: &mut Session,
) -> zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1 {
    // Focus B via Mod+Tab (toggles focus from C back to B).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Tab").expect("parse Mod+Tab"))
        .expect("focus B via Mod+Tab");
    b.wait(|s| s.keyboard_entered && s.last_keyboard_enter_serial.is_some());
    let serial_b = b.state.last_keyboard_enter_serial.expect("serial B");
    let source_b = set_primary(b, serial_b, "psm B", "psd B");
    b.sync("roundtrip B primary takeover");
    b.wait(|s| s.primary_selection_events.last() == Some(&true));
    source_b
}

fn set_primary(
    session: &Session,
    serial: u32,
    manager: &str,
    device: &str,
) -> zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1 {
    let source = session
        .state
        .primary_selection_manager
        .as_ref()
        .expect(manager)
        .create_source(&session.qh, ());
    source.offer("text/plain".to_owned());
    session
        .state
        .primary_selection_device
        .as_ref()
        .expect(device)
        .set_selection(Some(&source), serial);
    source
}
