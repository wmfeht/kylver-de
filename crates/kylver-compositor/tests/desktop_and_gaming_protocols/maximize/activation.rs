// SPDX-License-Identifier: MIT

//! Client sizes follow the activation advertised to the surface while focus changes are suppressed.

use super::*;

#[test]
fn client_maximize_overview_restore_commits_after_focus_returns() {
    check_overview_restore(true);
}

#[test]
fn client_maximize_overview_restore_commits_while_peer_has_focus() {
    check_overview_restore(false);
}

fn check_overview_restore(commit_after_cancel: bool) {
    let mut desktop = Desktop::with_layout("kylver.master");
    let (win, id, rect) = maximized_float(&mut desktop);
    let expected = content_size(&desktop, id, rect);
    desktop.state.dispatch(Action::OpenOverview);
    let peer = desktop.app.titled("new peer");
    desktop.map(&peer, (400, 300));
    let peer_id = desktop.find_window_by_title("new peer");
    assert_eq!(desktop.state.core.focused_window(), Some(peer_id));
    assert!(desktop.state.core.window(id).expect("floating").activated);
    desktop.app.clear_configures(&win);
    desktop.app.client.defer_ack = true;
    win.role.unset_maximized();
    desktop.pump();
    let reply = desktop.app.last_configure(&win).expect("overview restore");
    let states = desktop.app.states(&win);
    assert!(states.contains(&State::Activated.into()));
    assert!(!states.contains(&State::Maximized.into()));
    if !commit_after_cancel {
        desktop.app.resume_acks(&win);
        desktop.attach(&win, reply);
        let restored = desktop.state.core.window(id).expect("restored");
        assert_eq!(restored.floating_rect, Some(rect));
    }
    desktop.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    desktop.pump();
    assert_eq!(desktop.state.core.focused_window(), Some(id));
    if commit_after_cancel {
        desktop.app.resume_acks(&win);
        desktop.attach(&win, reply);
    }
    assert_eq!(desktop.frame(id), rect);
    assert_eq!(reply, expected);
    assert_eq!(desktop.app.last_configure(&win), Some(expected));
}

#[test]
fn client_maximize_overview_restore_focus_changes_between_reply_and_commit() {
    let mut desktop = Desktop::with_layout("kylver.master");
    let (win, id, rect) = maximized_float(&mut desktop);
    let expected = content_size(&desktop, id, rect);
    desktop.state.dispatch(Action::OpenOverview);
    win.role.unset_maximized();
    desktop.pump();
    assert_eq!(desktop.app.last_configure(&win), Some(expected));
    let peer = desktop.app.titled("late peer");
    desktop.map(&peer, (400, 300));
    assert_ne!(desktop.state.core.focused_window(), Some(id));
    assert!(desktop.app.states(&win).contains(&State::Activated.into()));
    desktop.attach(&win, expected);
    let restored = desktop.state.core.window(id).expect("restored");
    assert_eq!(restored.floating_rect, Some(rect));
}

#[test]
fn client_maximize_overview_restore_keeps_unadvertised_focus_inactive() {
    let mut desktop = Desktop::with_layout("kylver.floating");
    let (win, id, rect) = maximized_float(&mut desktop);
    let peer = desktop.app.titled("origin");
    desktop.map(&peer, (400, 300));
    let peer_id = desktop.find_window_by_title("origin");
    let expected = content_size(&desktop, id, rect);
    assert!(!desktop.app.states(&win).contains(&State::Activated.into()));
    desktop.state.dispatch(Action::OpenOverview);
    desktop.state.dispatch(Action::FocusWindow { id });
    assert_eq!(desktop.state.core.focused_window(), Some(id));
    desktop.app.clear_configures(&win);
    win.role.unset_maximized();
    desktop.pump();
    let reply = desktop.app.last_configure(&win).expect("inactive restore");
    assert!(!desktop.app.states(&win).contains(&State::Activated.into()));
    desktop.state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    desktop.pump();
    assert_eq!(desktop.state.core.focused_window(), Some(peer_id));
    desktop.attach(&win, reply);
    assert_eq!(desktop.frame(id), rect);
    assert_eq!(reply, expected);
}

#[test]
fn client_maximize_move_highlights_do_not_resize_inactive_tiles() {
    let mut desktop = bordered_desktop();
    let target = desktop.app.titled("target");
    let moving = desktop.app.titled("moving");
    let focused = desktop.app.toplevel();
    for win in [&target, &moving, &focused] {
        desktop.map(win, (400, 300));
    }
    let target_id = desktop.find_window_by_title("target");
    let moving_id = desktop.find_window_by_title("moving");
    let target_frame = desktop.frame(target_id);
    let moving_frame = desktop.frame(moving_id);
    let normal = content_size(&desktop, target_id, target_frame);
    let moving_normal = content_size(&desktop, moving_id, moving_frame);
    desktop.state.dispatch(Action::BeginMove {
        window: moving_id,
        pointer: (moving_frame.x + 30.0, moving_frame.y + 30.0),
    });
    desktop.state.dispatch(Action::UpdateGrab {
        pointer: (target_frame.x + 30.0, target_frame.y + 30.0),
    });
    assert_eq!(desktop.state.core.grabbed_window(), Some(moving_id));
    assert_eq!(desktop.state.core.active_drop_target(), Some(target_id));
    for (win, expected) in [(&target, normal), (&moving, moving_normal)] {
        desktop.app.clear_configures(win);
        win.role.set_maximized();
        desktop.pump();
        assert!(!desktop.app.states(win).contains(&State::Activated.into()));
        assert_eq!(desktop.app.last_configure(win), Some(expected));
    }
}
