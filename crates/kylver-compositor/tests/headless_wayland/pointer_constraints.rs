// SPDX-License-Identifier: MIT

use super::*;

const BTN_LEFT: u32 = 0x110;

struct Overlap {
    id_a: WindowId,
    id_b: WindowId,
    rect_a: kylver_core::Rect,
    rect_b: kylver_core::Rect,
}

impl Overlap {
    fn point(&self) -> (f64, f64) {
        let Self { rect_a, rect_b, .. } = *self;
        let overlap_x =
            f64::from(rect_b.x + rect_b.width * 0.5).min(f64::from(rect_a.x + rect_a.width - 10.0));
        let overlap_y = f64::from(rect_b.y + rect_b.height * 0.5)
            .min(f64::from(rect_a.y + rect_a.height - 10.0));
        (overlap_x, overlap_y)
    }

    fn exposed_corner(&self) -> (f64, f64) {
        (
            f64::from(self.rect_a.x + 24.0),
            f64::from(self.rect_a.y + 24.0),
        )
    }
}

fn map_pair(
    harness: &TestHarness,
    a: &mut Session,
    b: &mut Session,
) -> (ManagedTestWindow, ManagedTestWindow) {
    a.bind_pointer("client A wl_seat");
    b.bind_pointer("client B wl_seat");
    a.sync("client A pointer bind");
    b.sync("client B pointer bind");

    // Map tiled window A (window 1) and second window B (window 2).
    let win_a = a.map(1);
    a.sync("commit A");

    let win_b = b.map(2);
    b.sync("commit B");

    // Float window B so it overlaps tiled window A at a higher z-index.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+V").expect("parse Mod+V"))
        .expect("float window B");
    (win_a, win_b)
}

fn settled_pair(mut poses: Vec<HeadlessWindowPose>) -> Option<Overlap> {
    if poses.len() != 2 {
        return None;
    }
    poses.sort_by_key(|p| p.id);
    let pose_a = &poses[0];
    let pose_b = &poses[1];
    let above = pose_b.visual.z_index > pose_a.visual.z_index;
    let visible = pose_a.visual.opacity > 0.9 && pose_b.visual.opacity > 0.9;
    let sized = pose_b.visual.rect.width > 100.0 && pose_b.visual.rect.height > 100.0;
    (above && visible && sized).then_some(Overlap {
        id_a: pose_a.id,
        id_b: pose_b.id,
        rect_a: pose_a.visual.rect,
        rect_b: pose_b.visual.rect,
    })
}

fn wait_for_overlap(harness: &TestHarness, a: &mut Session, b: &mut Session) -> Overlap {
    // Wait for floating B's visual pose to settle above tiled A.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        a.try_roundtrip();
        b.try_roundtrip();
        let poses = harness.handle.window_poses().expect("query window poses");
        if let Some(pair) = settled_pair(poses) {
            return pair;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for tiled A + overlapping floating B poses"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn click_exposed_corner(harness: &TestHarness, a_only_x: f64, a_only_y: f64) {
    // Move pointer into uncovered region of tiled A and click to focus A cleanly.
    harness
        .handle
        .send_pointer_motion(a_only_x, a_only_y)
        .expect("move pointer into A");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press A");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release A");
}

#[test]
fn cursor_position_hint_over_floating_window_does_not_steal_focus_or_break_pointer_lock() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.tiling"));
    let mut a = harness.connect();
    let mut b = harness.connect();

    let (win_a, win_b) = map_pair(&harness, &mut a, &mut b);
    let pair = wait_for_overlap(&harness, &mut a, &mut b);
    let hint = focus_uncovered_tile(&harness, &mut a, &mut b, &pair);
    let locked_pointer = lock_and_hint(&mut a, &mut b, &win_a, hint);
    click_locked(&harness, &mut a, &mut b, pair.id_a);
    // Once A destroys the pointer lock, clicking at the hinted location inside floating B must
    // focus B and deliver the button event to B (not A) with a strictly monotonic button serial.
    locked_pointer.destroy();
    a.sync("roundtrip A after unlock");
    a.state.pointer_buttons.clear();
    b.state.pointer_buttons.clear();
    b.state.last_pointer_enter_serial = None;
    b.state.last_button_press_serial = None;
    click_after_unlock(&harness, &mut a, &mut b, pair.id_b);
    win_b.destroy();
    win_a.destroy();
    b.try_roundtrip();
    a.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn focus_uncovered_tile(
    harness: &TestHarness,
    a: &mut Session,
    b: &mut Session,
    pair: &Overlap,
) -> (f64, f64) {
    let Overlap {
        id_a,
        rect_a,
        rect_b,
        ..
    } = *pair;
    // Pick a point strictly inside A and outside B, and a hint point inside both A and B.
    let (a_only_x, a_only_y) = pair.exposed_corner();
    assert!(
        a_only_x < f64::from(rect_b.x) || a_only_y < f64::from(rect_b.y),
        "expected uncovered corner of tiled A ({rect_a:?}) outside floating B ({rect_b:?})"
    );
    let (overlap_x, overlap_y) = pair.point();
    assert!(
        overlap_x >= f64::from(rect_b.x)
            && overlap_x < f64::from(rect_b.x + rect_b.width)
            && overlap_y >= f64::from(rect_b.y)
            && overlap_y < f64::from(rect_b.y + rect_b.height),
        "overlap point ({overlap_x}, {overlap_y}) must lie inside floating B ({rect_b:?})"
    );

    click_exposed_corner(harness, a_only_x, a_only_y);
    a.wait(|s| s.windows.get(&1).is_some_and(|w| w.activated));
    b.wait(|s| s.windows.get(&2).is_some_and(|w| !w.activated));
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot")
            .focused_window_id,
        Some(id_a.0)
    );
    let hint_local_x = overlap_x - f64::from(rect_a.x);
    let hint_local_y = overlap_y - f64::from(rect_a.y);
    (hint_local_x, hint_local_y)
}

fn lock_and_hint(
    a: &mut Session,
    b: &mut Session,
    win_a: &ManagedTestWindow,
    (hint_local_x, hint_local_y): (f64, f64),
) -> zwp_locked_pointer_v1::ZwpLockedPointerV1 {
    // Lock the pointer on tiled window A.
    let constraints_a = a
        .state
        .pointer_constraints
        .as_ref()
        .expect("client A zwp_pointer_constraints_v1");
    let pointer_a = a.state.pointer.as_ref().expect("client A wl_pointer");
    let locked_pointer = constraints_a.lock_pointer(
        &win_a.surface,
        pointer_a,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &a.qh,
        (),
    );
    a.wait(|s| s.lock.active);

    // Set cursor position hint to a surface-local coordinate on A that falls inside floating B's
    // visual bounds, then commit while keeping the lock active.
    a.state.pointer_buttons.clear();
    b.state.pointer_buttons.clear();
    locked_pointer.set_cursor_position_hint(hint_local_x, hint_local_y);
    win_a.surface.commit();
    a.sync("commit cursor_position_hint");
    assert!(
        a.state.lock.active,
        "pointer lock must remain active after cursor_position_hint commit"
    );
    locked_pointer
}

fn click_locked(harness: &TestHarness, a: &mut Session, b: &mut Session, id_a: WindowId) {
    // Clicking while locked must NOT steal focus to floating B or deactivate A's pointer lock,
    // and the button press+release must be delivered to A (not B).
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press while locked");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release while locked");
    // Drain the FIFO `control_tx` channel before Wayland roundtrips so both button events are
    // guaranteed processed and flushed on the compositor loop.
    let snap_locked = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after locked click");
    a.sync("roundtrip A after locked click");
    b.sync("roundtrip B after locked click");

    assert_eq!(
        snap_locked.focused_window_id,
        Some(id_a.0),
        "click while pointer lock is active must keep focus on A"
    );
    assert!(
        a.state.windows.get(&1).is_some_and(|w| w.activated),
        "window A must remain activated after click during pointer lock"
    );
    assert!(
        b.state.windows.get(&2).is_some_and(|w| !w.activated),
        "overlapping floating window B must NOT become activated during A's pointer lock"
    );
    check_lock_delivery(a, b);
}

fn check_lock_delivery(a: &Session, b: &Session) {
    assert!(
        a.state.lock.active && a.state.lock.releases == 0,
        "pointer lock on A must stay active (locked={}, unlocks={})",
        a.state.lock.active,
        a.state.lock.releases
    );
    assert_eq!(
        a.state.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "locked window A must receive the pointer button press+release"
    );
    assert!(
        b.state.pointer_buttons.is_empty(),
        "overlapping floating window B must NOT receive clicks while A holds a pointer lock: {:?}",
        b.state.pointer_buttons
    );
}

fn click_after_unlock(harness: &TestHarness, a: &mut Session, b: &mut Session, id_b: WindowId) {
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press B after unlock");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release B after unlock");
    let snap_unlocked = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after clicking B");
    b.sync("roundtrip B after clicking B");
    a.sync("roundtrip A after clicking B");

    assert_eq!(
        snap_unlocked.focused_window_id,
        Some(id_b.0),
        "clicking overlapping floating window B after unlock must focus B"
    );
    assert!(
        b.state.windows.get(&2).is_some_and(|w| w.activated),
        "window B must activate once clicked after unlock"
    );
    assert_eq!(
        b.state.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "window B must receive the post-unlock press+release"
    );
    check_button_serial(b);
    assert!(
        a.state.windows.get(&1).is_some_and(|w| !w.activated),
        "window A must deactivate once B is clicked after unlock"
    );
    assert!(
        a.state.pointer_buttons.is_empty(),
        "window A must NOT receive the post-unlock click that targeted B: {:?}",
        a.state.pointer_buttons
    );
}

fn check_button_serial(b: &Session) {
    let enter_serial = b
        .state
        .last_pointer_enter_serial
        .expect("client B must receive wl_pointer.enter on stale focus resync");
    let button_serial = b
        .state
        .last_button_press_serial
        .expect("client B must receive wl_pointer.button press serial");
    assert!(
        button_serial > enter_serial,
        "wl_pointer.button serial ({button_serial}) must be strictly newer than resynced wl_pointer.enter serial ({enter_serial})"
    );
}

#[test]
fn confined_pointer_over_overlapping_floating_window_keeps_focus_and_confinement() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.tiling"));
    let mut a = harness.connect();
    let mut b = harness.connect();

    let (win_a, win_b) = map_pair(&harness, &mut a, &mut b);
    let pair = wait_for_overlap(&harness, &mut a, &mut b);
    let (a_only_x, a_only_y) = pair.exposed_corner();
    click_exposed_corner(&harness, a_only_x, a_only_y);
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot after focusing A")
            .focused_window_id,
        Some(pair.id_a.0)
    );
    a.wait(|s| s.windows.get(&1).is_some_and(|w| w.activated));

    // Confine the pointer to tiled window A.
    let constraints_a = a
        .state
        .pointer_constraints
        .as_ref()
        .expect("client A zwp_pointer_constraints_v1");
    let pointer_a = a.state.pointer.as_ref().expect("client A wl_pointer");
    let confined_pointer = constraints_a.confine_pointer(
        &win_a.surface,
        pointer_a,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &a.qh,
        (),
    );
    a.wait(|s| s.confinement.active);

    click_confined(&harness, &mut a, &mut b, &pair);
    // Destroy confinement; clicking at the overlap now focuses B and delivers to B.
    confined_pointer.destroy();
    a.sync("roundtrip A after unconfine");
    a.state.pointer_buttons.clear();
    b.state.pointer_buttons.clear();

    click_after_unconfine(&harness, &mut a, &mut b, pair.id_b);
    win_b.destroy();
    win_a.destroy();
    b.try_roundtrip();
    a.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn click_confined(harness: &TestHarness, a: &mut Session, b: &mut Session, pair: &Overlap) {
    let (overlap_x, overlap_y) = pair.point();
    // Move pointer into the region of A covered by floating B and click while confined.
    a.state.pointer_buttons.clear();
    b.state.pointer_buttons.clear();
    harness
        .handle
        .send_pointer_motion(overlap_x, overlap_y)
        .expect("move confined pointer into overlap");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press while confined");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release while confined");
    // Drain the FIFO `control_tx` channel before Wayland roundtrips so motion + both button events
    // are guaranteed processed and flushed on the compositor loop.
    let snap_confined = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after confined click");
    a.sync("roundtrip A after confined click");
    b.sync("roundtrip B after confined click");

    assert_eq!(
        snap_confined.focused_window_id,
        Some(pair.id_a.0),
        "click while pointer confinement is active must keep focus on A"
    );
    assert!(
        a.state.confinement.active && a.state.confinement.releases == 0,
        "pointer confinement on A must remain active (confined={}, unconfines={})",
        a.state.confinement.active,
        a.state.confinement.releases
    );
    assert_eq!(
        a.state.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "confined window A must receive the button event"
    );
    assert!(
        b.state.pointer_buttons.is_empty(),
        "overlapping floating window B must NOT steal clicks while A is confined"
    );
}

fn click_after_unconfine(harness: &TestHarness, a: &mut Session, b: &mut Session, id_b: WindowId) {
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press B after unconfine");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release B after unconfine");
    let snap_unconfined = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after clicking B");
    b.sync("roundtrip B after clicking B");
    a.sync("roundtrip A after clicking B");

    assert_eq!(snap_unconfined.focused_window_id, Some(id_b.0));
    assert!(b.state.windows.get(&2).is_some_and(|w| w.activated));
    assert_eq!(
        b.state.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ]
    );
    assert!(a.state.pointer_buttons.is_empty());
}

#[test]
fn pointer_focus_refresh_preserves_active_pointer_constraint() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.tiling"));
    let mut a = harness.connect();
    let mut b = harness.connect();

    a.bind_pointer("wl_seat bound for A");
    b.bind_pointer("wl_seat bound for B");

    let win_a = a.map(1);
    a.sync("map A");

    let win_b = b.map(2);
    b.sync("map B");

    let locked_pointer = lock_over_floating(&harness, &mut a, &mut b, &win_a);
    // Trigger layout dispatch + animation ticks while A stays focused and locked.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+R").expect("parse Mod+R"))
        .expect("dispatch resize action while locked");
    std::thread::sleep(Duration::from_millis(80));
    a.sync("roundtrip A");
    b.sync("roundtrip B");

    assert!(
        a.state.lock.active && a.state.lock.releases == 0,
        "continuous pointer focus refresh must NOT break an active pointer lock"
    );
    assert_eq!(
        b.state.pointer_entered_surface, None,
        "overlapping window B must NOT receive wl_pointer.enter while A holds an active pointer lock"
    );
    assert_eq!(
        b.state.pointer_enter_count, 0,
        "overlapping window B must receive zero enter events while A is locked"
    );

    locked_pointer.destroy();
    win_b.destroy();
    win_a.destroy();
    b.try_roundtrip();
    a.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn lock_over_floating(
    harness: &TestHarness,
    a: &mut Session,
    b: &mut Session,
    win_a: &ManagedTestWindow,
) -> zwp_locked_pointer_v1::ZwpLockedPointerV1 {
    // Float B so it overlaps tiled A, then focus A and lock the pointer on A.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+V").expect("parse Mod+V"))
        .expect("float B");
    let poses = a.wait_for_poses(&harness.handle, |ps| {
        ps.len() == 2
            && ps.iter().all(|p| (p.visual.scale - 1.0).abs() < 1e-3)
            && ps
                .iter()
                .any(|p| p.id == WindowId(2) && p.desired.z_index > 0)
    });
    let pose_a = poses.iter().find(|p| p.id == WindowId(1)).expect("pose A");
    let pose_b = poses.iter().find(|p| p.id == WindowId(2)).expect("pose B");

    focus_tile(harness, a, win_a, pose_a);
    let locked_pointer = a
        .state
        .pointer_constraints
        .as_ref()
        .expect("pointer constraints global")
        .lock_pointer(
            &win_a.surface,
            a.state.pointer.as_ref().expect("pointer A"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &a.qh,
            (),
        );
    win_a.surface.commit();
    a.wait(|c| c.lock.active);

    // Move pointer_location inside overlapping floating B via cursor_position_hint while locked.
    let hint_x = f64::from(pose_b.visual.rect.x + pose_b.visual.rect.width * 0.5)
        - f64::from(pose_a.visual.rect.x);
    let hint_y = f64::from(pose_b.visual.rect.y + pose_b.visual.rect.height * 0.5)
        - f64::from(pose_a.visual.rect.y);
    locked_pointer.set_cursor_position_hint(hint_x, hint_y);
    win_a.surface.commit();
    a.sync("commit hint");
    b.sync("drain B");
    b.state.pointer_enter_count = 0;
    b.state.pointer_motion_count = 0;
    locked_pointer
}

fn focus_tile(
    harness: &TestHarness,
    a: &mut Session,
    win_a: &ManagedTestWindow,
    pose_a: &HeadlessWindowPose,
) {
    // Pick a point inside A that is outside floating B to enter & lock A.
    let ax = f64::from(pose_a.visual.rect.x + 24.0);
    let ay = f64::from(pose_a.visual.rect.y + 48.0);
    harness
        .handle
        .send_pointer_motion(ax, ay)
        .expect("move pointer into A");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click A press");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("click A release");
    a.wait(|c| {
        c.pointer_entered_surface.as_ref() == Some(&win_a.surface.id())
            && c.windows.get(&1).is_some_and(|w| w.activated)
    });
}
