// SPDX-License-Identifier: MIT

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
fn click_layout_and_scroll_to_the_final_keyboard_layout() {
    let mut h = keyboard(FixtureProfile::Stress, BarEdge::Bottom, 1.0, 250.0);
    assert!(h.secondary_click_key(CHIP));
    let us = row_key("xkb-row:0");
    let japanese = row_key("xkb-row:2");
    let hangul = row_key("fcitx5-row:hangul");
    let german_check = row_key("xkb-row:1-check");
    let mozc_check = row_key("fcitx5-row:mozc-check");
    let initial = h.elements();
    assert_visible(element(&initial, &hangul));
    assert_visible(element(&initial, &mozc_check));
    assert_eq!(element(&initial, &japanese).visible[3], 0.0);
    let [x, y, w, height] = element(&initial, VIEWPORT).rect;
    assert!(height > 0.0);
    assert!(h.click_key(&hangul));
    assert_eq!(h.hub().fcitx5().snapshot().active_im, "hangul");
    assert!(h.element_rect(&mozc_check).is_none());
    assert_visible(element(&h.elements(), &format!("{hangul}-check")));
    h.scroll_point(x + w / 2.0, y + height / 2.0, 0.0, -1000.0);
    let scrolled = h.elements();
    assert_visible(element(&scrolled, &us));
    assert_visible(element(&scrolled, &german_check));
    assert_visible(element(&scrolled, &japanese));
    assert!(h.element_rect(&format!("{us}-check")).is_none());
    assert!(h.click_key(&us));
    let snapshot = h.hub().snapshot();
    assert_eq!(snapshot.compositor.raw().input.keyboard.active_index, 0);
    assert!(h.element_rect(&german_check).is_none());
    assert_visible(element(&h.elements(), &format!("{us}-check")));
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

fn assert_mozc_picker_sections(elements: &[ElementInfo]) {
    let im_header = element(elements, "luau:kylver.keyboard-layout:kbd-fcitx5-header");
    let xkb_header = element(elements, "luau:kylver.keyboard-layout:kbd-xkb-header");
    assert!(
        im_header.rect[1] < xkb_header.rect[1],
        "INPUT METHODS must appear above KEYBOARD LAYOUTS"
    );
    assert!(
        elements
            .iter()
            .any(|el| el.text.as_deref() == Some("Fcitx5"))
    );
    assert!(elements.iter().any(|el| el.text.as_deref() == Some("XKB")));
    assert_visible(element(
        elements,
        &format!("{}-check", row_key("fcitx5-row:mozc")),
    ));
    assert_visible(element(
        elements,
        &format!("{}-check", row_key("xkb-row:1")),
    ));
}

#[test]
fn overflow_row_and_picker_agree_on_mozc_and_escape_returns_to_overflow() {
    let mut h = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        edge: Some(BarEdge::Top),
        viewport_size: (640.0, 480.0),
        scale: 1.0,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("640x480 stress bar");
    h.settle();

    assert!(h.click_key("bar-overflow-btn"));
    h.settle();
    assert_eq!(h.telemetry()["active_popout"], "kylver.bar-overflow");
    assert!(
        h.elements()
            .iter()
            .any(|el| el.text.as_deref() == Some("Mozc あ")),
        "overflow menu must report active input method Mozc あ"
    );

    assert!(h.click_key("bar-overflow-item:kylver.keyboard-layout"));
    h.settle();
    assert_eq!(h.telemetry()["active_popout"], "kylver.keyboard-layout");
    assert_mozc_picker_sections(&h.elements());

    h.press_key(rune::Key::Tab);
    h.settle();
    assert!(
        h.focused_key()
            .is_some_and(|k| k.starts_with("luau:kylver.keyboard-layout:kbd-")),
        "Tab must move focus into keyboard layout rows, got {:?}",
        h.focused_key()
    );

    h.press_key(rune::Key::Escape);
    h.settle();
    assert_eq!(
        h.telemetry()["active_popout"],
        "kylver.bar-overflow",
        "Escape inside picker opened from overflow must return to More Bar Items"
    );
    h.press_key(rune::Key::Escape);
    h.settle();
    assert!(h.telemetry()["active_popout"].is_null());
    assert_eq!(
        h.focused_key(),
        Some("bar-overflow-btn"),
        "Escape from overflow must restore focus to bar-overflow-btn"
    );
}

#[test]
fn horizontal_chip_uses_full_bar_height_hit_area() {
    let h = keyboard(FixtureProfile::Rich, BarEdge::Top, 1.0, 480.0);
    let elements = h.elements();
    let chip = element(&elements, CHIP);
    assert!(
        (chip.rect[3] - 30.0).abs() <= 0.5,
        "horizontal bar chip should span full 30px height, got {:?}",
        chip.rect
    );
}

#[test]
fn picker_renders_rounded_inter_and_square_firacode_with_aligned_headers() {
    let mut rendered = Vec::new();
    for (tag, theme_toml, sans, mono) in [
        (
            "rounded-inter",
            "roundness = 1.0\n[typography]\nsans = \"Inter\"\n",
            "Inter",
            "ui-monospace",
        ),
        (
            "square-firacode",
            "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\n",
            "FiraCode Nerd Font Propo",
            "FiraCode Nerd Font Propo",
        ),
    ] {
        let mut h = HeadlessHarness::new(HarnessConfig {
            mode: HarnessMode::Offline(FixtureProfile::Stress),
            edge: Some(BarEdge::Top),
            viewport_size: (640.0, 480.0),
            scale: 1.0,
            bar_mode: BarMode::StatusBar,
            extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
            embedded_fonts: false,
            ..HarnessConfig::default()
        })
        .expect("picker style harness");
        h.hub()
            .apply_theme_toml(theme_toml)
            .expect("apply theme override");
        h.set_font_families(sans, mono);
        h.set_scene("panel-keyboard-layout");
        h.settle();

        let elements = h.elements();
        let im_header = element(&elements, "luau:kylver.keyboard-layout:kbd-fcitx5-header");
        let mozc = element(&elements, &row_key("fcitx5-row:mozc"));
        let im_text = text_in(&elements, im_header, "INPUT METHODS");
        let mozc_text = text_in(&elements, mozc, "Mozc");
        assert!(
            (im_text.rect[0] - mozc_text.rect[0]).abs() <= 0.5,
            "{tag}: INPUT METHODS ({:?}) must align with Mozc ({:?})",
            im_text.rect,
            mozc_text.rect
        );

        let png = h.render_software_png().expect("render picker png");
        assert!(!png.is_empty(), "{tag}: empty png");
        if let Ok(dir) = std::env::var("KYLVER_SNAP_DIR") {
            let path = std::path::PathBuf::from(dir).join(format!("picker-{tag}.png"));
            std::fs::write(path, &png).expect("write picker snapshot");
        }
        rendered.push(png);
    }
    assert_ne!(
        rendered[0], rendered[1],
        "rounded Inter and square FiraCode renders must differ"
    );
}
