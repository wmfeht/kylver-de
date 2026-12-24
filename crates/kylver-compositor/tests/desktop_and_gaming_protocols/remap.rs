// SPDX-License-Identifier: MIT

//! Unmap and remap the original role and surface through null-buffer commits.
use super::fixture::{Desktop, Toplevel};
use kylver_compositor::{ssd_input::build_ssd_window_spec, state::KylverState};
use kylver_core::{Action, Size, WindowId};
use smithay::{
    reexports::wayland_server::protocol::wl_surface::WlSurface, wayland::seat::WaylandFocus,
};
use wayland_protocols::xdg::shell::client::xdg_toplevel;

fn keyboard_surface(state: &KylverState) -> Option<WlSurface> {
    state
        .keyboard
        .current_focus()
        .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
}

pub(super) fn reflow(layout_id: &str) {
    let mut desktop = Desktop::with_layout(layout_id);

    // Map W1.
    let w1_window = desktop.app.titled("unmap-w1");
    w1_window.role.set_app_id("org.kylver.unmap.w1".to_owned());
    desktop.map(&w1_window, (700, 800));

    // Map W2 with metadata & min_size hints; W2 receives focus.
    let w2_window = desktop.app.titled("unmap-w2");
    w2_window.role.set_app_id("org.kylver.unmap.w2".to_owned());
    w2_window.role.set_min_size(320, 240);
    desktop.map(&w2_window, (700, 800));
    desktop.settle();

    let w1_id = desktop.find_window_by_title("unmap-w1");
    let w2_id = desktop.find_window_by_title("unmap-w2");
    let w1_wl = desktop.server_surface(w1_id);
    let w2_wl = desktop.server_surface(w2_id);
    assert_initial_focus(&desktop.state, w2_id, &w2_wl, layout_id);
    assert!(
        build_ssd_window_spec(&desktop.state, w2_id, None).is_some(),
        "{layout_id}: W2 must have an SSD spec before unmap"
    );
    assert!(desktop.state.foreign_toplevels.contains(w2_id));
    let w1_rect_before = desktop.frame(w1_id);

    // Unmap W2 by attaching a null buffer and committing (without destroying role object).
    desktop.unmap(&w2_window);
    desktop.settle();
    assert_unmanaged(&desktop.state, w2_id, layout_id);
    assert_remaining_window(&desktop.state, w1_id, &w1_wl, layout_id);
    assert!(
        build_ssd_window_spec(&desktop.state, w2_id, None).is_none(),
        "{layout_id}: unmapped W2 must have no SSD spec"
    );
    let w1_rect_after = desktop.frame(w1_id);
    if layout_id != "kylver.scroll" {
        assert!(
            w1_rect_after.width > w1_rect_before.width + 100.0,
            "{layout_id}: W1 must reflow to fill space freed by W2 (before={}, after={})",
            w1_rect_before.width,
            w1_rect_after.width
        );
    }

    prepare_remap(&mut desktop, &w2_window, w1_id, layout_id);
    // 2) Attach a new non-null buffer and commit -> W2 cleanly remaps into the layout.
    desktop.attach(&w2_window, (700, 800));
    desktop.settle();
    assert_remapped(&desktop, &w2_wl, layout_id);
    if layout_id != "kylver.scroll" {
        let w1_rect_remapped = desktop.frame(w1_id);
        assert!(
            w1_rect_remapped.width < w1_rect_after.width - 100.0,
            "{layout_id}: W1 must re-tile when W2 remaps (alone={}, remapped={})",
            w1_rect_after.width,
            w1_rect_remapped.width
        );
    }

    // Unmap W2 again, then destroy the already-unmapped toplevel -> clean no-op, no panic.
    desktop.unmap(&w2_window);
    assert_eq!(desktop.state.windows.len(), 1);
    w2_window.destroy();
    desktop.pump();
    assert_eq!(desktop.state.windows.len(), 1);
    assert_eq!(desktop.state.core.focused_window(), Some(w1_id));
    assert_eq!(keyboard_surface(&desktop.state), Some(w1_wl));
}

fn assert_initial_focus(state: &KylverState, w2_id: WindowId, w2_wl: &WlSurface, layout_id: &str) {
    assert_eq!(state.windows.len(), 2, "{layout_id}: both W1 and W2 mapped");
    assert_eq!(
        state.core.focused_window(),
        Some(w2_id),
        "{layout_id}: W2 must be focused before unmap"
    );
    assert_eq!(
        keyboard_surface(state),
        Some(w2_wl.clone()),
        "{layout_id}: keyboard focus must be on W2 before unmap"
    );
}

fn assert_unmanaged(state: &KylverState, w2_id: WindowId, layout_id: &str) {
    assert_eq!(
        state.windows.len(),
        1,
        "{layout_id}: W2 must be unmanaged after null-buffer commit"
    );
    assert!(!state.windows.contains_key(&w2_id));
    assert!(state.core.window(w2_id).is_none());
    assert!(
        !state.foreign_toplevels.contains(w2_id),
        "{layout_id}: foreign toplevel handle for unmapped W2 must be removed"
    );
}

fn assert_remaining_window(
    state: &KylverState,
    w1_id: WindowId,
    w1_wl: &WlSurface,
    layout_id: &str,
) {
    assert_eq!(
        state.core.focused_window(),
        Some(w1_id),
        "{layout_id}: focus must move to W1 after W2 unmaps"
    );
    assert_eq!(
        keyboard_surface(state),
        Some(w1_wl.clone()),
        "{layout_id}: keyboard focus must move to W1 after W2 unmaps"
    );
    let visible_ids: Vec<_> = state
        .reconciler
        .visible_windows(&state.core)
        .into_iter()
        .map(|w| w.id)
        .collect();
    assert_eq!(
        visible_ids,
        vec![w1_id],
        "{layout_id}: reconciler visible list must contain only W1"
    );
}

fn prepare_remap(desktop: &mut Desktop, w2_window: &Toplevel, w1_id: WindowId, layout_id: &str) {
    // A redundant null-buffer commit while already unmapped must be a harmless no-op.
    desktop.unmap(w2_window);
    assert_eq!(desktop.state.windows.len(), 1);
    assert_eq!(desktop.state.core.focused_window(), Some(w1_id));

    // Remap W2 via the standard xdg-shell sequence:
    // 1) Initial empty commit -> fresh configure (auto-acked by DesktopClient)
    let configures_before_remap = desktop.app.client.configure_count;
    desktop.commit(w2_window);
    assert!(
        desktop.app.client.configure_count > configures_before_remap,
        "{layout_id}: remapping W2 via initial commit must deliver a fresh configure"
    );
    assert_eq!(
        desktop.state.windows.len(),
        1,
        "{layout_id}: W2 must stay out of layout until it commits a non-null buffer"
    );
    assert_eq!(desktop.state.core.focused_window(), Some(w1_id));
}

fn assert_remapped(desktop: &Desktop, w2_wl: &WlSurface, layout_id: &str) {
    assert_eq!(
        desktop.state.windows.len(),
        2,
        "{layout_id}: W2 must remap cleanly after attaching a new buffer"
    );
    let w2_remapped_id = desktop.find_window_by_title("unmap-w2");
    assert_metadata(&desktop.state, w2_remapped_id);
    assert_eq!(
        desktop.state.core.focused_window(),
        Some(w2_remapped_id),
        "{layout_id}: remapped W2 must regain focus"
    );
    assert_eq!(
        keyboard_surface(&desktop.state),
        Some(w2_wl.clone()),
        "{layout_id}: remapped W2 must regain keyboard focus"
    );
    assert!(desktop.state.foreign_toplevels.contains(w2_remapped_id));
    assert!(build_ssd_window_spec(&desktop.state, w2_remapped_id, None).is_some());
}

fn assert_metadata(state: &KylverState, w2_remapped_id: WindowId) {
    let remapped_win = state.core.window(w2_remapped_id).expect("remapped w2");
    assert_eq!(remapped_win.title, "unmap-w2");
    assert_eq!(remapped_win.app_id, "org.kylver.unmap.w2");
    assert_eq!(remapped_win.size_hints.min_width, 320);
    assert_eq!(remapped_win.size_hints.min_height, 240);
}

pub(super) fn modal_with_renderer_buffers() {
    let (display, state, _tmp) = Desktop::start(
        "wayland-unmap-renderer-buffers",
        Size::new(1600, 900),
        true,
        None,
    );

    let mut desktop = Desktop::connect(display, state, _tmp);

    // 1. Initial empty commit before buffer attach must NOT trigger spurious unmap.
    let p_window = desktop.app.titled("parent-win");
    let cfgs_before_initial = desktop.app.client.configure_count;
    desktop.commit(&p_window);
    assert_eq!(
        desktop.state.windows.len(),
        1,
        "initial empty commit must not unmap a newly created toplevel"
    );
    assert!(desktop.app.client.configure_count > cfgs_before_initial);
    desktop.attach(&p_window, (800, 600));
    let parent_id = desktop.find_window_by_title("parent-win");

    // 2. Create modal child M with `set_parent(P)` + `set_modal()`, map a single buffer frame.
    let m_window = desktop.app.titled("modal-child");
    m_window.role.set_parent(Some(&p_window.role));
    let m_dlg = desktop.app.dialog(&m_window);
    m_dlg.set_modal();
    desktop.map(&m_window, (360, 220));
    let m_id = desktop.find_window_by_title("modal-child");
    assert!(desktop.state.modal_windows.contains(&m_id));
    assert_eq!(desktop.state.core.focused_window(), Some(m_id));

    // 3. Unmap M after a single buffer commit with `track_renderer_buffers = true` -> M is
    //    unmanaged, removed from modal_windows, and focus returns to parent P.
    desktop.unmap(&m_window);
    assert_eq!(desktop.state.windows.len(), 1);
    assert!(!desktop.state.modal_windows.contains(&m_id));
    assert_eq!(desktop.state.core.focused_window(), Some(parent_id));

    // 4. Remap M (empty commit -> fresh configure -> buffer attach) -> M regains modal + parent!
    let cfgs_before_remap = desktop.app.client.configure_count;
    desktop.commit(&m_window);
    assert!(
        desktop.app.client.configure_count > cfgs_before_remap,
        "remap initial commit with track_renderer_buffers=true must send a fresh configure"
    );
    desktop.attach(&m_window, (360, 220));
    let m_remapped = desktop.find_window_by_title("modal-child");
    assert_eq!(desktop.state.windows.len(), 2);
    assert_modal_restored(&desktop.state, m_remapped);
}

fn assert_modal_restored(state: &KylverState, m_remapped: WindowId) {
    assert!(
        state.modal_windows.contains(&m_remapped),
        "remapped modal dialog must preserve xdg_dialog_v1 modal state"
    );
    assert_eq!(state.core.focused_window(), Some(m_remapped));
    assert!(
        state
            .core
            .window(m_remapped)
            .expect("remapped modal")
            .floating,
        "remapped modal dialog must stay floating"
    );
}

#[test]
fn client_maximize_before_and_after_initial_remap_commit_stays_tiled() {
    let mut desktop = Desktop::with_layout("kylver.dwindle");
    let win = desktop.app.titled("remap-tiled");
    desktop.map(&win, (640, 480));
    desktop.unmap(&win);
    let before = desktop.app.client.configure_count;
    win.role.set_maximized();
    desktop.pump();
    assert_eq!(desktop.app.client.configure_count, before);
    desktop.commit(&win);
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    let tiled = u32::from(xdg_toplevel::State::TiledLeft);
    assert_eq!(desktop.app.client.configure_count, before + 1);
    assert!(!desktop.app.states(&win).contains(&maximized));
    assert!(desktop.app.states(&win).contains(&tiled));
    win.role.set_maximized();
    desktop.pump();
    assert_eq!(desktop.app.client.configure_count, before + 2);
    assert!(!desktop.app.states(&win).contains(&maximized));
    assert!(desktop.app.states(&win).contains(&tiled));
    desktop.attach(&win, (640, 480));
    let id = desktop.find_window_by_title("remap-tiled");
    let remapped = desktop.state.core.window(id).expect("remapped");
    assert!(remapped.configured_tiled && !remapped.maximized);
    assert!(!desktop.app.states(&win).contains(&maximized));
}

#[test]
fn client_maximize_on_remap_follows_the_parent_workspace() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let parent = desktop.app.titled("parent");
    desktop.map(&parent, (640, 480));
    let child = desktop.app.titled("child");
    desktop.map(&child, (320, 240));
    desktop.unmap(&child);
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop
        .state
        .dispatch(Action::SetWorkspaceLayout("kylver.floating".into()));
    child.role.set_maximized();
    child.role.set_parent(Some(&parent.role));
    desktop.commit(&child);
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    assert!(!desktop.app.states(&child).contains(&maximized));
    desktop.attach(&child, (320, 240));
    let id = desktop.find_window_by_title("child");
    let remapped = desktop.state.core.window(id).expect("child");
    assert_eq!(remapped.workspace, 1);
    assert!(!remapped.maximized);
}

#[test]
fn client_maximize_on_remap_honors_a_floating_modal_on_a_tiling_workspace() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let parent = desktop.app.toplevel();
    desktop.map(&parent, (640, 480));
    let child = desktop.app.titled("modal");
    child.role.set_parent(Some(&parent.role));
    let dialog = desktop.app.dialog(&child);
    dialog.set_modal();
    desktop.map(&child, (320, 240));
    desktop.unmap(&child);
    child.role.set_maximized();
    desktop.commit(&child);
    let maximized = u32::from(xdg_toplevel::State::Maximized);
    assert!(desktop.app.states(&child).contains(&maximized));
    desktop.attach(&child, (1600, 900));
    let id = desktop.find_window_by_title("modal");
    let remapped = desktop.state.core.window(id).expect("modal");
    assert!(remapped.floating && remapped.maximized);
    let original = remapped.pre_maximize_floating_rect.expect("restore rect");
    child.role.unset_maximized();
    desktop.pump();
    assert_eq!(desktop.frame(id), original);
}

pub(super) fn pre_remap_requests() {
    let mut desktop = Desktop::with_layout("kylver.floating");

    // Map then unmap a toplevel via null-buffer commit.
    let win = desktop.app.titled("remap-state-win");
    desktop.map(&win, (640, 480));
    assert_eq!(desktop.state.windows.len(), 1);

    desktop.unmap(&win);
    assert!(desktop.state.windows.is_empty());

    request_maximize(&mut desktop, &win);
    change_fullscreen(&mut desktop, &win);
    desktop.attach(&win, (1600, 900));
    let remapped_id = desktop.find_window_by_title("remap-state-win");
    let win = desktop
        .state
        .core
        .window(remapped_id)
        .expect("remapped window");
    assert!(
        win.fullscreen,
        "remapped window must honor pre-remap set_fullscreen request"
    );
    assert!(
        !win.maximized,
        "remapped window must honor pre-remap unset_maximized request"
    );
}

fn request_maximize(desktop: &mut Desktop, win: &Toplevel) {
    let maximized_state = xdg_toplevel::State::Maximized as u32;
    // 1. Requesting set_maximized BEFORE the remap initial commit must NOT send a premature
    //    configure, and the initial remap commit MUST advertise Maximized immediately.
    let cfgs_before = desktop.app.client.configure_count;
    win.role.set_maximized();
    desktop.pump();
    assert_eq!(
        desktop.app.client.configure_count, cfgs_before,
        "set_maximized while unmapped before initial commit must not emit a premature configure"
    );

    desktop.commit(win);
    assert_eq!(
        desktop.app.client.configure_count,
        cfgs_before + 1,
        "initial remap commit must emit exactly one configure"
    );
    assert!(
        desktop.app.states(win).contains(&maximized_state),
        "initial remap configure must immediately advertise Maximized, got {:?}",
        desktop.app.states(win)
    );
}

fn change_fullscreen(desktop: &mut Desktop, win: &Toplevel) {
    let maximized_state = xdg_toplevel::State::Maximized as u32;
    let fullscreen_state = xdg_toplevel::State::Fullscreen as u32;
    // 2. Requesting fullscreen / unfullscreen / unset_maximized BETWEEN initial remap commit
    //    and buffer attach must each emit a configure reply reflecting the updated state.
    let cfgs_after_initial = desktop.app.client.configure_count;
    win.role.set_fullscreen(None);
    desktop.pump();
    assert_eq!(
        desktop.app.client.configure_count,
        cfgs_after_initial + 1,
        "set_fullscreen after initial remap commit must emit a configure reply"
    );
    assert!(
        desktop.app.states(win).contains(&fullscreen_state),
        "configure reply must advertise Fullscreen, got {:?}",
        desktop.app.states(win)
    );

    let cfgs_after_fs = desktop.app.client.configure_count;
    win.role.unset_fullscreen();
    desktop.pump();
    assert_eq!(
        desktop.app.client.configure_count,
        cfgs_after_fs + 1,
        "unset_fullscreen after initial remap commit must emit a configure reply"
    );
    assert!(
        !desktop.app.states(win).contains(&fullscreen_state)
            && desktop.app.states(win).contains(&maximized_state),
        "configure reply after unset_fullscreen must clear Fullscreen while keeping Maximized, got {:?}",
        desktop.app.states(win)
    );

    let cfgs_after_unfs = desktop.app.client.configure_count;
    win.role.unset_maximized();
    desktop.pump();
    assert_eq!(desktop.app.client.configure_count, cfgs_after_unfs + 1);
    assert!(
        !desktop.app.states(win).contains(&maximized_state),
        "configure reply after unset_maximized must clear Maximized, got {:?}",
        desktop.app.states(win)
    );

    // Request fullscreen again before buffer attach and verify the remapped window is fullscreen.
    let cfgs_before_final_fs = desktop.app.client.configure_count;
    win.role.set_fullscreen(None);
    desktop.pump();
    assert_eq!(desktop.app.client.configure_count, cfgs_before_final_fs + 1);
    assert!(desktop.app.states(win).contains(&fullscreen_state));
}
