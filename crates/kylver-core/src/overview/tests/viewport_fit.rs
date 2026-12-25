// SPDX-License-Identifier: MIT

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

fn long_title_fixture() -> (Vec<GlobalOverviewSectionInput>, Vec<AppCatalogEntry>) {
    let win = stashed(sample_window(
        1,
        2,
        (1920.0, 1080.0),
        (
            "GIMP Reference Manual — Very Long Window Title For Short Viewports",
            "org.mozilla.firefox",
        ),
    ));
    let sections = vec![GlobalOverviewSectionInput {
        kind: OverviewSectionKind::Stash,
        windows: vec![win],
    }];
    let catalog = vec![sample_app(
        "org.gimp.GIMP",
        "GIMP Very Long Application Name For Launch Card",
        "gimp",
        &["image", "editor"],
    )];
    (sections, catalog)
}

fn assert_selected_label_fits(
    layout: &GlobalOverviewLayout,
    selected: &OverviewItemId,
    (out_w, out_h): (i32, i32),
    top_inset: i32,
) {
    let card = layout
        .cards
        .iter()
        .find(|card| &card.item == selected)
        .expect("selected card present");
    let min_top = top_inset as f32 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let max_bottom = out_h as f32 - OVERVIEW_BOTTOM_MARGIN;
    let expected_label_y = card.cell_rect.y + card.cell_rect.height + DEFAULT_OVERVIEW_LABEL_GAP;

    assert!(
        card.cell_rect.y >= min_top - 0.01,
        "{out_w}x{out_h} inset={top_inset}: cell top {} < {min_top}",
        card.cell_rect.y
    );
    assert!(
        (card.label_rect.y - expected_label_y).abs() < 0.01,
        "{out_w}x{out_h} inset={top_inset}: label y {} != {expected_label_y}",
        card.label_rect.y
    );
    assert!(
        (card.label_rect.height - DEFAULT_OVERVIEW_LABEL_HEIGHT).abs() < 0.01,
        "{out_w}x{out_h} inset={top_inset}: label height {} shrunk from {}",
        card.label_rect.height,
        DEFAULT_OVERVIEW_LABEL_HEIGHT
    );
    assert!(
        card.label_rect.y + card.label_rect.height <= max_bottom + 0.01,
        "{out_w}x{out_h} inset={top_inset}: label bottom {} > {max_bottom}",
        card.label_rect.y + card.label_rect.height
    );

    let vp_top = top_inset as f32 + OVERVIEW_FILTER_HUD_INSET;
    let vp = Rect::new(0.0, vp_top, out_w as f32, max_bottom - vp_top);
    assert!(
        is_overview_card_in_viewport(card, (0.0, 0.0), (layout.camera_x, layout.camera_y), vp),
        "{out_w}x{out_h} inset={top_inset}: {selected:?} outside viewport"
    );

    let (lx, ly) = rect_center(card.label_rect);
    assert_eq!(
        layout.hit_test_card_or_label_scrolled(
            layout.camera_x,
            layout.camera_y,
            lx - layout.camera_x,
            ly - layout.camera_y,
        ),
        Some(selected.clone())
    );
}

struct ViewportCase {
    viewport: (i32, i32),
    top_inset: i32,
    cell_size: f32,
}

fn assert_targets_fit_viewport(
    sections: &[GlobalOverviewSectionInput],
    catalog: &[AppCatalogEntry],
    targets: &[OverviewItemId],
    case: ViewportCase,
) {
    for selected in targets {
        let layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            app_catalog: catalog,
            filter_query: "gimp",
            selected: Some(selected),
            output_size: Size::new(case.viewport.0, case.viewport.1),
            top_inset: case.top_inset,
            cell_size: case.cell_size,
            ..layout_input(sections.to_vec())
        });
        assert_selected_label_fits(&layout, selected, case.viewport, case.top_inset);
    }
}

#[test]
fn filtered_selected_labels_fit_all_viewports_insets_and_cell_targets() {
    let (sections, catalog) = long_title_fixture();
    let targets = [
        OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
        OverviewItemId::Window(WindowId(1)),
    ];

    for viewport in MEASURED_VIEWPORTS {
        for top_inset in [0, 32] {
            for cell_size in [DEFAULT_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE] {
                assert_targets_fit_viewport(
                    &sections,
                    &catalog,
                    &targets,
                    ViewportCase {
                        viewport,
                        top_inset,
                        cell_size,
                    },
                );
            }
        }
    }
}

#[test]
fn short_viewport_shrinks_preview_before_label_and_unfiltered_grid_uses_height() {
    let (sections, catalog) = long_title_fixture();
    let ghost = OverviewItemId::GhostApp("org.gimp.GIMP".to_owned());

    let tight = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        app_catalog: &catalog,
        filter_query: "gimp",
        selected: Some(&ghost),
        output_size: Size::new(640, 220),
        top_inset: 32,
        cell_size: MAX_OVERVIEW_CELL_SIZE,
        ..layout_input(sections.clone())
    });
    assert_eq!(tight.cell_size, 1.0);
    assert_eq!(
        tight.cards[0].label_rect.height,
        DEFAULT_OVERVIEW_LABEL_HEIGHT
    );
    assert!(
        (tight.cards[0].label_rect.y
            - (tight.cards[0].cell_rect.y
                + tight.cards[0].cell_rect.height
                + DEFAULT_OVERVIEW_LABEL_GAP))
            .abs()
            < 0.01
    );

    let grid = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        output_size: Size::new(640, 480),
        top_inset: 32,
        cell_size: MAX_OVERVIEW_CELL_SIZE,
        ..layout_input(sections)
    });
    assert_eq!(grid.cols, 2);
    assert!((grid.cell_size - 240.0).abs() < 0.01);
    assert!(
        grid.cards[0].label_rect.y + grid.cards[0].label_rect.height
            <= 480.0 - OVERVIEW_BOTTOM_MARGIN + 0.01
    );
}
