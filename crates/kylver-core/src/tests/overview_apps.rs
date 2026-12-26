// SPDX-License-Identifier: MIT

use super::*;

fn search_overview() -> (CompositorState, WindowId) {
    let (mut state, [w_weak]) = desktop(Size::new(1600, 900));
    let _ = reduce(
        &mut state,
        metadata(w_weak, "org.mozilla.firefox", "GitHub - issue merge pr"),
    );
    let [w_stash] = add_windows(&mut state);
    let _ = reduce(&mut state, metadata(w_stash, "foot", "Terminal"));
    let _ = reduce(&mut state, Action::StashWindow(w_stash));

    let catalog = vec![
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
    ];
    let _ = reduce(&mut state, Action::SyncAppCatalog(catalog));
    assert_eq!(state.app_catalog().len(), 2);

    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(!state.overview().sections.is_empty());
    (state, w_weak)
}

#[test]
fn weak_match_follows_selected_ghost_and_stash_ignores_ghost() {
    let (mut state, w_weak) = search_overview();
    // The weak title match ranks below the app's ghost card.
    let filter_fx = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_no_configure(&filter_fx);
    assert!(state.overview().sections.is_empty());
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
            OverviewItemId::Window(w_weak),
        ]
    );
    assert_ghost_selected(&state);

    // ToggleStashSelectedInOverview is a strict no-op on a ghost card.
    let stash_noop = reduce(&mut state, Action::ToggleStashSelectedInOverview);
    assert!(stash_noop.is_empty());

    // Down steps to the weak window match; Up returns to the ghost.
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(state.overview().selected, Some(w_weak));
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Up),
    );
    assert_ghost_selected(&state);
}

fn assert_ghost_selected(state: &CompositorState) {
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
    );
    assert_eq!(state.overview().selected, None);
}

#[test]
fn strong_match_suppresses_ghost_until_filter_clears() {
    let (mut state, w_weak) = search_overview();
    let filter_fx = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_no_configure(&filter_fx);
    // Strong window match ("firefox" >= 300) suppresses ghost cards completely!
    let _ = reduce(&mut state, Action::OverviewSetFilter("firefox".to_owned()));
    assert_eq!(
        state.overview().filtered_items,
        vec![OverviewItemId::Window(w_weak)]
    );
    assert_eq!(state.overview().selected, Some(w_weak));
    assert_eq!(
        state.overview().cards[0].origin_badge.as_deref(),
        Some("WS 1")
    );

    // Clearing filter restores multi-workspace vertical grid with dividers.
    let _ = reduce(&mut state, Action::OverviewFilterClear);
    assert_eq!(state.overview().sections.len(), 2); // WS 1 + STASH
}

fn assert_ghost_launch(
    state: &mut CompositorState,
    mode: CloseOverviewMode,
    expected_request_id: u64,
) {
    let _ = reduce(state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_ghost_selected(state);
    let launch_fx = reduce(state, Action::CloseOverview { mode });
    assert!(!state.is_overview_active());
    assert!(launch_fx.contains(&Effect::LaunchDesktopApp {
        request_id: expected_request_id,
        desktop_id: "org.gimp.GIMP".to_owned(),
        target_workspace: 1,
        target_output: OutputId::DEFAULT,
    }));
}

#[test]
fn confirming_then_pulling_ghost_after_reopening_launches_twice_on_origin() {
    let (mut state, _) = search_overview();
    assert_ghost_launch(&mut state, CloseOverviewMode::Confirm, 1);
    let _ = reduce(&mut state, Action::OpenOverview);
    assert_ghost_launch(&mut state, CloseOverviewMode::PullToCurrent, 2);
}

#[test]
fn sync_app_catalog_deduplicates_by_desktop_id_and_skips_empty_ids() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let entry = |id: &str, name: &str| AppCatalogEntry {
        desktop_id: id.to_owned(),
        name: name.to_owned(),
        generic_name: String::new(),
        app_id: id.to_owned(),
        keywords: Vec::new(),
        exec_basename: id.to_owned(),
        icon_name: id.to_owned(),
        icon_path: None,
        pinned: false,
        recent_rank: 0,
    };
    let _ = reduce(
        &mut state,
        Action::SyncAppCatalog(vec![
            entry("", "Blank"),
            entry("gimp", "GIMP Primary"),
            entry("gimp", "GIMP Duplicate"),
            entry("firefox", "Firefox"),
        ]),
    );
    let catalog = state.app_catalog();
    let ids: Vec<_> = catalog
        .iter()
        .map(|entry| entry.desktop_id.as_str())
        .collect();
    assert_eq!(ids, ["gimp", "firefox"]);
    assert_eq!(catalog[0].name, "GIMP Primary");
}

fn gimp_and_browser_overview() -> (CompositorState, WindowId, WindowId) {
    let (mut state, w_browser) = search_overview();
    let [w_gimp] = add_windows(&mut state);
    let _ = reduce(
        &mut state,
        metadata(w_gimp, "gimp", "GNU Image Manipulation"),
    );
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_gimp))
    );
    assert_eq!(state.overview().selection_notice, None);
    (state, w_gimp, w_browser)
}

#[test]
fn removing_selected_window_clears_launch_activation_and_requires_fresh_choice() {
    let (mut state, w_gimp, w_weak) = gimp_and_browser_overview();

    let fx = reduce(&mut state, Action::WindowRemoved { id: w_gimp });
    assert_no_configure(&fx);
    assert_eq!(state.overview().selected_item, None);
    assert_eq!(
        state.overview().selection_notice,
        Some(OverviewSelectionNotice {
            kind: OverviewSelectionNoticeKind::WindowClosed,
            title: "GNU Image Manipulation".to_owned(),
            app_id: "gimp".to_owned(),
        })
    );
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
            OverviewItemId::Window(w_weak),
        ]
    );

    // Subsequent unrelated external update must not re-arm Launch behind the user's back.
    let [w_extra] = add_windows(&mut state);
    let _ = reduce(&mut state, metadata(w_extra, "foot", "Shell"));
    assert_eq!(state.overview().selected_item, None);
    assert!(state.overview().selection_notice.is_some());

    // Confirming with no intervening navigation emits zero launches.
    let empty_confirm = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(
        !empty_confirm
            .iter()
            .any(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
    );

    // Repro again, then explicitly select Launch -> emits exactly one LaunchDesktopApp.
    let (mut state, w_gimp, _) = gimp_and_browser_overview();
    let _ = reduce(&mut state, Action::WindowRemoved { id: w_gimp });
    assert_eq!(state.overview().selected_item, None);
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_ghost_selected(&state);
    assert_eq!(state.overview().selection_notice, None);
    let launch_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    let launches: Vec<_> = launch_fx
        .iter()
        .filter(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
        .collect();
    assert_eq!(launches.len(), 1);
    assert_eq!(
        launches[0],
        &Effect::LaunchDesktopApp {
            request_id: 1,
            desktop_id: "org.gimp.GIMP".to_owned(),
            target_workspace: 1,
            target_output: OutputId::DEFAULT,
        }
    );
}

#[test]
fn removing_selected_weak_or_stashed_window_clears_launch_fallback() {
    // Weak window match selected while ghost card is at index 0.
    let (mut state, w_weak) = search_overview();
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Down),
    );
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_weak))
    );
    let _ = reduce(&mut state, Action::WindowRemoved { id: w_weak });
    assert_eq!(state.overview().selected_item, None);
    assert!(matches!(
        state.overview().selection_notice,
        Some(OverviewSelectionNotice {
            kind: OverviewSelectionNoticeKind::WindowClosed,
            ..
        })
    ));

    // Stashed window (restore action) selected when removed.
    let (mut state, w_gimp, _) = gimp_and_browser_overview();
    let _ = reduce(&mut state, Action::StashWindow(w_gimp));
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_gimp))
    );
    let _ = reduce(&mut state, Action::WindowRemoved { id: w_gimp });
    assert_eq!(state.overview().selected_item, None);
    assert_eq!(
        state.overview().selection_notice.as_ref().map(|n| n.kind),
        Some(OverviewSelectionNoticeKind::WindowClosed)
    );
}

#[test]
fn metadata_change_dropping_selected_window_clears_launch_fallback() {
    let (mut state, w_gimp, _) = gimp_and_browser_overview();
    let _ = reduce(&mut state, metadata(w_gimp, "other", "Other Window"));
    assert_eq!(state.overview().selected_item, None);
    assert_eq!(
        state.overview().selection_notice,
        Some(OverviewSelectionNotice {
            kind: OverviewSelectionNoticeKind::SelectionChanged,
            title: "GNU Image Manipulation".to_owned(),
            app_id: "gimp".to_owned(),
        })
    );
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(
        !confirm_fx
            .iter()
            .any(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
    );
}

#[test]
fn removing_unrelated_window_retains_selection_and_typing_stays_fast() {
    let (mut state, w_browser) = search_overview();
    let [w_other] = add_windows(&mut state);
    let _ = reduce(&mut state, metadata(w_other, "foot", "Terminal"));
    let _ = reduce(&mut state, Action::OverviewSetFilter("firefox".to_owned()));
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_browser))
    );

    let _ = reduce(&mut state, Action::WindowRemoved { id: w_other });
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_browser))
    );
    assert_eq!(state.overview().selection_notice, None);

    // Intentional typing still selects the ghost card immediately for fast launch.
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_ghost_selected(&state);
    assert_eq!(state.overview().selection_notice, None);
    let fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(fx.contains(&Effect::LaunchDesktopApp {
        request_id: 1,
        desktop_id: "org.gimp.GIMP".to_owned(),
        target_workspace: 1,
        target_output: OutputId::DEFAULT,
    }));
}

fn select_weak_browser_under_gimp_query() -> (CompositorState, WindowId) {
    let (mut state, w_browser) = search_overview();
    let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
            OverviewItemId::Window(w_browser),
        ]
    );
    let _ = reduce(
        &mut state,
        Action::OverviewMoveSelection(OverviewDirection::Right),
    );
    assert_eq!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(w_browser))
    );
    let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(state.overview().manual_pan);
    (state, w_browser)
}

fn assert_confirms_window_without_launch(mut state: CompositorState, window: WindowId) {
    let fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::LaunchDesktopApp { .. })),
        "confirming selected browser must not emit LaunchDesktopApp"
    );
    assert_eq!(state.focused, Some(window));
}

fn assert_browser_selection_and_scroll(
    state: &CompositorState,
    w_browser: WindowId,
    expected_query: &str,
    scroll: (f32, Option<usize>),
) {
    let (expected_camera_x, expected_col) = scroll;
    let ov = state.overview();
    assert_eq!(
        (
            ov.filter_query.as_str(),
            ov.selected_item.as_ref(),
            ov.manual_pan,
            ov.preferred_col,
        ),
        (
            expected_query,
            Some(&OverviewItemId::Window(w_browser)),
            true,
            expected_col,
        )
    );
    assert!((ov.camera_x - expected_camera_x).abs() < 1e-4);
}

#[test]
fn trailing_space_and_removal_preserve_mixed_selection_and_scroll() {
    let (mut state, w_browser) = select_weak_browser_under_gimp_query();
    let saved_scroll = (state.overview().camera_x, state.overview().preferred_col);

    // Appending a trailing space keeps normalized query and ranked list unchanged.
    let fx = reduce(&mut state, Action::OverviewFilterAppend(" ".to_owned()));
    assert_no_configure(&fx);
    assert_browser_selection_and_scroll(&state, w_browser, "gimp ", saved_scroll);
    assert_confirms_window_without_launch(state.clone(), w_browser);

    // Removing the trailing space keeps selection and scroll position unchanged.
    let fx = reduce(&mut state, Action::OverviewFilterPop);
    assert_no_configure(&fx);
    assert_browser_selection_and_scroll(&state, w_browser, "gimp", saved_scroll);
    assert_confirms_window_without_launch(state.clone(), w_browser);

    // OverviewSetFilter with trailing spaces also preserves selection and scroll.
    let fx = reduce(&mut state, Action::OverviewSetFilter("gimp  ".to_owned()));
    assert_no_configure(&fx);
    assert_browser_selection_and_scroll(&state, w_browser, "gimp  ", saved_scroll);
    assert_confirms_window_without_launch(state, w_browser);
}

#[test]
fn substantive_query_edit_reranks_and_resets_mixed_selection() {
    let (mut state, _) = select_weak_browser_under_gimp_query();
    let _ = reduce(&mut state, Action::OverviewFilterAppend(" ".to_owned()));
    let fx = reduce(&mut state, Action::OverviewSetFilter("firefox".to_owned()));
    assert_no_configure(&fx);
    assert_eq!(
        (
            state.overview().manual_pan,
            state.overview().preferred_col,
            state.overview().filtered_items.len(),
        ),
        (false, Some(0), 1)
    );
    assert!(matches!(
        state.overview().selected_item,
        Some(OverviewItemId::Window(_))
    ));

    // A non-whitespace edit back toward GIMP resets selection to the top ghost item.
    let (mut state, w_browser) = select_weak_browser_under_gimp_query();
    let fx = reduce(&mut state, Action::OverviewFilterPop);
    assert_no_configure(&fx);
    assert_eq!(
        (
            state.overview().filter_query.as_str(),
            state.overview().manual_pan,
            state.overview().preferred_col,
        ),
        ("gim", false, Some(0))
    );
    assert_eq!(
        state.overview().filtered_items,
        vec![
            OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
            OverviewItemId::Window(w_browser),
        ]
    );
    assert_ghost_selected(&state);
}

#[test]
fn trailing_space_does_not_clear_selection_notice_or_arm_launch() {
    let (mut state, w_gimp, _) = gimp_and_browser_overview();
    let _ = reduce(&mut state, Action::WindowRemoved { id: w_gimp });
    assert_eq!(state.overview().selected_item, None);
    assert!(state.overview().selection_notice.is_some());

    let fx = reduce(&mut state, Action::OverviewFilterAppend(" ".to_owned()));
    assert_no_configure(&fx);
    assert_eq!(state.overview().filter_query, "gimp ");
    assert_eq!(state.overview().selected_item, None);
    assert!(state.overview().selection_notice.is_some());

    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(
        !confirm_fx
            .iter()
            .any(|e| matches!(e, Effect::LaunchDesktopApp { .. }))
    );
}
