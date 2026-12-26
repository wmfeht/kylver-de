// SPDX-License-Identifier: MIT

use std::ffi::OsStr;

use kylver_core::{AppCatalogEntry, OverviewDirection, StashSuspendState};
use kylver_protocol::ipc::OutputSummary;
use rune::rune_a11y::{
    Action as A11yAction, ActionData, ActionRequest, Live, Node, NodeId, Role, Toggled, TreeId,
    TreeUpdate,
};

use super::*;
use crate::state::overview_a11y::{
    LISTBOX_KEY, OverviewA11yTarget, SEARCH_FIELD_KEY, STASH_TOGGLE_KEY, STATUS_KEY,
    at_bridge_enabled_for,
};

struct TreeView<'a>(&'a TreeUpdate);

impl<'a> TreeView<'a> {
    fn by_key(&self, key: &str) -> &'a Node {
        self.0
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some(key))
            .map(|(_, node)| node)
            .unwrap_or_else(|| panic!("missing a11y node with author_id `{key}`"))
    }

    fn key_of(&self, id: NodeId) -> Option<&'a str> {
        self.0
            .nodes
            .iter()
            .find(|(nid, _)| *nid == id)
            .and_then(|(_, node)| node.author_id())
    }

    fn active_descendant_key(&self) -> Option<&'a str> {
        let id = self.by_key(SEARCH_FIELD_KEY).active_descendant()?;
        self.key_of(id)
    }

    fn assert_status(&self, expected: &str) {
        let status = self.by_key(STATUS_KEY);
        assert_eq!(
            (
                status.role(),
                status.live(),
                status.is_live_atomic(),
                status.label(),
            ),
            (Role::Status, Some(Live::Polite), true, Some(expected))
        );
    }

    fn assert_option_pos(&self, key: &str, position: usize, total: usize) -> &'a Node {
        let node = self.by_key(key);
        assert_eq!(
            (node.position_in_set(), node.size_of_set()),
            (Some(position), Some(total)),
            "unexpected position for `{key}`"
        );
        node
    }
}

fn view_of(state: &KylverState) -> TreeView<'_> {
    TreeView(state.overview_a11y.last_tree().expect("a11y tree"))
}

fn firefox_catalog_entry() -> AppCatalogEntry {
    AppCatalogEntry {
        desktop_id: "firefox.desktop".to_owned(),
        name: "Firefox".to_owned(),
        app_id: "firefox".to_owned(),
        ..AppCatalogEntry::default()
    }
}

fn fire_catalog_entry() -> AppCatalogEntry {
    AppCatalogEntry {
        desktop_id: "fire.desktop".to_owned(),
        name: "Fire".to_owned(),
        app_id: "fire".to_owned(),
        ..AppCatalogEntry::default()
    }
}

fn foot_catalog_entry() -> AppCatalogEntry {
    AppCatalogEntry {
        desktop_id: "foot.desktop".to_owned(),
        name: "Foot Terminal".to_owned(),
        app_id: "foot".to_owned(),
        ..AppCatalogEntry::default()
    }
}

fn assert_contains_all(actual: &str, expected: &[&str]) {
    for needle in expected {
        assert!(actual.contains(needle), "expected `{needle}` in `{actual}`");
    }
}

fn new_test_state() -> (Display<KylverState>, KylverState) {
    test_state("overview-a11y", Size::new(1280, 720))
}

fn seed_two_workspace_overview() -> (Display<KylverState>, KylverState, WindowId, WindowId) {
    let (display, mut state) = new_test_state();
    state.dispatch(Action::SyncAppCatalog(vec![firefox_catalog_entry()]));
    let ws1_win = add_window(&mut state, "firefox", "Release Notes");
    state.dispatch(Action::SwitchWorkspace(2));
    let ws2_win = add_window(&mut state, "foot", "Build Log");
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::OpenOverview);
    (display, state, ws1_win, ws2_win)
}

#[test]
fn empty_preview_and_stash_states_expose_search_and_announce_once() {
    let (_display, mut state) = new_test_state();
    state.dispatch(Action::OpenOverview);

    let snap = state.overview_a11y.last_snapshot().expect("snapshot");
    let view = view_of(&state);
    assert_eq!(view.key_of(view.0.focus), Some(SEARCH_FIELD_KEY));
    let search = view.by_key(SEARCH_FIELD_KEY);
    assert_eq!(search.role(), Role::SearchInput);
    assert_eq!(search.label(), Some("Search windows or apps"));
    assert_eq!(search.active_descendant(), None);
    let listbox = view.by_key(LISTBOX_KEY);
    assert_eq!(listbox.role(), Role::ListBox);
    assert_eq!(listbox.size_of_set(), Some(0));
    assert_eq!(
        search
            .controls()
            .iter()
            .filter_map(|&id| view.key_of(id))
            .collect::<Vec<_>>(),
        vec![LISTBOX_KEY]
    );
    view.assert_status("Workspace 1 empty");
    assert_eq!(snap.announcement, "Workspace 1 empty");

    state.dispatch(Action::OverviewSetStashFilter(true));
    let view = view_of(&state);
    assert_eq!(view.by_key(STASH_TOGGLE_KEY).toggled(), Some(Toggled::True));
    view.assert_status("No stashed windows");
    assert_eq!(
        view.by_key(SEARCH_FIELD_KEY).label(),
        Some("Filter stashed windows")
    );
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });

    // Jumping to an empty preview workspace while another workspace has a window announces Enter switch.
    let _ws1_win = add_window(&mut state, "foot", "Shell");
    state.dispatch(Action::OpenOverview);
    let updates_after_open = state.overview_a11y.update_count();
    state.dispatch(Action::SwitchWorkspace(2));
    view_of(&state).assert_status("Workspace 2 empty. Enter switches to Workspace 2. 1 window");
    assert_eq!(state.overview_a11y.update_count(), updates_after_open + 1);
}

#[test]
fn mixed_results_expose_app_title_action_location_and_position() {
    let (_display, mut state, ws1_win, ws2_win) = seed_two_workspace_overview();
    let view = view_of(&state);
    view.assert_status("2 windows");
    let ws1_key = format!("overview-window-{}", ws1_win.0);
    view.assert_option_pos(&ws1_key, 1, 2);
    assert_eq!(view.active_descendant_key(), Some(ws1_key.as_str()));

    let ws2_key = format!("overview-window-{}", ws2_win.0);
    let ws2_node = view.assert_option_pos(&ws2_key, 2, 2);
    let ws2_label = ws2_node.label().expect("ws2 label");
    assert_contains_all(
        ws2_label,
        &["Switch to", "foot", "Build Log", "Workspace 2"],
    );
    let ws2_desc = ws2_node.description().expect("ws2 description");
    assert_contains_all(
        ws2_desc,
        &["Shift+Enter moves to Workspace 1", "Delete closes."],
    );

    // Navigating between options updates active_descendant without re-announcing the count.
    let announcements_before_nav = state.overview_a11y.announcement_history().len();
    state.dispatch(Action::OverviewMoveSelection(OverviewDirection::Right));
    let view = view_of(&state);
    assert_eq!(
        (
            view.active_descendant_key(),
            view.by_key(&ws2_key).is_selected(),
            state.overview_a11y.announcement_history().len(),
        ),
        (Some(ws2_key.as_str()), Some(true), announcements_before_nav)
    );
}

#[test]
fn filtered_mixed_results_expose_ghost_card_and_hide_delete() {
    let (_display, mut state, ws1_win, _) = seed_two_workspace_overview();
    let ws1_key = format!("overview-window-{}", ws1_win.0);
    state.dispatch(Action::SyncAppCatalog(vec![
        firefox_catalog_entry(),
        fire_catalog_entry(),
    ]));
    state.dispatch(Action::OverviewSetFilter("fire".to_owned()));

    let view = view_of(&state);
    let ghost = state
        .overview_a11y
        .last_snapshot()
        .expect("snapshot")
        .options
        .iter()
        .find(|opt| matches!(opt.item, OverviewItemId::GhostApp(_)))
        .expect("exact-match unopened catalog entry should produce a ghost card");
    let ghost_node = view.assert_option_pos(&ghost.author_id, 2, 2);
    let label = ghost_node.label().expect("ghost label");
    assert_contains_all(label, &["Launch Fire", "Launch on Workspace 1"]);
    view.assert_status("1 app to launch, 1 window");

    let filtered_search_desc = view
        .by_key(SEARCH_FIELD_KEY)
        .description()
        .expect("search desc");
    assert!(
        filtered_search_desc.contains("Esc clears filter."),
        "got {filtered_search_desc}"
    );
    let filtered_ws1_desc = view.by_key(&ws1_key).description().expect("ws1 desc");
    assert!(
        !filtered_ws1_desc.contains("Delete closes."),
        "filtered window must not advertise Delete: {filtered_ws1_desc}"
    );
}

#[test]
fn filtered_stash_and_global_search_descriptions_match_escape_order() {
    let (_display, mut state, _, ws2_win) = seed_two_workspace_overview();
    let global_desc = view_of(&state)
        .by_key(SEARCH_FIELD_KEY)
        .description()
        .expect("search desc");
    assert!(global_desc.contains("Esc cancels."), "got {global_desc}");

    state.dispatch(Action::OverviewSetFilter("foot ".to_owned()));
    let view = view_of(&state);
    let search_desc = view
        .by_key(SEARCH_FIELD_KEY)
        .description()
        .expect("search desc");
    assert!(
        search_desc.contains("Esc clears filter."),
        "got {search_desc}"
    );
    let ws2_desc = view
        .by_key(&format!("overview-window-{}", ws2_win.0))
        .description()
        .expect("ws2 desc");
    assert!(
        !ws2_desc.contains("Delete closes."),
        "filtered query must not advertise Delete: {ws2_desc}"
    );

    let stashed_win = add_window(&mut state, "foot", "Stashed Shell");
    state.dispatch(Action::StashWindow(stashed_win));
    state.dispatch(Action::OverviewSetStashFilter(true));
    let stash_filtered_desc = view_of(&state)
        .by_key(SEARCH_FIELD_KEY)
        .description()
        .expect("stash search desc");
    assert!(
        stash_filtered_desc.contains("Esc clears filter."),
        "got {stash_filtered_desc}"
    );

    state.dispatch(Action::OverviewFilterClear);
    let stash_unfiltered_desc = view_of(&state)
        .by_key(SEARCH_FIELD_KEY)
        .description()
        .expect("stash unfiltered desc");
    assert!(
        stash_unfiltered_desc.contains("Esc shows all windows."),
        "got {stash_unfiltered_desc}"
    );
}

#[test]
fn zero_results_announced_once_across_animation_frames_and_scroll() {
    let (_display, mut state, _, _) = seed_two_workspace_overview();
    state.dispatch(Action::OverviewSetFilter("zzzz-no-match".to_owned()));
    let view = view_of(&state);
    view.assert_status("No windows or apps matching \"zzzz-no-match\"");
    assert_eq!(view.by_key(LISTBOX_KEY).size_of_set(), Some(0));
    assert_eq!(view.active_descendant_key(), None);

    let zero_announcements = state.overview_a11y.announcement_history().len();
    let zero_updates = state.overview_a11y.update_count();
    let base = state.last_tick;
    for frame in 1..=10 {
        let _ = state.tick_animations_at(base + std::time::Duration::from_millis(16 * frame));
    }
    state.dispatch(Action::OverviewScrollY(48.0));
    state.dispatch(Action::OverviewPanCamera(24.0));
    state.sync_overview_a11y();
    assert_eq!(
        state.overview_a11y.announcement_history().len(),
        zero_announcements
    );
    assert_eq!(state.overview_a11y.update_count(), zero_updates);
}

#[test]
fn stashed_windows_expose_restore_action_and_live_suspension_state() {
    let (_display, mut state) = new_test_state();
    let win = add_window(&mut state, "org.mozilla.firefox", "Docs");
    state.dispatch(Action::StashWindow(win));
    state.mirror_window_suspend_state(win, StashSuspendState::WaylandSuspended);

    state.dispatch(Action::OpenOverview);
    let key = format!("overview-window-{}", win.0);
    let view = view_of(&state);
    let node = view.by_key(&key);
    let label = node.label().expect("stashed label");
    assert!(label.contains("Restore"), "got {label}");
    assert!(label.contains("Stashed (Suspended)"), "got {label}");
    assert!(label.contains("From WS 1"), "got {label}");
    let desc = node.description().expect("stashed description");
    assert!(desc.contains("Enter restores to WS 1"), "got {desc}");

    state.mirror_window_suspend_state(win, StashSuspendState::ProcessFrozen);
    let label = view_of(&state).by_key(&key).label().expect("frozen label");
    assert!(label.contains("Stashed (Frozen)"), "got {label}");

    state.mirror_window_suspend_state(win, StashSuspendState::StashedExempt);
    let label = view_of(&state).by_key(&key).label().expect("active label");
    assert!(label.contains("Stashed (Active)"), "got {label}");
}

#[test]
fn external_removal_announces_window_closed_and_closing_blanks_tree() {
    let (_display, mut state) = new_test_state();
    state.dispatch(Action::SyncAppCatalog(vec![foot_catalog_entry()]));
    let origin_win = add_window(&mut state, "foot", "Main Shell");
    let other_win = add_window(&mut state, "firefox", "Browser");

    state.dispatch(Action::OpenOverview);
    assert_eq!(
        view_of(&state).active_descendant_key(),
        Some(format!("overview-window-{}", other_win.0).as_str())
    );

    // Filter matching both the open window and ghost app so closing leaves the ghost card.
    state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
    let win_key = format!("overview-window-{}", origin_win.0);
    assert_eq!(
        view_of(&state).active_descendant_key(),
        Some(win_key.as_str())
    );

    state.dispatch(Action::WindowRemoved { id: origin_win });
    let view = view_of(&state);
    let announcement = view.by_key(STATUS_KEY).label().expect("announcement");
    assert!(
        announcement.contains("Window closed: Foot Terminal — Main Shell. Selection cleared."),
        "got {announcement}"
    );
    assert_eq!(view.active_descendant_key(), None);

    let announcements_after_notice = state.overview_a11y.announcement_history().len();
    state.dispatch(Action::WindowRemoved { id: other_win });
    assert_eq!(
        state.overview_a11y.announcement_history().len(),
        announcements_after_notice
    );

    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    assert!(state.overview_a11y.last_snapshot().is_none());
    let blank = state.overview_a11y.last_tree().expect("blank tree");
    assert_eq!(blank.nodes.len(), 1);
    assert_eq!(blank.nodes[0].1.role(), Role::Window);
    assert_eq!(blank.focus, blank.nodes[0].0);
}

#[test]
fn returning_to_origin_window_blanks_tree_and_reopen_announces_again() {
    let (_display, mut state) = new_test_state();
    let origin = add_window(&mut state, "foot", "Editor");
    let _other = add_window(&mut state, "firefox", "Docs");
    state.dispatch(Action::FocusWindow { id: origin });

    state.dispatch(Action::OpenOverview);
    assert_eq!(state.overview_a11y.announcement_history().len(), 1);

    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    assert_eq!(state.core.focused_window(), Some(origin));
    assert!(state.overview_a11y.last_snapshot().is_none());

    state.dispatch(Action::OpenOverview);
    assert_eq!(state.overview_a11y.announcement_history().len(), 2);
}

#[test]
fn a11y_click_actions_toggle_stash_confirm_option_and_reject_stale_or_invalid() {
    let (_display, mut state) = new_test_state();
    let win = add_window(&mut state, "foot", "Shell");
    state.dispatch(Action::OpenOverview);

    let tree = state.overview_a11y.last_tree().expect("tree");
    let stash_id = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(STASH_TOGGLE_KEY))
        .map(|(id, _)| *id)
        .expect("stash id");
    let opt_id = tree
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(format!("overview-window-{}", win.0).as_str()))
        .map(|(id, _)| *id)
        .expect("option id");
    assert_eq!(
        state.overview_a11y.target_for_node(opt_id),
        Some(&OverviewA11yTarget::Item(OverviewItemId::Window(win)))
    );

    let req = |target_node, action, data| ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node,
        data,
    };

    assert!(
        !state.dispatch_overview_a11y_action(req(opt_id, A11yAction::Focus, None))
            && !state.dispatch_overview_a11y_action(req(
                opt_id,
                A11yAction::Click,
                Some(ActionData::NumericValue(1.0)),
            ))
    );
    assert!(state.dispatch_overview_a11y_action(req(stash_id, A11yAction::Click, None)));
    assert!(state.core.overview().stash_only);

    assert!(!state.dispatch_overview_a11y_action(req(opt_id, A11yAction::Click, None)));
    assert!(state.core.is_overview_active());

    assert!(state.dispatch_overview_a11y_action(req(stash_id, A11yAction::Click, None)));
    assert!(!state.core.overview().stash_only);
    assert!(!state.dispatch_overview_a11y_action(req(opt_id, A11yAction::Click, None)));
    assert!(state.core.is_overview_active());

    let refreshed_opt_id = state
        .overview_a11y
        .last_tree()
        .expect("tree")
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(format!("overview-window-{}", win.0).as_str()))
        .map(|(id, _)| *id)
        .expect("refreshed option id");
    assert!(state.dispatch_overview_a11y_action(req(refreshed_opt_id, A11yAction::Click, None)));
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.focused_window(), Some(win));
}

#[test]
fn no_at_bridge_env_disables_adapter_creation() {
    assert!(!at_bridge_enabled_for(Some(OsStr::new("1"))));
    assert!(at_bridge_enabled_for(Some(OsStr::new("0"))));
    assert!(at_bridge_enabled_for(None));
}

#[test]
fn missing_stash_output_is_announced_with_fallback_note() {
    let (_display, mut state) = new_test_state();
    let dp2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        x: 1920,
        ..state.primary_output_info().expect("summary").clone()
    });
    let win = add_window(&mut state, "foot", "Remote");
    state.dispatch(Action::MoveWindowToOutput {
        window: win,
        output: dp2,
    });
    state.dispatch(Action::StashWindow(win));
    state.remove_output(dp2).expect("unplug dp2");

    state.dispatch(Action::OpenOverview);
    let view = view_of(&state);
    let node = view.by_key(&format!("overview-window-{}", win.0));
    let label = node.label().expect("fallback label");
    let desc = node.description().expect("fallback desc");
    assert!(label.contains("Restore"), "got {label}");
    assert!(label.contains("From DP-2 · WS 1"), "got {label}");
    assert!(desc.contains("DP-2 missing"), "got {desc}");
}

#[test]
fn clicking_missing_destination_stashed_window_is_rejected_without_mutating_selection() {
    let (_display, mut state) = new_test_state();
    let active_win = add_window(&mut state, "foot", "Active");
    let stashed_win = add_window(&mut state, "firefox", "Stashed");
    state.dispatch(Action::StashWindow(stashed_win));
    state.dispatch(Action::OutputRemoved {
        id: kylver_core::OutputId::DEFAULT,
    });
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(active_win));
    assert!(
        state
            .core
            .stash_restore_plan(stashed_win)
            .is_some_and(|plan| plan.destination_missing())
    );

    let stashed_key = format!("overview-window-{}", stashed_win.0);
    assert!(view_of(&state).by_key(&stashed_key).is_disabled());
    let stashed_node_id = state
        .overview_a11y
        .last_tree()
        .expect("tree")
        .nodes
        .iter()
        .find(|(_, node)| node.author_id() == Some(stashed_key.as_str()))
        .map(|(id, _)| *id)
        .expect("stashed option node id");
    let selected_before = state.core.overview().selected_item.clone();
    assert_ne!(selected_before, Some(OverviewItemId::Window(stashed_win)));

    let req = ActionRequest {
        action: A11yAction::Click,
        target_tree: TreeId::ROOT,
        target_node: stashed_node_id,
        data: None,
    };
    assert!(!state.dispatch_overview_a11y_action(req));
    assert_eq!(state.core.overview().selected_item, selected_before);
    assert!(state.core.is_overview_active());
}

#[test]
fn ghost_option_includes_origin_output_on_multi_monitor() {
    let (_display, mut state) = new_test_state();
    let dp2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        x: 1920,
        ..state.primary_output_info().expect("summary").clone()
    });
    state.dispatch(Action::FocusOutput { id: dp2 });
    state.dispatch(Action::SyncAppCatalog(vec![fire_catalog_entry()]));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("fire".to_owned()));

    let ghost = state
        .overview_a11y
        .last_snapshot()
        .expect("snapshot")
        .options
        .iter()
        .find(|opt| matches!(opt.item, OverviewItemId::GhostApp(_)))
        .expect("ghost option");
    let view = view_of(&state);
    let node = view.by_key(&ghost.author_id);
    assert_contains_all(
        node.label().expect("ghost label"),
        &["Launch Fire", "Launch on Workspace 1 · DP-2"],
    );
    assert_contains_all(
        node.description().expect("ghost description"),
        &["Enter launches Fire on Workspace 1 · DP-2."],
    );
}
