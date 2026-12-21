// SPDX-License-Identifier: MIT

mod pose_transform;
pub(super) mod wayland;

use super::*;
use wayland::{TestClient, TestWindow, ack_configure, dispatch_event, pong};
use wayland_client::{
    Proxy, QueueHandle,
    protocol::{wl_compositor, wl_pointer, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct FocusClient {
    compositor_version: u32,
    wm_version: u32,
    bind_seat: bool,
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    entered_surface: Option<wayland_client::backend::ObjectId>,
    enters: usize,
    leaves: usize,
    motions: usize,
    last_local: Option<(f64, f64)>,
}

dispatch_event!(
    FocusClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| client.bind_global(proxy, event, qh)
);
dispatch_event!(
    FocusClient,
    xdg_surface::XdgSurface,
    |_, surface, event, _| ack_configure(surface, event)
);
dispatch_event!(FocusClient, wl_pointer::WlPointer, |client, _, event, _| {
    client.pointer_event(event)
});
wayland_client::delegate_noop!(FocusClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(FocusClient: ignore wl_surface::WlSurface);
dispatch_event!(FocusClient, xdg_wm_base::XdgWmBase, |_, wm, event, _| pong(
    wm, event
));
wayland_client::delegate_noop!(FocusClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(FocusClient: ignore wl_seat::WlSeat);

impl FocusClient {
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
                    self.compositor =
                        Some(reg.bind(name, version.min(self.compositor_version), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(reg.bind(name, version.min(self.wm_version), qh, ()));
                }
                "wl_seat" if self.bind_seat => {
                    self.seat = Some(reg.bind(name, version.min(7), qh, ()));
                }
                _ => {}
            }
        }
    }

    fn pointer_event(&mut self, ev: wl_pointer::Event) {
        match ev {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                self.entered_surface = Some(surface.id());
                self.enters += 1;
                self.last_local = Some((surface_x, surface_y));
            }
            wl_pointer::Event::Leave { .. } => {
                self.entered_surface = None;
                self.leaves += 1;
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                self.motions += 1;
                self.last_local = Some((surface_x, surface_y));
            }
            _ => {}
        }
    }
}

struct FocusTest {
    display: Display<KylverState>,
    state: KylverState,
    client: TestClient<FocusClient>,
    rounds: usize,
}

impl FocusTest {
    fn new(
        display: Display<KylverState>,
        state: KylverState,
        data: FocusClient,
        rounds: usize,
    ) -> Self {
        let client = TestClient::new(&display, data);
        let mut test = Self {
            display,
            state,
            client,
            rounds,
        };
        test.pump();
        test
    }

    fn reduced_motion(name: &str, compositor_version: u32) -> Self {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let theme_path = tmp.path().join("theme.toml");
        std::fs::write(&theme_path, "[motion]\nanimations_enabled = false\n")
            .expect("write reduced-motion theme.toml");
        let theme_store = ThemeStore::load_from_paths(None, Some(theme_path));

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let state = KylverState::new_with_theme_store(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            theme_store,
        )
        .expect("init KylverState");

        let data = FocusClient {
            compositor_version,
            wm_version: 5,
            bind_seat: true,
            ..Default::default()
        };
        let mut test = Self::new(display, state, data, 8);
        let seat = test.client.data.seat.as_ref().expect("wl_seat");
        test.client.data.pointer = Some(seat.get_pointer(&test.client.handle(), ()));
        test
    }

    fn pump(&mut self) {
        self.client
            .pump(&mut self.display, &mut self.state, self.rounds);
    }

    fn map_window(&mut self) -> TestWindow {
        let data = &self.client.data;
        let window = TestWindow::new(
            data.compositor.as_ref().expect("wl_compositor"),
            data.wm_base.as_ref().expect("xdg_wm_base"),
            &self.client.handle(),
        );
        window.surface.commit();
        self.pump();
        window
    }
}

fn advance(state: &mut KylverState, frames: usize) {
    for _ in 0..frames {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
}

fn center(rect: Rect) -> Point<f64, Logical> {
    (
        f64::from(rect.x + rect.width * 0.5),
        f64::from(rect.y + rect.height * 0.5),
    )
        .into()
}

#[test]
fn pointer_motion_hover_focus_respects_policy_hover_focusable_and_workspace_slide() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-hover-focus-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");

    let data = FocusClient {
        compositor_version: 6,
        wm_version: 6,
        ..Default::default()
    };
    let mut test = FocusTest::new(display, state, data, 4);
    let _first = test.map_window();
    let _second = test.map_window();
    let state = &mut test.state;
    let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
    ids.sort();
    assert_eq!(ids.len(), 2);
    let (w1, w2) = (ids[0], ids[1]);

    check_hover_motion(state, w1, w2);
    check_floating_focus(state, w1, w2);
    check_peeking_column(state, w1, w2);
    check_slide_hit_testing(&mut test, w1, w2);
}

fn check_hover_motion(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    advance(state, 100);
    assert_eq!(state.core.focused_window(), Some(w2));
    assert_eq!(state.active_focus_policy(), FocusPolicy::Hover);

    let r1 = state.visual_pose(w1).expect("w1 pose").rect;
    let r2 = state.visual_pose(w2).expect("w2 pose").rect;
    let p1 = center(r1);
    let p2 = center(r2);
    // 1. Absolute pointer motion into w1 hover-focuses w1.
    state.apply_pointer_motion(p1, 10);
    assert_eq!(state.core.focused_window(), Some(w1));

    // 2. Relative pointer motion into w2 hover-focuses w2.
    let delta = p2 - state.pointer_location;
    assert!(state.apply_relative_pointer_motion(delta, delta, 20, 20_000));
    assert_eq!(state.core.focused_window(), Some(w2));
}

fn check_floating_focus(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    // 3. `kylver.floating` emits `hover_focusable = false` for both regular and pinned
    //    floating windows and lets a focused regular window rise above a pinned floating one.
    let _ = state.set_layout("floating").expect("switch to floating");
    assert_eq!(state.active_focus_policy(), FocusPolicy::Click);
    state.dispatch(Action::ToggleFloating { id: w2 });
    advance(state, 100);
    for id in [w1, w2] {
        assert!(
            !state
                .core
                .window(id)
                .expect("floating window")
                .desired_pose
                .hover_focusable,
            "floating layout must disable hover focus for {id:?}"
        );
    }
    let f_r1 = state.visual_pose(w1).expect("w1 floating pose").rect;
    state.apply_pointer_motion(center(f_r1), 30);
    assert_eq!(
        state.core.focused_window(),
        Some(w2),
        "floating layout must not hover-focus another window"
    );
    // Focusing regular w1 raises it above pinned floating w2, and hovering w2 must not steal
    // focus back.
    state.dispatch(Action::FocusWindow { id: w1 });
    advance(state, 100);
    assert!(
        state.core.window(w1).expect("w1").desired_pose.z_index
            > state.core.window(w2).expect("w2").desired_pose.z_index,
        "pinned floating w2 must not override z-index in floating mode"
    );
    let f_r2 = state.visual_pose(w2).expect("w2 floating pose").rect;
    state.apply_pointer_motion(center(f_r2), 35);
    assert_eq!(
        state.core.focused_window(),
        Some(w1),
        "hovering a pinned floating window in floating mode must not steal focus"
    );
    // Restore w2 to non-floating before proceeding to scroll test below.
    state.dispatch(Action::ToggleFloating { id: w2 });
}

fn check_peeking_column(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    // 4. `hover_focusable = false` on a peeking edge column in `kylver.scroll` must block
    //    hover focus even though `surface_under_pointer_with_window` hits the surface.
    let _ = state.set_layout("scroll").expect("switch to scroll");
    assert_eq!(state.active_focus_policy(), FocusPolicy::Hover);
    state.dispatch(Action::FocusWindow { id: w2 });
    state.dispatch(Action::LayoutCommand {
        command: "switch_preset_column_width".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    advance(state, 120);
    let w1_scroll = state.core.window(w1).expect("w1 scroll");
    assert!(
        !w1_scroll.desired_pose.hover_focusable,
        "widened column 2 must leave peeking column 1 with hover_focusable = false"
    );
    let w1_vis = state.visual_pose(w1).expect("w1 scroll vis").rect;
    let peek_x = f64::from(((w1_vis.x + w1_vis.width) * 0.5).clamp(8.0, 40.0));
    let peek_y = f64::from(w1_vis.y + w1_vis.height * 0.5);
    state.apply_pointer_motion((peek_x, peek_y).into(), 40);
    assert_eq!(
        state
            .surface_under_pointer_with_window()
            .and_then(|(_, _, id)| id),
        Some(w1),
        "pointer must hit peeking w1 surface"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w2),
        "hover_focusable = false must prevent hover-focusing peeking column w1"
    );
}

fn check_slide_hit_testing(test: &mut FocusTest, w1: WindowId, w2: WindowId) {
    // 5. Mid-workspace-slide hit-testing must never phantom-hit an incoming WS 2 window over
    //    the outgoing WS 1 region.
    let _ = test
        .state
        .set_layout("master")
        .expect("switch back to master");
    test.state.dispatch(Action::SwitchWorkspace(2));
    let _incoming = test.map_window();
    let state = &mut test.state;
    let w3 = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != w1 && id != w2)
        .expect("w3 on WS 2");
    advance(state, 100);
    state.dispatch(Action::SwitchWorkspace(1));
    advance(state, 100);

    // Start slide WS 1 -> WS 2 and step briefly so incoming w3 is still near the bottom.
    state.dispatch(Action::SwitchWorkspace(2));
    assert!(state.reconciler.is_workspace_sliding());
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.02, true);
    let w3_desired = state.core.window(w3).expect("w3").desired_pose.rect;
    let w3_visual = state.visual_pose(w3).expect("w3 visual").rect;
    assert!(w3_visual.y > w3_desired.y + 100.0);

    let probe_x = f64::from(w3_desired.x + w3_desired.width * 0.5);
    let outgoing_y = f64::from(w3_desired.y + 20.0);
    state.apply_pointer_motion((probe_x, outgoing_y).into(), 50);
    assert_eq!(
        state
            .surface_under_pointer_with_window()
            .and_then(|(_, _, id)| id),
        None,
        "surface_under_pointer_with_window must not phantom-hit incoming w3 over outgoing WS 1 region mid-slide"
    );

    let incoming_y = f64::from((w3_visual.y + 20.0).min(700.0));
    state.apply_pointer_motion((probe_x, incoming_y).into(), 60);
    assert_eq!(
        state
            .surface_under_pointer_with_window()
            .and_then(|(_, _, id)| id),
        Some(w3),
        "pointer inside incoming w3 live visual bounds must hit w3"
    );
}

#[test]
fn continuous_pointer_focus_sync_resets_cursor_respects_guards_and_avoids_hover_steal() {
    let mut test = FocusTest::reduced_motion("kylver-pointer-sync-unit-test", 6);
    let a = test.map_window();
    let win_a = *test
        .state
        .core
        .window_order()
        .first()
        .expect("win_a registered");
    let a_rect = test
        .state
        .core
        .window(win_a)
        .expect("win_a")
        .desired_pose
        .rect;
    let cx = f64::from(a_rect.x + a_rect.width * 0.5);
    let cy = f64::from(a_rect.y + a_rect.height * 0.5);

    test.state.apply_pointer_motion((cx, cy).into(), 1);
    test.pump();
    assert_eq!(test.client.data.entered_surface, Some(a.surface.id()));
    check_idle_and_cursor_reset(&mut test, &a);
    check_local_motion(&mut test, win_a, cx, cy);
    check_drag_guard(&mut test, &a);
    check_keyboard_focus(&mut test, win_a, cx, cy);
}

fn check_idle_and_cursor_reset(test: &mut FocusTest, a: &TestWindow) {
    // 1. Repeated idle sync_pointer_focus_if_changed emits ZERO redundant wl_pointer.motion.
    let motions_before_idle = test.client.data.motions;
    test.state.sync_pointer_focus_if_changed(2);
    test.state.sync_pointer_focus_if_changed(3);
    let _ = test.state.tick_animations();
    test.pump();
    assert_eq!(
        test.client.data.motions, motions_before_idle,
        "unchanged surface and surface-local coords must not emit redundant wl_pointer.motion"
    );

    // 2. Switching to empty workspace 2 leaves surf_a AND resets custom CursorImageStatus.
    test.state.cursor_status = CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Text);
    test.state.dispatch(Action::SwitchWorkspace(2));
    test.pump();
    assert_eq!(test.state.pointer.current_focus(), None);
    assert_eq!(test.client.data.entered_surface, None);
    assert_eq!(
        test.state.cursor_status,
        CursorImageStatus::default_named(),
        "leaving a client surface on workspace switch must reset CursorImageStatus to default"
    );

    // 3. Switching back to workspace 1 re-enters surf_a without motion; opening overview leaves
    //    surf_a and resets a Hidden cursor back to default; closing overview re-enters surf_a.
    test.state.dispatch(Action::SwitchWorkspace(1));
    test.pump();
    assert_eq!(test.client.data.entered_surface, Some(a.surface.id()));

    test.state.cursor_status = CursorImageStatus::Hidden;
    test.state.dispatch(Action::OpenOverview);
    test.pump();
    assert_eq!(test.state.pointer.current_focus(), None);
    assert_eq!(test.client.data.entered_surface, None);
    assert_eq!(
        test.state.cursor_status,
        CursorImageStatus::default_named(),
        "opening overview must clear client pointer focus and reset hidden cursor"
    );

    test.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    test.pump();
    assert_eq!(test.client.data.entered_surface, Some(a.surface.id()));
}

fn check_local_motion(test: &mut FocusTest, win_a: WindowId, cx: f64, cy: f64) {
    // 4. Moving a floating window under a still cursor updates surface-local coordinates.
    test.state.dispatch(Action::ToggleFloating { id: win_a });
    test.state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(cx as f32 - 200.0, cy as f32 - 150.0, 400.0, 300.0),
    });
    test.pump();
    let local_before_move = test
        .client
        .data
        .last_local
        .expect("local coords before move");
    let motions_before_move = test.client.data.motions;
    test.state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(cx as f32 - 100.0, cy as f32 - 150.0, 400.0, 300.0),
    });
    test.pump();
    assert!(
        test.client.data.motions > motions_before_move,
        "moving a window under a still cursor must emit wl_pointer.motion"
    );
    let local_after_move = test
        .client
        .data
        .last_local
        .expect("local coords after move");
    assert!(
        (local_after_move.0 - local_before_move.0).abs() > 50.0,
        "surface-local x must shift when window moves under still cursor: {local_before_move:?} -> {local_after_move:?}"
    );
}

fn check_drag_guard(test: &mut FocusTest, a: &TestWindow) {
    // 5. Guards: dnd_active and compositor active_grab suppress sync_pointer_focus_if_changed.
    test.state.dnd_active = true;
    let motions_before_guard = test.client.data.motions;
    test.state.dispatch(Action::SwitchWorkspace(2));
    test.pump();
    assert_eq!(
        test.client.data.entered_surface,
        Some(a.surface.id()),
        "sync_pointer_focus_if_changed must no-op while dnd_active is true"
    );
    assert_eq!(test.client.data.motions, motions_before_guard);
    test.state.dnd_active = false;
    test.state.sync_pointer_focus_if_changed(10);
    test.pump();
    assert_eq!(test.client.data.entered_surface, None);
}

fn check_keyboard_focus(test: &mut FocusTest, win_a: WindowId, cx: f64, cy: f64) {
    // Restore workspace 1 and verify no focus-follows-mouse stealing when a new window
    // moves under a still cursor while another window owns keyboard focus.
    test.state.dispatch(Action::SwitchWorkspace(1));
    let _b = test.map_window();
    let win_b = *test
        .state
        .core
        .window_order()
        .iter()
        .find(|&&id| id != win_a)
        .expect("win_b registered");
    assert_eq!(test.state.core.focused_window(), Some(win_b));
    // Move win_a directly under the still cursor while win_b remains keyboard-focused.
    test.state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(cx as f32 - 100.0, cy as f32 - 100.0, 200.0, 200.0),
    });
    test.pump();
    assert_eq!(
        test.state.core.focused_window(),
        Some(win_b),
        "sync_pointer_focus_if_changed must NOT steal keyboard focus via focus-follows-mouse"
    );
}

fn map_drag_targets(test: &mut FocusTest) -> (TestWindow, TestWindow) {
    let a = test.map_window();
    let b = test.map_window();
    let order = test.state.core.window_order().to_vec();
    assert_eq!(order.len(), 2);
    let (win_a, win_b) = (order[0], order[1]);
    // Place A and B as non-overlapping floating rects with empty desktop space at (1100, 600).
    test.state.dispatch(Action::ToggleFloating { id: win_a });
    test.state.dispatch(Action::SetFloatingRect {
        id: win_a,
        rect: Rect::new(50.0, 50.0, 300.0, 300.0),
    });
    test.state.dispatch(Action::ToggleFloating { id: win_b });
    test.state.dispatch(Action::SetFloatingRect {
        id: win_b,
        rect: Rect::new(450.0, 50.0, 300.0, 300.0),
    });
    test.pump();
    (a, b)
}

#[test]
fn button_release_syncs_pointer_focus_only_when_last_button_releases() {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    let mut test = FocusTest::reduced_motion("kylver-btn-release-focus-test", 5);
    let (a, b) = map_drag_targets(&mut test);
    // Move onto A, press Left + Right, drag onto B.
    test.state.apply_pointer_motion((150.0, 150.0).into(), 10);
    test.pump();
    assert_eq!(test.client.data.entered_surface, Some(a.surface.id()));

    test.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 20);
    test.state
        .apply_pointer_button(BTN_RIGHT, ButtonState::Pressed, 25);
    test.state.apply_pointer_motion((550.0, 150.0).into(), 30);
    test.pump();
    assert_eq!(
        test.client.data.entered_surface,
        Some(a.surface.id()),
        "implicit ClickGrab must keep focus on A while dragging onto B"
    );

    // Releasing Right while Left is still held must keep ClickGrab and focus on A.
    test.state
        .apply_pointer_button(BTN_RIGHT, ButtonState::Released, 35);
    test.pump();
    assert!(test.state.pointer.is_grabbed());
    assert_eq!(
        test.client.data.entered_surface,
        Some(a.surface.id()),
        "releasing secondary button while primary button is held must not switch focus"
    );

    // Releasing Left (last held button) must immediately move focus to B without motion.
    test.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 40);
    test.pump();
    assert!(!test.state.pointer.is_grabbed());
    assert_eq!(
        test.client.data.entered_surface,
        Some(b.surface.id()),
        "releasing last held button over B must immediately transfer pointer focus to B"
    );

    // Press over B with custom cursor, drag onto empty desktop, release -> leave B & reset cursor.
    test.state.cursor_status = CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Text);
    test.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 50);
    test.state.apply_pointer_motion((1100.0, 600.0).into(), 60);
    test.pump();
    assert_eq!(test.client.data.entered_surface, Some(b.surface.id()));

    test.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, 70);
    test.pump();
    assert_eq!(
        test.client.data.entered_surface, None,
        "releasing button over empty desktop must immediately leave B"
    );
    assert_eq!(
        test.state.cursor_status,
        CursorImageStatus::default_named(),
        "releasing button over empty desktop must reset custom cursor status to default"
    );
}
