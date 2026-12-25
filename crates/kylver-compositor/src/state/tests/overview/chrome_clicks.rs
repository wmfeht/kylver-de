// SPDX-License-Identifier: MIT

use super::*;
use smithay::backend::input::TouchSlot;

const BTN_LEFT: u32 = 0x110;

fn tap_touch(state: &mut KylverState, x: f32, y: f32, t: u32) {
    let slot = TouchSlot::from(Some(1));
    state.handle_touch_down(slot, Point::from((f64::from(x), f64::from(y))), t);
    state.handle_touch_up(slot, t + 1);
}

fn press_escape(state: &mut KylverState) {
    state.trigger_key_chord(&kylver_core::KeyChord::new(
        KeyModifiers::default(),
        "escape",
    ));
}

fn assert_bar_points_keep_overview(state: &mut KylverState, bar: Rect, chip: Rect) {
    let expected_query = state.core.overview().filter_query.clone();
    let expected_selection = state.core.overview().selected_item.clone();
    let sample_points = [
        ("icon/left", bar.x + 16.0, bar.y + 20.0),
        ("caret/text", bar.x + 44.0, bar.y + 20.0),
        ("query middle", chip.x - 40.0, bar.y + 20.0),
        ("match count", bar.x + bar.width - 24.0, bar.y + 20.0),
        (
            "bar bottom",
            bar.x + bar.width * 0.5,
            bar.y + bar.height - 4.0,
        ),
    ];

    for (idx, (label, x, y)) in sample_points.into_iter().enumerate() {
        assert!(bar.contains(x, y), "{label} must be inside bar rect");
        assert!(!chip.contains(x, y), "{label} must avoid stash chip");
        let t = 10 + idx as u32 * 10;
        click_left(state, x, y, t);
        assert!(state.core.is_overview_active(), "{label} click dismissed");
        assert_eq!(
            state.core.overview().filter_query,
            expected_query,
            "{label}"
        );
        assert_eq!(
            state.core.overview().selected_item,
            expected_selection,
            "{label}"
        );
    }

    tap_touch(state, bar.x + 44.0, bar.y + 20.0, 100);
    assert!(state.core.is_overview_active(), "bar touch tap dismissed");
    assert_eq!(state.core.overview().filter_query, expected_query);
    assert_eq!(state.core.overview().selected_item, expected_selection);
}

#[test]
fn clicking_filter_bar_surfaces_keeps_query_and_selection_and_escape_clears_then_cancels() {
    let (_display, mut state) = test_state("kylver-ov-bar-clicks", Size::new(1280, 720));
    state.dispatch(Action::SetTopInset(32));
    let _alpha = add_window(&mut state, "foot", "Alpha Terminal");
    let beta = add_window(&mut state, "org.example.docs", "Beta Tutorial");
    state.dispatch(Action::SyncAppCatalog(vec![kylver_core::AppCatalogEntry {
        desktop_id: "org.example.beta".to_owned(),
        name: "Beta".to_owned(),
        app_id: "beta".to_owned(),
        exec_basename: "beta".to_owned(),
        ..kylver_core::AppCatalogEntry::default()
    }]));

    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("beta".to_owned()));
    state.dispatch(Action::OverviewSelectItem(OverviewItemId::Window(beta)));

    let bar = state.overview_filter_bar_bounds().expect("filter bar rect");
    let chip = state
        .overview_stash_control_rect()
        .expect("stash chip rect");
    assert!((bar.y - 48.0).abs() < 0.01);
    assert!((bar.height - 64.0).abs() < 0.01);
    assert_bar_points_keep_overview(&mut state, bar, chip);

    press_escape(&mut state);
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().filter_query.is_empty());

    press_escape(&mut state);
    assert!(!state.core.is_overview_active());

    state.dispatch(Action::OpenOverview);
    let std_bar = state.overview_filter_bar_bounds().expect("std bar rect");
    assert!((std_bar.y - 48.0).abs() < 0.01);
    assert!((std_bar.height - 40.0).abs() < 0.01);
    let std_chip = state.overview_stash_control_rect().expect("std chip rect");
    assert_bar_points_keep_overview(&mut state, std_bar, std_chip);

    click_left(&mut state, 12.0, 200.0, 200);
    assert!(!state.core.is_overview_active());
}

#[test]
fn clicking_zero_result_empty_state_keeps_query_until_backdrop_click_or_escape() {
    let (_display, mut state) = test_state("kylver-ov-empty-state-clicks", Size::new(1280, 720));
    state.dispatch(Action::SetTopInset(32));
    let _win = add_window(&mut state, "foot", "Terminal");

    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("zzzz-no-match".to_owned()));
    let empty_rect = state
        .overview_empty_state_bounds()
        .expect("zero-result empty state rect");
    let (cx, cy) = chip_center(empty_rect);

    click_left(&mut state, cx, cy, 10);
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.overview().filter_query, "zzzz-no-match");

    tap_touch(&mut state, empty_rect.x + 8.0, empty_rect.y + 8.0, 20);
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.overview().filter_query, "zzzz-no-match");

    click_left(&mut state, empty_rect.x - 12.0, cy, 30);
    assert!(!state.core.is_overview_active());

    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("zzzz-no-match".to_owned()));
    click_left(&mut state, cx, cy, 40);
    assert!(state.core.is_overview_active());
    press_escape(&mut state);
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().filter_query.is_empty());
    press_escape(&mut state);
    assert!(!state.core.is_overview_active());

    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewToggleStashFilter);
    let stash_empty = state
        .overview_empty_state_bounds()
        .expect("empty stash state rect");
    let (sx, sy) = chip_center(stash_empty);
    click_left(&mut state, sx, sy, 50);
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().stash_only);
    click_left(
        &mut state,
        sx,
        stash_empty.y + stash_empty.height + 16.0,
        60,
    );
    assert!(!state.core.is_overview_active());
}

#[test]
fn clicking_empty_workspace_hint_keeps_overview_open_and_respects_viewport_clip() {
    let (_display, mut state) = test_state("kylver-ov-empty-hint-clicks", Size::new(1280, 720));
    state.dispatch(Action::SetTopInset(32));
    state.dispatch(Action::OpenOverview);
    snap_overview(&mut state);

    let hints = state.overview_empty_workspace_hint_bounds();
    assert_eq!(hints.len(), 1);
    let hint = hints[0];
    let (hx, hy) = chip_center(hint);

    click_left(&mut state, hx, hy, 10);
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().filter_query.is_empty());

    tap_touch(&mut state, hint.x + 20.0, hy, 20);
    assert!(state.core.is_overview_active());

    assert!(
        !state.overview_empty_workspace_hint_contains(Point::from((hx, 60.0))),
        "points above viewport clip must not hit hint"
    );

    click_left(&mut state, hx, hint.y + hint.height + 24.0, 30);
    assert!(!state.core.is_overview_active());
}

#[test]
fn multi_output_empty_state_uses_focused_output_origin() {
    let (_display, mut state) = test_state("kylver-ov-empty-multi-out", Size::new(1280, 720));
    let out2 = kylver_core::OutputId(2);
    state.dispatch(Action::OutputAdded(kylver_core::OutputCoreState {
        id: out2,
        name: "DP-2".to_owned(),
        logical_rect: Rect::new(1280.0, 0.0, 1280.0, 720.0),
        scale_120: 120,
        transform: 0,
        insets: kylver_core::OutputInsets::new(32, 0, 0, 0),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    }));
    state.dispatch(Action::FocusOutput { id: out2 });
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("no-such-window".to_owned()));

    let empty_rect = state
        .overview_empty_state_bounds()
        .expect("second output empty state rect");
    assert!(empty_rect.x >= 1280.0);
    let (cx, cy) = chip_center(empty_rect);
    state.pointer_location = Point::from((f64::from(cx), f64::from(cy)));
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 10);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, 11);
    assert!(state.core.is_overview_active());

    click_left(&mut state, 1292.0, cy, 20);
    assert!(!state.core.is_overview_active());
}
