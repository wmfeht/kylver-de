use super::*;

const EV_LEFTMETA: u32 = 125;
const EV_RIGHT: u32 = 106;
const EV_A: u32 = 30;
const EV_TAB: u32 = 15;
const EV_O: u32 = 24;
const EV_ESC: u32 = 1;

#[test]
fn bound_key_release_without_press() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

    session.bind_keyboard("wl_seat bound");
    session.sync("wl_keyboard bind roundtrip");

    let w1 = session.create(1);
    let w2 = session.create(2);
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((531, 576)))
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size == Some((435, 576)) && w.activated)
    });
    w1.ack_and_attach(&mut session.state);
    w2.ack_and_attach(&mut session.state);
    session.wait(|s| s.keyboard_entered);

    session.state.keyboard_events.clear();
    session.state.keyboard_modifiers.clear();

    resize_focused(&harness, &mut session);
    check_resize_events(&session);
    // Normal unbound key still delivers both press and release cleanly.
    session.state.keyboard_events.clear();
    harness.handle.send_key(EV_A, true).expect("press A");
    harness.handle.send_key(EV_A, false).expect("release A");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after A");
    session.sync("roundtrip after A");
    assert_eq!(
        session.state.keyboard_events,
        vec![
            (EV_A, wl_keyboard::KeyState::Pressed),
            (EV_A, wl_keyboard::KeyState::Released),
        ],
        "normal unbound key must deliver press and release"
    );

    w2.destroy();
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn resize_focused(harness: &TestHarness, session: &mut Session) {
    // Mod+Right triggers ResizeFocused(+64, 0) without changing focus.
    // Right's press is swallowed by the compositor, so its release must NOT leak to the client.
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_key(EV_RIGHT, true)
        .expect("press Right");
    harness
        .handle
        .send_key(EV_RIGHT, false)
        .expect("release Right");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod");

    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((595, 576)))
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size == Some((371, 576)))
    });
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after Mod+Right");
    session.sync("roundtrip after Mod+Right");
}

fn check_resize_events(session: &Session) {
    let right_presses = session
        .state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_RIGHT && st == wl_keyboard::KeyState::Pressed)
        .count();
    let right_releases = session
        .state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_RIGHT && st == wl_keyboard::KeyState::Released)
        .count();
    assert_eq!(
        (right_presses, right_releases),
        (0, 0),
        "intercepted Mod+Right must deliver neither press nor release of key {EV_RIGHT}, got {:?}",
        session.state.keyboard_events
    );

    // Modifier key (Mod) WAS forwarded on press, so its release MUST still be forwarded.
    let mod_presses = session
        .state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_LEFTMETA && st == wl_keyboard::KeyState::Pressed)
        .count();
    let mod_releases = session
        .state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_LEFTMETA && st == wl_keyboard::KeyState::Released)
        .count();
    assert_eq!(
        (mod_presses, mod_releases),
        (1, 1),
        "forwarded modifier key must deliver both press and release, got {:?}",
        session.state.keyboard_events
    );
    assert_eq!(
        session.state.keyboard_modifiers.last().map(|m| m.0),
        Some(0),
        "depressed modifiers must return to 0 after releasing Mod"
    );
}

#[test]
fn bound_key_release_after_focus_change() {
    let harness = TestHarness::start(Size::new(1000, 600));

    let mut a = harness.connect();
    a.bind_keyboard("client A wl_seat bound");
    a.sync("client A keyboard bind");

    let mut b = harness.connect();
    b.bind_keyboard("client B wl_seat bound");
    b.sync("client B keyboard bind");

    let win_a = a.map(1);
    a.sync("map window A");

    let win_b = b.create(2);
    b.wait(|s| {
        s.windows
            .get(&2)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    win_b.ack_and_attach(&mut b.state);
    b.wait(|s| s.keyboard_entered);
    a.sync("sync client A");

    a.state.keyboard_events.clear();
    a.state.keyboard_enter_keys.clear();
    a.state.keyboard_modifiers.clear();
    b.state.keyboard_events.clear();
    b.state.keyboard_enter_keys.clear();
    b.state.keyboard_modifiers.clear();

    release_tab_first(&harness, &mut a, &mut b);
    release_modifier_first(&harness, &mut a, &mut b);
    // Verify normal unbound key still works on newly focused client B.
    b.state.keyboard_events.clear();
    harness.handle.send_key(EV_A, true).expect("press A");
    harness.handle.send_key(EV_A, false).expect("release A");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after A");
    b.sync("roundtrip B");
    assert_eq!(
        b.state.keyboard_events,
        vec![
            (EV_A, wl_keyboard::KeyState::Pressed),
            (EV_A, wl_keyboard::KeyState::Released),
        ],
        "normal unbound key must still deliver press+release to focused client B"
    );

    win_b.destroy();
    win_a.destroy();
    b.try_roundtrip();
    a.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn release_tab_first(harness: &TestHarness, a: &mut Session, b: &mut Session) {
    // Mod+Tab switches focus from B -> A.
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness.handle.send_key(EV_TAB, true).expect("press Tab");

    a.wait(|s| s.keyboard_entered && s.windows.get(&1).is_some_and(|w| w.activated));
    assert_eq!(
        a.state.keyboard_enter_keys.last().map(Vec::as_slice),
        Some(&[EV_LEFTMETA][..]),
        "client A wl_keyboard.enter keys must contain only forwarded Mod ({EV_LEFTMETA}), not intercepted Tab"
    );

    // Release Tab while A has focus, then release Mod.
    harness.handle.send_key(EV_TAB, false).expect("release Tab");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after Mod+Tab");
    a.sync("roundtrip A");
    b.sync("roundtrip B");

    let tab_events_a: Vec<_> = a
        .state
        .keyboard_events
        .iter()
        .copied()
        .filter(|&(k, _)| k == EV_TAB)
        .collect();
    let tab_events_b: Vec<_> = b
        .state
        .keyboard_events
        .iter()
        .copied()
        .filter(|&(k, _)| k == EV_TAB)
        .collect();
    assert!(
        tab_events_a.is_empty() && tab_events_b.is_empty(),
        "stray Tab key event leaked after Mod+Tab focus change: client_a={tab_events_a:?}, client_b={tab_events_b:?}"
    );
    assert!(
        a.state
            .keyboard_events
            .contains(&(EV_LEFTMETA, wl_keyboard::KeyState::Released)),
        "client A must receive Mod release since Mod was held on enter: {:?}",
        a.state.keyboard_events
    );
    assert_eq!(
        a.state.keyboard_modifiers.last().map(|m| m.0),
        Some(0),
        "client A depressed modifiers must clear after Mod release"
    );
}

fn release_modifier_first(harness: &TestHarness, a: &mut Session, b: &mut Session) {
    // Now test releasing Mod BEFORE releasing Tab (Mod+Tab A -> B, release Mod, then release Tab).
    a.state.keyboard_events.clear();
    b.state.keyboard_events.clear();
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness.handle.send_key(EV_TAB, true).expect("press Tab");
    b.wait(|s| s.keyboard_entered && s.windows.get(&2).is_some_and(|w| w.activated));
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod first");
    harness
        .handle
        .send_key(EV_TAB, false)
        .expect("release Tab second");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after reverse release order");
    a.sync("roundtrip A");
    b.sync("roundtrip B");

    assert!(
        a.state.keyboard_events.iter().all(|&(k, _)| k != EV_TAB)
            && b.state.keyboard_events.iter().all(|&(k, _)| k != EV_TAB),
        "releasing Mod before Tab must still suppress Tab release: a={:?}, b={:?}",
        a.state.keyboard_events,
        b.state.keyboard_events
    );
}

#[test]
fn overview_key_release_does_not_leak_to_clients() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

    session.bind_keyboard("wl_seat bound");
    session.sync("wl_keyboard bind roundtrip");

    let w1 = session.map(1);
    session.wait(|s| s.keyboard_entered);

    session.state.keyboard_events.clear();

    exit_with_escape(&harness, &mut session);
    reenter_overview(&harness, &mut session);
    exit_with_chord(&harness, &mut session);
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn exit_with_escape(harness: &TestHarness, session: &mut Session) {
    // Open overview with Mod+O, then close with Escape.
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness.handle.send_key(EV_O, true).expect("press O");
    harness.handle.send_key(EV_O, false).expect("release O");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod");
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot while in overview");
    assert!(snap.overview.is_some(), "Mod+O must enter overview");

    harness.handle.send_key(EV_ESC, true).expect("press Esc");
    harness.handle.send_key(EV_ESC, false).expect("release Esc");
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after exiting overview");
    assert!(snap.overview.is_none(), "Escape must exit overview");

    session.sync("roundtrip after overview exit");

    let leaked: Vec<_> = session
        .state
        .keyboard_events
        .iter()
        .copied()
        .filter(|&(k, _)| k == EV_O || k == EV_ESC)
        .collect();
    assert!(
        leaked.is_empty(),
        "overview toggle/exit keys must not leak press or release to client: {leaked:?}"
    );
}

fn reenter_overview(harness: &TestHarness, session: &mut Session) {
    // Also verify entering overview and exiting via Mod+O (where Mod is pressed while overview
    // is active, held across exit, and released afterwards): neither Mod nor O leaks a stray
    // key release, and the client's depressed modifiers still return to 0.
    session.state.keyboard_events.clear();
    session.state.keyboard_modifiers.clear();
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod to enter overview");
    harness
        .handle
        .send_key(EV_O, true)
        .expect("press O to enter overview");
    harness
        .handle
        .send_key(EV_O, false)
        .expect("release O after enter");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod after enter");
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot in overview")
            .overview
            .is_some()
    );
    session.sync("flush before Mod+O exit");
    session.state.keyboard_events.clear();
    session.state.keyboard_modifiers.clear();
}

fn exit_with_chord(harness: &TestHarness, session: &mut Session) {
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod inside overview");
    harness
        .handle
        .send_key(EV_O, true)
        .expect("press O to exit overview");
    harness
        .handle
        .send_key(EV_O, false)
        .expect("release O after exit");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod after exit");
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot after Mod+O exit")
            .overview
            .is_none(),
        "Mod+O inside overview must exit overview"
    );
    session.sync("roundtrip after Mod+O exit");

    assert!(
        session.state.keyboard_events.is_empty(),
        "keys pressed inside overview must not leak press or release after exit: {:?}",
        session.state.keyboard_events
    );
    if let Some(&(depressed, _, _, _)) = session.state.keyboard_modifiers.last() {
        assert_eq!(
            depressed, 0,
            "depressed modifiers must return to 0 after releasing suppressed Mod"
        );
    }
}
