// SPDX-License-Identifier: MIT

//! Pointer switching and layout of the bundled keyboard indicator and popup.

use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::ElementInfo;

const CHIP: &str = "luau-bar:kylver.keyboard-layout:kylver.keyboard-layout.chip";
const VIEWPORT: &str = "luau-panel-scroll:kylver.keyboard-layout";

fn keyboard(profile: FixtureProfile, edge: BarEdge, scale: f32, height: f32) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        edge: Some(edge),
        viewport_size: (1440.0, height),
        scale,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline keyboard indicator")
}

fn element<'a>(elements: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn row_key(source: &str) -> String {
    format!("luau:kylver.keyboard-layout:kbd-{source}")
}

fn text_in<'a>(elements: &'a [ElementInfo], row: &ElementInfo, text: &str) -> &'a ElementInfo {
    let [_, y, _, h] = row.rect;
    elements
        .iter()
        .find(|el| el.text.as_deref() == Some(text) && (y..y + h).contains(&el.rect[1]))
        .unwrap_or_else(|| panic!("missing {text} in {:?}", row.key))
}

fn assert_visible(row: &ElementInfo) {
    assert!(row.rect[3] > 0.0);
    assert_eq!(row.visible, row.rect, "clipped {:?}", row.key);
}

#[test]
fn short_lists_fit_above_and_below_the_bar_at_both_scales() {
    for edge in [BarEdge::Top, BarEdge::Bottom] {
        for scale in [1.0, 2.0] {
            let mut h = keyboard(FixtureProfile::Rich, edge, scale, 900.0);
            assert!(h.secondary_click_key(CHIP));
            let elements = h.elements();
            let viewport = element(&elements, VIEWPORT);
            assert_visible(viewport);
            let rows: Vec<_> = elements.iter().filter(|el| el.role == "menuitem").collect();
            assert_eq!(rows.len(), 4);
            for row in &rows {
                assert_visible(row);
            }
            let [_, y, _, height] = rows[3].rect;
            let space_below = viewport.rect[1] + viewport.rect[3] - y - height;
            assert!((0.0..=16.0).contains(&space_below), "{space_below}");
        }
    }
}

#[test]
fn click_layout_and_scroll_to_the_final_input_method() {
    let mut h = keyboard(FixtureProfile::Stress, BarEdge::Bottom, 1.0, 330.0);
    assert!(h.secondary_click_key(CHIP));
    let us = row_key("xkb-row:0");
    let hangul = row_key("fcitx5-row:hangul");
    let german_check = row_key("xkb-row:1-check");
    let mozc_check = row_key("fcitx5-row:mozc-check");
    let initial = h.elements();
    assert_visible(element(&initial, &us));
    assert_visible(element(&initial, &german_check));
    assert!(h.element_rect(&format!("{us}-check")).is_none());
    assert!(h.click_key(&us));
    let snapshot = h.hub().snapshot();
    assert_eq!(snapshot.compositor.raw().input.keyboard.active_index, 0);
    assert!(h.element_rect(&german_check).is_none());
    let elements = h.elements();
    assert_visible(element(&elements, &format!("{us}-check")));
    let [x, y, w, height] = element(&elements, VIEWPORT).rect;
    assert!(height > 0.0);
    assert_eq!(element(&elements, &hangul).visible[3], 0.0);
    h.scroll_point(x + w / 2.0, y + height / 2.0, 0.0, -1000.0);
    let scrolled = h.elements();
    assert_visible(element(&scrolled, &mozc_check));
    assert_visible(element(&scrolled, &hangul));
    assert!(h.click_key(&hangul));
    assert_eq!(h.hub().fcitx5().snapshot().active_im, "hangul");
    assert!(h.element_rect(&mozc_check).is_none());
    assert_visible(element(&h.elements(), &format!("{hangul}-check")));
}

#[test]
fn vertical_chip_centers_its_label_on_either_edge() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        let h = keyboard(FixtureProfile::Rich, edge, 1.0, 900.0);
        let elements = h.elements();
        let chip = element(&elements, CHIP);
        let [x, _, w, _] = chip.rect;
        let label = text_in(&elements, chip, "US");
        let font = label.text_style.as_ref().expect("chip typography");
        assert_eq!((font.size, font.weight), (10.0, 600.0));
        assert!((label.rect[0] + label.rect[2] / 2.0 - x - w / 2.0).abs() <= 0.5);
    }
}

#[test]
fn single_and_two_line_rows_align_and_mark_both_current_sources() {
    let mut h = keyboard(FixtureProfile::Stress, BarEdge::Top, 1.0, 900.0);
    assert!(h.secondary_click_key(CHIP));
    let elements = h.elements();
    let german = element(&elements, &row_key("xkb-row:1"));
    let mozc = element(&elements, &row_key("fcitx5-row:mozc"));
    let left = |row, name| text_in(&elements, row, name).rect[0];
    let right = |row, name| {
        let [x, _, w, _] = text_in(&elements, row, name).rect;
        x + w
    };
    assert_eq!(left(german, "German"), left(mozc, "Mozc"));
    let badge_edge = right(german, "DE");
    assert_eq!(badge_edge, right(mozc, "あ"));
    for (source, badge) in [("xkb-row:0", "US"), ("fcitx5-row:hangul", "한")] {
        let key = row_key(source);
        assert!(h.element_rect(&format!("{key}-check")).is_none());
        assert_eq!(badge_edge, right(element(&elements, &key), badge));
    }
    for source in ["xkb-row:1", "fcitx5-row:mozc"] {
        assert_visible(element(&elements, &format!("{}-check", row_key(source))));
    }
}
