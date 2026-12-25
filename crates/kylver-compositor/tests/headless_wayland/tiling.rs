// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn tiles_two_real_xdg_toplevels_and_negotiates_ssd() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

    // Window 1 opens -> full usable area (976x576), Activated, ServerSide decoration.
    let w1 = session.create(1);
    session.wait(|s| {
        s.windows.get(&1).is_some_and(|w| {
            w.last_size == Some((976, 576))
                && w.activated
                && w.decoration_mode == Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
        })
    });
    w1.ack_and_attach(&mut session.state);
    session.sync("roundtrip after w1 attach");

    // Window 2 opens -> Luau `kylver.master` split at default 0.55 ratio (531 + 435);
    // w2 focused, w1 deactivated.
    let w2 = session.create(2);
    session.wait(|s| {
        let ok1 = s
            .windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((531, 576)) && !w.activated);
        let ok2 = s
            .windows
            .get(&2)
            .is_some_and(|w| w.last_size == Some((435, 576)) && w.activated);
        ok1 && ok2
    });
    w1.ack_and_attach(&mut session.state);
    w2.ack_and_attach(&mut session.state);
    session.sync("roundtrip after w2 attach");

    // Window 2 closes -> Window 1 re-expands to 976x576 and regains Activated focus.
    w2.destroy();
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((976, 576)) && w.activated)
    });

    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn luau_keybinds_resize_and_close_real_wayland_clients() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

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

    // Mod+Equal via bundled `workflows/keybinds/keybinds.luau` -> ResizeFocused(+64, 0) ->
    // re-runs `layouts/master/layout.luau` -> sends updated configure (+64 on master, -64 on stack).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Equal").expect("parse Mod+Equal"))
        .expect("send Mod+Equal");
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((595, 576)))
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size == Some((371, 576)))
    });

    // Mod+W via bundled `workflows/keybinds/keybinds.luau` -> CloseFocused ->
    // sends real `xdg_toplevel::Close` to focused Window 2.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+W").expect("parse Mod+W"))
        .expect("send Mod+W");
    session.wait(|s| s.windows.get(&2).is_some_and(|w| w.closed));

    w2.destroy();
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layout_focus_policy_hover_for_tiling_and_click_for_floating() {
    check_tiled_hover();
    check_floating_click();
}

fn check_tiled_hover() {
    // 1. Tiling layout (`kylver.master`, focus_policy = "hover"): mouseover focuses without click.
    let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.master"));
    let mut session = harness.connect();

    let w1 = session.map(1);
    session.sync("roundtrip w1");

    let w2 = session.map(2);
    session.sync("roundtrip w2");
    session.wait(|s| s.windows.get(&2).is_some_and(|w| w.activated));
    // Wait briefly for the tiling split spring animation to settle so w1 occupies the left
    // half and w2 occupies the right half cleanly before probing hover coordinates.
    std::thread::sleep(Duration::from_millis(250));
    session.sync("roundtrip tiling settle");

    // Move pointer over Window 1 (left master pane) without clicking -> Window 1 activates.
    harness
        .handle
        .send_pointer_motion(200.0, 300.0)
        .expect("hover w1");
    session.wait(|s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
            && s.windows.get(&2).is_some_and(|w| !w.activated)
    });

    // Move pointer over Window 2 (right stack pane) without clicking -> Window 2 activates.
    harness
        .handle
        .send_pointer_motion(800.0, 300.0)
        .expect("hover w2");
    session.wait(|s| {
        s.windows.get(&2).is_some_and(|w| w.activated)
            && s.windows.get(&1).is_some_and(|w| !w.activated)
    });

    w2.destroy();
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean tiling shutdown");
}

fn check_floating_click() {
    // 2. Floating layout (`kylver.floating`, focus_policy = "click"): mouseover does NOT steal
    //    focus; clicking activates the window.
    let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.floating"));
    let mut session = harness.connect();

    let w1 = session.map(1);
    session.sync("roundtrip float w1");

    let w2 = session.map(2);
    session.sync("roundtrip w2");
    session.wait(|s| s.windows.get(&2).is_some_and(|w| w.activated));

    // Wait briefly for the floating window spring animation to settle and resolve an exposed
    // coordinate inside w1's visual rect (since floating windows now re-frame to their
    // committed buffer size per issue #138).
    std::thread::sleep(Duration::from_millis(250));
    session.sync("roundtrip settle");
    let poses = harness.handle.window_poses().expect("query floating poses");
    let w1_rect = poses
        .iter()
        .min_by_key(|p| p.id.0)
        .expect("w1 pose")
        .visual
        .rect;
    let w1_x = f64::from(w1_rect.x + (w1_rect.width * 0.5).min(8.0));
    let w1_y = f64::from(w1_rect.y + (w1_rect.height * 0.5).min(8.0));
    harness
        .handle
        .send_pointer_motion(w1_x, w1_y)
        .expect("hover float w1");
    std::thread::sleep(Duration::from_millis(80));
    session.sync("roundtrip after hover");
    assert!(
        session.state.windows[&2].activated && !session.state.windows[&1].activated,
        "floating layout must NOT focus on hover"
    );

    // Clicking exposed w1 MUST activate w1.
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click float w1");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release float w1");
    session.wait(|s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
            && s.windows.get(&2).is_some_and(|w| !w.activated)
    });

    w2.destroy();
    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean floating shutdown");
}

#[test]
fn headless_clock_only_advances_springs_on_explicit_steps() {
    fn step_opening(steps: &[u64]) -> HeadlessWindowPose {
        let harness = TestHarness::start_virtual(Size::new(1000, 600));
        let handle = &harness.handle;
        let mut session = harness.connect();
        let window = session.map(1);
        session.sync("attach");
        let read = || handle.window_poses().expect("read poses").remove(0);
        let initial = read();
        let frame = handle
            .sample_window(initial.id)
            .expect("sample")
            .expect("mapped");
        assert_eq!(handle.advance_animations(15001).expect("step"), None);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(handle.advance_animations(0).expect("step"), Some(0));
        assert_eq!(initial, read());
        let mut elapsed = 0;
        for &ms in steps {
            elapsed += ms;
            assert_eq!(handle.advance_animations(ms).expect("step"), Some(elapsed));
        }
        let stepped = read();
        assert_ne!(stepped.visual, initial.visual);
        assert_eq!(
            handle.sample_window(initial.id).expect("sample"),
            Some(frame)
        );
        window.surface.damage(0, 0, 1, 1);
        window.surface.commit();
        session.sync("redraw");
        assert!(handle.sample_window(initial.id).expect("sample") > Some(frame));
        window.destroy();
        session.sync("unmap");
        assert_eq!(handle.sample_window(initial.id).expect("sample"), None);
        stepped
    }
    assert_eq!(step_opening(&[49]), step_opening(&[16, 16, 16, 1]));
}

#[test]
fn headless_clock_cannot_step_realtime_host() {
    let harness = TestHarness::start(Size::new(1000, 600));
    assert_eq!(harness.handle.advance_animations(16).expect("step"), None);
}

#[test]
fn headless_clock_distinguishes_first_buffer_from_unmapped_windows() {
    use kylver_compositor::backend::headless::WindowSample;

    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let handle = &harness.handle;
    let mut session = harness.connect();
    let window = session.create(1);
    session.wait(|s| s.windows[&1].last_size.is_some());
    let id = handle.window_poses().expect("poses")[0].id;
    let sample = || handle.poll_window_frame(id).expect("sample");
    assert_eq!(sample(), Some(WindowSample::Pending));
    assert_eq!(handle.sample_window(id).expect("frame"), None);

    window.ack_and_attach(&mut session.state);
    session.sync("first frame");
    let frame = handle.sample_window(id).expect("frame").expect("mapped");
    assert_eq!(sample(), Some(WindowSample::Frame(frame)));

    window.surface.attach(None, 0, 0);
    window.surface.commit();
    session.sync("unmap");
    assert_eq!(sample(), None);
    window.destroy();
    session.sync("destroy");
    assert_eq!(sample(), None);
}
