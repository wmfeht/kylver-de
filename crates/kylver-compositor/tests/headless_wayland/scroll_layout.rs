// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn scroll_layout_niri_parity_zero_reflow_tabs_and_hover_guard() {
    let harness = TestHarness::start_with_layout(Size::new(1200, 720), Some("kylver.scroll"));
    let mut session = harness.connect();

    let [w1, w2, w3] = open_scroll_columns(&mut session);
    group_last_two_columns(&harness, &mut session);
    click_inactive_tab(&harness, &mut session);
    check_tab_switch(&harness, &mut session);
    check_peeking_column(&harness, &mut session);
    w3.destroy();
    w2.destroy();
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean scroll test shutdown");
}

fn open_scroll_columns(session: &mut Session) -> [ManagedTestWindow; 3] {
    // 1. Open Window 1 -> verify initial size in `kylver.scroll`.
    let w1 = session.named_window(1, "Editor", "dev.editor");
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w1.ack_and_attach(&mut session.state);
    session.sync("roundtrip w1");
    let w1_initial_size = session.state.windows[&1]
        .last_size
        .expect("w1 initial size");
    let w1_size_changes_before = session.state.windows[&1].size_changes;

    // 2. Open Window 2 to the right of Window 1 -> Window 1 MUST NOT receive any size reflow!
    let w2 = session.named_window(2, "Terminal", "com.terminal");
    session.wait(|s| {
        s.windows
            .get(&2)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
            && s.windows.get(&1).is_some_and(|w| !w.activated)
    });
    w2.ack_and_attach(&mut session.state);
    w1.ack_and_attach(&mut session.state);
    session.sync("roundtrip w2");
    assert_eq!(
        session.state.windows[&1].last_size,
        Some(w1_initial_size),
        "opening Window 2 in kylver.scroll must not resize Window 1"
    );
    assert_eq!(
        session.state.windows[&1].size_changes, w1_size_changes_before,
        "Window 1 must receive zero size reflow configures when Window 2 opens"
    );

    // 3. Open Window 3 to the right of Window 2.
    let w3 = session.named_window(3, "Browser", "org.browser");
    session.wait(|s| {
        s.windows
            .get(&3)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w3.ack_and_attach(&mut session.state);
    session.sync("roundtrip w3");
    [w1, w2, w3]
}

fn group_last_two_columns(harness: &TestHarness, session: &mut Session) {
    // 4. Consume Window 3 into Window 2's column (`Mod+BracketLeft`) and toggle tabbed display
    //    (`Mod+G`): Window 3 stays active & visible with a 2-tab strip, Window 2 becomes hidden.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+BracketLeft").expect("parse Mod+BracketLeft"))
        .expect("send Mod+BracketLeft");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+G").expect("parse Mod+G"))
        .expect("send Mod+G");

    let _ = session.wait_for_poses(&harness.handle, |ps| {
        let p2 = ps.iter().find(|p| p.id == WindowId(2));
        let p3 = ps.iter().find(|p| p.id == WindowId(3));
        matches!(
            (p2, p3),
            (Some(p2), Some(p3))
                if p2.desired.hidden
                    && p2.visual.hidden
                    && !p3.desired.hidden
                    && p3.desired.tab_strip.as_ref().is_some_and(|ts| ts.tabs.len() == 2)
        )
    });
    // Allow spring positions to settle cleanly.
    std::thread::sleep(Duration::from_millis(250));
    session.sync("settle tabbed column");
}

fn click_inactive_tab(harness: &TestHarness, session: &mut Session) {
    let poses = harness.handle.window_poses().expect("settled tabbed poses");
    let p3 = poses.iter().find(|p| p.id == WindowId(3)).expect("w3 pose");
    let (p3_x, p3_y, p3_w, p3_h) = visual_rect_of(&p3.visual);

    // 5. Verify `surface_under_pointer` skips the hidden inactive tab (w2) and hits active tab w3.
    harness
        .handle
        .send_pointer_motion(p3_x + p3_w * 0.5, p3_y + p3_h * 0.5)
        .expect("move pointer over tabbed column");
    session.sync("roundtrip pointer over tab");
    assert_eq!(
        harness
            .handle
            .pointer_target_window()
            .expect("query pointer target"),
        Some(WindowId(3)),
        "surface_under_pointer must skip hidden inactive tab w2 and hit active tab w3"
    );

    // 6. Click Window 2's tab indicator segment -> switches active tab back to Window 2!
    let tab_spec = p3
        .desired
        .tab_strip
        .as_ref()
        .expect("active tab must expose tab_strip");
    let ssd = SsdEngine::default();
    let compiled_tab = ssd
        .compile_tab_indicator(
            tab_spec,
            p3_w.round().max(1.0) as u32,
            p3_h.round().max(1.0) as u32,
            &SemanticTokens::dark_default(),
            0,
        )
        .expect("compile tab indicator for hit-test");
    let w2_seg = compiled_tab
        .segments
        .iter()
        .find(|(id, _)| *id == WindowId(2))
        .expect("w2 tab segment")
        .1;
    let click_x = p3_x + f64::from(w2_seg.x + w2_seg.width * 0.5);
    let click_y = p3_y + f64::from(w2_seg.y + w2_seg.height * 0.5);
    harness
        .handle
        .send_pointer_motion(click_x, click_y)
        .expect("move pointer to w2 tab segment");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click w2 tab segment");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release w2 tab segment");
}

fn check_tab_switch(harness: &TestHarness, session: &mut Session) {
    session.wait(|s| {
        s.windows.get(&2).is_some_and(|w| w.activated)
            && s.windows.get(&3).is_some_and(|w| !w.activated)
    });
    let switched_poses = session.wait_for_poses(&harness.handle, |ps| {
        let p2 = ps.iter().find(|p| p.id == WindowId(2));
        let p3 = ps.iter().find(|p| p.id == WindowId(3));
        matches!(
            (p2, p3),
            (Some(p2), Some(p3)) if !p2.desired.hidden && p3.desired.hidden
        )
    });
    assert!(
        switched_poses
            .iter()
            .find(|p| p.id == WindowId(2))
            .is_some_and(|p| !p.desired.hidden)
    );
}

fn check_peeking_column(harness: &TestHarness, session: &mut Session) {
    // 7. Verify `hover_focusable = false` guard on a peeking edge column:
    //    Widen column 2 (`Mod+R` cycles 1/2 -> 2/3) so column 1 (w1) peeks partially on the left
    //    edge (`x < 0`, `right > 50`) with `hover_focusable == false`.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+R").expect("parse Mod+R"))
        .expect("send Mod+R to widen col 2");
    let hover_poses = session.wait_for_poses(&harness.handle, |ps| {
        ps.iter().find(|p| p.id == WindowId(1)).is_some_and(|p1| {
            !p1.desired.hover_focusable
                && p1.desired.rect.x < 0.0
                && (p1.desired.rect.x + p1.desired.rect.width) > 40.0
        })
    });
    std::thread::sleep(Duration::from_millis(250));
    session.sync("settle widened column");
    let settled_poses = harness.handle.window_poses().expect("settled hover poses");
    let p1 = settled_poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("w1 pose");
    assert!(!p1.desired.hover_focusable);
    let (p1_x, p1_y, p1_w, p1_h) = visual_rect_of(&p1.visual);
    let peek_x = ((p1_x + p1_w) * 0.5).clamp(16.0, (p1_x + p1_w - 8.0).max(16.0));
    let peek_y = p1_y + p1_h * 0.5;
    let _ = hover_poses;

    // Hover over the peeking left column (w1) without clicking -> focus MUST stay on w2!
    harness
        .handle
        .send_pointer_motion(peek_x, peek_y)
        .expect("hover peeking w1");
    std::thread::sleep(Duration::from_millis(120));
    session.sync("roundtrip after peeking hover");
    assert!(
        session.state.windows[&2].activated && !session.state.windows[&1].activated,
        "hovering a peeking edge column with hover_focusable=false must NOT steal focus or oscillate camera"
    );

    // Explicitly clicking the peeking edge column DOES focus it.
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click peeking w1");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release peeking w1");
    session.wait(|s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
            && s.windows.get(&2).is_some_and(|w| !w.activated)
    });
}
