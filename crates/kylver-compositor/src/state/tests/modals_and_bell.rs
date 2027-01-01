// SPDX-License-Identifier: MIT

use kylver_tokens::SystemBellMode;

use super::*;
use wayland_protocols::xdg::{
    dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
    system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
};

delegate_noop!(DesktopProtoClient: ignore XdgDialogV1);
delegate_noop!(DesktopProtoClient: ignore XdgWmDialogV1);
delegate_noop!(DesktopProtoClient: ignore XdgSystemBellV1);

struct Dialog {
    window: ClientWindow,
    role: XdgDialogV1,
}

impl Dialog {
    fn destroy(self) {
        self.role.destroy();
        self.window.top.destroy();
        self.window.xdg.destroy();
        self.window.surface.destroy();
    }
}

fn dialog(client: &DesktopClient, shell: &DesktopShell, parent: Option<&ClientWindow>) -> Dialog {
    let window = shell.window();
    if let Some(parent) = parent {
        window.top.set_parent(Some(&parent.top));
    }
    let manager = client.bind::<XdgWmDialogV1>(1);
    let role = manager.get_xdg_dialog(&window.top, &shell.qh, ());
    Dialog { window, role }
}

fn settle(state: &mut KylverState) {
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

fn assert_modal_link(state: &KylverState, parent: WindowId, child: WindowId) {
    assert!(state.modal_windows.contains(&child));
    assert_eq!(state.modal_parent_window(child), Some(parent));
    assert!(state.has_active_modal_child(parent));
    assert_eq!(state.topmost_modal_descendant(parent), Some(child));
}

fn assert_fullscreen_parent(state: &KylverState, parent: WindowId) {
    assert!(state.core.window(parent).expect("parent").fullscreen);
    assert_eq!(state.visual_pose(parent).expect("parent pose").z_index, 500);
}

fn assert_modal_placement(state: &KylverState, parent_rect: Rect, modal1_id: WindowId) {
    // Modal child must auto-float centered over parent's rect inside usable bounds.
    let m1_win = state.core.window(modal1_id).expect("modal1");
    assert!(m1_win.floating, "modal dialog must auto-float");
    let m1_rect = m1_win.desired_pose.rect;
    let expected_cx = parent_rect.x + parent_rect.width * 0.5;
    let expected_cy = parent_rect.y + parent_rect.height * 0.5;
    let actual_cx = m1_rect.x + m1_rect.width * 0.5;
    let actual_cy = m1_rect.y + m1_rect.height * 0.5;
    assert!(
        (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
        "modal center ({actual_cx}, {actual_cy}) should align with parent center ({expected_cx}, {expected_cy})"
    );
    assert!(m1_rect.y >= 36.0 && m1_rect.y + m1_rect.height <= 900.0);
}

fn check_fullscreen_stacking(state: &mut KylverState, parent_id: WindowId, modal1_id: WindowId) {
    // Even if parent is fullscreen (z=500), modal effective z-index must strictly exceed it,
    // and redirecting focus to the modal child must keep the parent fullscreen.
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: true,
    });
    assert_eq!(state.core.focused_window(), Some(modal1_id));
    assert_fullscreen_parent(state, parent_id);
    let parent_fs_z = state
        .visual_pose(parent_id)
        .expect("fullscreen parent pose")
        .z_index;
    let m1_z = state.visual_pose(modal1_id).expect("modal1 pose").z_index;
    assert!(
        state.effective_modal_z_index(modal1_id, m1_z)
            > state.effective_modal_z_index(parent_id, parent_fs_z),
        "modal dialog must stack strictly above fullscreen parent"
    );
    state.dispatch(Action::SetFullscreen {
        id: parent_id,
        fullscreen: false,
    });
}

fn assert_titlebar_redirects_focus(
    state: &mut KylverState,
    parent_rect: Rect,
    modal1_id: WindowId,
) {
    settle(state);
    let parent_ssd_outcome = crate::ssd_input::route_ssd_button_press(
        state,
        parent_rect.x + 12.0,
        parent_rect.y + 12.0,
        true,
    );
    assert!(matches!(
        parent_ssd_outcome,
        crate::ssd_input::SsdPointerOutcome::HandledAction {
            window_id,
            action: Some(Action::FocusWindow { id }),
            close_window: false,
            start_move: false,
            ..
        } if window_id == modal1_id && id == modal1_id
    ));
}

#[test]
fn xdg_dialog_modal_floats_above_parent_intercepts_focus_and_restores_parent_focus() {
    let (mut display, mut state, mut client) =
        desktop("kylver-xdg-dialog-test", Size::new(1600, 900));
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    let shell = client.shell(6, 6);
    state.dispatch(Action::SetTopInset(36));

    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    let parent_rect = Rect::new(200.0, 100.0, 900.0, 600.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    settle(&mut state);

    let modal1 = dialog(&client, &shell, Some(&parent));
    let modal1_id = client.map(&mut display, &mut state, &modal1.window);
    modal1.role.set_modal();
    client.pump(&mut display, &mut state);

    assert_modal_link(&state, parent_id, modal1_id);
    assert_eq!(state.core.focused_window(), Some(modal1_id));

    assert_modal_placement(&state, parent_rect, modal1_id);
    check_fullscreen_stacking(&mut state, parent_id, modal1_id);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });

    // Attempting to focus parent P via Action::FocusWindow redirects to modal M1 and pulses bell.
    state.set_system_bell_mode(SystemBellMode::Visual);
    assert!(state.last_visual_bell().is_none());
    state.dispatch(Action::FocusWindow { id: parent_id });
    assert_eq!(state.core.focused_window(), Some(modal1_id));
    assert!(state.last_visual_bell().is_some());

    // Clicking on parent P's SSD titlebar redirects focus to M1 instead of dragging/closing P.
    assert_titlebar_redirects_focus(&mut state, parent_rect, modal1_id);

    // Transitive modal chain: P -> M1 -> M2.
    let modal2 = dialog(&client, &shell, Some(&modal1.window));
    let modal2_id = client.map(&mut display, &mut state, &modal2.window);
    modal2.role.set_modal();
    client.pump(&mut display, &mut state);

    assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal2_id));
    assert_eq!(state.topmost_modal_descendant(modal1_id), Some(modal2_id));
    state.dispatch(Action::FocusWindow { id: parent_id });
    assert_eq!(state.core.focused_window(), Some(modal2_id));

    // Destroying M2 restores focus to M1; unmodalizing M1 restores focus to P.
    modal2.destroy();
    client.pump(&mut display, &mut state);
    assert!(!state.modal_windows.contains(&modal2_id));
    assert_eq!(state.core.focused_window(), Some(modal1_id));

    modal1.role.unset_modal();
    client.pump(&mut display, &mut state);
    assert!(!state.modal_windows.contains(&modal1_id));
    assert!(!state.has_active_modal_child(parent_id));
    assert_eq!(state.core.focused_window(), Some(parent_id));

    // While session-locked, modal_changed(true) must NOT steal keyboard focus.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    modal1.role.set_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), None);
}

#[test]
fn xdg_dialog_modal_destroy_preserves_fullscreen_parent_with_intervening_window() {
    let (mut display, mut state, mut client) =
        desktop("kylver-xdg-dialog-fs-destroy-test", Size::new(1280, 720));
    let shell = client.shell(6, 6);
    // Create windows in order [P, U, M] where U is an intervening non-fullscreen window.
    let parent = shell.window();
    let p_id = client.map(&mut display, &mut state, &parent);
    let unrelated = shell.window();
    let u_id = client.map(&mut display, &mut state, &unrelated);
    let modal = dialog(&client, &shell, Some(&parent));
    let m_id = client.map(&mut display, &mut state, &modal.window);
    assert_eq!(state.core.window_order(), &[p_id, u_id, m_id]);

    modal.role.set_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), Some(m_id));

    // Fullscreen parent P -> focus redirects to modal M while P stays fullscreen.
    state.dispatch(Action::SetFullscreen {
        id: p_id,
        fullscreen: true,
    });
    assert_eq!(state.core.focused_window(), Some(m_id));
    assert!(state.core.window(p_id).expect("parent").fullscreen);
    assert!(!state.core.window(u_id).expect("unrelated").fullscreen);

    // Destroying focused modal M must restore focus directly to fullscreen parent P without
    // transiently focusing U and kicking P out of fullscreen.
    modal.destroy();
    client.pump(&mut display, &mut state);

    assert!(!state.modal_windows.contains(&m_id));
    assert_eq!(state.core.focused_window(), Some(p_id));
    assert_fullscreen_parent(&state, p_id);
}

fn assert_bell_event(state: &mut KylverState, window: WindowId, count: u64) {
    assert_eq!(state.system_bell_count(), count);
    assert!(state.last_visual_bell().is_some());
    assert_eq!(state.take_pending_bell_event(), Some(Some(window)));
}

fn assert_bell_decay(state: &KylverState, t1: Instant) {
    // Visual bell alpha decays cleanly to 0.0 over VISUAL_BELL_DURATION.
    assert!((state.visual_bell_alpha(t1) - 1.0).abs() < 1e-5);
    assert!(state.visual_bell_alpha(t1 + VISUAL_BELL_DURATION / 2) > 0.4);
    assert_eq!(state.visual_bell_alpha(t1 + VISUAL_BELL_DURATION), 0.0);
}

#[test]
fn xdg_system_bell_rate_limits_marks_unfocused_urgent_and_respects_lock() {
    let (mut display, mut state, mut client) =
        desktop("kylver-system-bell-test", Size::new(1280, 720));
    state.set_system_bell_mode(SystemBellMode::Both);
    let shell = client.shell(6, 6);
    let bell = client.bind::<XdgSystemBellV1>(1);
    let first = shell.window();
    let w1 = client.map(&mut display, &mut state, &first);
    let second = shell.window();
    let w2 = client.map(&mut display, &mut state, &second);
    assert_eq!(state.core.focused_window(), Some(w2));

    // Unfocused window w1 rings over the real Wayland wire -> marks urgent + visual bell pulse.
    bell.ring(Some(&first.surface));
    client.pump(&mut display, &mut state);
    assert!(state.core.window(w1).expect("w1").urgent);
    assert!(!state.core.window(w2).expect("w2").urgent);
    assert_bell_event(&mut state, w1, 1);

    // Immediate second ring from same client within BELL_MIN_INTERVAL is rate-limited.
    bell.ring(Some(&second.surface));
    client.pump(&mut display, &mut state);
    assert_eq!(state.system_bell_count(), 1);
    assert_eq!(state.take_pending_bell_event(), None);

    // Deterministic timestamp tests for rate-limit expiry, focused window, and lock gating.
    let t0 = state.last_visual_bell().expect("bell timestamp");
    let wl2 = state
        .windows
        .get(&w2)
        .and_then(ManagedWindow::wl_surface)
        .expect("w2 surface");
    // Still inside 150ms window -> rejected.
    assert!(!state.ring_system_bell_at(Some(&wl2), t0 + Duration::from_millis(50)));
    // Past 150ms window -> accepted, but focused visible window w2 is NOT marked urgent.
    let t1 = t0 + BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(state.ring_system_bell_at(Some(&wl2), t1));
    assert!(!state.core.window(w2).expect("w2").urgent);
    assert_bell_event(&mut state, w2, 2);
    assert_bell_decay(&state, t1);

    // Session lock suppresses both bell acceptance and visual bell alpha.
    state.dispatch(Action::LockSession);
    let t2 = t1 + BELL_MIN_INTERVAL + Duration::from_millis(10);
    assert!(!state.ring_system_bell_at(None, t2));
    assert_eq!(state.system_bell_count(), 2);
    assert_eq!(state.visual_bell_alpha(t1), 0.0);
}

fn assert_background_modal(state: &KylverState, focused: WindowId, modal: WindowId) {
    assert_eq!(state.core.focused_window(), Some(focused));
    assert!(state.core.window(modal).expect("modal").urgent);
    assert!(state.modal_windows.contains(&modal));
}

#[test]
fn xdg_dialog_background_and_inactive_workspace_modal_cannot_steal_focus_and_marks_urgent() {
    let (mut display, mut state, mut client) =
        desktop("kylver-xdg-dialog-focus-guard-test", Size::new(1600, 900));
    let shell = client.shell(6, 6);
    // Workspace 1: unfocused parent P1, modal child M1, and focused unrelated window U.
    let p1 = shell.window();
    let _p1_id = client.map(&mut display, &mut state, &p1);
    let m1 = dialog(&client, &shell, Some(&p1));
    let m1_id = client.map(&mut display, &mut state, &m1.window);
    let unrelated = shell.window();
    let u_id = client.map(&mut display, &mut state, &unrelated);
    assert_eq!(state.core.focused_window(), Some(u_id));

    // Unfocused app's child M1 calls set_modal() while unrelated U is focused:
    // MUST NOT steal focus from U, and MUST mark M1 urgent instead.
    m1.role.set_modal();
    client.pump(&mut display, &mut state);
    assert_background_modal(&state, u_id, m1_id);

    // Workspace 2: background app P2 + child M2 on inactive workspace 2.
    state.dispatch(Action::SwitchWorkspace(2));
    let p2 = shell.window();
    let _p2_id = client.map(&mut display, &mut state, &p2);
    let m2 = dialog(&client, &shell, Some(&p2));
    let m2_id = client.map(&mut display, &mut state, &m2.window);
    // Switch back to workspace 1 with U focused.
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: u_id });
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.focused_window(), Some(u_id));

    // Background client on inactive workspace 2 calls set_modal():
    // MUST NOT hijack focus or switch workspaces, and MUST mark M2 + workspace 2 urgent.
    m2.role.set_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.active_workspace(), 1);
    assert_background_modal(&state, u_id, m2_id);
    assert!(state.core.workspace_has_urgent(2));
}

#[test]
fn modal_cycles_break_at_the_lowest_id_and_preserve_tails() {
    let pair_raw = |id: WindowId| match id {
        WindowId(1) => Some(WindowId(2)),
        WindowId(2) => Some(WindowId(1)),
        _ => None,
    };
    assert_eq!(resolve_acyclic_modal_parent(WindowId(1), pair_raw), None);
    assert_eq!(
        resolve_acyclic_modal_parent(WindowId(2), pair_raw),
        Some(WindowId(1))
    );

    let triple_raw = |id: WindowId| match id {
        WindowId(10) => Some(WindowId(20)),
        WindowId(20) => Some(WindowId(30)),
        WindowId(30) => Some(WindowId(10)),
        WindowId(40) => Some(WindowId(20)),
        _ => None,
    };
    for (id, expected) in [(10, None), (20, Some(30)), (30, Some(10)), (40, Some(20))] {
        assert_eq!(
            resolve_acyclic_modal_parent(WindowId(id), triple_raw),
            expected.map(WindowId),
            "window {id}"
        );
    }
}

fn assert_modal_close_button(state: &mut KylverState, b_id: WindowId) {
    // B is focusable and its SSD close button routes `close_window: true`.
    let b_rect = Rect::new(320.0, 180.0, 520.0, 340.0);
    state.dispatch(Action::SetFloatingRect {
        id: b_id,
        rect: b_rect,
    });
    state.dispatch(Action::FocusWindow { id: b_id });
    assert_eq!(state.core.focused_window(), Some(b_id));
    settle(state);
    let tokens = state.theme_store.snapshot().tokens.clone();
    let metrics = kylver_ssd::SsdMetrics::from_tokens(&tokens);
    let layout = kylver_ssd::compute_titlebar_layout(
        b_rect.width,
        kylver_ssd::SsdWindowState::Focused,
        &metrics,
    );
    let close_btn = layout.close_button().expect("close button must fit");
    assert_eq!(
        crate::ssd_input::route_ssd_button_press(
            state,
            b_rect.x + close_btn.x + close_btn.width * 0.5,
            b_rect.y + close_btn.y + close_btn.height * 0.5,
            true,
        ),
        crate::ssd_input::SsdPointerOutcome::HandledAction {
            window_id: b_id,
            zone: kylver_ssd::SsdHitZone::ButtonClose,
            action: None,
            start_move: false,
            start_resize: None,
            close_window: true,
        }
    );
}

#[test]
fn xdg_dialog_cyclic_parent_pair_breaks_into_strict_dag_and_stays_closeable() {
    let (mut display, mut state, mut client) =
        desktop("kylver-xdg-dialog-cycle-test", Size::new(1600, 900));
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    let shell = client.shell(6, 6);
    let a = dialog(&client, &shell, None);
    let a_id = client.map(&mut display, &mut state, &a.window);
    let b = dialog(&client, &shell, None);
    let b_id = client.map(&mut display, &mut state, &b.window);
    assert!(a_id < b_id);

    b.window.top.set_parent(Some(&a.window.top));
    a.role.set_modal();
    b.role.set_modal();
    client.pump(&mut display, &mut state);

    assert_eq!(state.modal_parent_window(a_id), None);
    assert_modal_link(&state, a_id, b_id);
    assert_eq!(state.topmost_modal_descendant(b_id), None);
    assert!(!state.has_active_modal_child(b_id));

    assert_modal_close_button(&mut state, b_id);

    // Verify FocusPrev cycling from modal leaf B skips blocked parent A and reaches U.
    let unrelated = shell.window();
    let u_id = client.map(&mut display, &mut state, &unrelated);
    state.dispatch(Action::FocusWindow { id: b_id });
    assert_eq!(state.core.focused_window(), Some(b_id));
    state.dispatch(Action::FocusPrev);
    assert_eq!(
        state.core.focused_window(),
        Some(u_id),
        "FocusPrev from modal B must skip blocked parent A and reach unrelated window U"
    );

    // Attempting a cyclic `A.set_parent(B)` over the wire is rejected by Smithay with
    // `xdg_toplevel::Error::InvalidParent` (never deadlocking the compositor).
    a.window.top.set_parent(Some(&b.window.top));
    let _ = client.conn.flush();
    let _ = display.dispatch_clients(&mut state);
    let _ = display.flush_clients();
    assert_eq!(state.modal_parent_window(a_id), None);
}

#[test]
fn xdg_dialog_unfocused_modal_close_and_unmodal_does_not_steal_focus_from_unrelated_window() {
    let (mut display, mut state, mut client) =
        desktop("kylver-xdg-dialog-restore-guard-test", Size::new(1600, 900));
    let shell = client.shell(6, 6);
    // Parent P + modal M + unrelated window W.
    let parent = shell.window();
    let p_id = client.map(&mut display, &mut state, &parent);
    let modal = dialog(&client, &shell, Some(&parent));
    let m_id = client.map(&mut display, &mut state, &modal.window);
    modal.role.set_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), Some(m_id));

    let unrelated = shell.window();
    let w_id = client.map(&mut display, &mut state, &unrelated);
    state.dispatch(Action::FocusWindow { id: w_id });
    assert_eq!(state.core.focused_window(), Some(w_id));

    // 1. Unfocused modal M calls unset_modal() -> W keeps focus, P dim clears.
    modal.role.unset_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), Some(w_id));
    assert!(!state.has_active_modal_child(p_id));

    // 2. Unfocused modal M re-modalizes (cannot steal focus from W) and then destroys itself ->
    //    W STILL keeps focus!
    modal.role.set_modal();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), Some(w_id));
    assert!(state.has_active_modal_child(p_id));

    modal.destroy();
    client.pump(&mut display, &mut state);
    assert_eq!(state.core.focused_window(), Some(w_id));
    assert!(!state.has_active_modal_child(p_id));
}

#[test]
fn scene_revision_preserves_transient_modal_changes() {
    use kylver_protocol::ipc::SceneTarget;
    let (mut display, mut state, mut client) = desktop("kylver-scene-modal", Size::new(1200, 800));
    let shell = client.shell(6, 6);
    let parent = shell.window();
    let parent_id = client.map(&mut display, &mut state, &parent);
    let child = dialog(&client, &shell, Some(&parent));
    let child_id = client.map(&mut display, &mut state, &child.window);
    let before = state.public_compositor_snapshot();
    assert_eq!(before.blocking_modal, None);
    child.role.set_modal();
    child.role.unset_modal();
    client.pump(&mut display, &mut state);
    let after = state.public_compositor_snapshot();
    assert_eq!(after.blocking_modal, None);
    assert!(after.structural_revision >= before.structural_revision + 2);
    child.role.set_modal();
    client.pump(&mut display, &mut state);
    let active = state.public_compositor_snapshot();
    assert_eq!(
        active.blocking_modal,
        Some(SceneTarget::Window {
            window_id: child_id.0
        })
    );
    let modal = active
        .windows
        .iter()
        .find(|w| w.id == child_id.0)
        .expect("child");
    assert_eq!(modal.modal_parent, Some(parent_id.0));
}
