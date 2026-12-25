// SPDX-License-Identifier: MIT

//! XDG activation, hit testing and maximized window geometry.
use super::fixture::{App, Desktop, Toplevel, pump_clients};
use kylver_compositor::state::KylverState;
use kylver_core::{Action, Rect, Size, WindowId};
use smithay::backend::input::ButtonState;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

fn assert_tiled_reply(desktop: &Desktop, win: &Toplevel, id: WindowId) {
    let states = desktop.app.states(win);
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    assert!(!states.contains(&maximized));
    for edge in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        assert!(states.contains(&edge.into()));
    }
    let window = desktop.state.core.window(id).expect("tiled window");
    assert!(!window.maximized && window.configured_tiled);
    let content = desktop.insets(id).content_rect(desktop.frame(id));
    assert_eq!(
        desktop.app.last_configure(win),
        Some((content.width.round() as i32, content.height.round() as i32))
    );
}

#[test]
fn client_maximize_before_map_keeps_the_tiled_slot() {
    for layout in ["kylver.master", "kylver.dwindle", "kylver.scroll"] {
        let (display, state, _tmp) =
            Desktop::start(layout, Size::new(1600, 900), false, Some(layout));
        let mut desktop = Desktop::connect(display, state, _tmp);
        let peer = desktop.app.toplevel();
        desktop.map(&peer, (800, 600));
        let win = desktop.app.titled("startup");
        let before = desktop.app.client.configure_count;
        win.role.set_maximized();
        desktop.commit(&win);
        assert!(desktop.app.client.configure_count > before);
        let id = desktop.find_window_by_title("startup");
        assert_tiled_reply(&desktop, &win, id);
        desktop.attach(&win, desktop.app.last_configure(&win).expect("slot"));
        assert!(!desktop.state.core.window(id).expect("mapped").maximized);
    }
}

#[test]
fn client_maximize_before_parent_moves_from_floating_to_tiled() {
    check_late_parent("kylver.master", "kylver.floating");
}

#[test]
fn client_maximize_before_parent_moves_from_tiled_to_floating() {
    check_late_parent("kylver.floating", "kylver.dwindle");
}

fn check_late_parent(parent_layout: &str, active_layout: &str) {
    let mut desktop = Desktop::with_layout(parent_layout);
    let parent = desktop.app.toplevel();
    desktop.map(&parent, (640, 480));
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop
        .state
        .dispatch(Action::SetWorkspaceLayout(active_layout.into()));
    let child = desktop.app.titled("late-parent");
    child.role.set_maximized();
    child.role.set_parent(Some(&parent.role));
    desktop.commit(&child);
    let id = desktop.find_window_by_title("late-parent");
    let floating = parent_layout == "kylver.floating";
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    let tiled = u32::from(xdg_toplevel::State::TiledLeft);
    assert_eq!(desktop.app.states(&child).contains(&maximized), floating);
    assert_eq!(desktop.app.states(&child).contains(&tiled), !floating);
    desktop.attach(&child, (640, 480));
    let mapped = desktop.state.core.window(id).expect("child");
    assert_eq!(mapped.workspace, 1);
    assert_eq!(mapped.maximized, floating);
    assert_eq!(desktop.app.states(&child).contains(&maximized), floating);
    assert_eq!(desktop.state.core.active_workspace(), 2);
}

#[test]
fn client_maximize_before_modal_uses_final_floating_placement() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let parent = desktop.app.toplevel();
    desktop.map(&parent, (640, 480));
    let child = desktop.app.titled("late-modal");
    child.role.set_maximized();
    child.role.set_parent(Some(&parent.role));
    let dialog = desktop.app.dialog(&child);
    dialog.set_modal();
    desktop.map(&child, (640, 480));
    let id = desktop.find_window_by_title("late-modal");
    let mapped = desktop.state.core.window(id).expect("modal");
    assert!(mapped.floating && mapped.maximized);
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    assert!(desktop.app.states(&child).contains(&maximized));
}

#[test]
fn client_maximize_before_parent_does_not_override_a_later_user_action() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let parent = desktop.app.toplevel();
    desktop.map(&parent, (640, 480));
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    let child = desktop.app.titled("user-maximized");
    child.role.set_maximized();
    desktop.commit(&child);
    let id = desktop.find_window_by_title("user-maximized");
    desktop.state.dispatch(Action::ToggleMaximize);
    child.role.set_parent(Some(&parent.role));
    desktop.map(&child, (640, 480));
    let child = desktop.state.core.window(id).expect("child");
    assert_eq!(child.workspace, 1);
    assert!(child.maximized);
}

#[test]
fn client_maximize_hidden_replies_reflect_current_window_state() {
    for layout in ["kylver.master", "kylver.floating"] {
        let mut desktop = Desktop::with_layout(layout);
        let win = desktop.app.titled("hidden");
        desktop.map(&win, (640, 480));
        let id = desktop.find_window_by_title("hidden");
        desktop.state.dispatch(Action::ToggleMaximize);
        desktop.state.dispatch(Action::SwitchWorkspace(2));
        desktop.pump();
        let maximized = u32::from(xdg_toplevel::State::Maximized);
        assert!(desktop.app.states(&win).contains(&maximized));
        let before = desktop.app.client.configure_count;
        desktop.app.clear_configures(&win);
        win.role.unset_maximized();
        desktop.pump();
        assert_eq!(desktop.app.client.configure_count, before + 1);
        assert!(!desktop.state.core.window(id).expect("hidden").maximized);
        assert!(!desktop.app.states(&win).contains(&maximized));

        desktop.app.clear_configures(&win);
        win.role.set_maximized();
        desktop.pump();
        assert_eq!(desktop.app.client.configure_count, before + 2);
        let floating = layout == "kylver.floating";
        assert_eq!(desktop.app.states(&win).contains(&maximized), floating);
        let hidden = desktop.state.core.window(id).expect("hidden");
        assert_eq!(hidden.maximized, floating);
    }
}

#[test]
fn client_maximize_after_map_replies_and_respects_user_maximize() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let win = desktop.app.titled("mapped");
    desktop.map(&win, (800, 600));
    let id = desktop.find_window_by_title("mapped");
    let before = desktop.app.client.configure_count;
    desktop.app.clear_configures(&win);
    win.role.set_maximized();
    desktop.pump();
    assert_eq!(desktop.app.client.configure_count, before + 1);
    assert_tiled_reply(&desktop, &win, id);

    desktop.state.dispatch(Action::ToggleMaximize);
    desktop.pump();
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    assert!(desktop.app.states(&win).contains(&maximized));
    let before = desktop.app.client.configure_count;
    win.role.set_maximized();
    desktop.pump();
    assert_eq!(desktop.app.client.configure_count, before + 1);
    assert!(desktop.app.states(&win).contains(&maximized));
    win.role.unset_maximized();
    desktop.pump();
    assert_tiled_reply(&desktop, &win, id);
}

#[test]
fn client_maximize_on_floating_layout_before_and_after_map() {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let win = desktop.app.titled("floating");
    win.role.set_maximized();
    desktop.commit(&win);
    let id = desktop.find_window_by_title("floating");
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    assert!(desktop.app.states(&win).contains(&maximized));
    desktop.attach(&win, (1600, 900));
    win.role.unset_maximized();
    desktop.pump();
    assert!(!desktop.app.states(&win).contains(&maximized));
    let rect = desktop.frame(id);
    win.role.set_maximized();
    desktop.pump();
    assert!(desktop.app.states(&win).contains(&maximized));
    win.role.unset_maximized();
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
    assert!(!desktop.state.core.window(id).expect("restored").maximized);
}

pub(super) fn maximize_and_restore() {
    let mut desktop = Desktop::new(Size::new(1600, 900));
    desktop.state.dispatch(Action::SetTopInset(36));

    let win = desktop.app.toplevel();
    desktop.map(&win, (640, 420));

    let win_id = *desktop.state.windows.keys().next().expect("window mapped");
    let floating_rect = Rect::new(180.0, 120.0, 640.0, 420.0);
    desktop.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: floating_rect,
    });
    desktop.pump();

    let maximized_bit = u32::from(xdg_toplevel::State::Maximized);
    assert!(
        !desktop.app.states(&win).contains(&maximized_bit),
        "floating window must start unmaximized"
    );

    // Request `set_maximized` -> expect `State::Maximized`, usable-area rect `(0, 36, 1600, 864)`,
    // and content size matching usable area minus SSD insets.
    let cfg_before = desktop.app.client.configure_count;
    win.role.set_maximized();
    desktop.pump();

    assert!(desktop.app.client.configure_count > cfg_before);
    assert!(
        desktop.app.states(&win).contains(&maximized_bit),
        "xdg_toplevel::configure must advertise State::Maximized"
    );
    let win_max = desktop.state.core.window(win_id).expect("maximized window");
    assert!(win_max.maximized);
    assert_eq!(
        win_max.desired_pose.rect,
        Rect::new(0.0, 36.0, 1600.0, 864.0)
    );
    assert_eq!(win_max.pre_maximize_floating_rect, Some(floating_rect));

    let insets = desktop.insets(win_id);
    assert_eq!(
        desktop.app.client.last_size,
        (
            (1600.0 - insets.left - insets.right).round() as i32,
            (864.0 - insets.top - insets.bottom).round() as i32,
        ),
        "maximized configure dimensions must match usable output area minus SSD chrome"
    );

    // Request `unset_maximized` -> clears `State::Maximized` and restores exact floating geometry.
    let cfg_unmax = desktop.app.client.configure_count;
    win.role.unset_maximized();
    desktop.pump();

    assert!(desktop.app.client.configure_count > cfg_unmax);
    assert!(
        !desktop.app.states(&win).contains(&maximized_bit),
        "unset_maximized must remove State::Maximized from configure"
    );
    let win_restored = desktop.state.core.window(win_id).expect("restored window");
    assert!(!win_restored.maximized);
    assert_eq!(win_restored.pre_maximize_floating_rect, None);
    assert_eq!(
        win_restored.desired_pose.rect, floating_rect,
        "unset_maximized must restore exact pre-maximize floating geometry"
    );
}

pub(super) fn redirect_parent_click() {
    let mut desktop = Desktop::new(Size::new(1600, 900));
    desktop.state.dispatch(Action::SetTopInset(36));

    // Create and map parent window P at (160, 100, 900, 600).
    let p_window = desktop.app.titled("parent-app");
    desktop.map(&p_window, (900, 600));

    let parent_id = *desktop.state.windows.keys().next().expect("parent window");
    let parent_rect = Rect::new(160.0, 100.0, 900.0, 600.0);
    desktop.state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    desktop.settle();

    // Create modal child M with `set_parent(P)` + `xdg_dialog_v1::set_modal()`.
    let m_window = desktop.app.titled("modal-confirm");
    m_window.role.set_parent(Some(&p_window.role));
    let m_dlg = desktop.app.dialog(&m_window);
    desktop.commit(&m_window);
    desktop.app.attach_solid_shm(&m_window.surface, (360, 220));
    m_dlg.set_modal();
    desktop.pump();

    let modal_id = desktop
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("modal window");

    // Settle layout animations so pointer hit-testing matches final poses.
    desktop.settle();

    assert_modal_child(&desktop.state, parent_id, modal_id);
    assert_eq!(desktop.state.core.focused_window(), Some(modal_id));

    let p_pose = desktop.state.visual_pose(parent_id).expect("parent pose");
    let m_pose = desktop.state.visual_pose(modal_id).expect("modal pose");
    assert!(
        m_pose.z_index >= p_pose.z_index,
        "modal z_index ({}) must be >= parent z_index ({})",
        m_pose.z_index,
        p_pose.z_index
    );

    // Click directly on an exposed corner of parent window P (outside modal M's bounds):
    // focus MUST redirect back to modal M (parent P must NOT steal focus!).
    assert_parent_click_bell_modes(&mut desktop, parent_rect, modal_id);

    // Destroy modal child M -> parent P automatically regains focus!
    m_dlg.destroy();
    m_window.destroy();
    desktop.pump();

    assert!(!desktop.state.has_active_modal_child(parent_id));
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(parent_id),
        "destroying modal child MUST restore focus to parent window"
    );
}

fn assert_parent_click_bell_modes(desktop: &mut Desktop, parent_rect: Rect, modal_id: WindowId) {
    let click_x = f64::from(parent_rect.x + 24.0);
    let click_y = f64::from(parent_rect.y + parent_rect.height - 24.0);
    desktop
        .state
        .set_system_bell_mode(kylver_tokens::SystemBellMode::Off);
    click(desktop, (click_x, click_y), 100);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(modal_id),
        "clicking parent window while modal child is open MUST redirect focus to modal child"
    );
    assert!(
        desktop.state.last_visual_bell().is_none(),
        "Off mode must suppress visual bell on modal-blocked parent click"
    );

    desktop
        .state
        .set_system_bell_mode(kylver_tokens::SystemBellMode::Visual);
    click(desktop, (click_x, click_y), 120);
    assert_eq!(desktop.state.core.focused_window(), Some(modal_id));
    assert!(
        desktop.state.last_visual_bell().is_some(),
        "clicking modal-blocked parent should pulse visual bell when Visual mode is enabled"
    );
}

fn assert_modal_child(state: &KylverState, parent_id: WindowId, modal_id: WindowId) {
    let m_win = state.core.window(modal_id).expect("modal window state");
    assert!(m_win.floating, "modal child must auto-float");
    assert_eq!(state.modal_parent_window(modal_id), Some(parent_id));
    assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal_id));
}

pub(super) fn ring_background_bell() {
    let (mut display, mut state, _tmp) =
        Desktop::start("wayland-bell-test", Size::new(1280, 720), false, None);
    let mut a = App::inproc(&display);
    let mut b = App::inproc(&display);
    pump_clients(&mut display, &mut state, &mut [&mut a, &mut b]);
    let foreground = a.toplevel();
    foreground.surface.commit();
    pump_clients(&mut display, &mut state, &mut [&mut a]);
    let w_a = state.core.focused_window().expect("w_a");
    state.dispatch(Action::SwitchWorkspace(2));
    let background = b.toplevel();
    background.surface.commit();
    pump_clients(&mut display, &mut state, &mut [&mut b]);
    let w_b = state.core.focused_window().expect("w_b");
    assert_ne!(w_a, w_b);

    // Focus w_a on workspace 1 so w_b is unfocused on workspace 2.
    state.set_system_bell_mode(kylver_tokens::SystemBellMode::Both);
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w_a });
    assert_eq!(state.system_bell_count(), 0);

    // First bell ring on unfocused w_b: accepted, sets urgent, pulses visual bell.
    let bell_b = b
        .client
        .system_bell
        .as_ref()
        .expect("xdg_system_bell_v1 bound")
        .clone();
    bell_b.ring(Some(&background.surface));
    pump_clients(&mut display, &mut state, &mut [&mut b]);

    assert_eq!(state.system_bell_count(), 1);
    assert!(state.last_visual_bell().is_some());
    assert_eq!(state.take_pending_bell_event(), Some(Some(w_b)));
    assert_background_urgency(&state, w_b);

    // Rapid burst of 5 consecutive bell rings from the same client MUST be rate-limited!
    for _ in 0..5 {
        bell_b.ring(Some(&background.surface));
    }
    pump_clients(&mut display, &mut state, &mut [&mut b]);
    assert_eq!(
        state.system_bell_count(),
        1,
        "rapid burst of xdg_system_bell_v1::ring must be rate-limited"
    );
    assert_eq!(state.take_pending_bell_event(), None);

    // Focusing w_b clears its urgency.
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::FocusWindow { id: w_b });
    assert!(!state.core.window(w_b).expect("w_b").urgent);
    assert!(!state.core.workspace_has_urgent(2));
}

fn assert_background_urgency(state: &KylverState, w_b: WindowId) {
    assert!(
        state.core.window(w_b).expect("w_b").urgent,
        "bell on unfocused window must set urgent == true"
    );
    assert!(
        state.core.workspace_has_urgent(2),
        "workspace 2 must report urgent == true after background bell"
    );
}

fn click(desktop: &mut Desktop, point: (f64, f64), time: u32) {
    desktop.state.apply_pointer_motion(point.into(), time);
    desktop
        .state
        .apply_pointer_button(0x110, ButtonState::Pressed, time + 1);
    desktop
        .state
        .apply_pointer_button(0x110, ButtonState::Released, time + 2);
    desktop.pump();
}

fn click_center(desktop: &mut Desktop, rect: Rect, time: u32) -> (f64, f64) {
    let center = (
        f64::from(rect.x + rect.width * 0.5),
        f64::from(rect.y + rect.height * 0.5),
    );
    click(desktop, center, time);
    center
}

pub(super) fn check_maximized_visibility(layout_id: &str) {
    let (display, state, _tmp) = Desktop::start(
        &format!("wayland-max-vis-{layout_id}"),
        Size::new(1600, 900),
        false,
        Some(layout_id),
    );
    assert_eq!(state.core.active_layout_id(), layout_id);

    let mut desktop = Desktop::connect(display, state, _tmp);

    // The user can maximize A even on a tiling workspace.
    let a_window = desktop.app.titled("win-a");
    desktop.map(&a_window, (800, 600));
    let a_id = desktop.find_window_by_title("win-a");

    maximize(&mut desktop, a_id, layout_id);
    assert_eq!(
        desktop.state.visual_pose(a_id).expect("a pose").rect,
        Rect::new(0.0, 0.0, 1600.0, 900.0),
        "{layout_id}"
    );

    let _child = check_non_modal(&mut desktop, &a_window, a_id, layout_id);
    maximize(&mut desktop, a_id, layout_id);
    let _plain = check_plain_window(&mut desktop, a_id, layout_id);
    maximize(&mut desktop, a_id, layout_id);
    check_focus_cycle(&mut desktop, a_id, layout_id);
    maximize(&mut desktop, a_id, layout_id);
    check_modal(&mut desktop, &a_window, a_id, layout_id);
}

fn maximize(desktop: &mut Desktop, a_id: WindowId, layout_id: &str) {
    desktop.state.dispatch(Action::SetMaximized {
        id: a_id,
        maximized: true,
    });
    desktop.pump();
    desktop.settle();
    assert!(
        desktop.state.core.window(a_id).expect("a").maximized,
        "{layout_id}"
    );
}

fn check_non_modal(
    desktop: &mut Desktop,
    a_window: &Toplevel,
    a_id: WindowId,
    layout_id: &str,
) -> Toplevel {
    // Map non-modal child B with `set_parent(A)` (400x200).
    //    B must take focus, A must unmaximize, and clicking B's center must hit B (not A!).
    let b_window = desktop.app.titled("child-b");
    b_window.role.set_parent(Some(&a_window.role));
    desktop.map(&b_window, (400, 200));
    desktop.settle();
    let b_id = desktop.find_window_by_title("child-b");
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(b_id),
        "{layout_id}"
    );
    assert!(
        !desktop.state.core.window(a_id).expect("a").maximized,
        "{layout_id}: mapping non-modal child B must unmaximize parent A"
    );
    let b_rect = desktop.state.visual_pose(b_id).expect("b pose").rect;
    let (b_cx, b_cy) = click_center(desktop, b_rect, 100);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(b_id),
        "{layout_id}: clicking non-modal child B center ({b_cx}, {b_cy}) must keep focus on B, not buried under A"
    );
    b_window
}

fn check_plain_window(desktop: &mut Desktop, a_id: WindowId, layout_id: &str) -> Toplevel {
    let c_window = desktop.app.titled("plain-c");
    desktop.map(&c_window, (500, 300));
    desktop.settle();
    let c_id = desktop.find_window_by_title("plain-c");
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(c_id),
        "{layout_id}"
    );
    assert!(
        !desktop.state.core.window(a_id).expect("a").maximized,
        "{layout_id}: mapping plain window C must unmaximize A"
    );
    let c_rect = desktop.state.visual_pose(c_id).expect("c pose").rect;
    click_center(desktop, c_rect, 200);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(c_id),
        "{layout_id}: clicking plain new window C center must hit C"
    );
    c_window
}

fn check_focus_cycle(desktop: &mut Desktop, a_id: WindowId, layout_id: &str) {
    desktop.state.dispatch(Action::FocusNext);
    desktop.pump();
    desktop.settle();
    let cycled_id = desktop.state.core.focused_window().expect("cycled focus");
    assert_ne!(cycled_id, a_id, "{layout_id}");
    assert!(
        !desktop.state.core.window(a_id).expect("a").maximized,
        "{layout_id}: FocusNext from maximized A must unmaximize A"
    );
    let cyc_rect = desktop
        .state
        .visual_pose(cycled_id)
        .expect("cycled pose")
        .rect;
    click_center(desktop, cyc_rect, 300);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(cycled_id),
        "{layout_id}: clicking FocusNext target center must hit it"
    );
}

fn check_modal(desktop: &mut Desktop, a_window: &Toplevel, a_id: WindowId, layout_id: &str) {
    let m_window = desktop.app.titled("modal-m");
    m_window.role.set_parent(Some(&a_window.role));
    let m_dlg = desktop.app.dialog(&m_window);
    m_dlg.set_modal();
    desktop.map(&m_window, (400, 240));
    desktop.settle();

    let m_id = desktop.find_window_by_title("modal-m");
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(m_id),
        "{layout_id}"
    );
    assert!(
        desktop.state.core.window(m_id).expect("m").floating,
        "{layout_id}: modal child M must auto-float"
    );
    assert!(
        desktop.state.core.window(a_id).expect("a").maximized,
        "{layout_id}: modal child M must NOT needlessly unmaximize parent A"
    );
    let a_pose = desktop.state.visual_pose(a_id).expect("a pose");
    let m_pose = desktop.state.visual_pose(m_id).expect("m pose");
    assert!(
        m_pose.z_index > a_pose.z_index,
        "{layout_id}: modal z ({}) must be strictly above maximized parent z ({})",
        m_pose.z_index,
        a_pose.z_index
    );
    click_center(desktop, m_pose.rect, 400);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(m_id),
        "{layout_id}: clicking modal M over maximized A must focus M"
    );

    // Destroying modal M restores focus to parent A while A stays maximized!
    m_dlg.destroy();
    m_window.destroy();
    desktop.pump();
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(a_id),
        "{layout_id}"
    );
    assert!(
        desktop.state.core.window(a_id).expect("a").maximized,
        "{layout_id}: parent A must stay maximized after modal M closes"
    );
}
