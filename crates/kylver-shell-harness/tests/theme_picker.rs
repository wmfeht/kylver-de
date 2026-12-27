// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::{BarMode, HarnessConfig, HeadlessHarness};
use rune::{ElementInfo, Key};

const FRAME: &str = "luau-modal-frameless:kylver.theme-picker";
const PREFIX: &str = "luau:kylver.theme-picker:theme-";

#[derive(Clone, Copy)]
struct FontSpec {
    tag: &'static str,
    sans: &'static str,
    mono: &'static str,
    roundness: f32,
}

const ROUNDED_INTER: FontSpec = FontSpec {
    tag: "rounded",
    sans: "Inter",
    mono: "JetBrainsMono Nerd Font",
    roundness: 1.0,
};

const SQUARE_FIRACODE: FontSpec = FontSpec {
    tag: "square",
    sans: "FiraCode Nerd Font Propo",
    mono: "FiraCode Nerd Font Propo",
    roundness: 0.0,
};

#[derive(Clone, Copy, Debug)]
enum Part {
    FilterPill,
    FilterPlaceholder,
    FilterText,
    FilterClear,
    NavPrev,
    NavNext,
    Stage,
    DotRail,
    CountLabel,
    FooterHints,
    HintEscape,
    EmptyLabel,
    EmptyClear,
}

impl Part {
    const fn suffix(self) -> &'static str {
        match self {
            Self::FilterPill => "filter-pill",
            Self::FilterPlaceholder => "filter-placeholder",
            Self::FilterText => "filter-text",
            Self::FilterClear => "filter-clear",
            Self::NavPrev => "nav-prev",
            Self::NavNext => "nav-next",
            Self::Stage => "carousel-stage",
            Self::DotRail => "dot-rail",
            Self::CountLabel => "count-label",
            Self::FooterHints => "footer-hints",
            Self::HintEscape => "hint-escape",
            Self::EmptyLabel => "empty-label",
            Self::EmptyClear => "empty-clear",
        }
    }

    fn key(self) -> String {
        format!("{PREFIX}{}", self.suffix())
    }
}

fn picker_harness(size: (f32, f32), spec: FontSpec) -> HeadlessHarness {
    let mut h = HeadlessHarness::new(HarnessConfig {
        viewport_size: size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: false,
        ..HarnessConfig::default()
    })
    .expect("offline theme picker harness");
    h.set_font_families(spec.sans, spec.mono);
    h.set_scene("modal-theme-picker");
    h.settle();
    h
}

fn find_el(elements: &[ElementInfo], part: Part) -> &ElementInfo {
    let key = part.key();
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(key.as_str()) && !el.exiting)
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn has_el(elements: &[ElementInfo], part: Part) -> bool {
    let key = part.key();
    elements
        .iter()
        .any(|el| el.key.as_deref() == Some(key.as_str()) && !el.exiting)
}

fn text_under(elements: &[ElementInfo], part: Part) -> String {
    let parent = find_el(elements, part);
    elements
        .iter()
        .filter(|el| !el.exiting && el.path.starts_with(&parent.path))
        .filter_map(|el| el.text.as_deref())
        .collect::<Vec<_>>()
        .join("")
}

fn dot_count(elements: &[ElementInfo]) -> usize {
    let active_key = format!("{PREFIX}dot-active");
    let dot_prefix = format!("{PREFIX}dot:");
    elements
        .iter()
        .filter(|el| {
            !el.exiting
                && el
                    .key
                    .as_deref()
                    .is_some_and(|k| k.starts_with(&dot_prefix) || k == active_key)
        })
        .count()
}

fn type_query(h: &mut HeadlessHarness, query: &str) {
    for ch in query.chars() {
        h.press_key(Key::Text(ch.to_string()));
    }
}

fn click_part(h: &mut HeadlessHarness, part: Part) {
    let key = part.key();
    let rect = h
        .element_rect(&key)
        .unwrap_or_else(|| panic!("missing clickable {key}"));
    h.click_point(rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
}

fn render_image(h: &HeadlessHarness) -> image::RgbaImage {
    let bytes = h.render_software_png().expect("software PNG");
    image::load_from_memory(&bytes)
        .expect("decode PNG")
        .to_rgba8()
}

fn snap_if_requested(img: &image::RgbaImage, name: &str) {
    let Some(dir) = std::env::var_os("KYLVER_646_SNAP_DIR") else {
        return;
    };
    let path = PathBuf::from(dir).join(name);
    let _ = std::fs::create_dir_all(path.parent().expect("snap parent"));
    img.save(&path).expect("save snap PNG");
}

fn assert_no_default_focus_ring(img: &image::RgbaImage) {
    for (x, y, px) in img.enumerate_pixels() {
        let is_legacy =
            px[0].abs_diff(0x15) <= 2 && px[1].abs_diff(0x57) <= 2 && px[2].abs_diff(0x9a) <= 2;
        assert!(
            !is_legacy,
            "stray #15579a default focus ring pixel at ({x}, {y}): {px:?}"
        );
    }
}

fn assert_contained(outer: [f32; 4], inner: [f32; 4], part: Part) {
    assert!(
        inner[0] >= outer[0] - 1.0
            && inner[1] >= outer[1] - 1.0
            && inner[0] + inner[2] <= outer[0] + outer[2] + 1.0
            && inner[1] + inner[3] <= outer[1] + outer[3] + 1.0,
        "{part:?}: {inner:?} escaped {outer:?}"
    );
}

fn assert_initial_layout(els: &[ElementInfo], frame: [f32; 4], spec: FontSpec) {
    assert_eq!(
        text_under(els, Part::FilterPlaceholder),
        "Type to search themes"
    );
    assert!(!has_el(els, Part::FilterClear));
    assert_eq!(text_under(els, Part::CountLabel), "1 of 7");
    assert_eq!(text_under(els, Part::HintEscape), "EscCancel");
    assert_eq!(dot_count(els), 7, "{}: expected 7 dots", spec.tag);
    for part in [
        Part::FilterPill,
        Part::NavPrev,
        Part::NavNext,
        Part::Stage,
        Part::DotRail,
        Part::FooterHints,
    ] {
        assert_contained(frame, find_el(els, part).rect, part);
    }
    let prev = find_el(els, Part::NavPrev).rect;
    let stage = find_el(els, Part::Stage).rect;
    let next = find_el(els, Part::NavNext).rect;
    assert!(
        prev[0] + prev[2] <= stage[0] && stage[0] + stage[2] <= next[0],
        "nav buttons must stay clear of carousel stage: prev={prev:?} stage={stage:?} next={next:?}"
    );
}

fn verify_spec(spec: FontSpec) {
    let mut h = picker_harness((1440.0, 900.0), spec);
    h.hub()
        .apply_theme_toml(&format!(
            "preset = \"kylver\"\nroundness = {}\n",
            spec.roundness
        ))
        .expect("apply arctic dusk");
    h.settle();

    let els = h.elements();
    let frame = h.element_rect(FRAME).expect("modal frame rect");
    assert_initial_layout(&els, frame, spec);
    let default_img = render_image(&h);
    assert_no_default_focus_ring(&default_img);
    snap_if_requested(&default_img, &format!("{}-default.png", spec.tag));

    click_part(&mut h, Part::NavNext);
    assert_eq!(text_under(&h.elements(), Part::CountLabel), "2 of 7");
    click_part(&mut h, Part::NavPrev);
    let after_prev = h.elements();
    assert_eq!(text_under(&after_prev, Part::CountLabel), "1 of 7");
    assert!(
        !after_prev
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some("harness-tooltip")),
        "{}: stale tooltip remained visible after nav-prev became disabled",
        spec.tag
    );

    type_query(&mut h, "dark");
    let filtered = h.elements();
    assert_eq!(text_under(&filtered, Part::FilterText), "dark");
    assert!(has_el(&filtered, Part::FilterClear));
    assert_eq!(text_under(&filtered, Part::CountLabel), "1 of 2");
    assert_eq!(text_under(&filtered, Part::HintEscape), "EscClear search");
    assert_eq!(dot_count(&filtered), 2, "{}: expected 2 dots", spec.tag);
    let dark_img = render_image(&h);
    assert_no_default_focus_ring(&dark_img);
    snap_if_requested(&dark_img, &format!("{}-dark.png", spec.tag));

    h.press_key(Key::Escape);
    let cleared = h.elements();
    assert_eq!(text_under(&cleared, Part::CountLabel), "2 of 7");
    assert_eq!(text_under(&cleared, Part::HintEscape), "EscCancel");
    assert!(
        h.element_rect(FRAME).is_some(),
        "{}: first Esc must keep modal open",
        spec.tag
    );

    h.press_key(Key::Escape);
    assert!(
        h.element_rect(FRAME).is_none(),
        "{}: second Esc must cancel modal",
        spec.tag
    );
}

#[test]
fn rounded_inter_and_square_firacode_discoverable_search_and_navigation() {
    verify_spec(ROUNDED_INTER);
    verify_spec(SQUARE_FIRACODE);
}

#[test]
fn zero_match_and_narrow_scaled_layout_stay_clean() {
    let mut h = picker_harness((1440.0, 900.0), ROUNDED_INTER);
    type_query(&mut h, "zzzz");
    let els = h.elements();
    assert_eq!(text_under(&els, Part::CountLabel), "0 of 0");
    assert_eq!(text_under(&els, Part::EmptyLabel), "No matching themes");
    assert!(has_el(&els, Part::EmptyClear));
    assert_eq!(text_under(&els, Part::HintEscape), "EscClear search");
    snap_if_requested(&render_image(&h), "zero-match.png");

    h.press_key(Key::Enter);
    assert!(
        h.element_rect(FRAME).is_some(),
        "Enter on zero matches must not close modal"
    );
    click_part(&mut h, Part::EmptyClear);
    assert_eq!(text_under(&h.elements(), Part::CountLabel), "1 of 7");

    let mut narrow = picker_harness((640.0, 640.0), ROUNDED_INTER);
    narrow
        .hub()
        .apply_theme_toml("preset = \"kylver\"\n[typography]\nbase_size = 15.0\n")
        .expect("apply scaled theme");
    narrow.settle();
    let n_els = narrow.elements();
    let frame = narrow.element_rect(FRAME).expect("narrow frame");
    assert!(
        frame[2] <= 640.0 && frame[3] <= 640.0,
        "overflow: {frame:?}"
    );
    let search = find_el(&n_els, Part::FilterPill).rect;
    let dots = find_el(&n_els, Part::DotRail).rect;
    let footer = find_el(&n_els, Part::FooterHints).rect;
    assert_contained(frame, search, Part::FilterPill);
    assert_contained(frame, dots, Part::DotRail);
    assert_contained(frame, footer, Part::FooterHints);
    assert!(
        dots[1] + dots[3] <= footer[1],
        "dots overlap footer: {dots:?} vs {footer:?}"
    );
    snap_if_requested(&render_image(&narrow), "narrow-scaled.png");
}
