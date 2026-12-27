// SPDX-License-Identifier: MIT

use super::*;

mod matching;
mod viewport_fit;

fn sample_window(
    id: u64,
    ws: u32,
    (w, h): (f32, f32),
    (title, app_id): (&str, &str),
) -> GlobalOverviewWindow {
    GlobalOverviewWindow {
        id: WindowId(id),
        workspace: ws,
        output_name: Some("DP-1".to_owned()),
        stash_origin_output_missing: false,
        width: w,
        height: h,
        title: title.to_owned(),
        app_id: app_id.to_owned(),
        stashed: false,
        suspend_state: StashSuspendState::Active,
    }
}

fn stashed(mut window: GlobalOverviewWindow) -> GlobalOverviewWindow {
    window.stashed = true;
    window.suspend_state = StashSuspendState::WaylandSuspended;
    window
}

fn layout_input(sections: Vec<GlobalOverviewSectionInput>) -> GlobalOverviewLayoutInput<'static> {
    GlobalOverviewLayoutInput {
        sections,
        app_catalog: &[],
        filter_query: "",
        stash_only: false,
        selected: None,
        hovered: None,
        output_size: Size::new(1280, 720),
        top_inset: 32,
        output_count: 1,
        origin_workspace: 1,
        preview_workspace: None,
        camera_x: 0.0,
        camera_y: 0.0,
        manual_pan: false,
        manual_scroll: false,
        cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
        card_gap: DEFAULT_OVERVIEW_CARD_GAP,
        label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
        label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
        max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
    }
}

fn active_workspace(windows: Vec<GlobalOverviewWindow>) -> Vec<GlobalOverviewSectionInput> {
    vec![GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Workspace {
            workspace: 1,
            output_name: Some("DP-1".to_owned()),
            is_active: true,
        },
        windows,
    }]
}

fn sample_app(desktop_id: &str, name: &str, app_id: &str, keywords: &[&str]) -> AppCatalogEntry {
    AppCatalogEntry {
        desktop_id: desktop_id.to_owned(),
        name: name.to_owned(),
        generic_name: String::new(),
        app_id: app_id.to_owned(),
        keywords: keywords.iter().map(|s| (*s).to_owned()).collect(),
        exec_basename: desktop_id.to_owned(),
        icon_name: desktop_id.to_owned(),
        icon_path: None,
        pinned: false,
        recent_rank: 0,
    }
}

fn mixed_aspect_sections() -> Vec<GlobalOverviewSectionInput> {
    vec![
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: false,
            },
            windows: vec![
                sample_window(1, 1, (1920.0, 1080.0), ("Wide 16:9", "firefox")),
                sample_window(2, 1, (600.0, 1080.0), ("Tall 9:16", "foot")),
            ],
        },
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 2,
                output_name: Some("DP-2".to_owned()),
                is_active: true,
            },
            windows: vec![sample_window(3, 2, (800.0, 800.0), ("Square 1:1", "code"))],
        },
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Stash,
            windows: vec![stashed(sample_window(
                4,
                1,
                (1280.0, 720.0),
                ("Discord", "discord"),
            ))],
        },
    ]
}

fn assert_section_headers(layout: &GlobalOverviewLayout) {
    assert_eq!(layout.sections.len(), 3);
    assert_eq!(layout.sections[0].label, "WORKSPACE 1 · DP-1");
    assert_eq!(layout.sections[0].badge, None);
    let active = &layout.sections[1];
    assert_eq!(active.label, "WORKSPACE 2 · DP-2");
    assert_eq!(active.badge.as_deref(), Some("ACTIVE"));
    assert_eq!(layout.sections[2].label, "STASH");
    assert_eq!(layout.sections[2].badge.as_deref(), Some("1 window"));
}

fn assert_square_previews(layout: &GlobalOverviewLayout) {
    let expected_sizes = [
        (WindowId(1), 1920.0_f32, 1080.0_f32),
        (WindowId(2), 600.0, 1080.0),
        (WindowId(3), 800.0, 800.0),
        (WindowId(4), 1280.0, 720.0),
    ];

    let cell_side = layout.cards[0].cell_rect.width;
    for (card, &(wid, orig_w, orig_h)) in layout.cards.iter().zip(&expected_sizes) {
        assert_eq!(card.window_id(), Some(wid));
        // Uniform square invariant
        assert!((card.cell_rect.width - cell_side).abs() < 1e-4);
        assert!((card.cell_rect.height - cell_side).abs() < 1e-4);
        // Aspect-ratio preservation
        let vis_ratio = card.visual_rect.width / card.visual_rect.height;
        let orig_ratio = orig_w / orig_h;
        assert!(
            (vis_ratio - orig_ratio).abs() < 1e-3,
            "aspect ratio mismatch for {wid:?}: {vis_ratio} vs {orig_ratio}"
        );
        // Vertical & horizontal centering inside square cell
        let top_pad = card.visual_rect.y - card.cell_rect.y;
        let bot_pad = (card.cell_rect.y + card.cell_rect.height)
            - (card.visual_rect.y + card.visual_rect.height);
        assert!((top_pad - bot_pad).abs() < 0.5);
        let left_pad = card.visual_rect.x - card.cell_rect.x;
        let right_pad = (card.cell_rect.x + card.cell_rect.width)
            - (card.visual_rect.x + card.visual_rect.width);
        assert!((left_pad - right_pad).abs() < 0.5);
        // Zero reflow on WindowPose
        let pose = &layout.poses[&wid];
        assert_eq!(pose.rect.width, orig_w);
        assert_eq!(pose.rect.height, orig_h);
    }
}

#[test]
fn global_layout_enforces_uniform_square_aspect_fit_vertical_centering_and_zero_reflow() {
    let sel = OverviewItemId::Window(WindowId(3));
    let layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        selected: Some(&sel),
        output_size: Size::new(1920, 1080),
        output_count: 2,
        origin_workspace: 2,
        ..layout_input(mixed_aspect_sections())
    });
    assert_eq!(layout.camera_x, 0.0);
    assert_section_headers(&layout);
    assert_square_previews(&layout);
    // Active section (WORKSPACE 2) must be vertically centered in viewport!
    let avail_top = 32.0 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let avail_h = 1080.0 - OVERVIEW_BOTTOM_MARGIN - avail_top;
    let viewport_mid = avail_top + avail_h * 0.5;
    let ws2_top = layout.sections[1].rect.y;
    let ws2_bottom = layout.cards[2].label_rect.y + layout.cards[2].label_rect.height;
    let ws2_screen_mid = (ws2_top + ws2_bottom) * 0.5 - layout.camera_y;
    assert!(
        (ws2_screen_mid - viewport_mid).abs() < 0.5,
        "WS 2 screen mid {ws2_screen_mid} must equal viewport mid {viewport_mid}"
    );

    // Overscroll bounds allow centering both WS 1 (min_camera_y < camera_y) and STASH (max_camera_y > camera_y).
    assert!(layout.min_camera_y < layout.camera_y);
    assert!(layout.max_camera_y > layout.camera_y);

    // Scrolled hit-testing hits WS 2 card at its scrolled screen coordinates!
    let card = &layout.cards[2];
    let screen_cx = card.cell_rect.x + card.cell_rect.width * 0.5 - layout.camera_x;
    let screen_cy = card.cell_rect.y + card.cell_rect.height * 0.5 - layout.camera_y;
    assert_eq!(
        layout.hit_test_card_or_label_scrolled(
            layout.camera_x,
            layout.camera_y,
            screen_cx,
            screen_cy
        ),
        Some(OverviewItemId::Window(WindowId(3)))
    );
}

fn browser_sections() -> Vec<GlobalOverviewSectionInput> {
    vec![
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: true,
            },
            windows: vec![sample_window(
                1,
                1,
                (1280.0, 720.0),
                ("GitHub - issue merge pr", "firefox"),
            )],
        },
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Stash,
            windows: vec![stashed(sample_window(
                2,
                2,
                (1280.0, 720.0),
                ("Firefox Notes", "org.mozilla.firefox"),
            ))],
        },
    ]
}

fn assert_ghost_row(weak_layout: &GlobalOverviewLayout) {
    assert_eq!(
        weak_layout.filtered_items,
        vec![
            OverviewItemId::GhostApp("gimp".to_owned()),
            OverviewItemId::GhostApp("gimp-beta".to_owned()),
            OverviewItemId::Window(WindowId(1)),
        ]
    );
    assert_eq!(weak_layout.cards[2].origin_badge.as_deref(), Some("WS 1"));
    let cards = &weak_layout.cards;
    // All cards share one centered horizontal row (`y` identical).
    assert_eq!(cards[0].cell_rect.y, cards[1].cell_rect.y);
    assert_eq!(cards[1].cell_rect.y, cards[2].cell_rect.y);
}

#[test]
fn filtered_row_hides_sections_ranks_descending_and_triggers_ghost_apps_on_weak_match() {
    let sections = browser_sections();
    let catalog = vec![
        sample_app("gimp", "GIMP", "gimp", &["image", "editor"]),
        sample_app("gimp-beta", "GIMP Beta", "gimp-beta", &["image"]),
        sample_app("firefox", "Firefox", "org.mozilla.firefox", &["browser"]),
    ];

    // 1. Weak window match ("gimp" vs "GitHub - issue merge pr" < 300) -> prepends matching
    //    ghost apps at indices 0..k, with weak window match to their right!
    let ghost_sel = OverviewItemId::GhostApp("gimp".to_owned());
    let weak_layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        app_catalog: &catalog,
        filter_query: "gimp",
        selected: Some(&ghost_sel),
        output_size: Size::new(1920, 1080),
        camera_y: 120.0,
        manual_scroll: true,
        ..layout_input(sections.clone())
    });
    assert!(
        weak_layout.sections.is_empty(),
        "dividers hidden in filter mode"
    );
    assert_eq!(weak_layout.camera_y, 0.0);
    assert_ghost_row(&weak_layout);
    // 2. Strong window match ("firefox" == 1000 >= 300) suppresses ghost cards completely!
    let strong_layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        app_catalog: &catalog,
        filter_query: "firefox",
        selected: Some(&OverviewItemId::Window(WindowId(1))),
        output_size: Size::new(1920, 1080),
        ..layout_input(sections)
    });
    assert!(strong_layout.sections.is_empty());
    assert_eq!(
        strong_layout.filtered_items,
        vec![
            OverviewItemId::Window(WindowId(1)),
            OverviewItemId::Window(WindowId(2)),
        ]
    );
    let cards = &strong_layout.cards;
    assert_eq!(cards[0].origin_badge.as_deref(), Some("WS 1"));
    assert_eq!(cards[1].origin_badge.as_deref(), Some("From WS 2"));
}

#[test]
fn stashed_origin_badges_preserve_display_and_workspace_across_modes() {
    let mut win_dp2 = stashed(sample_window(
        2,
        2,
        (1280.0, 720.0),
        ("Design Doc", "org.example.doc"),
    ));
    win_dp2.output_name = Some("DP-2".to_owned());

    let sections = vec![GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Stash,
        windows: vec![win_dp2.clone()],
    }];
    let multi_grid = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        output_count: 2,
        ..layout_input(sections.clone())
    });
    assert_eq!(
        multi_grid.cards[0].origin_badge.as_deref(),
        Some("From DP-2 · WS 2")
    );
    let multi_filt = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        output_count: 2,
        filter_query: "design",
        ..layout_input(sections.clone())
    });
    assert_eq!(
        multi_filt.cards[0].origin_badge.as_deref(),
        Some("From DP-2 · WS 2")
    );

    let single_grid = compute_global_overview_layout(&layout_input(sections));
    assert_eq!(
        single_grid.cards[0].origin_badge.as_deref(),
        Some("From WS 2")
    );

    win_dp2.stash_origin_output_missing = true;
    let missing_sections = vec![GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Stash,
        windows: vec![win_dp2],
    }];
    let missing_grid = compute_global_overview_layout(&layout_input(missing_sections));
    assert_eq!(
        missing_grid.cards[0].origin_badge.as_deref(),
        Some("From DP-2 · WS 2")
    );
}

#[test]
fn compute_overview_poses_applies_top_hud_inset_when_filter_active() {
    let w1 = WindowId(1);
    let mut sizes = BTreeMap::new();
    sizes.insert(w1, (1600.0, 900.0));
    let output = Size::new(1600, 900);

    let mut ov = OverviewState {
        active: true,
        all_items: vec![w1],
        items: vec![w1],
        selected: Some(w1),
        ..OverviewState::default()
    };

    let unfiltered = compute_overview_poses(&ov, &sizes, output, 32);
    ov.filter_query = "term".to_owned();
    let filtered = compute_overview_poses(&ov, &sizes, output, 32);

    let card_unfiltered = &unfiltered.cards[0];
    let card_filtered = &filtered.cards[0];
    assert!(
        card_filtered.visual_rect.y > card_unfiltered.visual_rect.y,
        "active filter query must shift overview cards down below the filter HUD"
    );
    assert!(
        card_filtered.visual_rect.y >= 32.0 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN - 0.1,
        "filtered card top {} must clear top_inset + OVERVIEW_FILTER_HUD_INSET + top_margin",
        card_filtered.visual_rect.y
    );
    let pose = &filtered.poses[&w1];
    assert_eq!(pose.rect.width, 1600.0);
    assert_eq!(pose.rect.height, 900.0);
}

#[test]
fn tall_section_centers_selected_row_and_manual_scroll_clamps_to_overscroll_bounds() {
    // 12 windows in WS 1 -> 3 rows on 1280x720 (4 cols per row), taller than `avail_h`!
    let ws1_wins: Vec<GlobalOverviewWindow> = (1..=12)
        .map(|i| sample_window(i, 1, (1280.0, 720.0), (&format!("Win {i}"), "foot")))
        .collect();
    let sections = active_workspace(ws1_wins);
    let sel_row0 = OverviewItemId::Window(WindowId(1));
    let sel_row2 = OverviewItemId::Window(WindowId(10));
    let base_input = |selected: &OverviewItemId, manual_scroll: bool, cam_y: f32| {
        compute_global_overview_layout(&GlobalOverviewLayoutInput {
            selected: Some(selected),
            camera_y: cam_y,
            manual_scroll,
            ..layout_input(sections.clone())
        })
    };

    let lay_r0 = base_input(&sel_row0, false, 0.0);
    let lay_r2 = base_input(&sel_row2, false, 0.0);
    assert!(lay_r0.cols >= 1);
    assert!(
        lay_r2.cards[9].row_in_section > lay_r0.cards[0].row_in_section,
        "window 10 must wrap onto a lower row than window 1"
    );
    assert!(
        lay_r2.camera_y > lay_r0.camera_y + 100.0,
        "selecting a lower row in a tall section must shift camera_y down to center that row ({} vs {})",
        lay_r0.camera_y,
        lay_r2.camera_y
    );

    // Verify selected row 2 is vertically centered in `[avail_top, out_h - bottom_margin]`.
    let avail_top = 32.0 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let avail_h = 720.0 - OVERVIEW_BOTTOM_MARGIN - avail_top;
    let viewport_mid = avail_top + avail_h * 0.5;
    let row2_top = lay_r2.cards[9].cell_rect.y;
    let row2_bottom = lay_r2.cards[9].label_rect.y + lay_r2.cards[9].label_rect.height;
    let row2_screen_mid = (row2_top + row2_bottom) * 0.5 - lay_r2.camera_y;
    assert!(
        (row2_screen_mid - viewport_mid).abs() < 1.0,
        "row 2 screen mid {row2_screen_mid} should center on {viewport_mid}"
    );

    // Manual scroll clamps strictly within `[min_camera_y, max_camera_y]`.
    let clamped_low = base_input(&sel_row0, true, -99_999.0);
    let clamped_high = base_input(&sel_row0, true, 99_999.0);
    assert_eq!(clamped_low.camera_y, clamped_low.min_camera_y);
    assert_eq!(clamped_high.camera_y, clamped_high.max_camera_y);
}

#[test]
fn filtered_row_caps_ghosts_ranks_pinned_recent_and_pans_when_overflowing() {
    let mut catalog: Vec<AppCatalogEntry> = (1..=6)
        .map(|i| {
            let mut app = sample_app(
                &format!("app-{i}"),
                &format!("Alpha Tool {i}"),
                &format!("alpha-{i}"),
                &[],
            );
            app.recent_rank = i as u32;
            app
        })
        .collect();
    catalog[1].pinned = true; // app-2 pinned should win over higher recent_rank unpinned!

    let layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        app_catalog: &catalog,
        filter_query: "alpha",
        ..layout_input(Vec::new())
    });
    assert_eq!(layout.filtered_items.len(), DEFAULT_MAX_GHOST_CARDS);
    assert_eq!(
        layout.filtered_items[0],
        OverviewItemId::GhostApp("app-2".to_owned()),
        "pinned app must outrank unpinned apps of equal fuzzy score"
    );
    assert_eq!(
        layout.filtered_items[1],
        OverviewItemId::GhostApp("app-6".to_owned()),
        "higher recent_rank must win among equal-score unpinned apps"
    );

    // Overflowing 6-window filtered row auto-centers selected rightmost card and clamps manual pan.
    let wins: Vec<GlobalOverviewWindow> = (1..=6)
        .map(|i| sample_window(i, 1, (1280.0, 720.0), (&format!("Term {i}"), "foot")))
        .collect();
    let sections = active_workspace(wins);
    let sel_first = OverviewItemId::Window(WindowId(1));
    let sel_last = OverviewItemId::Window(WindowId(6));
    let lay_first = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        filter_query: "foot",
        selected: Some(&sel_first),
        ..layout_input(sections.clone())
    });
    let lay_last = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        filter_query: "foot",
        selected: Some(&sel_last),
        ..layout_input(sections.clone())
    });
    assert!(
        lay_last.camera_x > lay_first.camera_x + 100.0,
        "overflowing filtered row must pan camera_x to reveal rightmost card"
    );
    let lay_pan_clamped = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        filter_query: "foot",
        selected: Some(&sel_first),
        camera_x: -99_999.0,
        manual_pan: true,
        ..layout_input(sections)
    });
    assert_eq!(lay_pan_clamped.camera_x, -OVERVIEW_SIDE_MARGIN);
}

fn assert_finite_grid(unfilt: &GlobalOverviewLayout) {
    assert!(unfilt.camera_x.is_finite());
    assert!(unfilt.camera_y.is_finite());
    assert_finite_scroll_bounds(unfilt);
    assert!(unfilt.cell_size.is_finite() && unfilt.cell_size >= 1.0);
    let card = &unfilt.cards[0];
    assert!(card.cell_rect.x.is_finite() && card.cell_rect.y.is_finite());
    assert!(card.visual_rect.width.is_finite() && card.visual_rect.height.is_finite());
    assert!(card.label_rect.y.is_finite() && card.label_rect.height.is_finite());
}

fn assert_finite_scroll_bounds(unfilt: &GlobalOverviewLayout) {
    assert!(unfilt.min_camera_y.is_finite());
    assert!(unfilt.max_camera_y.is_finite());
}

fn assert_valid_pose(pose: &WindowPose) {
    assert!(
        pose.rect.x.is_finite()
            && pose.rect.y.is_finite()
            && pose.rect.width >= 1.0
            && pose.rect.height >= 1.0
            && pose.scale.is_finite()
            && pose.scale > 0.0
    );
}

#[test]
fn global_layout_sanitizes_non_finite_inputs_and_deduplicates_ghost_desktop_ids() {
    let bad_win = sample_window(1, 1, (f32::NAN, f32::INFINITY), ("Bad Window", "app"));
    let sections = active_workspace(vec![bad_win]);
    // Unfiltered with NaN/Inf fields must stay 100% finite and positive.
    let unfilt = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        camera_x: f32::NAN,
        camera_y: f32::INFINITY,
        manual_pan: true,
        manual_scroll: true,
        cell_size: f32::NAN,
        card_gap: f32::INFINITY,
        label_height: f32::NEG_INFINITY,
        label_gap: f32::NAN,
        ..layout_input(sections.clone())
    });
    assert_finite_grid(&unfilt);
    assert_valid_pose(&unfilt.poses[&WindowId(1)]);
    // Filtered with duplicate `desktop_id`s deduplicates before enforcing `max_ghost_cards`.
    let mut gimp_low = sample_app("gimp", "GIMP Old", "gimp", &[]);
    gimp_low.recent_rank = 1;
    let mut gimp_high = sample_app("gimp", "GIMP", "gimp", &[]);
    gimp_high.recent_rank = 10;
    let catalog = vec![
        gimp_low,
        gimp_high,
        sample_app("gimp-2", "GIMP Alpha", "gimp-2", &[]),
        sample_app("gimp-3", "GIMP Beta", "gimp-3", &[]),
        sample_app("gimp-4", "GIMP Gamma", "gimp-4", &[]),
    ];
    let filt = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        app_catalog: &catalog,
        filter_query: "gimp",
        camera_x: f32::NAN,
        camera_y: f32::NAN,
        manual_pan: true,
        manual_scroll: true,
        cell_size: f32::INFINITY,
        card_gap: f32::NAN,
        label_height: f32::NAN,
        label_gap: f32::INFINITY,
        max_ghost_cards: 4,
        ..layout_input(sections)
    });
    assert!(filt.camera_x.is_finite() && filt.camera_y.is_finite());
    assert_eq!(
        filt.filtered_items,
        vec![
            OverviewItemId::GhostApp("gimp".to_owned()),
            OverviewItemId::GhostApp("gimp-2".to_owned()),
            OverviewItemId::GhostApp("gimp-3".to_owned()),
            OverviewItemId::GhostApp("gimp-4".to_owned()),
        ],
        "duplicate desktop_id must be deduplicated without wasting ghost card slots"
    );
}

fn rect_center(rect: Rect) -> (f32, f32) {
    (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
}

fn four_blank_margin_points(card: &OverviewCardGeometry) -> [(&'static str, f32, f32); 4] {
    let cell = card.cell_rect;
    let vis = card.visual_rect;
    let (vis_cx, vis_cy) = rect_center(vis);
    [
        ("top", vis_cx, (cell.y + vis.y) * 0.5),
        (
            "bottom",
            vis_cx,
            (vis.y + vis.height + cell.y + cell.height) * 0.5,
        ),
        ("left", (cell.x + vis.x) * 0.5, vis_cy),
        (
            "right",
            (vis.x + vis.width + cell.x + cell.width) * 0.5,
            vis_cy,
        ),
    ]
}

fn assert_window_card_margins(
    layout: &GlobalOverviewLayout,
    card: &OverviewCardGeometry,
    scroll: (f32, f32),
) {
    let (sx, sy) = scroll;
    let expected = Some(card.item.clone());
    for (side, cx, cy) in four_blank_margin_points(card) {
        assert!(card.cell_rect.contains(cx, cy), "{side} inside cell");
        assert!(!card.visual_rect.contains(cx, cy), "{side} outside visual");
        assert!(!card.label_rect.contains(cx, cy), "{side} outside label");
        assert_eq!(
            layout.hit_test_card_or_label_scrolled(sx, sy, cx - sx, cy - sy),
            None,
            "{:?} {side} margin must not hit",
            card.item
        );
    }
    let (vx, vy) = rect_center(card.visual_rect);
    let (lx, ly) = rect_center(card.label_rect);
    assert_eq!(
        layout.hit_test_card_or_label_scrolled(sx, sy, vx - sx, vy - sy),
        expected
    );
    assert_eq!(
        layout.hit_test_card_or_label_scrolled(sx, sy, lx - sx, ly - sy),
        expected
    );
}

fn assert_ghost_card_target(
    layout: &GlobalOverviewLayout,
    card: &OverviewCardGeometry,
    scroll: (f32, f32),
) {
    let (sx, sy) = scroll;
    let expected = Some(card.item.clone());
    for (side, cx, cy) in four_blank_margin_points(card) {
        assert!(card.cell_rect.contains(cx, cy), "{side} inside cell");
        assert!(!card.visual_rect.contains(cx, cy), "{side} outside icon");
        assert_eq!(
            layout.hit_test_card_or_label_scrolled(sx, sy, cx - sx, cy - sy),
            expected,
            "ghost card {side} margin must stay clickable"
        );
    }
    let (vx, vy) = rect_center(card.visual_rect);
    let (lx, ly) = rect_center(card.label_rect);
    assert_eq!(
        layout.hit_test_card_or_label_scrolled(sx, sy, vx - sx, vy - sy),
        expected
    );
    assert_eq!(
        layout.hit_test_card_or_label_scrolled(sx, sy, lx - sx, ly - sy),
        expected
    );
}

#[test]
fn blank_margins_exclude_window_cards_and_preserve_ghost_launch_targets() {
    let sections = vec![
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: true,
            },
            windows: vec![
                sample_window(1, 1, (1280.0, 720.0), ("Documentation", "docs")),
                sample_window(2, 1, (600.0, 1080.0), ("Portrait Tool", "tool")),
            ],
        },
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Stash,
            windows: vec![
                stashed(sample_window(3, 1, (1280.0, 720.0), ("Music", "music"))),
                stashed(sample_window(4, 1, (600.0, 1080.0), ("Notes", "notes"))),
            ],
        },
    ];
    let selected = OverviewItemId::Window(WindowId(1));
    let layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        selected: Some(&selected),
        ..layout_input(sections.clone())
    });
    for scroll in [
        (layout.camera_x, layout.camera_y),
        (layout.camera_x, layout.camera_y + 120.0),
    ] {
        for card in &layout.cards {
            assert_window_card_margins(&layout, card, scroll);
        }
    }

    let catalog = vec![sample_app("gimp", "GIMP", "gimp", &["image"])];
    let filtered = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        app_catalog: &catalog,
        filter_query: "gi",
        ..layout_input(sections)
    });
    let ghost = filtered
        .cards
        .iter()
        .find(|c| matches!(c.item, OverviewItemId::GhostApp(_)))
        .expect("ghost launch card");
    for scroll in [
        (filtered.camera_x, filtered.camera_y),
        (filtered.camera_x + 80.0, filtered.camera_y),
    ] {
        assert_ghost_card_target(&filtered, ghost, scroll);
    }
}

#[test]
fn previewing_empty_workspace_distinguishes_origin_and_centers_preview() {
    let sections = vec![
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: true,
            },
            windows: vec![sample_window(1, 1, (1280.0, 720.0), ("Origin", "foot"))],
        },
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 2,
                output_name: Some("DP-1".to_owned()),
                is_active: false,
            },
            windows: Vec::new(),
        },
        GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 3,
                output_name: Some("DP-1".to_owned()),
                is_active: false,
            },
            windows: vec![sample_window(3, 3, (1280.0, 720.0), ("Other", "firefox"))],
        },
    ];
    let preview = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        output_size: Size::new(1920, 1080),
        origin_workspace: 1,
        preview_workspace: Some(2),
        ..layout_input(sections.clone())
    });
    assert_eq!(preview.sections[0].badge.as_deref(), Some("ORIGIN"));
    assert!(!preview.sections[0].is_preview);
    assert_eq!(preview.sections[1].badge.as_deref(), Some("PREVIEW"));
    assert!(preview.sections[1].is_preview);
    assert!(preview.sections[1].is_empty_placeholder);
    assert_eq!(preview.sections[2].badge, None);
    assert!(!preview.sections[2].is_preview);

    let avail_top = 32.0 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let avail_h = 1080.0 - OVERVIEW_BOTTOM_MARGIN - avail_top;
    let viewport_mid = avail_top + avail_h * 0.5;
    let ws2_top = preview.sections[1].rect.y;
    let ws2_bottom =
        ws2_top + SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP + EMPTY_SECTION_PLACEHOLDER_HEIGHT;
    let ws2_mid_screen = (ws2_top + ws2_bottom) * 0.5 - preview.camera_y;
    assert!((ws2_mid_screen - viewport_mid).abs() < 0.5);

    let same_origin = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        output_size: Size::new(1920, 1080),
        origin_workspace: 1,
        preview_workspace: Some(1),
        ..layout_input(sections)
    });
    assert_eq!(same_origin.sections[0].badge.as_deref(), Some("ACTIVE"));
    assert!(!same_origin.sections[0].is_preview);
}

#[test]
fn stash_section_header_badge_pluralizes_window_count() {
    let one_stash = vec![GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Stash,
        windows: vec![stashed(sample_window(
            1,
            1,
            (1280.0, 720.0),
            ("Friends List", "steam"),
        ))],
    }];
    let two_stash = vec![GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Stash,
        windows: vec![
            stashed(sample_window(
                1,
                1,
                (1280.0, 720.0),
                ("Friends List", "steam"),
            )),
            stashed(sample_window(
                2,
                1,
                (1280.0, 720.0),
                ("Appearance", "org.kylver.Settings"),
            )),
        ],
    }];
    let layout_one = compute_global_overview_layout(&layout_input(one_stash));
    let layout_two = compute_global_overview_layout(&layout_input(two_stash));
    assert_eq!(layout_one.sections[0].badge.as_deref(), Some("1 window"));
    assert_eq!(layout_two.sections[0].badge.as_deref(), Some("2 windows"));
    assert_eq!(format_stash_window_count(0), "0 windows");
}
