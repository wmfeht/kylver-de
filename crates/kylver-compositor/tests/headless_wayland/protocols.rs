// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn advertises_core_protocols_and_wlr_layer_shell() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let session = harness.connect();

    for required in [
        "wl_compositor",
        "wl_shm",
        "xdg_wm_base",
        "zxdg_decoration_manager_v1",
        "wl_seat",
        "wl_output",
        "wl_data_device_manager",
        "zwp_relative_pointer_manager_v1",
        "zwp_pointer_constraints_v1",
        "zwlr_layer_shell_v1",
    ] {
        assert!(
            session.state.globals.contains(required),
            "expected Wayland global `{required}` to be advertised; got {:?}",
            session.state.globals
        );
    }

    assert_eq!(
        probe_global_version(harness.handle.socket_path(), "zwlr_layer_shell_v1"),
        Some(5),
        "zwlr_layer_shell_v1 must be advertised at version 5 to unsandboxed clients"
    );
    assert!(
        !session.state.globals.contains("xwayland_shell_v1"),
        "xwayland_shell_v1 must stay hidden from non-XWayland Wayland clients"
    );

    harness.handle.stop().expect("clean headless shutdown");
}

#[derive(Default)]
struct GlobalVersionProbe {
    versions: HashMap<String, u32>,
}

dispatch!(GlobalVersionProbe, wl_registry::WlRegistry, () => on_probe_registry);

fn on_probe_registry(state: &mut GlobalVersionProbe, event: wl_registry::Event) {
    if let wl_registry::Event::Global {
        interface, version, ..
    } = event
    {
        state.versions.insert(interface, version);
    }
}

fn probe_global_version(socket_path: &Path, interface: &str) -> Option<u32> {
    let stream = UnixStream::connect(socket_path).expect("connect global probe client");
    let conn = Connection::from_socket(stream).expect("create probe Wayland connection");
    let mut queue = conn.new_event_queue::<GlobalVersionProbe>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut probe = GlobalVersionProbe::default();
    queue.roundtrip(&mut probe).expect("probe roundtrip");
    probe.versions.get(interface).copied()
}

#[test]
fn chromium_protocols_xdg_popup_unconstraining_reposition_and_fullscreen() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let mut session = harness.connect();

    check_chromium_globals(&session.state);
    let w1 = session.create(1);
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 696)) && w.activated)
    });
    w1.ack_and_attach(&mut session.state);
    session.sync("commit w1");

    exercise_popup(&mut session, &w1, &harness.handle);
    // Fullscreen request must configure full output dimensions (1280x720) with Fullscreen state.
    w1.toplevel.set_fullscreen(None);
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.fullscreen && w.last_size == Some((1280, 720)))
    });
    w1.toplevel.unset_fullscreen();
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| !w.fullscreen && w.last_size == Some((1256, 696)))
    });

    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn check_chromium_globals(client_state: &TestClient) {
    // Verify all Chromium Ozone/Wayland globals are advertised.
    for required in [
        "wp_viewporter",
        "wp_single_pixel_buffer_manager_v1",
        "wp_fractional_scale_manager_v1",
        "xdg_activation_v1",
        "zwp_primary_selection_device_manager_v1",
        "wp_cursor_shape_manager_v1",
        "wl_data_device_manager",
    ] {
        assert!(
            client_state.globals.contains(required),
            "expected Chromium-required Wayland global `{required}`, got: {:?}",
            client_state.globals
        );
    }
}

fn exercise_popup(session: &mut Session, w1: &ManagedTestWindow, handle: &HeadlessHandle) {
    // Create an xdg_popup positioned near the far right/bottom edge so unconstraining must slide
    // or flip it inside the 1280x720 output.
    let compositor = session
        .state
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .clone();
    let wm_base = session.state.wm_base.as_ref().expect("xdg_wm_base").clone();
    let popup_wl = compositor.create_surface(&session.qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_wl, &session.qh, 100);
    let pos = wm_base.create_positioner(&session.qh, ());
    pos.set_size(240, 180);
    pos.set_anchor_rect(1200, 620, 10, 10);
    pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    pos.set_constraint_adjustment(
        xdg_positioner::ConstraintAdjustment::FlipX
            | xdg_positioner::ConstraintAdjustment::FlipY
            | xdg_positioner::ConstraintAdjustment::SlideX
            | xdg_positioner::ConstraintAdjustment::SlideY,
    );
    let popup = popup_xdg.get_popup(Some(&w1.xdg_surface), &pos, &session.qh, 100);
    popup_wl.commit();

    session.wait(|s| s.popups.get(&100).and_then(|p| p.last_geometry).is_some());
    let (px, py, pw, ph) = session.state.popups[&100]
        .last_geometry
        .expect("popup configured geometry");
    assert_eq!((pw, ph), (240, 180));
    // Window sits at (12, 12); popup right edge (12 + px + 240) must not overflow 1280, and
    // bottom edge (12 + py + 180) must not overflow 720.
    assert!(
        12 + px + pw <= 1280,
        "popup x={px} w={pw} overflowed output width"
    );
    assert!(
        12 + py + ph <= 720,
        "popup y={py} h={ph} overflowed output height"
    );

    popup_xdg.ack_configure(session.state.pending_serials[&100]);
    popup_wl.commit();
    session.sync("commit initial popup placement");

    // Reposition request must send `repositioned(token)` + updated `configure`.
    let pos2 = wm_base.create_positioner(&session.qh, ());
    pos2.set_size(200, 140);
    pos2.set_anchor_rect(40, 40, 10, 10);
    pos2.set_anchor(xdg_positioner::Anchor::BottomLeft);
    pos2.set_gravity(xdg_positioner::Gravity::BottomRight);
    popup.reposition(&pos2, 42);
    session.wait(|s| {
        s.popups.get(&100).is_some_and(|p| {
            p.repositioned_tokens.contains(&42) && p.last_geometry == Some((40, 50, 200, 140))
        })
    });

    let before = handle
        .compositor_snapshot()
        .expect("before reposition commit");
    popup_xdg.ack_configure(session.state.pending_serials[&100]);
    popup_wl.commit();
    session.sync("commit repositioned popup");
    let moved = handle
        .compositor_snapshot()
        .expect("after reposition commit");
    assert!(moved.structural_revision > before.structural_revision);

    popup.destroy();
    popup_xdg.destroy();
    popup_wl.destroy();
    pos.destroy();
    pos2.destroy();
}

#[test]
fn headless_wayland_roundtrips_wake_immediately_without_poll_timeout() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

    let w1 = session.create(1);
    session.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w1.ack_and_attach(&mut session.state);
    session.sync("roundtrip after w1 attach");

    // Without `display.backend().poll_fd()` registered in `calloop`, each roundtrip sits unread
    // until the 4 ms `event_loop.dispatch` timeout expires (~80 ms for 20 sequential roundtrips).
    // With `poll_fd` registered, 20 roundtrips typically complete in < 2 ms; 30 ms leaves ample
    // CI headroom while reliably catching any regression back to timer-driven polling.
    const ROUNDTRIPS: usize = 20;
    let start = Instant::now();
    for _ in 0..ROUNDTRIPS {
        session.sync("sequential Wayland roundtrip");
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(30),
        "{ROUNDTRIPS} sequential Wayland roundtrips took {elapsed:?} (expected < 30ms; \
         without Wayland poll_fd registration each roundtrip stalls on the 4ms dispatch timeout)"
    );

    w1.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn negative_and_zero_size_wl_region_does_not_panic_compositor() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut session = harness.connect();

    let win = session.map(1);
    session.sync("initial map roundtrip");

    let compositor = session.state.compositor.clone().expect("wl_compositor");

    // 1. Negative width/height on both `add` and `subtract` (LibreOffice sends (-1, -1)) MUST
    //    NOT panic the compositor in debug builds, and roundtrip MUST succeed cleanly.
    let neg_region = compositor.create_region(&session.qh, ());
    neg_region.add(0, 0, -1, -1);
    neg_region.subtract(0, 0, -5, -5);
    neg_region.add(10, 10, -2, 50);
    neg_region.subtract(10, 10, 50, -3);
    neg_region.add(0, 0, 0, 100);
    neg_region.add(0, 0, 100, 0);
    win.surface.set_input_region(Some(&neg_region));
    win.surface.set_opaque_region(Some(&neg_region));
    win.surface.commit();
    session.sync("roundtrip after negative-size wl_region must succeed");
    neg_region.destroy();

    // 2. Valid positive rectangles mixed with negative/zero rectangles MUST keep working normally.
    let mixed_region = compositor.create_region(&session.qh, ());
    mixed_region.add(0, 0, 400, 300);
    mixed_region.add(0, 0, -1, -1);
    mixed_region.subtract(10, 10, 40, 40);
    mixed_region.subtract(0, 0, -8, -8);
    win.surface.set_input_region(Some(&mixed_region));
    win.surface.set_opaque_region(Some(&mixed_region));
    win.surface.commit();
    session.sync("roundtrip after mixed valid + negative wl_region must succeed");
    mixed_region.destroy();

    // Verify compositor is still alive and responsive to queries.
    let poses = harness.handle.window_poses().expect("compositor alive");
    assert_eq!(poses.len(), 1, "mapped window must remain tracked");

    win.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn oversized_input_region_only_blocks_targeted_clicks() {
    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let handle = &harness.handle;
    let mut session = harness.connect();
    let win = session.map(1);
    session.sync("map");
    handle.advance_animations(1500).expect("settle");
    let id = handle.window_poses().expect("poses")[0].id;
    let compositor = session.state.compositor.as_ref().expect("wl_compositor");
    let region = compositor.create_region(&session.qh, ());
    for x in 0..256 {
        region.add(x, 0, 1, 600);
    }
    for allowed in [true, false] {
        if !allowed {
            region.add(256, 0, 1, 600);
        }
        win.surface.set_input_region(Some(&region));
        win.surface.commit();
        session.sync("commit input region");
        let revision = handle
            .compositor_snapshot()
            .expect("scene")
            .structural_revision;
        let frame = handle.sample_window(id).expect("sample").expect("frame");
        let (captured, pixels) = handle
            .capture_window(id, revision)
            .expect("capture")
            .expect("image");
        assert_eq!(frame, captured);
        assert_eq!(pixels.dimensions(), (4, 4));
        assert_eq!(handle.sample_window(id).expect("sample again"), Some(frame));
        assert_eq!(
            handle
                .click_window_pixel(id, revision, true, frame, [2, 2])
                .expect("rehearse click"),
            Some(allowed)
        );
    }
    region.destroy();
    win.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}
