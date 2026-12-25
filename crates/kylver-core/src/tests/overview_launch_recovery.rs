// SPDX-License-Identifier: MIT

use super::*;

fn gimp_entry() -> AppCatalogEntry {
    AppCatalogEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: "GIMP".to_owned(),
        generic_name: "Image Editor".to_owned(),
        app_id: "gimp".to_owned(),
        keywords: vec!["photo".to_owned()],
        exec_basename: "gimp".to_owned(),
        icon_name: "gimp".to_owned(),
        icon_path: None,
        pinned: true,
        recent_rank: 2,
    }
}

fn launch_gimp_from_ws3() -> (CompositorState, Vec<Effect>) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::SyncAppCatalog(vec![gimp_entry()]));
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    let fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    (state, fx)
}

fn assert_gimp_query_selected(state: &CompositorState) {
    assert_eq!(
        (
            state.is_overview_active(),
            state.overview().filter_query.as_str(),
            state.overview().selected_item.as_ref(),
        ),
        (
            true,
            "gimp",
            Some(&OverviewItemId::GhostApp("org.gimp.GIMP".to_owned())),
        )
    );
}

fn assert_gimp_failure_state(state: &CompositorState, request_id: u64, expected_error: &str) {
    assert!(state.overview().pending_launches.is_empty());
    assert_gimp_query_selected(state);
    let failure = state.overview().launch_failure.as_ref().expect("failure");
    assert_eq!(
        (failure.attempt.request_id, failure.error.as_str()),
        (request_id, expected_error)
    );
}

#[test]
fn confirming_ghost_tracks_request_and_success_keeps_overview_closed() {
    let (mut state, fx) = launch_gimp_from_ws3();
    assert!(!state.is_overview_active());
    assert!(fx.contains(&Effect::LaunchDesktopApp {
        request_id: 1,
        desktop_id: "org.gimp.GIMP".to_owned(),
        target_workspace: 3,
        target_output: OutputId::DEFAULT,
    }));
    assert_eq!(state.overview().pending_launches.len(), 1);

    let ok_fx = reduce(
        &mut state,
        Action::OverviewLaunchFinished {
            request_id: 1,
            ok: true,
            error: None,
        },
    );
    assert_eq!(
        (
            ok_fx.is_empty(),
            state.is_overview_active(),
            state.overview().pending_launches.is_empty(),
            state.overview().launch_failure.is_none(),
        ),
        (true, false, true, true)
    );
}

#[test]
fn failure_reopens_with_original_search_selection_and_retries_once() {
    let (mut state, _) = launch_gimp_from_ws3();
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);

    let _ = reduce(
        &mut state,
        Action::OverviewLaunchFinished {
            request_id: 1,
            ok: false,
            error: Some("No matching launcher entry".to_owned()),
        },
    );
    assert_eq!(state.overview().origin_workspace, 3);
    assert_gimp_failure_state(&state, 1, "No matching launcher entry");

    let first_retry = reduce(&mut state, Action::OverviewRetryFailedLaunch);
    assert!(!state.is_overview_active());
    assert_eq!(
        first_retry
            .iter()
            .filter(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
            .collect::<Vec<_>>(),
        vec![&Effect::LaunchDesktopApp {
            request_id: 2,
            desktop_id: "org.gimp.GIMP".to_owned(),
            target_workspace: 3,
            target_output: OutputId::DEFAULT,
        }]
    );

    let second_retry = reduce(&mut state, Action::OverviewRetryFailedLaunch);
    assert!(
        !second_retry
            .iter()
            .any(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
    );
}

#[test]
fn dismiss_launch_failure_keeps_original_query_and_selection() {
    let (mut state, _) = launch_gimp_from_ws3();
    let _ = reduce(
        &mut state,
        Action::OverviewLaunchFinished {
            request_id: 1,
            ok: false,
            error: Some("spawn failed".to_owned()),
        },
    );
    assert!(state.overview().launch_failure.is_some());

    let _ = reduce(&mut state, Action::OverviewDismissLaunchFailure);
    assert!(state.overview().launch_failure.is_none());
    assert_gimp_query_selected(&state);
}

fn fail_request(state: &mut CompositorState, request_id: u64, error: &str) {
    let _ = reduce(
        state,
        Action::OverviewLaunchFinished {
            request_id,
            ok: false,
            error: Some(error.to_owned()),
        },
    );
}

#[test]
fn failure_while_locked_clears_pending_without_reopening_overview() {
    let (mut state, _) = launch_gimp_from_ws3();
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());

    fail_request(&mut state, 1, "missing executable");
    assert_eq!(
        (
            state.overview().pending_launches.is_empty(),
            state.is_overview_active(),
            state.overview().launch_failure.is_none(),
        ),
        (true, false, true)
    );
}

#[test]
fn second_failure_keeps_first_visible_failure_and_query_coherent() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let firefox = AppCatalogEntry {
        desktop_id: "org.mozilla.firefox".to_owned(),
        name: "Firefox".to_owned(),
        generic_name: "Web Browser".to_owned(),
        app_id: "firefox".to_owned(),
        keywords: vec!["web".to_owned()],
        exec_basename: "firefox".to_owned(),
        icon_name: "firefox".to_owned(),
        icon_path: None,
        pinned: false,
        recent_rank: 1,
    };
    let _ = reduce(
        &mut state,
        Action::SyncAppCatalog(vec![gimp_entry(), firefox]),
    );
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    let _ = reduce(&mut state, Action::SwitchWorkspace(4));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("firefox".to_owned()));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.overview().pending_launches.len(), 2);

    fail_request(&mut state, 1, "gimp failed");
    fail_request(&mut state, 2, "firefox failed");

    assert_gimp_failure_state(&state, 1, "gimp failed");
}

#[test]
fn failure_while_editing_different_query_preserves_new_query() {
    let (mut state, _) = launch_gimp_from_ws3();
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("fire".to_owned()));

    fail_request(&mut state, 1, "missing executable");
    assert!(state.is_overview_active());
    assert_eq!(state.overview().filter_query, "fire");
    assert!(state.overview().launch_failure.is_some());
}

#[test]
fn editing_query_or_selecting_item_clears_launch_failure() {
    let (mut state, _) = launch_gimp_from_ws3();
    let _ = reduce(
        &mut state,
        Action::OverviewLaunchFinished {
            request_id: 1,
            ok: false,
            error: Some("failed".to_owned()),
        },
    );
    let _ = reduce(&mut state, Action::OverviewFilterAppend("x".to_owned()));
    assert!(state.overview().launch_failure.is_none());

    let (mut state2, _) = launch_gimp_from_ws3();
    let _ = reduce(
        &mut state2,
        Action::OverviewLaunchFinished {
            request_id: 1,
            ok: false,
            error: Some("failed".to_owned()),
        },
    );
    let _ = reduce(
        &mut state2,
        Action::OverviewSelectItem(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned())),
    );
    assert!(state2.overview().launch_failure.is_none());
}
