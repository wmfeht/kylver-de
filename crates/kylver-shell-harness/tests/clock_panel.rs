// SPDX-License-Identifier: MIT

//! Layout and pointer regressions for the bundled clock and calendar.

use std::time::{Duration, Instant};

use kylver_shell_core::BarEdge;
use kylver_shell_harness::{BarMode, HarnessConfig, HeadlessHarness};
use rune::ElementInfo;

const WEEK: &str = "luau:kylver.clock:clock-week-header";
const GRID: &str = "luau:kylver.clock:clock-calendar-grid";

fn calendar(edge: BarEdge) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        edge: Some(edge),
        viewport_size: (1440.0, 900.0),
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_panel: Some("kylver.clock".into()),
        ..HarnessConfig::default()
    })
    .expect("offline clock")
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

fn assert_grid(elements: &[ElementInfo], columns: usize) {
    let grid = element(elements, GRID);
    let [x, _, w, _] = grid.rect;
    let width = (w + 4.0) / columns as f32 - 4.0;
    let cells: Vec<_> = elements
        .iter()
        .filter(|el| el.path.starts_with(&grid.path) && !el.exiting)
        .filter(|el| {
            el.key
                .as_deref()
                .is_some_and(|k| k.starts_with("luau:kylver.clock:clock-") && k != GRID)
        })
        .collect();
    assert_eq!(cells.len(), columns * 7);
    for (i, cell) in cells.iter().enumerate() {
        near(cell.rect[0], x + (i % columns) as f32 * (width + 4.0));
        near(cell.rect[2], width);
        near(cell.rect[3], if i < columns { 24.0 } else { 30.0 });
        centered_label(elements, cell);
    }
}

#[test]
fn week_toggle_uses_the_whole_column_and_realigns_the_month() {
    let mut h = calendar(BarEdge::Top);
    assert_grid(&h.elements(), 8);
    let [x, y, w, height] = h.element_rect(WEEK).expect("week toggle");
    h.click_point(x + w - 2.0, y + height / 2.0);
    let elements = h.elements();
    assert_grid(&elements, 8);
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
    assert_grid(&h.elements(), 7);
}

#[test]
fn bottom_card_keeps_symmetric_insets_and_centered_month_actions() {
    let mut h = calendar(BarEdge::Bottom);
    for (action, glyph, month) in [
        ("next", "›", "January 2027"),
        ("prev", "‹", "December 2026"),
    ] {
        let elements = h.elements();
        let [_, y, _, height] = element(&elements, "luau-panel-card:kylver.clock").rect;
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
    for action in ["prev", "next"] {
        let key = format!("luau:kylver.clock:clock-{action}-month");
        let button = element(&elements, &key);
        let label = centered_label(&elements, button);
        assert_eq!(&button.rect[2..], &[30.0, 30.0]);
        assert!(label.rect[3] <= button.rect[3], "{key}: {:?}", label.rect);
        near(label.text_style.as_ref().expect("arrow font").size, 24.0);
    }
}

#[test]
fn vertical_clock_centers_each_line_on_both_edges() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        let h = calendar(edge);
        let elements = h.elements();
        let bar = element(&elements, "luau-bar:kylver.clock:kylver.clock.bar");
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
