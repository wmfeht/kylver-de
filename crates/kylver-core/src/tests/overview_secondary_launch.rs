// SPDX-License-Identifier: MIT

use super::*;

fn gimp_catalog() -> Vec<AppCatalogEntry> {
    vec![
        AppCatalogEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp".to_owned(),
            keywords: vec!["photo".to_owned()],
            exec_basename: "gimp".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 10,
        },
        AppCatalogEntry {
            desktop_id: "gimp-beta".to_owned(),
            name: "GIMP Beta".to_owned(),
            generic_name: "Image Editor".to_owned(),
            app_id: "gimp-beta".to_owned(),
            keywords: vec!["photo".to_owned()],
            exec_basename: "gimp-beta".to_owned(),
            icon_name: "gimp".to_owned(),
            icon_path: None,
            pinned: true,
            recent_rank: 99,
        },
        AppCatalogEntry {
            desktop_id: "firefox".to_owned(),
            name: "Firefox".to_owned(),
            generic_name: "Web Browser".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            keywords: vec!["browser".to_owned()],
            exec_basename: "firefox".to_owned(),
            icon_name: "firefox".to_owned(),
            icon_path: None,
            pinned: true,
            recent_rank: 50,
        },
    ]
}

fn tutorial_overview(stashed: bool) -> (CompositorState, WindowId, WindowId) {
    let (mut state, [w_browser]) = desktop(Size::new(1600, 900));
    let _ = reduce(
        &mut state,
        metadata(w_browser, "org.mozilla.firefox", "GIMP Tutorial"),
    );
    let [w_term] = add_windows(&mut state);
    let _ = reduce(&mut state, metadata(w_term, "foot", "Terminal"));
    if stashed {
        let _ = reduce(&mut state, Action::StashWindow(w_browser));
    }
    let _ = reduce(&mut state, Action::SyncAppCatalog(gimp_catalog()));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    (state, w_browser, w_term)
}

fn assert_gimp_ghost_selected(state: &CompositorState) {
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    assert_eq!(state.overview().selected, None);
}

fn assert_no_launch(effects: &[Effect]) {
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
    );
}

fn assert_single_gimp_launch(effects: &[Effect]) {
    let launches: Vec<_> = effects
        .iter()
        .filter(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
        .collect();
    assert_eq!(
        launches,
        vec![&Effect::LaunchDesktopApp {
            request_id: 1,
            desktop_id: "org.gimp.GIMP".to_owned(),
            target_workspace: 1,
            target_output: OutputId::DEFAULT,
        }]
    );
}

#[test]
fn strong_title_match_keeps_exact_other_app_launch_secondary() {
    let (mut state, w_browser, w_term) = tutorial_overview(false);
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::Window(w_browser),
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
        ]
    );
    assert!(
        !state
            .overview()
            .filtered_items
            .contains(&OverviewItemId::Window(w_term))
    );
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_browser))
    );

    let _ = reduce(&mut state, Action::OverviewSetFilter("gim".to_owned()));
    assert_eq!(
        state.overview().filtered_items,
        vec![OverviewItemId::Window(w_browser)]
    );
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));

    let mut focus_state = state.clone();
    let focus_fx = reduce(
        &mut focus_state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(focus_state.focused, Some(w_browser));
    assert_no_launch(&focus_fx);

    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Right),
    );
    assert_gimp_ghost_selected(&state);
    let launch_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_single_gimp_launch(&launch_fx);
}

fn assert_stashed_tutorial_actions() {
    let (mut stashed_state, w_browser, _w_term) = tutorial_overview(true);
    assert_eq!(
        stashed_state.overview().filtered_items,
        vec![
            OverviewItemId::Window(w_browser),
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
        ]
    );
    assert_eq!(
        stashed_state
            .stash_restore_plan(w_browser)
            .and_then(|plan| plan.here_destination_label()),
        Some("WS 1".to_owned())
    );
    let mut restore_state = stashed_state.clone();
    let restore_fx = reduce(
        &mut restore_state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!restore_state.is_window_stashed(w_browser));
    assert_eq!(restore_state.focused, Some(w_browser));
    assert_no_launch(&restore_fx);

    let _ = reduce(
        &mut stashed_state,
        Action::OverviewMoveSelection(OverviewDirection::Right),
    );
    let launch_fx = reduce(
        &mut stashed_state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(stashed_state.is_window_stashed(w_browser));
    assert_single_gimp_launch(&launch_fx);
}

fn assert_running_gimp_suppresses_ghost() {
    let (mut gimp_state, [w_gimp]) = desktop(Size::new(1600, 900));
    let _ = reduce(
        &mut gimp_state,
        metadata(w_gimp, "org.gimp.GIMP", "photo.xcf"),
    );
    let [w_tut] = add_windows(&mut gimp_state);
    let _ = reduce(
        &mut gimp_state,
        metadata(w_tut, "org.mozilla.firefox", "GIMP Tutorial"),
    );
    let _ = reduce(&mut gimp_state, Action::SyncAppCatalog(gimp_catalog()));
    let _ = reduce(&mut gimp_state, Action::OpenOverview);
    let _ = reduce(
        &mut gimp_state,
        Action::OverviewSetFilter("gimp".to_owned()),
    );
    assert_eq!(
        gimp_state.overview().filtered_items,
        vec![
            OverviewItemId::Window(w_gimp),
            OverviewItemId::Window(w_tut),
        ]
    );
}

#[test]
fn stashed_tutorial_vs_running_gimp_empty_catalog_and_zero_ghost_pref() {
    assert_stashed_tutorial_actions();
    assert_running_gimp_suppresses_ghost();

    let (mut empty_state, w_empty_browser, _) = tutorial_overview(true);
    let _ = reduce(&mut empty_state, Action::SyncAppCatalog(Vec::new()));
    assert_eq!(
        empty_state.overview().filtered_items,
        vec![OverviewItemId::Window(w_empty_browser)]
    );

    let (mut zero_state, w_zero_browser, _) = tutorial_overview(true);
    zero_state.set_overview_config(DEFAULT_OVERVIEW_CELL_SIZE, 0);
    let _ = reduce(
        &mut zero_state,
        Action::OverviewSetFilter("gimp".to_owned()),
    );
    assert_eq!(
        zero_state.overview().filtered_items,
        vec![OverviewItemId::Window(w_zero_browser)]
    );
}

#[test]
fn live_window_ranks_before_stashed_and_secondary_ghost() {
    let (mut state, [w_stashed]) = desktop(Size::new(1600, 900));
    let _ = reduce(
        &mut state,
        metadata(w_stashed, "org.mozilla.firefox", "GIMP Tutorial"),
    );
    let [w_live] = add_windows(&mut state);
    let _ = reduce(
        &mut state,
        metadata(w_live, "org.mozilla.firefox", "GIMP Tutorial"),
    );
    let _ = reduce(&mut state, Action::StashWindow(w_stashed));
    let _ = reduce(&mut state, Action::SyncAppCatalog(gimp_catalog()));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::Window(w_live),
            OverviewItemId::Window(w_stashed),
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
        ]
    );
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_live))
    );
}

#[test]
fn empty_leaf_window_app_id_does_not_suppress_exact_catalog_app() {
    let (mut state, w_odd, _) = tutorial_overview(false);
    let _ = reduce(&mut state, metadata(w_odd, "org.example.", "GIMP Tutorial"));
    let _ = reduce(
        &mut state,
        Action::SyncAppCatalog(vec![AppCatalogEntry {
            desktop_id: "org.gimp.GIMP".to_owned(),
            name: "GIMP".to_owned(),
            app_id: String::new(),
            exec_basename: String::new(),
            ..AppCatalogEntry::default()
        }]),
    );
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::Window(w_odd),
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
        ]
    );
}
