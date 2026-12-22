// SPDX-License-Identifier: MIT

use super::*;

const KEY_ESC: u32 = 1;
const KEY_W: u32 = 17;
const KEY_ENTER: u32 = 28;
const KEY_A: u32 = 30;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;

#[test]
fn physical_ctrl_close_override_targets_overview_selection() {
    let harness = TestHarness::start_configured(
        Size::new(1280, 720),
        None,
        Some("[bindings]\nwindow_close = \"Ctrl+X\"\noverview_toggle = \"Mod+O\"\n"),
    );
    let mut session = harness.connect();
    let window = session.map(1);
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse overview"))
        .expect("open overview");
    const CTRL: u32 = 29;
    const X: u32 = 45;
    for (key, pressed) in [(CTRL, true), (X, true), (X, false), (CTRL, false)] {
        harness.handle.send_key(key, pressed).expect("send Ctrl+X");
    }
    session.wait(|s| s.windows.get(&1).is_some_and(|w| w.closed));
    window.destroy();
    harness.handle.stop().expect("stop compositor");
}

#[test]
fn overview_mod_o_zero_reflow_keyboard_click_label_and_escape_cancel() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.scroll"));
    let mut session = harness.connect();

    let [w1, w2, w3] = setup_tabbed_windows(&harness, &mut session);
    let orig_sel = enter_overview(&harness, &mut session);
    check_navigation(&harness, orig_sel);
    filter_and_cancel(&harness, &mut session);
    select_hidden_tab(&harness);
    confirm_hidden_tab(&harness, &mut session);
    click_label(&harness, &mut session);
    close_selected(&harness, &mut session);
    w3.destroy();
    w2.destroy();
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean overview test shutdown");
}

fn setup_tabbed_windows(harness: &TestHarness, session: &mut Session) -> [ManagedTestWindow; 3] {
    let w1 = session.named_window(1, "Alpha Editor", "dev.alpha");
    session.wait(|s| s.windows.get(&1).is_some_and(|w| w.last_size.is_some()));
    w1.ack_and_attach(&mut session.state);

    let w2 = session.named_window(2, "Beta Term", "com.beta");
    session.wait(|s| s.windows.get(&2).is_some_and(|w| w.last_size.is_some()));
    w2.ack_and_attach(&mut session.state);

    let w3 = session.named_window(3, "Gamma Docs", "org.gamma");
    session.wait(|s| {
        s.windows
            .get(&3)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w3.ack_and_attach(&mut session.state);
    session.sync("roundtrip 3 windows");

    // Put w3 into w2's column and switch to tabbed display so w2 is hidden (`hidden == true`).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+BracketLeft").expect("parse Mod+BracketLeft"))
        .expect("consume w3 into w2 col");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+G").expect("parse Mod+G"))
        .expect("tab col 2");
    let _ = session.wait_for_poses(&harness.handle, |ps| {
        ps.iter()
            .find(|p| p.id == WindowId(2))
            .is_some_and(|p| p.desired.hidden)
            && ps
                .iter()
                .find(|p| p.id == WindowId(3))
                .is_some_and(|p| !p.desired.hidden)
    });
    w1.ack_and_attach(&mut session.state);
    w2.ack_and_attach(&mut session.state);
    w3.ack_and_attach(&mut session.state);
    session.sync("flush before overview");
    [w1, w2, w3]
}

fn enter_overview(harness: &TestHarness, session: &mut Session) -> u64 {
    // Snapshot configure counts right before entering overview to enforce ZERO reflow configures!
    let cfg_before = (
        session.state.windows[&1].configured_count,
        session.state.windows[&2].configured_count,
        session.state.windows[&3].configured_count,
    );

    // 1. Trigger `Mod+O` -> enter overview!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("toggle overview on");

    let ov_poses = session.wait_for_poses(&harness.handle, |ps| {
        ps.len() == 3
            && ps
                .iter()
                .all(|p| !p.desired.hidden && !p.visual.hidden && p.desired.scale < 0.9)
    });
    assert_eq!(ov_poses.len(), 3);

    // Wait for zoom springs to settle so visual scale < 1.0 and bounds match cards cleanly.
    std::thread::sleep(Duration::from_millis(280));
    session.sync("roundtrip overview settle");

    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot in overview");
    let ov = snap.overview.expect("overview snapshot must be active");
    assert!(ov.active);
    assert_eq!(ov.window_ids.len(), 3);
    let orig_sel = ov.selected_window_id.expect("selected window in overview");
    assert_eq!(orig_sel, 3);

    // Verify metadata sync + scaled visual bounds in window_summaries().
    let w1_summary = snap.windows.iter().find(|w| w.id == 1).expect("w1 summary");
    assert_eq!(w1_summary.title, "Alpha Editor");
    assert_eq!(w1_summary.app_id, "dev.alpha");
    let w1_orig_w = session.state.windows[&1].last_size.expect("w1 size").0;
    assert!(
        w1_summary.geometry[2] < w1_orig_w,
        "window_summaries() must report scaled visual width ({}) < unscaled width ({})",
        w1_summary.geometry[2],
        w1_orig_w
    );

    check_no_reflow(harness, session, cfg_before);
    orig_sel
}

fn check_no_reflow(harness: &TestHarness, session: &Session, cfg_before: (usize, usize, usize)) {
    // Verify ALL 3 windows (including hidden tab w2!) are visible with visual.scale < 1.0 and
    // ZERO xdg_toplevel::configure events were sent!
    let settled_ov_poses = harness
        .handle
        .window_poses()
        .expect("settled overview poses");
    for p in &settled_ov_poses {
        assert!(!p.desired.hidden && !p.visual.hidden);
        assert!(
            p.visual.scale < 0.95 && p.visual.scale > 0.25,
            "overview visual scale for {:?} must be zoomed out, got {}",
            p.id,
            p.visual.scale
        );
    }
    assert_eq!(
        (
            session.state.windows[&1].configured_count,
            session.state.windows[&2].configured_count,
            session.state.windows[&3].configured_count,
        ),
        cfg_before,
        "entering overview MUST send zero xdg_toplevel::configure reflow events"
    );
}

fn check_navigation(harness: &TestHarness, orig_sel: u64) {
    // 2. Real XKB keyboard navigation (`Left` / `Right` with clamped ends / stray `a` / `Escape`).
    // Window 3 is the last card in the row, so `Left` steps backward and `Right` steps back to it.
    harness.handle.send_key(KEY_LEFT, true).expect("press Left");
    harness
        .handle
        .send_key(KEY_LEFT, false)
        .expect("release Left");
    std::thread::sleep(Duration::from_millis(30));
    let after_left = harness
        .handle
        .compositor_snapshot()
        .expect("snap after Left")
        .overview
        .expect("still in overview")
        .selected_window_id;
    assert_ne!(after_left, Some(orig_sel), "Left must step selection back");

    harness
        .handle
        .send_key(KEY_RIGHT, true)
        .expect("press Right");
    harness
        .handle
        .send_key(KEY_RIGHT, false)
        .expect("release Right");
    std::thread::sleep(Duration::from_millis(30));
    let after_right = harness
        .handle
        .compositor_snapshot()
        .expect("snap after Right")
        .overview
        .expect("still in overview")
        .selected_window_id;
    assert_eq!(
        after_right,
        Some(orig_sel),
        "Right must move selection back to original card"
    );
}

fn filter_and_cancel(harness: &TestHarness, session: &mut Session) {
    // Move selection away again, type letter 'a' into live overview filter (must not leak to
    // clients), then verify two-stage Escape: first clears filter while staying in overview,
    // second cancels overview and restores original focus.
    harness
        .handle
        .send_key(KEY_LEFT, true)
        .expect("press Left 2");
    harness
        .handle
        .send_key(KEY_LEFT, false)
        .expect("release Left 2");
    harness.handle.send_key(KEY_A, true).expect("type a");
    harness.handle.send_key(KEY_A, false).expect("release a");
    std::thread::sleep(Duration::from_millis(30));
    let after_type = harness
        .handle
        .compositor_snapshot()
        .expect("snap after typing filter char")
        .overview
        .expect("typing filter char keeps overview open");
    assert_eq!(
        after_type.filter_query, "a",
        "printable letter in overview must append to live filter_query"
    );

    harness
        .handle
        .send_key(KEY_ESC, true)
        .expect("press Escape 1 to clear filter");
    harness
        .handle
        .send_key(KEY_ESC, false)
        .expect("release Escape 1");
    std::thread::sleep(Duration::from_millis(30));
    let after_esc_clear = harness
        .handle
        .compositor_snapshot()
        .expect("snap after first Escape")
        .overview
        .expect("first Escape with active filter must stay in overview");
    assert!(
        after_esc_clear.filter_query.is_empty(),
        "first Escape must clear overview filter_query"
    );

    harness
        .handle
        .send_key(KEY_ESC, true)
        .expect("press Escape 2 to cancel overview");
    harness
        .handle
        .send_key(KEY_ESC, false)
        .expect("release Escape 2");
    std::thread::sleep(Duration::from_millis(40));
    session.sync("roundtrip after Escape");
    let after_esc = harness
        .handle
        .compositor_snapshot()
        .expect("snap after Escape");
    assert!(
        after_esc.overview.is_none(),
        "second Escape with empty filter must exit overview mode"
    );
    assert_eq!(
        after_esc.focused_window_id,
        Some(3),
        "Escape cancel must restore original focused window (w3)"
    );
}

fn select_hidden_tab(harness: &TestHarness) {
    // 3. Re-enter `Mod+O`, select hidden tab `w2`, and press `Enter` -> exits overview, unhides
    //    and focuses `w2`!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("re-enter overview");
    std::thread::sleep(Duration::from_millis(40));
    for _ in 0..4 {
        let cur_sel = harness
            .handle
            .compositor_snapshot()
            .expect("snap seeking w2")
            .overview
            .expect("overview open")
            .selected_window_id;
        if cur_sel == Some(2) {
            break;
        }
        harness.handle.send_key(KEY_LEFT, true).expect("step Left");
        harness
            .handle
            .send_key(KEY_LEFT, false)
            .expect("release Left");
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap selected w2")
            .overview
            .expect("overview open")
            .selected_window_id,
        Some(2),
        "must be able to select formerly-hidden tab w2 in overview"
    );
}

fn confirm_hidden_tab(harness: &TestHarness, session: &mut Session) {
    harness
        .handle
        .send_key(KEY_ENTER, true)
        .expect("press Enter to confirm w2");
    harness
        .handle
        .send_key(KEY_ENTER, false)
        .expect("release Enter");

    session.wait(|s| s.windows.get(&2).is_some_and(|w| w.activated));
    let after_confirm_poses = session.wait_for_poses(&harness.handle, |ps| {
        ps.iter()
            .find(|p| p.id == WindowId(2))
            .is_some_and(|p| !p.desired.hidden)
            && ps
                .iter()
                .find(|p| p.id == WindowId(3))
                .is_some_and(|p| p.desired.hidden)
    });
    assert!(
        after_confirm_poses
            .iter()
            .find(|p| p.id == WindowId(2))
            .is_some_and(|p| !p.desired.hidden)
    );
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap after Enter")
            .overview
            .is_none()
    );
}

fn click_label(harness: &TestHarness, session: &mut Session) {
    // 4. Re-enter `Mod+O`, click directly on Window 1's label pill underneath its card!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("re-enter overview for label click");
    std::thread::sleep(Duration::from_millis(280));
    session.sync("settle overview for label click");
    let label_poses = harness
        .handle
        .window_poses()
        .expect("poses for label click");
    let w1_pose = label_poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("w1 overview pose");
    let (w1_x, w1_y, w1_w, w1_h) = visual_rect_of(&w1_pose.visual);
    let label_click_x = w1_x + w1_w * 0.5;
    let label_click_y =
        w1_y + w1_h + f64::from(DEFAULT_OVERVIEW_LABEL_GAP) + f64::from(DEFAULT_LABEL_HEIGHT) * 0.5;
    assert!(
        label_click_y > w1_y + w1_h + 10.0,
        "label click must land strictly underneath the card rect"
    );

    harness
        .handle
        .send_pointer_motion(label_click_x, label_click_y)
        .expect("hover w1 label pill");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click w1 label pill");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release w1 label pill");

    session.wait(|s| s.windows.get(&1).is_some_and(|w| w.activated));
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap after label click")
            .overview
            .is_none(),
        "clicking w1's label pill must exit overview and focus w1"
    );
}

fn close_selected(harness: &TestHarness, session: &mut Session) {
    // 5. Re-enter `Mod+O`, press `Mod+W` -> sends `xdg_toplevel::close` to selected window (w1)!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("re-enter overview for close");
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap before Mod+W close")
            .overview
            .expect("overview active")
            .selected_window_id,
        Some(1)
    );
    const KEY_LEFTMETA: u32 = 125;
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Meta in overview");
    harness
        .handle
        .send_key(KEY_W, true)
        .expect("press Mod+W in overview");
    harness
        .handle
        .send_key(KEY_W, false)
        .expect("release Mod+W in overview");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Meta in overview");
    session.wait(|s| s.windows.get(&1).is_some_and(|w| w.closed));
}
