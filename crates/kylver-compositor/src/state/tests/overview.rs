// SPDX-License-Identifier: MIT

use super::*;

mod a11y;
mod chrome_clicks;
mod guarded_keys;
mod keys;
mod margins;
mod rebound_keys;
mod stash_hover;
mod stationary_hover;
mod viewport_fit;

fn add_plain_window(state: &mut KylverState) -> WindowId {
    let id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id });
    id
}

fn add_window(state: &mut KylverState, app: &str, title: &str) -> WindowId {
    let id = add_plain_window(state);
    state.dispatch(Action::WindowMetadataChanged {
        id,
        app_id: app.to_owned(),
        title: title.to_owned(),
    });
    id
}

fn snap_overview(state: &mut KylverState) {
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);
}

fn scroll_scene(state: &mut KylverState) -> WindowId {
    state.dispatch(Action::SetTopInset(32));
    for i in 0..4 {
        add_window(state, "foot", &format!("Term {i}"));
    }
    state.dispatch(Action::SwitchWorkspace(2));
    let target = add_window(state, "firefox", "Browser 0");
    for i in 1..4 {
        add_window(state, "firefox", &format!("Browser {i}"));
    }
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::OpenOverview);
    snap_overview(state);
    target
}

fn card_centers(state: &KylverState, target: WindowId) -> ((f32, f32), (f32, f32)) {
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    let card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.window_id() == Some(target))
        .expect("workspace 2 card");
    let center = |rect: Rect| {
        (
            rect.x - sx + rect.width * 0.5,
            rect.y - sy + rect.height * 0.5,
        )
    };
    (center(card.cell_rect), center(card.label_rect))
}

fn check_scrolled_hits(state: &mut KylverState, target_win: WindowId) {
    let ((cell_cx, cell_cy), (label_cx, label_cy)) = card_centers(state, target_win);
    assert_eq!(
        state.overview_item_at(cell_cx, cell_cy),
        Some(OverviewItemId::Window(target_win))
    );
    assert_eq!(
        state.overview_item_at(label_cx, label_cy),
        Some(OverviewItemId::Window(target_win))
    );
    assert_eq!(
        state.overview_item_at(cell_cx, 10.0),
        None,
        "pointer over top status bar clip band must not hit scrolled overview cards"
    );

    // Hover must follow the scrolled cell.
    state.handle_overview_pointer_motion(
        Point::from((f64::from(cell_cx), f64::from(cell_cy))),
        Point::from((0.0, 0.0)),
        100,
    );
    assert_eq!(
        state.core.overview().hovered_item,
        Some(OverviewItemId::Window(target_win))
    );
}

fn assert_pulled_window_focused(state: &KylverState, target_win: WindowId) {
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(
        state.core.window(target_win).expect("pulled win").workspace,
        1
    );
    assert_eq!(state.core.focused_window(), Some(target_win));
}

#[test]
fn overview_pointer_scroll_hit_testing_shift_click_and_backdrop_cancel() {
    const BTN_LEFT: u32 = 0x110;

    let (_display, mut state) = test_state("kylver-overview-pointer-v2-test", Size::new(1280, 720));
    let target_win = scroll_scene(&mut state);

    // Unfiltered wheel scrolling moves the camera vertically.
    let cam_y_before = state.core.overview().camera_y;
    let cam_x_before = state.core.overview().camera_x;
    state.handle_overview_scroll_axis(0.0, 120.0);
    assert_eq!(state.core.overview().camera_x, cam_x_before);
    assert!(
        state.core.overview().camera_y > cam_y_before,
        "unfiltered vertical wheel must scroll overview vertically"
    );
    snap_overview(&mut state);
    check_scrolled_hits(&mut state, target_win);

    // Filtering switches to a single horizontal row.
    state.dispatch(Action::OverviewSetFilter("e".to_owned()));
    snap_overview(&mut state);
    let f_cam_x_before = state.core.overview().camera_x;
    let f_cam_y_before = state.core.overview().camera_y;
    state.handle_overview_scroll_axis(0.0, 30.0);
    assert_eq!(state.core.overview().camera_y, f_cam_y_before);
    assert!(
        state.core.overview().camera_x > f_cam_x_before,
        "filtered wheel must pan centered single row horizontally"
    );
    state.dispatch(Action::OverviewFilterClear);
    state.dispatch(Action::OverviewJumpSection(1));
    snap_overview(&mut state);

    // Shift-click pulls the first workspace 2 card into workspace 1.
    let ((pull_x, pull_y), _) = card_centers(&state, target_win);
    state.pointer_location = Point::from((f64::from(pull_x), f64::from(pull_y)));
    state.modifiers.shift = true;
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 200);
    state.modifiers.shift = false;
    assert_pulled_window_focused(&state, target_win);

    // Reopening and clicking the empty backdrop cancels back to the origin.
    state.dispatch(Action::OpenOverview);
    snap_overview(&mut state);
    state.pointer_location = Point::from((4.0, 40.0));
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, 300);
    assert_pulled_window_focused(&state, target_win);
}

fn add_adjacent_outputs(state: &mut KylverState) {
    use kylver_core::OutputCoreState;

    // Add an adjacent monitor to the right (x = 1280..2560) and one below (y = 720..1440).
    state.dispatch(Action::OutputAdded(OutputCoreState {
        id: OutputId(2),
        name: "DP-RIGHT".to_owned(),
        logical_rect: Rect::new(1280.0, 0.0, 1280.0, 720.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    }));
    state.dispatch(Action::OutputAdded(OutputCoreState {
        id: OutputId(3),
        name: "DP-BELOW".to_owned(),
        logical_rect: Rect::new(0.0, 720.0, 1280.0, 720.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::default(),
        active_workspace: 3,
        prev_workspace: 3,
        mirror_of: None,
        enabled: true,
    }));
    state.dispatch(Action::FocusOutput {
        id: OutputId::DEFAULT,
    });
}

#[test]
fn overview_item_at_rejects_points_outside_focused_output_on_adjacent_monitors() {
    let (_display, mut state) = test_state("kylver-overview-bounds-test", Size::new(1280, 720));
    add_adjacent_outputs(&mut state);
    // Populate enough windows on WS 1 (3 rows) that cards overflow vertically below y=720
    // and horizontally beyond x=1280 when filtered.
    for i in 0..12 {
        add_window(&mut state, "foot", &format!("Terminal {i}"));
    }
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectIndex(0));
    snap_overview(&mut state);

    // Find a card whose scrolled rect extends beyond the focused output's bottom edge (y >= 720).
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    let below_card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.cell_rect.y - sy + c.cell_rect.height * 0.5 >= 720.0)
        .expect("expected card scrolled past focused output bottom edge");
    let below_x = below_card.cell_rect.x - sx + below_card.cell_rect.width * 0.5;
    let below_y = below_card.cell_rect.y - sy + below_card.cell_rect.height * 0.5;
    assert!(below_y >= 720.0);
    assert_eq!(
        state.overview_item_at(below_x, below_y),
        None,
        "click on monitor below focused output must NOT hit clipped-off overview card"
    );

    // Filter to a single horizontal row overflowing beyond x >= 1280 on the right monitor.
    state.dispatch(Action::OverviewSetFilter("terminal".to_owned()));
    snap_overview(&mut state);
    let (fsx, fsy) = state.reconciler.overview_scroll_offset();
    let right_card = state
        .core
        .overview()
        .cards
        .iter()
        .find(|c| c.cell_rect.x - fsx + c.cell_rect.width * 0.5 >= 1280.0)
        .expect("expected filtered card overflowing past focused output right edge");
    let right_x = right_card.cell_rect.x - fsx + right_card.cell_rect.width * 0.5;
    let right_y = right_card.cell_rect.y - fsy + right_card.cell_rect.height * 0.5;
    assert!(right_x >= 1280.0);
    assert_eq!(
        state.overview_item_at(right_x, right_y),
        None,
        "click on monitor right of focused output must NOT hit clipped-off filtered card"
    );
    // Also reject coordinates left of focused output.
    assert_eq!(state.overview_item_at(-10.0, 360.0), None);
}

#[test]
fn window_at_visual_does_not_phantom_hit_incoming_window_over_outgoing_region_mid_slide() {
    let (_display, mut state) = test_state("kylver-slide-hit-test", Size::new(1280, 720));
    // Place w1 on WS 1 and w2 on WS 2, both occupying the full viewport at rest.
    add_plain_window(&mut state);
    for _ in 0..80 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    state.dispatch(Action::SwitchWorkspace(2));
    let w2 = add_plain_window(&mut state);
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }
    state.dispatch(Action::SwitchWorkspace(1));
    for _ in 0..100 {
        let _ = state.reconciler.reconcile(&state.core, 1.0 / 60.0);
    }

    // Start slide WS 1 -> WS 2 and step briefly so w1 is still near the top (`y < 0..~500`)
    // while incoming w2 is near the bottom (`y > ~500`).
    state.dispatch(Action::SwitchWorkspace(2));
    assert!(state.reconciler.is_workspace_sliding());
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.02, true);

    let w2_desired = state.core.window(w2).expect("w2").desired_pose.rect;
    let w2_visual = state.visual_pose(w2).expect("w2 visual pose").rect;
    assert!(
        w2_visual.y > w2_desired.y + 100.0,
        "w2 must still be sliding up from below ({} vs {})",
        w2_visual.y,
        w2_desired.y
    );

    // Probe a point inside w2's un-offset `desired_pose` (which is currently occupied by
    // outgoing w1 near the top of the screen, strictly above incoming w2's live visual top).
    let probe_x = w2_desired.x + w2_desired.width * 0.5;
    let probe_y = w2_desired.y + 20.0;
    assert!(probe_y < w2_visual.y);
    assert!(
        state.core.window_at(probe_x, probe_y).is_some(),
        "sanity: un-offset core desired_pose contains probe point"
    );
    assert_eq!(
        state.window_at_visual(probe_x, probe_y),
        None,
        "window_at_visual must not fall back to un-offset core.window_at over outgoing region mid-slide"
    );

    // Probing inside incoming w2's live visual bounds still hits w2 accurately.
    let live_y = (w2_visual.y + 20.0).min(700.0);
    assert_eq!(
        state.window_at_visual(probe_x, live_y).map(|(id, _, _)| id),
        Some(w2)
    );
}

#[test]
fn overview_visual_pose_fallback_and_pose_ref_apply_scroll_offsets() {
    let (_display, mut state) = test_state("kylver-ov-visual-pose-fallback", Size::new(1280, 720));
    add_plain_window(&mut state);
    state.dispatch(Action::SwitchWorkspace(2));
    add_plain_window(&mut state);

    // Open overview on WS 2 (non-zero `camera_y` / `overview_scroll_offset().1`), then add
    // `w3` directly into `state.core` without reconciling so `reconciler.visual_pose(w3)` is
    // `None` and exercises the `KylverState::visual_pose` and `active_window_visual_pose_ref`
    // fallback paths!
    state.dispatch(Action::OpenOverview);
    let (sx, sy) = state.reconciler.overview_scroll_offset();
    assert!(sy.abs() > 10.0);

    let w3 = state.core.allocate_window_id();
    let _ = kylver_core::reduce(&mut state.core, Action::WindowAdded { id: w3 });
    assert!(state.reconciler.visual_pose(w3).is_none());

    let w3_desired = state.core.window(w3).expect("w3").desired_pose.clone();
    let w3_vis = state.visual_pose(w3).expect("fallback visual_pose");
    assert!((w3_vis.rect.x - (w3_desired.rect.x - sx)).abs() < 1e-4);
    assert!((w3_vis.rect.y - (w3_desired.rect.y - sy)).abs() < 1e-4);

    let w3_state = state.core.window(w3).expect("w3 state");
    let (pose_ref, ox, oy) = state
        .active_window_visual_pose_ref(w3_state, false)
        .expect("fallback pose ref");
    assert_eq!((ox, oy), (-sx, -sy));
    assert!((pose_ref.rect.x + ox - w3_vis.rect.x).abs() < 1e-4);
    assert!((pose_ref.rect.y + oy - w3_vis.rect.y).abs() < 1e-4);
}

fn click_left(state: &mut KylverState, x: f32, y: f32, t: u32) {
    const BTN_LEFT: u32 = 0x110;
    state.pointer_location = Point::from((f64::from(x), f64::from(y)));
    state.apply_pointer_button(BTN_LEFT, ButtonState::Pressed, t);
    state.apply_pointer_button(BTN_LEFT, ButtonState::Released, t + 1);
}

fn chip_center(chip: Rect) -> (f32, f32) {
    (chip.x + chip.width * 0.5, chip.y + chip.height * 0.5)
}

fn assert_escape_unwinds_stash_filter(state: &mut KylverState, browser: WindowId) {
    state.dispatch(Action::OverviewSetFilter("br".to_owned()));
    assert_eq!(state.core.overview().items, vec![browser]);
    state.trigger_key_chord(&kylver_core::KeyChord::new(
        KeyModifiers::default(),
        "escape",
    ));
    assert!(state.core.overview().filter_query.is_empty());
    assert!(state.core.overview().stash_only);
    state.trigger_key_chord(&kylver_core::KeyChord::new(
        KeyModifiers::default(),
        "escape",
    ));
    assert!(state.core.is_overview_active());
    assert!(!state.core.overview().stash_only);
}

fn assert_zero_stash_click(state: &mut KylverState) {
    state.dispatch(Action::OpenOverview);
    let zero_chip = state
        .overview_stash_control_rect()
        .expect("zero-count stash button rect");
    let (zx, zy) = chip_center(zero_chip);
    click_left(state, zx, zy, 5);
    assert!(state.core.overview().stash_only);
    assert!(state.core.overview().filtered_items.is_empty());
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
}

#[test]
fn clicking_overview_stash_control_filters_and_restores_named_stashed_window() {
    let (_display, mut state) = test_state("kylver-ov-stash-control", Size::new(1280, 720));
    state.dispatch(Action::SetTopInset(32));
    let browser = add_window(&mut state, "firefox", "Browser");
    let notes = add_window(&mut state, "org.example.notes", "Notes");
    let terminal = add_window(&mut state, "foot", "Terminal");
    let stash_doc = add_window(&mut state, "editor", "Git stash notes");
    assert_zero_stash_click(&mut state);

    state.dispatch(Action::FocusWindow { id: browser });
    state.dispatch(Action::StashFocused);
    state.dispatch(Action::FocusWindow { id: notes });
    state.dispatch(Action::StashFocused);
    state.dispatch(Action::FocusWindow { id: terminal });
    state.dispatch(Action::FocusWindow { id: stash_doc });
    assert_eq!(state.core.stash_len(), 2);

    state.dispatch(Action::OpenOverview);
    let chip = state
        .overview_stash_control_rect()
        .expect("visible stash button rect");
    let (cx, cy) = chip_center(chip);

    state.dispatch(Action::OverviewSetFilter("stash".to_owned()));
    assert_eq!(state.core.overview().items, vec![stash_doc]);
    state.dispatch(Action::OverviewFilterClear);

    state.handle_overview_pointer_motion(
        Point::from((f64::from(cx), f64::from(cy))),
        Point::from((0.0, 0.0)),
        10,
    );
    assert!(state.overview_stash_hovered);
    click_left(&mut state, chip.x - 40.0, cy, 20);
    assert!(state.core.is_overview_active());
    assert!(!state.core.overview().stash_only);

    click_left(&mut state, cx, cy, 30);
    assert!(state.core.overview().stash_only);
    assert_eq!(state.core.overview().items, vec![browser, notes]);
    assert_escape_unwinds_stash_filter(&mut state, browser);

    click_left(&mut state, cx, cy, 40);
    state.dispatch(Action::OverviewSetFilter("notes".to_owned()));
    assert_eq!(state.core.overview().items, vec![notes]);
    state.trigger_key_chord(&kylver_core::KeyChord::new(
        KeyModifiers::default(),
        "return",
    ));
    assert!(!state.core.is_overview_active());
    assert!(!state.core.is_window_stashed(notes));
    assert!(state.core.is_window_stashed(browser));
    assert_eq!(state.core.focused_window(), Some(notes));
    assert!(!state.overview_stash_hovered);
}
