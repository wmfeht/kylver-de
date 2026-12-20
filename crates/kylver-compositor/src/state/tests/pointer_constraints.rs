// SPDX-License-Identifier: MIT

use super::pointer_focus::wayland::{
    TestClient, TestWindow, ack_configure, dispatch_event, settle,
};
use super::*;
use wayland_client::{
    QueueHandle,
    protocol::{wl_compositor, wl_pointer, wl_region, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::{
    wp::pointer_constraints::zv1::client::{zwp_locked_pointer_v1, zwp_pointer_constraints_v1},
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};
#[derive(Default)]
struct LockTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    pointer: Option<wl_pointer::WlPointer>,
    locked: bool,
    unlocks: usize,
}

dispatch_event!(
    LockTestClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| client.bind_global(proxy, event, qh)
);
dispatch_event!(
    LockTestClient,
    xdg_surface::XdgSurface,
    |_, surface, event, _| ack_configure(surface, event)
);
dispatch_event!(
    LockTestClient,
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    |client, _, event, _| client.lock_event(event)
);
wayland_client::delegate_noop!(LockTestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(LockTestClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(LockTestClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(LockTestClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(LockTestClient: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(LockTestClient: ignore wl_pointer::WlPointer);
wayland_client::delegate_noop!(
    LockTestClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1
);
wayland_client::delegate_noop!(LockTestClient: ignore wl_region::WlRegion);

impl LockTestClient {
    fn bind_global(
        &mut self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                }
                "wl_seat" => {
                    self.seat = Some(reg.bind(name, version.min(7), qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    self.constraints = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }

    fn lock_event(&mut self, ev: zwp_locked_pointer_v1::Event) {
        match ev {
            zwp_locked_pointer_v1::Event::Locked => self.locked = true,
            zwp_locked_pointer_v1::Event::Unlocked => {
                self.locked = false;
                self.unlocks += 1;
            }
            _ => {}
        }
    }
}

struct LockTest {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<LockTestClient>,
    window: TestWindow,
}

impl LockTest {
    fn map(
        mut display: Display<KylverState>,
        mut state: KylverState,
        mut client: TestClient<LockTestClient>,
    ) -> Self {
        client.pump(&mut display, &mut state, 8);
        let qh = client.handle();
        let cli = &mut client.data;
        cli.pointer = Some(cli.seat.as_ref().expect("wl_seat").get_pointer(&qh, ()));
        let window = TestWindow::new(
            cli.compositor.as_ref().expect("compositor"),
            cli.wm_base.as_ref().expect("wm"),
            &qh,
        );
        for _ in 0..2 {
            window.surface.commit();
            client.pump(&mut display, &mut state, 8);
        }
        Self {
            display,
            state,
            client,
            window,
        }
    }

    fn pump(&mut self) {
        self.client.pump(&mut self.display, &mut self.state, 8);
    }

    fn lock(
        &mut self,
        region: Option<&wl_region::WlRegion>,
    ) -> zwp_locked_pointer_v1::ZwpLockedPointerV1 {
        let cli = &self.client.data;
        let qh = self.client.handle();
        let locked_ptr = cli
            .constraints
            .as_ref()
            .expect("pointer constraints")
            .lock_pointer(
                &self.window.surface,
                cli.pointer.as_ref().expect("wl_pointer"),
                region,
                zwp_pointer_constraints_v1::Lifetime::Persistent,
                &qh,
                (),
            );
        self.pump();
        locked_ptr
    }

    fn physical_region(&self) -> wl_region::WlRegion {
        // X11 physical region (1800, 900, 600, 450) == logical (1200..1600, 600..900) at 1.5x.
        let region_outside = self
            .client
            .data
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_region(&self.client.handle(), ());
        region_outside.add(1800, 900, 600, 450);
        region_outside
    }

    fn scaled_xwayland() -> Self {
        // 4K output at 1.5x scale (logical 2560x1440, physical 3840x2160) under default Native mode.
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-xwayland-pointer-constraint-test".to_owned(),
            Size::new(2560, 1440),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        let out_id = state.outputs.primary_output().expect("primary output").id;
        state
            .reconfigure_output(
                out_id,
                OutputSummary {
                    name: "DP-1".to_owned(),
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 60_000,
                    scale_120: 180,
                    x: 0,
                    y: 0,
                    enabled: true,
                    ..OutputSummary::default()
                },
            )
            .expect("configure 4K @ 1.5x");
        let client = TestClient::new(&display, LockTestClient::default());
        state.xwayland_client = Some(client.server.clone());
        state.sync_xwayland_scale();
        let mut test = Self::map(display, state, client);
        let win_id = *test
            .state
            .core
            .window_order()
            .first()
            .expect("window mapped");
        test.state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        settle(&mut test.state);
        test
    }

    fn check_scaled_hint(
        &mut self,
        lock: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        physical: (f64, f64),
        logical: (f64, f64),
    ) {
        lock.set_cursor_position_hint(physical.0, physical.1);
        self.window.surface.commit();
        self.pump();
        let actual = self.state.pointer_location;
        assert!(
            (actual.x - logical.0).abs() < 1e-3 && (actual.y - logical.1).abs() < 1e-3,
            "X11 hint {physical:?} at 1.5x should land at {logical:?}, got {actual:?}"
        );
    }
}

fn check_locked_ssd(
    state: &KylverState,
    win_a: WindowId,
    titlebar_x: f64,
    titlebar_y: f64,
) -> crate::ssd_input::SsdHoverState {
    // SSD hit-testing, routing, and hover fast-path updates must all yield None / Miss while
    // pointer lock is active (both over B's titlebar and inside A's client area).
    let mut ssd_hover = crate::ssd_input::SsdHoverState::new();
    assert_eq!(
        crate::ssd_input::hit_test_windows_ssd(state, titlebar_x as f32, titlebar_y as f32),
        None,
        "SSD hit-test must return None while a pointer lock is active"
    );
    assert_eq!(
        crate::ssd_input::route_ssd_button_press(state, titlebar_x as f32, titlebar_y as f32, true),
        crate::ssd_input::SsdPointerOutcome::Miss,
        "SSD button routing must NOT steal clicks while a pointer lock is active"
    );
    // Pre-seed hover state on A's client area so `update_from_pointer` enters the fast path;
    // while locked, it must clear back to `(None, None)` instead of returning `ClientArea`.
    ssd_hover.update(Some((win_a, kylver_ssd::SsdHitZone::ClientArea)));
    assert!(
        ssd_hover.update_from_pointer(state, 50.0, 50.0),
        "SsdHoverState::update_from_pointer must clear pre-existing client-area hover while locked"
    );
    assert_eq!(
        ssd_hover.hovered(),
        (None, None),
        "SsdHoverState must remain cleared on fast-path coordinates while pointer lock is active"
    );
    assert!(
        !ssd_hover.update_from_pointer(state, titlebar_x as f32, titlebar_y as f32),
        "SsdHoverState must stay cleared over B's titlebar while locked"
    );
    assert_eq!(ssd_hover.hovered(), (None, None));
    ssd_hover
}

fn overlapping_windows() -> (LockTest, WindowId, WindowId) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        "kylver-pointer-lock-ssd-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let client = TestClient::new(&display, LockTestClient::default());
    let mut test = LockTest::map(display, state, client);
    let win_a = *test
        .state
        .core
        .window_order()
        .first()
        .expect("window A mapped");
    // Add floating window B overlapping A with a standard floating SSD titlebar.
    let win_b = test.state.core.allocate_window_id();
    test.state.dispatch(Action::WindowAdded { id: win_b });
    test.state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: kylver_core::Rect::new(400.0, 150.0, 400.0, 300.0),
    });
    test.state.dispatch(Action::FocusWindow { id: win_a });
    settle(&mut test.state);
    (test, win_a, win_b)
}

#[test]
fn active_pointer_lock_blocks_ssd_stealing_refresh_focus_and_clamps_out_of_bounds_hint() {
    let (mut test, win_a, win_b) = overlapping_windows();
    // Move pointer into uncovered A and lock pointer on A.
    test.state.apply_pointer_motion((50.0, 50.0).into(), 10);
    let locked_ptr = test.lock(None);
    assert!(test.client.data.locked && test.state.is_pointer_locked());

    // Hint directly onto floating B's SSD titlebar region (y = 150 + 14 = 164).
    let a_bounds = test.state.visual_pose(win_a).expect("pose A").rect;
    let titlebar_x = 600.0_f64;
    let titlebar_y = 164.0_f64;
    locked_ptr.set_cursor_position_hint(
        titlebar_x - f64::from(a_bounds.x),
        titlebar_y - f64::from(a_bounds.y),
    );
    test.window.surface.commit();
    test.pump();
    let mut ssd_hover = check_locked_ssd(&test.state, win_a, titlebar_x, titlebar_y);
    // Unrelated `refresh_pointer_focus` must NOT break the lock or change focus to B.
    test.state.refresh_pointer_focus(20);
    test.pump();
    assert!(
        test.state.is_pointer_locked() && test.client.data.locked,
        "refresh_pointer_focus must preserve active pointer lock"
    );

    assert_eq!(test.client.data.unlocks, 0);
    // Out-of-bounds cursor_position_hint must be clamped within A's surface bounds.
    locked_ptr.set_cursor_position_hint(99_999.0, -500.0);
    test.window.surface.commit();
    test.pump();
    assert!(
        test.state.pointer_location.x <= f64::from(a_bounds.x + a_bounds.width)
            && test.state.pointer_location.y >= f64::from(a_bounds.y),
        "out-of-bounds cursor_position_hint must clamp to locking surface bounds: {:?} vs {:?}",
        test.state.pointer_location,
        a_bounds
    );

    // After destroying the lock, SSD hit-testing and hover on B's titlebar work normally again.
    locked_ptr.destroy();
    test.pump();
    assert!(!test.state.has_active_pointer_constraint());
    assert!(
        ssd_hover.update_from_pointer(&test.state, titlebar_x as f32, titlebar_y as f32),
        "SsdHoverState must resume tracking B's titlebar once unlocked"
    );
    assert_eq!(ssd_hover.window_id(), Some(win_b));
    assert!(
        matches!(
            crate::ssd_input::route_ssd_button_press(
                &test.state,
                titlebar_x as f32,
                titlebar_y as f32,
                true
            ),
            crate::ssd_input::SsdPointerOutcome::HandledAction { window_id, .. }
                if window_id == win_b
        ),
        "SSD titlebar click on floating B must work normally once pointer lock is released"
    );
}

#[test]
fn xwayland_native_pointer_constraint_region_and_cursor_position_hint_scale_by_output() {
    let mut test = LockTest::scaled_xwayland();
    let region_outside = test.physical_region();
    // 1. Pointer at logical (500, 500) -> X11 (750, 750) is OUTSIDE region -> must not lock.
    test.state.apply_pointer_motion((500.0, 500.0).into(), 10);
    let lock_first = test.lock(Some(&region_outside));
    assert!(
        !test.client.data.locked && !test.state.is_pointer_locked(),
        "pointer outside X11 physical constraint region must not activate lock"
    );

    // Moving into logical (1300, 700) -> X11 (1950, 1050) activates via try_activate.
    test.state.apply_pointer_motion((1300.0, 700.0).into(), 20);
    test.pump();
    assert!(
        test.client.data.locked && test.state.is_pointer_locked(),
        "moving into logical (1300, 700) -> X11 (1950, 1050) must activate lock"
    );

    // 2. Destroy and re-create constraint while pointer is ALREADY at logical (1300, 700):
    //    PointerConstraintsHandler::new_constraint must scale local coords by 1.5x and
    //    activate immediately without requiring another motion event.
    lock_first.destroy();
    test.pump();
    test.client.data.locked = false;
    let region_inside = test.physical_region();
    let lock_second = test.lock(Some(&region_inside));
    assert!(
        test.client.data.locked && test.state.is_pointer_locked(),
        "new_constraint must scale pointer location into X11 physical space and activate immediately"
    );

    // 3. cursor_position_hint in X11 physical coords (1920, 1080) must divide by 1.5x to land
    //    at exact logical center (1280, 720) rather than overshooting to (1920, 1080).
    test.check_scaled_hint(&lock_second, (1920.0, 1080.0), (1280.0, 720.0));
    test.check_scaled_hint(&lock_second, (3000.0, 1500.0), (2000.0, 1000.0));
}
