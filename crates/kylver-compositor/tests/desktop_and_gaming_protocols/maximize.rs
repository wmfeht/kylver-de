// SPDX-License-Identifier: MIT

use super::fixture::{Desktop, Toplevel};
use kylver_core::{Action, CloseOverviewMode, DecorationStyle, Rect, Size, WindowId};
use wayland_protocols::xdg::shell::client::xdg_toplevel::State;

#[path = "maximize/activation.rs"]
mod activation;

fn background_parent(floating: bool) -> (Desktop, Toplevel) {
    let (parent_layout, active_layout) = if floating {
        ("kylver.floating", "kylver.master")
    } else {
        ("kylver.master", "kylver.floating")
    };
    let mut desktop = Desktop::with_layout(parent_layout);
    let parent = desktop.app.titled("parent");
    desktop.map(&parent, (640, 480));
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop
        .state
        .dispatch(Action::SetWorkspaceLayout(active_layout.into()));
    (desktop, parent)
}

#[test]
fn client_maximize_under_fullscreen_follows_tiled_parent() {
    check_fullscreen_parent(false);
}

#[test]
fn client_maximize_under_fullscreen_follows_floating_parent() {
    check_fullscreen_parent(true);
}

fn check_fullscreen_parent(floating: bool) {
    let (mut desktop, parent) = background_parent(floating);
    let child = desktop.app.titled("child");
    child.role.set_maximized();
    child.role.set_fullscreen(None);
    child.role.set_parent(Some(&parent.role));
    desktop.map(&child, (1600, 900));
    let id = desktop.find_window_by_title("child");
    let window = desktop.state.core.window(id).expect("fullscreen child");
    assert!(window.fullscreen);
    assert_eq!(window.maximized, floating);
    let states = desktop.app.states(&child);
    assert!(states.contains(&State::Fullscreen.into()));
    assert!(!states.contains(&State::Maximized.into()));

    child.role.unset_fullscreen();
    desktop.pump();
    let states = desktop.app.states(&child);
    assert!(!states.contains(&State::Fullscreen.into()));
    assert_eq!(states.contains(&State::Maximized.into()), floating);
    assert_eq!(states.contains(&State::TiledLeft.into()), !floating);
    desktop.state.dispatch(Action::SwitchWorkspace(1));
    desktop.pump();
    let restored = desktop.state.core.window(id).expect("restored child");
    assert!(!restored.fullscreen);
    assert_eq!(restored.maximized, floating);
}

#[test]
fn client_maximize_hidden_unset_configures_restored_content_before_commit() {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let (win, id, rect) = maximized_float(&mut desktop);
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop.pump();
    desktop.app.clear_configures(&win);
    win.role.unset_maximized();
    desktop.pump();
    let reply = desktop.app.last_configure(&win).expect("hidden restore");
    // A hidden window uses unfocused SSD insets.
    let content = desktop.insets(id).content_rect(rect);
    assert!(content.height < rect.height);
    desktop.attach(&win, reply);
    desktop.state.dispatch(Action::SwitchWorkspace(1));
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
    assert_eq!(
        reply,
        (content.width.round() as i32, content.height.round() as i32)
    );
}

#[test]
fn client_maximize_repeated_modal_placement_preserves_client_restore() {
    check_modal_restore(false);
}

#[test]
fn client_maximize_repeated_modal_placement_preserves_user_restore() {
    check_modal_restore(true);
}

fn check_modal_restore(user: bool) {
    let mut desktop = Desktop::with_layout("kylver.master");
    let parent = desktop.app.toplevel();
    desktop.map(&parent, (640, 480));
    let child = desktop.app.titled("modal");
    let dialog = desktop.app.dialog(&child);
    dialog.set_modal();
    desktop.commit(&child);
    let id = desktop.find_window_by_title("modal");
    let rect = desktop.frame(id);
    assert!(rect.width < 1600.0);
    if user {
        desktop.state.dispatch(Action::FocusWindow { id });
        desktop.state.dispatch(Action::ToggleMaximize);
    } else {
        child.role.set_maximized();
    }
    child.role.set_parent(Some(&parent.role));
    desktop.map(&child, (1600, 900));
    let modal = desktop.state.core.window(id).expect("modal");
    assert!(modal.floating && modal.maximized);
    assert_eq!(modal.pre_maximize_floating_rect, Some(rect));
    child.role.unset_maximized();
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
}

#[test]
fn client_maximize_overview_rescue_uses_tiled_destination() {
    check_rescue(false);
}

#[test]
fn client_maximize_overview_rescue_uses_floating_destination() {
    check_rescue(true);
}

fn check_rescue(floating: bool) {
    let (mut desktop, parent) = background_parent(floating);
    let parent_id = desktop.find_window_by_title("parent");
    desktop.state.dispatch(Action::OpenOverview);
    assert!(desktop.state.close_window(parent_id));
    let child = desktop.app.titled("rescue");
    child.role.set_maximized();
    child.role.set_parent(Some(&parent.role));
    desktop.map(&child, (640, 480));
    let id = desktop.find_window_by_title("rescue");
    assert!(!desktop.state.core.is_overview_active());
    assert_eq!(desktop.state.core.focused_window(), Some(id));
    let rescued = desktop.state.core.window(id).expect("rescued");
    assert_eq!(rescued.workspace, 1);
    assert_eq!(rescued.maximized, floating);
    let states = desktop.app.states(&child);
    assert_eq!(states.contains(&State::Maximized.into()), floating);
    assert_eq!(states.contains(&State::TiledLeft.into()), !floating);
}

#[test]
fn client_maximize_late_modal_preserves_floating_layout_restore() {
    check_late_modal(false);
}

#[test]
fn client_maximize_late_modal_preserves_user_floating_layout_restore() {
    check_late_modal(true);
}

fn check_late_modal(user: bool) {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let win = desktop.app.titled("promoted");
    desktop.commit(&win);
    let id = desktop.find_window_by_title("promoted");
    let rect = Rect::new(150.0, 80.0, 640.0, 480.0);
    desktop
        .state
        .dispatch(Action::UpdateFloatingRect { id, rect });
    let implicit = desktop.state.core.window(id).expect("implicit float");
    assert!(!implicit.floating);
    if user {
        desktop.state.dispatch(Action::FocusWindow { id });
        desktop.state.dispatch(Action::ToggleMaximize);
    } else {
        win.role.set_maximized();
    }
    desktop.pump();
    let saved = desktop.state.core.window(id).expect("maximized");
    assert_eq!(saved.pre_maximize_floating_rect, Some(rect));
    let dialog = desktop.app.dialog(&win);
    dialog.set_modal();
    desktop.attach(&win, (1600, 900));
    let modal = desktop.state.core.window(id).expect("modal");
    assert!(modal.floating && modal.maximized);
    assert_eq!(modal.pre_maximize_floating_rect, Some(rect));
    win.role.unset_maximized();
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
}

fn maximized_float(desktop: &mut Desktop) -> (Toplevel, WindowId, Rect) {
    let win = desktop.app.titled("floating");
    desktop.map(&win, (640, 480));
    let id = desktop.find_window_by_title("floating");
    let rect = Rect::new(150.0, 80.0, 640.0, 480.0);
    desktop.state.dispatch(Action::SetFloatingRect { id, rect });
    win.role.set_maximized();
    desktop.pump();
    desktop.attach(&win, desktop.app.last_configure(&win).expect("maximized"));
    (win, id, rect)
}

#[test]
fn client_maximize_hidden_restore_ignores_stale_buffer_until_ack() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let (win, id, rect) = maximized_float(&mut desktop);
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop.pump();
    let old = desktop.app.last_configure(&win).expect("old size");
    desktop.app.client.defer_ack = true;
    desktop.app.clear_configures(&win);
    win.role.unset_maximized();
    desktop.pump();
    let reply = desktop.app.last_configure(&win).expect("restore");
    assert_ne!(old, reply);
    desktop.attach(&win, old);
    let hidden = desktop.state.core.window(id).expect("hidden");
    assert_eq!(hidden.floating_rect, Some(rect));
    desktop.app.resume_acks(&win);
    desktop.attach(&win, reply);
    desktop.state.dispatch(Action::SwitchWorkspace(1));
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
}

#[test]
fn client_maximize_restore_during_overview_uses_normal_frame() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let (win, id, rect) = maximized_float(&mut desktop);
    win.role.set_fullscreen(None);
    desktop.pump();
    desktop.state.dispatch(Action::OpenOverview);
    assert!(desktop.state.core.is_overview_active());
    win.role.unset_maximized();
    desktop.pump();
    assert!(desktop.app.states(&win).contains(&State::Fullscreen.into()));
    desktop.app.clear_configures(&win);
    win.role.unset_fullscreen();
    desktop.pump();
    let reply = desktop.app.last_configure(&win).expect("overview restore");
    desktop.attach(&win, reply);
    assert!(desktop.state.core.is_overview_active());
    desktop.state.dispatch(Action::ToggleOverview);
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
}

#[test]
fn client_maximize_restore_during_peer_move_uses_normal_frame() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let peer = desktop.app.titled("peer");
    desktop.map(&peer, (400, 300));
    let peer_id = desktop.find_window_by_title("peer");
    let (win, id, rect) = maximized_float(&mut desktop);
    let expected = content_size(&desktop, id, rect);
    desktop.state.dispatch(Action::BeginMove {
        window: peer_id,
        pointer: (50.0, 50.0),
    });
    assert_eq!(desktop.state.core.grabbed_window(), Some(peer_id));
    desktop.app.clear_configures(&win);
    win.role.unset_maximized();
    desktop.pump();
    let reply = desktop.app.last_configure(&win).expect("move restore");
    assert!(desktop.app.states(&win).contains(&State::Activated.into()));
    assert_eq!(reply, expected);
    desktop.attach(&win, reply);
    assert_eq!(desktop.state.core.grabbed_window(), Some(peer_id));
    desktop.state.dispatch(Action::EndGrab);
    desktop.pump();
    assert_eq!(desktop.frame(id), rect);
}

#[test]
fn client_maximize_fullscreen_remap_initial_reply_prefers_fullscreen() {
    let (mut desktop, parent) = background_parent(true);
    let win = remap_fullscreen(&mut desktop, &parent);
    assert_fullscreen_only(&desktop, &win);
}

#[test]
fn client_maximize_fullscreen_remap_hidden_registration_preserves_both_requests() {
    let (mut desktop, parent) = background_parent(true);
    let win = remap_fullscreen(&mut desktop, &parent);
    desktop.attach(&win, (1600, 900));
    let id = desktop.find_window_by_title("remap");
    let child = desktop.state.core.window(id).expect("remap");
    assert_eq!(child.workspace, 1);
    assert!(child.fullscreen && child.maximized);
    assert_fullscreen_only(&desktop, &win);
    win.role.unset_fullscreen();
    desktop.pump();
    let states = desktop.app.states(&win);
    assert!(states.contains(&State::Maximized.into()));
    assert!(!states.contains(&State::Fullscreen.into()));
}

fn remap_fullscreen(desktop: &mut Desktop, parent: &Toplevel) -> Toplevel {
    let win = desktop.app.titled("remap");
    desktop.map(&win, (640, 480));
    desktop.unmap(&win);
    desktop.app.clear_configures(&win);
    win.role.set_maximized();
    win.role.set_fullscreen(None);
    win.role.set_parent(Some(&parent.role));
    desktop.commit(&win);
    assert!(desktop.app.last_configure(&win).is_some());
    win
}

fn assert_fullscreen_only(desktop: &Desktop, win: &Toplevel) {
    let states = desktop.app.states(win);
    assert!(states.contains(&State::Fullscreen.into()));
    assert!(!states.contains(&State::Maximized.into()));
    assert!(!states.contains(&State::TiledLeft.into()));
}

#[test]
fn client_maximize_geometry_only_allows_relocation_until_first_buffer() {
    let (mut desktop, parent) = background_parent(true);
    let child = desktop.app.titled("geometry");
    child.role.set_maximized();
    child.xdg.set_window_geometry(0, 0, 640, 480);
    desktop.commit(&child);
    child.role.set_parent(Some(&parent.role));
    desktop.attach(&child, (640, 480));
    let id = desktop.find_window_by_title("geometry");
    let placed = desktop.state.core.window(id).expect("placed");
    assert_eq!(placed.workspace, 1);
    assert!(placed.maximized);
    let peer = desktop.app.toplevel();
    desktop.map(&peer, (640, 480));
    child.role.set_parent(Some(&peer.role));
    desktop.pump();
    assert_eq!(desktop.state.core.window(id).expect("mapped").workspace, 1);
}

fn content_size(desktop: &Desktop, id: WindowId, frame: Rect) -> (i32, i32) {
    let content = desktop.insets(id).content_rect(frame);
    (content.width.round() as i32, content.height.round() as i32)
}

#[test]
fn client_maximize_hidden_tiled_replies_use_saved_slot() {
    check_hidden_slot(Desktop::with_layout("kylver.master"));
}

#[test]
fn client_maximize_hidden_tiled_replies_subtract_ssd_from_saved_slot() {
    check_hidden_slot(bordered_desktop());
}

fn bordered_desktop() -> Desktop {
    let (display, mut state, _tmp) = Desktop::start(
        "hidden-slot",
        Size::new(1600, 900),
        true,
        Some("kylver.master"),
    );
    // The built-in border reserves client space; Luau borders draw outside it.
    state.decoration_registry = kylver_luau::DecorationPluginRegistry::discover(Vec::new(), None);
    Desktop::connect(display, state, _tmp)
}

fn check_hidden_slot(mut desktop: Desktop) {
    let peer = desktop.app.toplevel();
    desktop.map(&peer, (640, 480));
    let win = desktop.app.titled("slot");
    desktop.map(&win, (640, 480));
    let id = desktop.find_window_by_title("slot");
    let slot = desktop.frame(id);
    assert!(slot.width < 1600.0);
    desktop.state.dispatch(Action::ToggleMaximize);
    desktop.pump();
    assert!(desktop.app.states(&win).contains(&State::Maximized.into()));
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop.pump();
    let expected = content_size(&desktop, id, slot);
    if desktop.state.track_renderer_buffers {
        assert!(expected.0 < slot.width.round() as i32);
    }
    for maximize in [false, true] {
        desktop.app.clear_configures(&win);
        if maximize {
            win.role.set_maximized();
        } else {
            win.role.unset_maximized();
        }
        desktop.pump();
        let states = desktop.app.states(&win);
        assert!(states.contains(&State::TiledLeft.into()));
        assert!(!states.contains(&State::Maximized.into()));
        assert_eq!(desktop.app.last_configure(&win), Some(expected));
        let hidden = desktop.state.core.window(id).expect("hidden");
        assert!(hidden.configured_tiled && !hidden.configured_maximized);
        assert_eq!(hidden.configured_size.width, slot.width.round() as i32);
    }
}

#[test]
fn client_maximize_overview_cancel_corrects_acknowledged_fallback() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let win = desktop.app.titled("behind");
    desktop.map(&win, (640, 480));
    let id = desktop.find_window_by_title("behind");
    let rect = Rect::new(150.0, 80.0, 640.0, 480.0);
    desktop.state.dispatch(Action::SetFloatingRect { id, rect });
    let peer = desktop.app.titled("focused");
    desktop.map(&peer, (640, 480));
    let peer_id = desktop.find_window_by_title("focused");
    assert_eq!(desktop.state.core.focused_window(), Some(peer_id));
    let restored = content_size(&desktop, id, rect);
    desktop.attach(&win, restored);
    desktop.state.dispatch(Action::OpenOverview);
    win.role.set_maximized();
    desktop.pump();
    let large = desktop.app.last_configure(&win).expect("overview maximize");
    assert!(large.0 > restored.0);
    assert!(desktop.app.states(&win).contains(&State::Maximized.into()));

    // The large configure is acknowledged, but its buffer arrives after cancellation.
    desktop.app.client.defer_ack = true;
    desktop.app.clear_configures(&win);
    desktop.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    desktop.pump();
    assert_eq!(desktop.state.core.focused_window(), Some(peer_id));
    assert!(!desktop.state.core.window(id).expect("restored").maximized);
    assert_eq!(desktop.app.last_configure(&win), Some(restored));
    let states = desktop.app.states(&win);
    assert!(!states.contains(&State::Maximized.into()));
    assert!(!states.contains(&State::TiledLeft.into()));
    assert!(desktop.app.states(&peer).contains(&State::Activated.into()));
    desktop.attach(&win, large);
    assert_eq!(desktop.frame(id), rect);
    desktop.app.resume_acks(&win);
    desktop.attach(&win, restored);
    assert_eq!(desktop.frame(id), rect);
    assert_eq!(desktop.app.last_configure(&win), Some(restored));
    assert!(!desktop.app.states(&win).contains(&State::Maximized.into()));
}

fn tabbed_scroll() -> (Desktop, Toplevel, WindowId, Toplevel) {
    let (display, state, _tmp) =
        Desktop::start("tabbed", Size::new(1600, 900), false, Some("kylver.scroll"));
    let mut desktop = Desktop::connect(display, state, _tmp);
    let peer = desktop.app.toplevel();
    desktop.map(&peer, (640, 480));
    let tab = desktop.app.titled("active-tab");
    desktop.map(&tab, (640, 480));
    let id = desktop.find_window_by_title("active-tab");
    for command in ["consume_or_expel_left", "toggle_column_tabbed_display"] {
        desktop.state.dispatch(Action::LayoutCommand {
            command: command.into(),
            args: Default::default(),
        });
    }
    desktop.pump();
    let active = desktop.state.core.window(id).expect("active tab");
    assert_eq!(active.desired_pose.decorations, DecorationStyle::TabStrip);
    assert!(!active.desired_pose.hidden);
    (desktop, tab, id, peer)
}

#[test]
fn client_maximize_overview_cancel_keeps_scroll_tab_content_size() {
    let (mut desktop, tab, id, _peer) = tabbed_scroll();
    let frame = desktop.frame(id);
    let expected = content_size(&desktop, id, frame);
    assert!(expected.1 < frame.height.round() as i32);
    desktop.state.dispatch(Action::OpenOverview);
    desktop.app.clear_configures(&tab);
    tab.role.set_maximized();
    desktop.pump();
    let states = desktop.app.states(&tab);
    assert!(states.contains(&State::TiledLeft.into()));
    assert!(!states.contains(&State::Maximized.into()));
    assert_eq!(desktop.app.last_configure(&tab), Some(expected));
    desktop.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    desktop.pump();
    assert_eq!(desktop.app.last_configure(&tab), Some(expected));
    desktop.attach(&tab, expected);
    assert_eq!(desktop.frame(id), frame);
    assert_eq!(content_size(&desktop, id, desktop.frame(id)), expected);
    assert!(!desktop.app.states(&tab).contains(&State::Maximized.into()));
}

#[test]
fn client_maximize_hidden_scroll_tab_recovers_strip_after_fullscreen() {
    let (mut desktop, tab, id, _peer) = tabbed_scroll();
    let frame = desktop.frame(id);
    let expected = content_size(&desktop, id, frame);
    assert!(expected.1 < frame.height.round() as i32);
    tab.role.set_fullscreen(None);
    desktop.pump();
    assert_fullscreen_only(&desktop, &tab);
    assert_eq!(desktop.app.last_configure(&tab), Some((1600, 900)));
    desktop.state.dispatch(Action::SwitchWorkspace(2));
    desktop.pump();
    // The decoration plan owns the border when a plugin is loaded; otherwise the legacy strip
    // uses the unfocused border width.
    let tokens = desktop.state.theme_store.snapshot().tokens.clone();
    let metrics = kylver_ssd::SsdMetrics::from_tokens(&tokens);
    let metrics = if desktop.state.decoration_registry.is_plugin_loaded() {
        metrics.without_border()
    } else {
        metrics
    };
    let content = metrics
        .insets(
            DecorationStyle::TabStrip,
            kylver_ssd::SsdWindowState::Normal,
        )
        .content_rect(frame);
    let hidden = (content.width.round() as i32, content.height.round() as i32);
    desktop.app.clear_configures(&tab);
    tab.role.unset_fullscreen();
    desktop.pump();
    assert_eq!(desktop.app.last_configure(&tab), Some(hidden));
    desktop.app.clear_configures(&tab);
    tab.role.set_maximized();
    desktop.pump();
    assert_eq!(desktop.app.last_configure(&tab), Some(hidden));
    assert!(desktop.app.states(&tab).contains(&State::TiledLeft.into()));
    desktop.state.dispatch(Action::SwitchWorkspace(1));
    desktop.pump();
    assert_eq!(content_size(&desktop, id, desktop.frame(id)), expected);
    assert_eq!(desktop.app.last_configure(&tab), Some(expected));
}

#[test]
fn client_maximize_scroll_tab_reconfigures_when_strip_disappears() {
    let (mut desktop, tab, id, peer) = tabbed_scroll();
    let frame = desktop.frame(id);
    let with_strip = content_size(&desktop, id, frame);
    tab.role.set_maximized();
    desktop.pump();
    assert_eq!(desktop.app.last_configure(&tab), Some(with_strip));
    peer.destroy();
    desktop.pump();
    assert_eq!(desktop.frame(id), frame);
    let without_strip = content_size(&desktop, id, frame);
    assert!(without_strip.1 > with_strip.1);
    assert_eq!(desktop.app.last_configure(&tab), Some(without_strip));
}
