// SPDX-License-Identifier: MIT

use kylver_core::{
    DEFAULT_OVERVIEW_CELL_SIZE, DEFAULT_OVERVIEW_LABEL_GAP, DEFAULT_OVERVIEW_LABEL_HEIGHT,
    MAX_OVERVIEW_CELL_SIZE, OVERVIEW_BOTTOM_MARGIN, OVERVIEW_FILTER_HUD_INSET, OVERVIEW_TOP_MARGIN,
    OutputCoreState, OutputId, OutputInsets, OverviewItemId, Rect, StashSuspendState,
};
use kylver_ssd::filter_bar_action_label;

use super::*;

const MEASURED_VIEWPORTS: [(i32, i32); 7] = [
    (640, 480),
    (800, 480),
    (960, 540),
    (1024, 600),
    (1280, 720),
    (1440, 900),
    (1920, 1080),
];

const LONG_WINDOW_TITLE: &str =
    "GIMP Reference Manual — Very Long Window Title For Short And Scaled Displays";
const LONG_APP_NAME: &str = "GIMP Very Long Application Name For Launch Card Verification";

fn seed_filtered_fixture(state: &mut KylverState) -> (OverviewItemId, OverviewItemId) {
    let win = add_window(state, "org.mozilla.firefox", LONG_WINDOW_TITLE);
    state.dispatch(Action::StashWindow(win));
    state.dispatch(Action::SyncAppCatalog(vec![kylver_core::AppCatalogEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: LONG_APP_NAME.to_owned(),
        app_id: "gimp".to_owned(),
        exec_basename: "gimp".to_owned(),
        keywords: vec!["image".to_owned()],
        ..kylver_core::AppCatalogEntry::default()
    }]));
    (
        OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
        OverviewItemId::Window(win),
    )
}

fn configure_output(state: &mut KylverState, (w, h): (i32, i32), scale_120: u32, top_inset: i32) {
    state.dispatch(Action::OutputAdded(OutputCoreState {
        id: OutputId::DEFAULT,
        name: "eDP-1".to_owned(),
        logical_rect: Rect::new(0.0, 0.0, w as f32, h as f32),
        scale_120,
        transform: 0,
        insets: OutputInsets::new(top_inset, 0, 0, 0),
        active_workspace: 1,
        prev_workspace: 1,
        mirror_of: None,
        enabled: true,
    }));
}

fn assert_stash_strip_clearance(
    state: &KylverState,
    selected: &OverviewItemId,
    (out_w, out_h, top_inset): (i32, i32, i32),
    label_bottom: f32,
) {
    let OverviewItemId::Window(win_id) = *selected else {
        return;
    };
    if !state.core.is_window_stashed(win_id) {
        return;
    }
    let max_w = out_w.saturating_sub(48).max(1) as u32;
    let strip_spec = crate::backend::scene::window_target_strip_spec(state, win_id, max_w);
    let strip_rect = crate::backend::scene::overview_target_strip_rect(
        crate::backend::scene::OverviewStripPlacement {
            viewport_w: out_w as f32,
            viewport_h: out_h as f32,
            avail_top: top_inset as f32 + OVERVIEW_FILTER_HUD_INSET,
            strip_w: kylver_ssd::target_strip_width(&strip_spec) as f32,
            strip_h: kylver_ssd::target_strip_height(&strip_spec) as f32,
        },
    );
    assert!(
        label_bottom <= strip_rect.y + 0.01,
        "{out_w}x{out_h} inset={top_inset}: label bottom {label_bottom} overlaps stash strip top {}",
        strip_rect.y
    );
}

fn assert_selected_card_fits_output(
    state: &KylverState,
    selected: &OverviewItemId,
    (out_w, out_h): (i32, i32),
    top_inset: i32,
) {
    let scroll = state.reconciler.overview_scroll_offset();
    let card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| &c.item == selected)
        .expect("selected overview card")
        .clone();

    let bar_h =
        kylver_ssd::filter_bar_height(&crate::state::overview::build_overview_filter_bar_spec(
            state,
            out_w.saturating_sub(48).max(1) as u32,
        )) as f32;
    let bar_rect = crate::state::overview::overview_filter_bar_rect(
        crate::state::overview::OverviewBarPlacement {
            viewport_w: out_w as f32,
            top_inset,
            bar_w: 320.0,
            bar_h,
        },
    );
    let min_top = top_inset as f32 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let max_bottom = out_h as f32 - OVERVIEW_BOTTOM_MARGIN;
    let card_top = card.cell_rect.y - scroll.1;
    let label_top = card.label_rect.y - scroll.1;
    let label_bottom = label_top + card.label_rect.height;

    assert!(card_top >= bar_rect.y + bar_rect.height - 0.01);
    assert!(card_top >= min_top - 0.01);
    assert!(
        (card.label_rect.y
            - (card.cell_rect.y + card.cell_rect.height + DEFAULT_OVERVIEW_LABEL_GAP))
            .abs()
            < 0.01
    );
    assert!((card.label_rect.height - DEFAULT_OVERVIEW_LABEL_HEIGHT).abs() < 0.01);
    assert!(label_bottom <= max_bottom + 0.01);
    assert_stash_strip_clearance(state, selected, (out_w, out_h, top_inset), label_bottom);
    assert!(state.core.is_overview_selected_window_in_viewport(scroll));

    let (lx, ly) = (
        card.label_rect.x + card.label_rect.width * 0.5 - scroll.0,
        card.label_rect.y + card.label_rect.height * 0.5 - scroll.1,
    );
    assert_eq!(state.overview_item_at(lx, ly), Some(selected.clone()));

    let spec = crate::state::overview::build_overview_filter_bar_spec(
        state,
        out_w.saturating_sub(48).max(1) as u32,
    );
    let action_text = filter_bar_action_label(&spec).expect("action text preserved");
    match selected {
        OverviewItemId::GhostApp(_) => assert!(action_text.starts_with("Launch ")),
        OverviewItemId::Window(_) => {
            assert!(action_text.starts_with("Restore "));
            assert!(card.origin_badge.is_some());
            assert_eq!(card.suspend_state, StashSuspendState::WaylandSuspended);
        }
    }
}

fn select_and_snap(state: &mut KylverState, item: &OverviewItemId) {
    match item {
        OverviewItemId::GhostApp(_) => {
            let idx = state
                .core
                .overview()
                .filtered_items
                .iter()
                .position(|candidate| candidate == item)
                .expect("ghost launch card in filtered_items");
            state.dispatch(Action::OverviewSelectIndex(idx));
        }
        OverviewItemId::Window(id) => state.dispatch(Action::OverviewSelectWindow(*id)),
    }
    snap_overview(state);
}

struct OutputFitCase {
    logical: (i32, i32),
    scale_120: u32,
    top_inset: i32,
    cell_size: f32,
}

fn assert_targets_fit_case(
    state: &mut KylverState,
    targets: &[&OverviewItemId],
    case: OutputFitCase,
) {
    configure_output(state, case.logical, case.scale_120, case.top_inset);
    state.core.set_overview_config(case.cell_size, 4);
    for selected in targets {
        select_and_snap(state, selected);
        assert_selected_card_fits_output(state, selected, case.logical, case.top_inset);
    }
}

fn assert_scaled_viewports_fit(state: &mut KylverState, targets: &[&OverviewItemId]) {
    for (logical, scale_120) in [((640, 480), 240), ((853, 480), 180), ((960, 540), 240)] {
        for top_inset in [0, 32] {
            assert_targets_fit_case(
                state,
                targets,
                OutputFitCase {
                    logical,
                    scale_120,
                    top_inset,
                    cell_size: MAX_OVERVIEW_CELL_SIZE,
                },
            );
        }
    }
}

#[test]
fn filtered_labels_fit_across_viewports_insets_max_cell_and_scaled_outputs() {
    let (_display, mut state) = test_state("kylver-overview-viewport-fit", Size::new(1280, 720));
    let (ghost, win) = seed_filtered_fixture(&mut state);
    let targets = [&ghost, &win];
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("gimp".to_owned()));

    for logical in MEASURED_VIEWPORTS {
        for top_inset in [0, 32] {
            for cell_size in [DEFAULT_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE] {
                assert_targets_fit_case(
                    &mut state,
                    &targets,
                    OutputFitCase {
                        logical,
                        scale_120: 120,
                        top_inset,
                        cell_size,
                    },
                );
            }
        }
    }
    assert_scaled_viewports_fit(&mut state, &targets);
}
