// SPDX-License-Identifier: MIT

//! Issue #78: children follow their parent's workspace and output without stealing focus.
use super::fixture::{Desktop, Toplevel};
use kylver_compositor::{focus::FocusTarget, state::KylverState};
use kylver_core::{Action, DecorationStyle, OutputId, Rect, Size, WindowId, WindowState};
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
use wayland_protocols::xdg::dialog::v1::client::xdg_dialog_v1::XdgDialogV1;

struct Children {
    modal_id: WindowId,
    non_modal_id: WindowId,
    _dialog: XdgDialogV1,
    modal: Toplevel,
    _non_modal: Toplevel,
}

// Batch both initial commits, then both buffer attaches, before dispatching each pair.
fn open_children(
    desktop: &mut Desktop,
    p_window: &Toplevel,
    modal: &str,
    non_modal: &str,
) -> Children {
    let m_window = desktop.app.titled(modal);
    m_window.role.set_parent(Some(&p_window.role));
    let m_dlg = desktop.app.dialog(&m_window);
    m_dlg.set_modal();
    m_window.surface.commit();

    let t_window = desktop.app.titled(non_modal);
    t_window.role.set_parent(Some(&p_window.role));
    desktop.commit(&t_window);
    desktop.app.attach_solid_shm(&m_window.surface, (360, 220));
    desktop.attach(&t_window, (480, 320));

    let modal_id = desktop.find_window_by_title(modal);
    let non_modal_id = desktop.find_window_by_title(non_modal);
    Children {
        modal_id,
        non_modal_id,
        _dialog: m_dlg,
        modal: m_window,
        _non_modal: t_window,
    }
}

pub(super) fn preserve_workspace_focus() {
    let (display, mut state, _tmp) =
        Desktop::start("wayland-child-ws-test", Size::new(1600, 900), false, None);
    state.dispatch(Action::SetTopInset(36));

    let mut desktop = Desktop::connect(display, state, _tmp);

    // Map parent P on workspace 1 at an off-center floating rect so centering on P
    //    is clearly distinguishable from centering on workspace 2's usable area.
    let p_window = desktop.app.titled("parent-ws1");
    desktop.map(&p_window, (760, 500));
    let parent_id = *desktop.state.windows.keys().next().expect("parent window");
    let parent_rect = Rect::new(80.0, 70.0, 760.0, 500.0);
    desktop.state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    desktop.settle();

    // Switch to workspace 2 and map two windows (W2a, W2b), explicitly focusing the older W2a
    //    so naive fallback to the last window in order cannot mask focus restoration bugs.
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    assert_eq!(desktop.state.core.active_workspace(), 2);
    desktop
        .state
        .dispatch(Action::SetWorkspaceLayout("kylver.master".into()));

    let w2a_window = desktop.app.titled("ws2-a");
    desktop.map(&w2a_window, (640, 480));
    let w2a_id = desktop
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("w2a");

    let w2b_window = desktop.app.titled("ws2-b");
    desktop.map(&w2b_window, (640, 480));
    let w2b_id = desktop
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id && id != w2a_id)
        .expect("w2b");

    desktop.state.dispatch(Action::FocusWindow { id: w2a_id });
    assert_eq!(desktop.state.core.focused_window(), Some(w2a_id));
    let w2a_server_surf = desktop.server_surface(w2a_id);

    let children = open_children(&mut desktop, &p_window, "modal-child", "non-modal-child");
    assert_background_children(&desktop.state, &children, parent_rect);
    // Neither M nor T may steal focus on active workspace 2: W2a MUST retain keyboard focus!
    assert_eq!(desktop.state.core.active_workspace(), 2);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(w2a_id),
        "W2a on active workspace 2 must keep core focus"
    );
    assert_keyboard_focus(
        &desktop.state,
        w2a_id,
        FocusTarget::Wayland(w2a_server_surf),
    );
    check_modal_before_parent(&mut desktop, &p_window, parent_rect, w2a_id);

    // Setting a parent after mapping must leave W2b on workspace 2.
    w2b_window.role.set_parent(Some(&p_window.role));
    desktop.pump();
    assert_eq!(
        desktop.state.core.window(w2b_id).expect("w2b").workspace,
        2,
        "already-mapped window must NOT be teleported across workspaces on late set_parent"
    );

    switch_back_to_family(&mut desktop, parent_id, &children);
}

fn switch_back_to_family(desktop: &mut Desktop, parent_id: WindowId, children: &Children) {
    let modal_id = children.modal_id;
    let frame = desktop
        .state
        .core
        .window(modal_id)
        .expect("hidden modal")
        .floating_rect
        .expect("hidden frame");
    desktop.app.clear_configures(&children.modal);
    desktop.state.dispatch(Action::SwitchWorkspace(1));
    desktop.pump();
    assert_eq!(desktop.state.core.active_workspace(), 1);
    assert_family_workspace(&desktop.state, parent_id, children);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(modal_id),
        "switching back to workspace 1 should focus modal child M of P"
    );
    assert!(
        !desktop.state.core.window(modal_id).expect("m").urgent,
        "focusing modal M upon switching to workspace 1 must clear urgency"
    );
    assert_eq!(desktop.frame(modal_id), frame);
    let content = desktop.insets(modal_id).content_rect(frame);
    let reply = desktop.app.last_configure(&children.modal).expect("focus");
    assert_eq!(reply, (content.width as i32, content.height as i32));
    desktop.attach(&children.modal, reply);
    assert_eq!(desktop.frame(modal_id), frame);
}

fn assert_family_workspace(state: &KylverState, parent_id: WindowId, children: &Children) {
    assert_eq!(state.core.window(parent_id).expect("p").workspace, 1);
    assert_eq!(
        state.core.window(children.modal_id).expect("m").workspace,
        1
    );
    assert_eq!(
        state
            .core
            .window(children.non_modal_id)
            .expect("t")
            .workspace,
        1
    );
}

fn assert_background_children(state: &KylverState, children: &Children, parent_rect: Rect) {
    let m_win = state.core.window(children.modal_id).expect("modal window");
    let t_win = state
        .core
        .window(children.non_modal_id)
        .expect("non-modal window");
    assert_eq!(
        m_win.workspace, 1,
        "modal child M must open on parent's workspace 1, not active workspace 2"
    );
    assert_eq!(
        t_win.workspace, 1,
        "non-modal child T must open on parent's workspace 1, not active workspace 2"
    );
    assert_background_activation(m_win, t_win);
    // M MUST be centered on P's rect (80, 70, 760, 500) -> center (460, 320), clamped inside
    // workspace 1's usable rect [0..1600, 36..900].
    let m_rect = m_win.floating_rect.expect("modal floating rect");
    // The child was tiled when configured, but became a hidden floating modal before map.
    assert_eq!(m_win.committed_size, Size::new(360, 220));
    let chrome = kylver_compositor::ssd_input::floating_window_ssd_insets(
        state,
        children.modal_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    assert_eq!(
        m_win.desired_pose.decorations,
        DecorationStyle::TilingBorder
    );
    assert_eq!(m_rect.width, 360.0 + chrome.horizontal());
    assert_eq!(m_rect.height, 220.0 + chrome.vertical());
    assert_centered(m_rect, parent_rect, "modal M");
    assert!(m_rect.x >= 0.0 && m_rect.x + m_rect.width <= 1600.0);
    assert!(m_rect.y >= 36.0 && m_rect.y + m_rect.height <= 900.0);
}

fn assert_background_activation(m_win: &WindowState, t_win: &WindowState) {
    assert!(m_win.floating, "modal child M must auto-float");
    assert!(
        m_win.urgent,
        "background modal child M must be marked urgent"
    );
    assert!(
        !m_win.activated,
        "background modal child M must not be activated"
    );
    assert!(
        !t_win.activated,
        "background non-modal child T must not be activated"
    );
}

fn assert_centered(m_rect: Rect, parent_rect: Rect, label: &str) {
    let expected_cx = parent_rect.x + parent_rect.width * 0.5;
    let expected_cy = parent_rect.y + parent_rect.height * 0.5;
    let actual_cx = m_rect.x + m_rect.width * 0.5;
    let actual_cy = m_rect.y + m_rect.height * 0.5;
    assert!(
        (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
        "{label} center ({actual_cx}, {actual_cy}) must align with parent P center ({expected_cx}, {expected_cy}), rect={m_rect:?}"
    );
}

fn assert_keyboard_focus(state: &KylverState, w2a_id: WindowId, target: FocusTarget) {
    assert_eq!(
        state.keyboard.current_focus(),
        Some(target),
        "W2a on active workspace 2 must keep Wayland keyboard focus"
    );
    assert!(state.core.window(w2a_id).expect("w2a").activated);
}

fn check_modal_before_parent(
    desktop: &mut Desktop,
    p_window: &Toplevel,
    parent_rect: Rect,
    w2a_id: WindowId,
) {
    // Reverse order: `set_modal()` BEFORE `set_parent(P)` before first buffer commit must
    //    also relocate to workspace 1, re-center on P, and keep W2a focused.
    let m2_window = desktop.app.titled("modal-before-parent");
    let m2_dlg = desktop.app.dialog(&m2_window);
    m2_dlg.set_modal();
    m2_window.role.set_parent(Some(&p_window.role));
    desktop.map(&m2_window, (360, 220));
    let modal2_id = desktop.find_window_by_title("modal-before-parent");
    let m2_win = desktop.state.core.window(modal2_id).expect("modal2");
    assert_eq!(m2_win.workspace, 1);
    let m2_rect = m2_win.floating_rect.expect("modal2 floating rect");
    assert_centered(m2_rect, parent_rect, "reverse-order modal M2");
    assert_eq!(desktop.state.core.focused_window(), Some(w2a_id));

    // Destroy M2 so only P, M, T remain on workspace 1 for the switch-back check.
    m2_dlg.destroy();
    m2_window.destroy();
    desktop.pump();
    assert_eq!(desktop.state.core.focused_window(), Some(w2a_id));
}

fn two_outputs() -> (Desktop, OutputId, OutputId) {
    let (display, mut state, _tmp) = Desktop::start(
        "wayland-child-multimon-test",
        Size::new(1600, 900),
        false,
        None,
    );
    state.dispatch(Action::SetTopInset(36));

    let out1 = state.core.focused_output();
    let out2 = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        focused: false,
        x: 1600,
        y: 0,
        transform: 0,
        physical_width_mm: 530,
        physical_height_mm: 300,
        internal: false,
        make: "Kylver".to_owned(),
        model: "Side-24".to_owned(),
        serial: "HDMI1-0002".to_owned(),
        description: "Kylver Side-24 (HDMI-A-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![OutputModeSummary {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
        }],
        enabled: true,
        active_workspace: 2,
        gamma_controlled: false,
        ..OutputSummary::default()
    });
    assert_ne!(out1, out2);
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 2,
    });
    state.dispatch(Action::FocusOutput { id: out1 });

    (Desktop::connect(display, state, _tmp), out1, out2)
}

pub(super) fn preserve_output_focus() {
    let (mut desktop, out1, out2) = two_outputs();
    // Map parent P on output 1 / workspace 1 at (120, 100, 800, 500).
    let p_window = desktop.app.titled("out1-parent");
    desktop.map(&p_window, (800, 500));
    let parent_id = *desktop.state.windows.keys().next().expect("parent");
    let parent_rect = Rect::new(120.0, 100.0, 800.0, 500.0);
    desktop.state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    assert_eq!(desktop.state.core.output_for_window(parent_id), Some(out1));
    assert_eq!(
        desktop.state.core.window(parent_id).expect("p").workspace,
        1
    );

    // Focus output 2 (displaying workspace 2) and map W2 on output 2 / workspace 2.
    desktop.state.dispatch(Action::FocusOutput { id: out2 });
    assert_eq!(desktop.state.core.focused_output(), out2);
    assert_eq!(desktop.state.core.active_workspace(), 2);

    let w2_window = desktop.app.titled("out2-win");
    desktop.map(&w2_window, (800, 600));
    let w2_id = desktop
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("w2");
    assert_eq!(desktop.state.core.output_for_window(w2_id), Some(out2));
    assert_eq!(desktop.state.core.focused_window(), Some(w2_id));

    // Create modal child M and non-modal child T of P while output 2 / ws 2 is focused.
    let children = open_children(&mut desktop, &p_window, "out1-modal", "out1-nonmodal");
    assert_child_output(&desktop.state, children.modal_id, out1);
    assert_child_output(&desktop.state, children.non_modal_id, out1);
    let modal_id = children.modal_id;
    // Modal M must be centered on P inside output 1's usable rect [0..1600, 36..900].
    let m_rect = desktop
        .state
        .core
        .window(modal_id)
        .expect("m")
        .floating_rect
        .expect("m floating rect");
    assert_centered(m_rect, parent_rect, "multi-monitor modal M");
    assert!(m_rect.x >= 0.0 && m_rect.x + m_rect.width <= 1600.0);
    assert_focused_output(&desktop.state, out2, w2_id);
    // Even when output 2's workspace is empty (focused == None), creating a modal child of P
    // on output 1 must NOT hijack focused_output away from output 2!
    w2_window.destroy();
    desktop.pump();
    assert_eq!(desktop.state.core.focused_output(), out2);
    assert_eq!(desktop.state.core.focused_window(), None);

    let m3_window = desktop.app.titled("out1-modal-empty-out2");
    m3_window.role.set_parent(Some(&p_window.role));
    let m3_dlg = desktop.app.dialog(&m3_window);
    m3_dlg.set_modal();
    desktop.commit(&m3_window);
    let modal3_id = desktop.find_window_by_title("out1-modal-empty-out2");
    assert_child_output(&desktop.state, modal3_id, out1);
    assert_eq!(
        desktop.state.core.focused_output(),
        out2,
        "modal on output 1 must not hijack focused_output from empty output 2"
    );
    assert_eq!(desktop.state.core.focused_window(), None);
}

fn assert_child_output(state: &KylverState, id: WindowId, out: OutputId) {
    assert_eq!(state.core.window(id).expect("child").workspace, 1);
    assert_eq!(state.core.output_for_window(id), Some(out));
}

fn assert_focused_output(state: &KylverState, out2: OutputId, w2_id: WindowId) {
    assert_eq!(state.core.focused_output(), out2);
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2_id));
}

pub(super) fn preserve_fullscreen_and_lock() {
    let (display, mut state, _tmp) = Desktop::start(
        "wayland-child-fs-preserve-test",
        Size::new(1600, 900),
        false,
        None,
    );
    state.dispatch(Action::SetTopInset(36));

    let mut desktop = Desktop::connect(display, state, _tmp);

    // Map parent P on workspace 1.
    let p_window = desktop.app.titled("parent-ws1");
    desktop.map(&p_window, (800, 600));
    let parent_id = desktop.find_window_by_title("parent-ws1");

    // Switch to workspace 2 and fullscreen W2.
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    let w2_window = desktop.app.titled("ws2-fullscreen");
    desktop.map(&w2_window, (1600, 900));
    let w2_id = desktop.find_window_by_title("ws2-fullscreen");
    desktop.state.dispatch(Action::SetFullscreen {
        id: w2_id,
        fullscreen: true,
    });
    assert!(desktop.state.core.window(w2_id).expect("w2").fullscreen);
    assert_eq!(desktop.state.core.focused_window(), Some(w2_id));
    assert_eq!(desktop.state.core.last_fullscreen_focus(2), Some(w2_id));

    // Create both a modal child M and a non-modal child T of ws1 parent P in a single burst
    //    (creating both toplevels BEFORE calling set_parent on either!).
    let m_window = desktop.app.titled("ws1-modal-bg");

    let t_window = desktop.app.titled("ws1-nonmodal-bg");

    m_window.role.set_parent(Some(&p_window.role));
    let m_dlg = desktop.app.dialog(&m_window);
    m_dlg.set_modal();
    m_window.surface.commit();

    t_window.role.set_parent(Some(&p_window.role));
    desktop.commit(&t_window);
    desktop.app.attach_solid_shm(&m_window.surface, (360, 220));
    desktop.attach(&t_window, (480, 320));

    let m_id = desktop.find_window_by_title("ws1-modal-bg");
    let t_id = desktop.find_window_by_title("ws1-nonmodal-bg");
    assert_eq!(desktop.state.core.window(m_id).expect("m").workspace, 1);
    assert_eq!(desktop.state.core.window(t_id).expect("t").workspace, 1);

    assert_fullscreen_focus(&desktop.state, w2_id);
    assert_eq!(
        desktop.state.core.window(parent_id).expect("p").workspace,
        1
    );
    check_locked_placement(&mut desktop, &p_window);
}

fn assert_fullscreen_focus(state: &KylverState, w2_id: WindowId) {
    // W2 on active workspace 2 MUST remain fullscreen and focused at FULLSCREEN_Z!
    let w2 = state.core.window(w2_id).expect("w2");
    assert!(
        w2.fullscreen,
        "fullscreen window on active workspace 2 must stay fullscreen when a workspace 1 child opens"
    );
    assert_eq!(state.core.focused_window(), Some(w2_id));
    assert_eq!(state.core.last_fullscreen_focus(2), Some(w2_id));
    assert_eq!(w2.desired_pose.z_index, 500);
}

fn check_locked_placement(desktop: &mut Desktop, p_window: &Toplevel) {
    // While session-locked, a blocked MoveWindowsToWorkspace on an unmapped child must NOT
    //    drop its pending placement before set_parent arrives.
    desktop.state.dispatch(Action::LockSession);
    let lock_window = desktop.app.titled("locked-child");
    desktop.commit(&lock_window);
    let lock_child_id = desktop.find_window_by_title("locked-child");
    desktop.state.dispatch(Action::MoveWindowsToWorkspace {
        windows: vec![lock_child_id],
        workspace: 3,
    });
    assert_eq!(
        desktop
            .state
            .core
            .window(lock_child_id)
            .expect("lock_child")
            .workspace,
        2,
        "MoveWindowsToWorkspace is a blocked no-op while session-locked"
    );

    lock_window.role.set_parent(Some(&p_window.role));
    desktop.pump();
    assert_eq!(
        desktop
            .state
            .core
            .window(lock_child_id)
            .expect("lock_child")
            .workspace,
        1,
        "blocked MoveWindowsToWorkspace while locked must not prevent set_parent relocation to ws 1"
    );
    assert_eq!(desktop.state.core.focused_window(), None);
}

pub(super) fn preserve_maximized() {
    let mut desktop = Desktop::new(Size::new(1600, 900));

    // Map parent P on workspace 1.
    let p_window = desktop.app.titled("ws1-parent");
    desktop.map(&p_window, (800, 500));
    let parent_id = desktop.find_window_by_title("ws1-parent");

    // Switch to workspace 2, map W2, and maximize W2.
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    let w2_window = desktop.app.titled("ws2-maximized");
    desktop.map(&w2_window, (1600, 900));
    let w2_id = desktop.find_window_by_title("ws2-maximized");
    desktop.state.dispatch(Action::ToggleMaximize);
    desktop.pump();
    assert!(desktop.state.core.window(w2_id).expect("w2").maximized);
    assert_eq!(desktop.state.core.focused_window(), Some(w2_id));
    assert_eq!(desktop.state.core.last_maximized_focus(2), Some(w2_id));

    // Create non-modal child T and modal child M of ws1 parent P in a burst while ws2 is active.
    let t_window = desktop.app.titled("ws1-nonmodal");

    let m_window = desktop.app.titled("ws1-modal");

    t_window.role.set_parent(Some(&p_window.role));
    t_window.surface.commit();

    // Reverse order for M: `set_modal()` BEFORE `set_parent(P)`.
    let m_dlg = desktop.app.dialog(&m_window);
    m_dlg.set_modal();
    m_window.role.set_parent(Some(&p_window.role));
    desktop.commit(&m_window);
    desktop.app.attach_solid_shm(&t_window.surface, (400, 250));
    desktop.attach(&m_window, (360, 220));

    let t_id = desktop.find_window_by_title("ws1-nonmodal");
    let m_id = desktop.find_window_by_title("ws1-modal");
    assert_eq!(desktop.state.core.window(t_id).expect("t").workspace, 1);
    assert_eq!(desktop.state.core.window(m_id).expect("m").workspace, 1);
    assert_eq!(
        desktop.state.core.window(parent_id).expect("p").workspace,
        1
    );

    // W2 on active workspace 2 MUST remain maximized and focused!
    let w2 = desktop.state.core.window(w2_id).expect("w2");
    assert!(
        w2.maximized,
        "maximized window on active workspace 2 must stay maximized when a workspace 1 child opens"
    );
    assert_eq!(desktop.state.core.focused_window(), Some(w2_id));
    assert_eq!(desktop.state.core.last_maximized_focus(2), Some(w2_id));
}
