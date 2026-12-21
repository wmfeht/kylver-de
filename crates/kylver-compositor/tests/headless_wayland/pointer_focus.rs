// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn stalled_client_survives_pointer_motion_burst_without_disconnect() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

    session.bind_pointer("wl_seat bound");

    let win = session.map(1);
    session.sync("initial map roundtrip");

    let (cx, cy) = settled_center(&harness, &mut session);
    // Enter the mapped surface first while the client is actively reading.
    harness
        .handle
        .send_pointer_motion(cx, cy)
        .expect("initial pointer enter");
    session.sync("roundtrip after pointer enter");
    let motions_before_burst = session.state.pointer_motion_count;

    // Simulate a temporarily stalled client: send a large burst of high-frequency pointer
    // motion events while the client does not read from its Wayland socket.
    // With wayland-backend's default 4 KiB per-client outgoing buffer, 15,000 motions
    // overflow the kernel socket buffer + 4 KiB user buffer and disconnect the client.
    const BURST_MOTIONS: usize = 15_000;
    for i in 0..BURST_MOTIONS {
        let offset = if i % 2 == 0 { 0.0 } else { 1.0 };
        harness
            .handle
            .send_pointer_motion(cx + offset, cy)
            .expect("send burst pointer motion");
    }

    // Barrier: wait until the compositor has processed all 15,000 motion events before
    // the client resumes reading.
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("compositor snapshot barrier after motion burst");

    // Client resumes reading; it must still be connected, complete a roundtrip cleanly,
    // and receive the queued burst of motion events.
    session.sync("stalled client must survive 15,000 pointer motions without disconnect");
    let received_burst_motions = session.state.pointer_motion_count - motions_before_burst;
    assert_eq!(
        received_burst_motions, BURST_MOTIONS,
        "client must receive all {BURST_MOTIONS} buffered pointer motion events after resuming"
    );

    win.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn settled_center(harness: &TestHarness, session: &mut Session) -> (f64, f64) {
    // Wait for the initial spawn scale spring (`0.94 -> 1.0`) to snap to rest so continuous
    // pointer focus refresh does not emit additional surface-motion updates during the burst.
    let poses = session.wait_for_poses(&harness.handle, |ps| {
        ps.first().is_some_and(|p| {
            (p.visual.scale - p.desired.scale).abs() <= f32::EPSILON
                && (p.visual.rotation - p.desired.rotation).abs() <= f32::EPSILON
        })
    });
    let pose = poses
        .first()
        .expect("mapped window must have a visible pose");
    let cx = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let cy = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    (cx, cy)
}

#[test]
fn pointer_focus_leaves_on_workspace_switch_and_reenters_on_switch_back_without_motion() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let mut session = harness.connect();

    session.bind_pointer("wl_seat bound");

    let win = session.map(1);
    session.sync("initial map roundtrip");

    // Wait briefly for initial spawn animation to settle so the window sits at its final rect.
    std::thread::sleep(Duration::from_millis(260));
    let poses = harness.handle.window_poses().expect("window poses");
    let pose = poses
        .first()
        .expect("mapped window must have a visible pose");
    let cx = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let cy = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);

    harness
        .handle
        .send_pointer_motion(cx, cy)
        .expect("move pointer over window");
    session.wait(|c| c.pointer_entered_surface.as_ref() == Some(&win.surface.id()));

    switch_away_and_back(&harness, &mut session, &win);
    // Once the workspace slide animation settles, idle ticks must NOT spam redundant wl_pointer.motion.
    std::thread::sleep(Duration::from_millis(350));
    session.sync("roundtrip after slide settle");
    let settled_motions = session.state.pointer_motion_count;
    std::thread::sleep(Duration::from_millis(80));
    session.sync("roundtrip after idle wait");
    assert_eq!(
        session.state.pointer_motion_count, settled_motions,
        "idle animation ticks must not emit redundant wl_pointer.motion events"
    );

    win.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn switch_away_and_back(harness: &TestHarness, session: &mut Session, win: &ManagedTestWindow) {
    // Switch to empty workspace 2 via keyboard without moving the mouse.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Next").expect("parse Mod+Next"))
        .expect("switch to workspace 2");
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot on workspace 2");
    assert_eq!(snap.outputs[0].active_workspace, 2);
    assert_eq!(
        harness
            .handle
            .pointer_target_window()
            .expect("pointer target on empty workspace"),
        None
    );

    // Hidden window on workspace 1 must immediately lose wl_pointer focus without any motion.
    session.wait(|c| c.pointer_entered_surface.is_none() && c.pointer_leave_count >= 1);

    // Switch back to workspace 1 via keyboard without moving the mouse: window must re-enter.
    let enters_before_return = session.state.pointer_enter_count;
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Prior").expect("parse Mod+Prior"))
        .expect("switch back to workspace 1");
    session.wait(|c| {
        c.pointer_entered_surface.as_ref() == Some(&win.surface.id())
            && c.pointer_enter_count > enters_before_return
    });
}

#[test]
fn pointer_focus_updates_on_window_map_and_close_under_still_cursor() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let mut session = harness.connect();

    session.bind_pointer("wl_seat bound");

    // Park the pointer in the center of empty workspace 1.
    harness
        .handle
        .send_pointer_motion(640.0, 360.0)
        .expect("park pointer on empty workspace");
    session.sync("roundtrip after parking pointer");
    assert_eq!(session.state.pointer_entered_surface, None);

    // Map Window 1 directly under the still cursor: it must receive wl_pointer.enter without motion.
    let win1 = session.map(1);
    session.wait(|c| c.pointer_entered_surface.as_ref() == Some(&win1.surface.id()));

    // Destroy Window 1 under the still cursor: it must immediately receive wl_pointer.leave.
    let leaves_before_close = session.state.pointer_leave_count;
    win1.destroy();
    session.wait(|c| {
        c.pointer_entered_surface.is_none() && c.pointer_leave_count > leaves_before_close
    });

    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn pointer_focus_updates_when_scroll_camera_moves_window_away_from_still_cursor() {
    let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.scroll"));
    let mut session = harness.connect();

    session.bind_pointer("wl_seat bound");

    let win1 = session.map(1);

    let win2 = session.map(2);

    let win3 = session.map(3);
    session.sync("roundtrip 3 windows");

    let px = point_at_first_column(&harness, &mut session, &win1);
    scroll_to_third_column(&harness, &mut session, px);
    let expected_target = harness
        .handle
        .pointer_target_window()
        .expect("pointer target after scroll")
        .expect("another column must now sit under the still cursor");
    assert_ne!(
        expected_target,
        WindowId(1),
        "Window 1 must have scrolled away from under the cursor"
    );
    let expected_surface_id = match expected_target.0 {
        2 => win2.surface.id(),
        3 => win3.surface.id(),
        other => panic!("unexpected window id {other} under cursor"),
    };

    session.wait(|c| c.pointer_entered_surface.as_ref() == Some(&expected_surface_id));

    // Continuous pointer focus refresh must NOT trigger hover-focus stealing away from Window 3.
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after scroll");
    assert_eq!(
        snap.focused_window_id,
        Some(3),
        "keyboard scroll focus must stay on Window 3 without hover-focus stealing"
    );

    win3.destroy();
    win2.destroy();
    win1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn point_at_first_column(
    harness: &TestHarness,
    session: &mut Session,
    win1: &ManagedTestWindow,
) -> f64 {
    // Focus back to Window 1 via keyboard so Window 1 is on-screen at the left edge.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Left").expect("parse Mod+Left"))
        .expect("focus win2");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Left").expect("parse Mod+Left"))
        .expect("focus win1");

    let poses = session.wait_for_poses(&harness.handle, |ps| {
        ps.iter().find(|p| p.id == WindowId(1)).is_some_and(|p| {
            (p.visual.rect.x - p.desired.rect.x).abs() < 1.0
                && (p.visual.scale - 1.0).abs() < 1e-3
                && p.visual.rect.x >= 0.0
                && p.visual.rect.x + p.visual.rect.width <= 1000.0
        })
    });
    let p1 = poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("win1 pose");
    let px = f64::from(p1.visual.rect.x + p1.visual.rect.width * 0.5);
    let py = f64::from(p1.visual.rect.y + p1.visual.rect.height * 0.5);

    // Move pointer over Window 1 and verify it enters Window 1.
    harness
        .handle
        .send_pointer_motion(px, py)
        .expect("move pointer over win1");
    session.wait(|c| c.pointer_entered_surface.as_ref() == Some(&win1.surface.id()));
    px
}

fn scroll_to_third_column(harness: &TestHarness, session: &mut Session, px: f64) {
    // Focus Window 3 via keyboard without moving the mouse: scroll camera slides Window 1 offscreen
    // to the left and brings another column under the still cursor.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Right").expect("parse Mod+Right"))
        .expect("focus win2");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Right").expect("parse Mod+Right"))
        .expect("focus win3");

    // Wait for scroll camera to settle with Window 1 scrolled away from (px, py).
    let settled = session.wait_for_poses(&harness.handle, |ps| {
        let p1 = ps.iter().find(|p| p.id == WindowId(1));
        let p3 = ps.iter().find(|p| p.id == WindowId(3));
        matches!(
            (p1, p3),
            (Some(p1), Some(p3))
                if (p1.visual.rect.x - p1.desired.rect.x).abs() < 1.0
                    && (p3.visual.rect.x - p3.desired.rect.x).abs() < 1.0
                    && f64::from(p1.visual.rect.x + p1.visual.rect.width) < px
        )
    });
    let _ = settled;
}

const BTN_LEFT: u32 = 0x110;

#[test]
fn pointer_focus_moves_to_surface_under_cursor_after_button_release() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.dwindle"));
    let mut a = harness.connect();
    let mut b = harness.connect();

    a.bind_pointer("seat A");
    b.bind_pointer("seat B");

    let win_a = a.map(1);
    a.sync("roundtrip A");

    let win_b = b.map(2);
    b.sync("roundtrip B");

    let (left_pt, right_pt) = tile_centers(&harness, &mut a);
    // Determine which client owns the left tile vs the right tile by hovering left_pt first.
    harness
        .handle
        .send_pointer_motion(left_pt.0, left_pt.1)
        .expect("hover left");
    std::thread::sleep(Duration::from_millis(50));
    a.sync("rt A hover");
    b.sync("rt B hover");

    let (origin, target) = if a.state.pointer_entered_surface.is_some() {
        (&mut a, &mut b)
    } else {
        assert!(
            b.state.pointer_entered_surface.is_some(),
            "left tile must enter one of the two clients"
        );
        (&mut b, &mut a)
    };
    drag_to_target(&harness, origin, target, right_pt);
    release_and_scroll(&harness, origin, target);
    win_b.destroy();
    win_a.destroy();
    a.try_roundtrip();
    b.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

fn tile_centers(harness: &TestHarness, a: &mut Session) -> ((f64, f64), (f64, f64)) {
    // Wait for both tiled windows to settle side by side in kylver.dwindle.
    let poses = a.wait_for_poses(&harness.handle, |poses| {
        poses.len() == 2
            && poses.iter().all(|p| {
                p.visual.rect.width > 100.0
                    && (p.visual.rect.x - p.desired.rect.x).abs() < 2.0
                    && (p.visual.rect.width - p.desired.rect.width).abs() < 2.0
            })
    });
    let mut sorted = poses;
    sorted.sort_by(|a, b| {
        a.visual
            .rect
            .x
            .partial_cmp(&b.visual.rect.x)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let left_rect = sorted[0].visual.rect;
    let right_rect = sorted[1].visual.rect;
    let left_pt = (
        f64::from(left_rect.x + left_rect.width * 0.5),
        f64::from(left_rect.y + left_rect.height * 0.5),
    );
    let right_pt = (
        f64::from(right_rect.x + right_rect.width * 0.5),
        f64::from(right_rect.y + right_rect.height * 0.5),
    );
    (left_pt, right_pt)
}

fn drag_to_target(
    harness: &TestHarness,
    origin: &mut Session,
    target: &mut Session,
    target_pt: (f64, f64),
) {
    // 1. Press BTN_LEFT over origin window A.
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press over A");
    origin.wait(|s| {
        s.pointer_buttons
            .contains(&(BTN_LEFT, wl_pointer::ButtonState::Pressed))
    });

    // 2. Drag pointer onto target window B while BTN_LEFT stays held -> implicit grab keeps focus on A.
    harness
        .handle
        .send_pointer_motion(target_pt.0, target_pt.1)
        .expect("drag onto B");
    std::thread::sleep(Duration::from_millis(50));
    origin.sync("rt A drag");
    target.sync("rt B drag");
    assert!(
        origin.state.pointer_entered_surface.is_some(),
        "origin window A must retain wl_pointer focus during implicit button grab"
    );
    assert!(
        target.state.pointer_entered_surface.is_none(),
        "target window B must NOT receive wl_pointer.enter while button is held"
    );
}

fn release_and_scroll(harness: &TestHarness, origin: &mut Session, target: &mut Session) {
    // 3. Release BTN_LEFT over B WITHOUT any further pointer motion -> A must immediately receive
    //    wl_pointer.leave and B must immediately receive wl_pointer.enter.
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release over B");
    origin.wait(|s| {
        s.pointer_buttons
            .contains(&(BTN_LEFT, wl_pointer::ButtonState::Released))
            && s.pointer_entered_surface.is_none()
    });
    target.wait(|s| s.pointer_entered_surface.is_some());

    // 4. Scroll immediately without moving the cursor -> scroll must be delivered to B, NOT A.
    origin.state.pointer_axis_events.clear();
    target.state.pointer_axis_events.clear();
    harness
        .handle
        .send_pointer_axis(0.0, 15.0)
        .expect("scroll over B after release");
    target.wait(|s| !s.pointer_axis_events.is_empty());
    origin.sync("rt A after scroll");
    assert!(
        origin.state.pointer_axis_events.is_empty(),
        "scroll after button release must NOT go to press-origin surface A: {:?}",
        origin.state.pointer_axis_events
    );
    assert_eq!(
        target.state.pointer_axis_events[0].0,
        wl_pointer::Axis::VerticalScroll
    );
    assert!((target.state.pointer_axis_events[0].1 - 15.0).abs() < 1e-6);
}
