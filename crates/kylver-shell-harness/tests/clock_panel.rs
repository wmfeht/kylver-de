// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_shell_core::BarEdge;
use kylver_shell_harness::{BarMode, HarnessConfig, HeadlessHarness};
use rune::ElementInfo;

const BAR: &str = "luau-bar:kylver.clock:kylver.clock.bar";
const WEEK: &str = "luau:kylver.clock:clock-week-header";
const WEEK_COL: &str = "luau:kylver.clock:clock-week-col";
const WEEK_DIV: &str = "luau:kylver.clock:clock-week-divider";
const DOW_ROW: &str = "luau:kylver.clock:clock-dow-row";
const GRID: &str = "luau:kylver.clock:clock-calendar-grid";
const CARD: &str = "luau-panel-card:kylver.clock";

fn harness(edge: BarEdge, open_panel: bool) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        edge: Some(edge),
        viewport_size: (1440.0, 900.0),
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_panel: open_panel.then(|| "kylver.clock".into()),
        ..HarnessConfig::default()
    })
    .expect("offline clock")
}

fn calendar(edge: BarEdge) -> HeadlessHarness {
    harness(edge, true)
}

fn element<'a>(elements: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn labels<'a>(elements: &'a [ElementInfo], parent: &ElementInfo) -> Vec<&'a ElementInfo> {
    elements
        .iter()
        .filter(|el| el.text.is_some() && el.path.starts_with(&parent.path) && !el.exiting)
        .collect()
}

fn near(actual: f32, expected: f32) {
    assert!((actual - expected).abs() <= 0.5, "{actual} vs {expected}");
}

fn centered_label<'a>(elements: &'a [ElementInfo], parent: &ElementInfo) -> &'a ElementInfo {
    let labels = labels(elements, parent);
    assert_eq!(labels.len(), 1, "{:?}", parent.key);
    let [x, y, w, h] = parent.rect;
    let [tx, ty, tw, th] = labels[0].rect;
    near(tx + tw / 2.0, x + w / 2.0);
    near(ty + th / 2.0, y + h / 2.0);
    labels[0]
}

fn assert_grid(elements: &[ElementInfo], show_iso_weeks: bool) {
    let grid = element(elements, GRID);
    let [x, gy, w, gh] = grid.rect;
    let width = (w + 4.0) / 7.0 - 4.0;

    let dow_row = element(elements, DOW_ROW);
    near(dow_row.rect[0], x);
    near(dow_row.rect[2], w);
    for col in 0..7 {
        let header = element(
            elements,
            &format!("luau:kylver.clock:clock-dow-{}", col + 1),
        );
        near(header.rect[0], x + col as f32 * (width + 4.0));
        near(header.rect[2], width);
        near(header.rect[3], 24.0);
        centered_label(elements, header);
    }

    let cells: Vec<_> = elements
        .iter()
        .filter(|el| el.path.starts_with(&grid.path) && !el.exiting)
        .filter(|el| {
            el.key
                .as_deref()
                .is_some_and(|k| k.starts_with("luau:kylver.clock:clock-day-"))
        })
        .collect();
    assert_eq!(cells.len(), 42);
    for (i, cell) in cells.iter().enumerate() {
        near(cell.rect[0], x + (i % 7) as f32 * (width + 4.0));
        near(cell.rect[2], width);
        near(cell.rect[3], 30.0);
        centered_label(elements, cell);
    }

    if show_iso_weeks {
        let week_header = element(elements, WEEK);
        let week_col = element(elements, WEEK_COL);
        let divider = element(elements, WEEK_DIV);
        near(week_header.rect[0], week_col.rect[0]);
        near(week_header.rect[2], week_col.rect[2]);
        near(week_header.rect[3], 24.0);
        centered_label(elements, week_header);
        near(divider.rect[1], gy);
        near(divider.rect[2], 1.0);
        near(divider.rect[3], gh);
        assert!(week_col.rect[0] + week_col.rect[2] < divider.rect[0]);
        assert!(divider.rect[0] + divider.rect[2] < x);
        for row in 0..6 {
            let week_cell = element(elements, &format!("luau:kylver.clock:clock-iso-w-{row}"));
            near(week_cell.rect[0], week_col.rect[0]);
            near(week_cell.rect[2], week_col.rect[2]);
            near(week_cell.rect[1], gy + row as f32 * 34.0);
            near(week_cell.rect[3], 30.0);
            centered_label(elements, week_cell);
        }
    } else {
        assert!(elements.iter().all(|el| el.key.as_deref() != Some(WEEK)));
        assert!(
            elements
                .iter()
                .all(|el| el.key.as_deref() != Some(WEEK_DIV))
        );
    }
}

fn bar_clock_open(h: &HeadlessHarness) -> bool {
    h.element_rect(CARD).is_some()
}

fn assert_contains(outer: [f32; 4], inner: [f32; 4], label: &str) {
    assert!(
        inner[0] >= outer[0] - 0.5
            && inner[1] >= outer[1] - 0.5
            && inner[0] + inner[2] <= outer[0] + outer[2] + 0.5
            && inner[1] + inner[3] <= outer[1] + outer[3] + 0.5,
        "{label} escaped container: inner={inner:?} outer={outer:?}"
    );
}

#[test]
fn clock_bar_hit_target_spans_full_bar_height() {
    let mut h = harness(BarEdge::Top, false);
    let elements = h.elements();
    let bar = element(&elements, BAR);
    near(bar.rect[1], 0.0);
    near(bar.rect[3], 30.0);
    let label = centered_label(&elements, bar);
    near(label.rect[1] + label.rect[3] / 2.0, 15.0);

    let mid_x = bar.rect[0] + bar.rect[2] / 2.0;
    for y in [2.0_f32, 15.0, 28.0] {
        assert!(!bar_clock_open(&h), "calendar should start closed at y={y}");
        h.click_point(mid_x, y);
        assert!(
            bar_clock_open(&h),
            "click at ({mid_x}, {y}) did not open calendar"
        );
        h.click_point(mid_x, y);
        assert!(
            !bar_clock_open(&h),
            "click at ({mid_x}, {y}) did not close calendar"
        );
    }
}

#[test]
fn week_toggle_uses_the_whole_column_and_realigns_the_month() {
    let mut h = calendar(BarEdge::Top);
    assert_grid(&h.elements(), true);
    let [x, y, w, height] = h.element_rect(WEEK).expect("week toggle");
    h.click_point(x + w - 2.0, y + height / 2.0);
    let elements = h.elements();
    assert_grid(&elements, true);
    let first = element(&elements, "luau:kylver.clock:clock-dow-1");
    assert_eq!(centered_label(&elements, first).text.as_deref(), Some("Su"));
}

#[test]
fn hiding_iso_weeks_redistributes_the_grid_over_seven_columns() {
    let mut h = calendar(BarEdge::Bottom);
    let mut config = h.hub().snapshot().config;
    config
        .extensions
        .set_extension_setting("kylver.clock", "show_iso_weeks", false.into());
    h.hub().set_config(config);
    // Configuration updates arrive on the service event worker.
    let deadline = Instant::now() + Duration::from_secs(2);
    while h.element_rect(WEEK).is_some() {
        assert!(Instant::now() < deadline, "ISO weeks still visible");
        std::thread::sleep(Duration::from_millis(5));
        h.settle();
    }
    assert_grid(&h.elements(), false);
}

#[test]
fn bottom_card_keeps_symmetric_insets_and_centered_month_actions() {
    let mut h = calendar(BarEdge::Bottom);
    for (action, glyph, month) in [
        ("next", "›", "January 2027"),
        ("prev", "‹", "December 2026"),
    ] {
        let elements = h.elements();
        let [_, y, _, height] = element(&elements, CARD).rect;
        let hero = element(&elements, "luau:kylver.clock:clock-panel-hero");
        let [_, gy, _, gh] = element(&elements, GRID).rect;
        near(hero.rect[1] - y, y + height - gy - gh);
        let key = format!("luau:kylver.clock:clock-{action}-month");
        let button = element(&elements, &key);
        assert_eq!(&button.rect[2..], &[30.0, 30.0]);
        let label = centered_label(&elements, button);
        assert_eq!(label.text.as_deref(), Some(glyph));
        near(label.text_style.as_ref().expect("arrow font").size, 18.0);
        assert!(h.click_key(&key));
        assert!(
            h.elements()
                .iter()
                .any(|el| el.text.as_deref() == Some(month) && !el.exiting)
        );
    }
}

#[test]
fn month_arrows_fit_their_buttons_at_one_and_a_half_font_scale() {
    let mut h = calendar(BarEdge::Top);
    h.hub().set_text_size(18.0).expect("1.5x typography");
    h.settle();
    let elements = h.elements();
    let card = element(&elements, CARD).rect;
    for action in ["prev", "next"] {
        let key = format!("luau:kylver.clock:clock-{action}-month");
        let button = element(&elements, &key);
        let label = centered_label(&elements, button);
        assert_eq!(&button.rect[2..], &[30.0, 30.0]);
        assert!(label.rect[3] <= button.rect[3], "{key}: {:?}", label.rect);
        near(label.text_style.as_ref().expect("arrow font").size, 24.0);
    }
    for key in [
        "luau:kylver.clock:clock-panel-hero-title",
        "luau:kylver.clock:clock-panel-hero-subtitle",
        "luau:kylver.clock:clock-year-progress-pct",
        "luau:kylver.clock:clock-week-header",
        "luau:kylver.clock:clock-week-col",
        "luau:kylver.clock:clock-day-2026-12-10",
    ] {
        assert_contains(card, element(&elements, key).rect, key);
    }
}

#[test]
fn square_firacode_and_light_theme_preserve_alignment_and_full_bar_target() {
    let mut h = HeadlessHarness::new(HarnessConfig {
        edge: Some(BarEdge::Top),
        viewport_size: (1440.0, 900.0),
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: false,
        open_panel: Some("kylver.clock".into()),
        ..HarnessConfig::default()
    })
    .expect("offline clock");
    h.set_font_families("FiraCode Nerd Font Propo", "FiraCode Nerd Font Propo");

    for toml in [
        "preset = \"kylver\"\nroundness = 0.0\n",
        "preset = \"kylver-light\"\nroundness = 1.0\n",
        "preset = \"kylver-light\"\nroundness = 0.0\n",
    ] {
        h.hub().apply_theme_toml(toml).expect("apply theme");
        h.settle();
        let elements = h.elements();
        let bar = element(&elements, BAR);
        near(bar.rect[1], 0.0);
        near(bar.rect[3], 30.0);
        let label = centered_label(&elements, bar);
        near(label.rect[1] + label.rect[3] / 2.0, 15.0);
        assert_grid(&elements, true);
        let card = element(&elements, CARD).rect;
        for key in [
            "luau:kylver.clock:clock-panel-hero-title",
            "luau:kylver.clock:clock-panel-hero-subtitle",
            "luau:kylver.clock:clock-year-progress-pct",
            "luau:kylver.clock:clock-day-2026-12-10",
        ] {
            assert_contains(card, element(&elements, key).rect, key);
        }
    }
}

#[test]
fn vertical_clock_centers_each_line_on_both_edges() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        let h = calendar(edge);
        let elements = h.elements();
        let bar = element(&elements, BAR);
        near(bar.rect[2], 32.0);
        let lines = labels(&elements, bar);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text.as_deref(), Some("10"));
        assert_eq!(lines[1].text.as_deref(), Some("42"));
        assert!(lines[0].rect[1] + lines[0].rect[3] <= lines[1].rect[1]);
        for line in lines {
            near(
                line.rect[0] + line.rect[2] / 2.0,
                bar.rect[0] + bar.rect[2] / 2.0,
            );
        }
    }
}
