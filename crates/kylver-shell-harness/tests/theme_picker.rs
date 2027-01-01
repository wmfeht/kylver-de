// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::{BarMode, HarnessConfig, HeadlessHarness};
use rune::{ElementInfo, Key};

const FRAME: &str = "luau-modal-frameless:kylver.theme-picker";
const PREFIX: &str = "theme-";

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

fn assert_filter_absent(els: &[ElementInfo], context: &str) {
    assert!(
        !has_el(els, Part::FilterPill),
        "{context}: filter pill must stay hidden when query is empty"
    );
    assert!(
        !has_el(els, Part::FilterClear),
        "{context}: filter clear button must stay hidden when query is empty"
    );
    assert!(
        !has_el(els, Part::FilterText),
        "{context}: filter text must stay hidden when query is empty"
    );
    assert!(
        !els.iter()
            .any(|el| !el.exiting && el.text.as_deref() == Some("Type to search themes")),
        "{context}: legacy placeholder text must not be rendered"
    );
}

fn assert_pill_compact_above_stage(els: &[ElementInfo], frame: [f32; 4], context: &str) {
    let pill = find_el(els, Part::FilterPill).rect;
    let stage = find_el(els, Part::Stage).rect;
    assert_contained(frame, pill, Part::FilterPill);
    assert!(
        pill[2] < frame[2] * 0.5,
        "{context}: filter pill should stay compact, not full-width: pill={pill:?} frame={frame:?}"
    );
    let pill_cx = pill[0] + pill[2] * 0.5;
    let frame_cx = frame[0] + frame[2] * 0.5;
    assert!(
        (pill_cx - frame_cx).abs() <= 2.0,
        "{context}: filter pill horizontally off-center: pill_cx={pill_cx} frame_cx={frame_cx}"
    );
    assert!(
        pill[1] + pill[3] <= stage[1] + 0.5,
        "{context}: filter pill overlaps stage: pill={pill:?} stage={stage:?}"
    );
}

fn find_instance_at(
    instances: &[rune::render::Instance],
    rect: [f32; 4],
) -> &rune::render::Instance {
    // Independent edge rounding during pixel snapping can shift width or height by up to 1px.
    instances
        .iter()
        .find(|inst| {
            inst.params[1] == 0.0
                && (inst.rect[0] - rect[0]).abs() <= 1.05
                && (inst.rect[1] - rect[1]).abs() <= 1.05
                && (inst.rect[2] - rect[2]).abs() <= 1.05
                && (inst.rect[3] - rect[3]).abs() <= 1.05
        })
        .unwrap_or_else(|| panic!("missing solid rendered instance for rect {rect:?}"))
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn approx_color(actual: [f32; 4], expected: rune::Color) -> bool {
    let a = expected.a;
    let exp = [
        linear_to_srgb(expected.r) * a,
        linear_to_srgb(expected.g) * a,
        linear_to_srgb(expected.b) * a,
        a,
    ];
    actual
        .iter()
        .zip(exp.iter())
        .all(|(x, y)| (x - y).abs() <= 0.02)
}

fn assert_pill_radii(h: &mut HeadlessHarness, tag: &str) {
    let els = h.elements();
    let pill_rect = find_el(&els, Part::FilterPill).rect;
    let clear_rect = find_el(&els, Part::FilterClear).rect;
    let tokens = h.hub().snapshot().theme.tokens;
    let look = kylver_kit::look::KylverLook::from_tokens(&tokens);
    let pill_inst = find_instance_at(h.instances(), pill_rect);
    let pill_radii = pill_inst.radii;
    let pill_border_w = pill_inst.params[0];
    let pill_border = pill_inst.border;
    if look.roundness <= 0.0 {
        assert_eq!(
            pill_radii, [0.0; 4],
            "{tag}: square mode pill must have 0px corners"
        );
    } else {
        assert!(
            pill_radii.iter().all(|&r| r > 0.0),
            "{tag}: rounded mode pill must have positive corners: {pill_radii:?}"
        );
    }
    assert!(
        (pill_border_w - 1.0).abs() <= 0.05,
        "{tag}: filter pill must use quiet 1px border, got {pill_border_w}"
    );
    assert!(
        approx_color(pill_border, look.text_muted),
        "{tag}: filter pill border {pill_border:?} must match accessible text_muted {:?}",
        look.text_muted
    );
    assert!(
        !approx_color(pill_border, look.kit.c.border_focus),
        "{tag}: filter pill border must not use focus accent"
    );

    let clear_el = find_el(&els, Part::FilterClear);
    assert_eq!(
        clear_el.role, "button",
        "{tag}: clear control must expose button role"
    );
    h.pointer_move(
        clear_rect[0] + clear_rect[2] * 0.5,
        clear_rect[1] + clear_rect[3] * 0.5,
    );
    h.settle();
    let clear_inst = find_instance_at(h.instances(), clear_rect);
    let inset = look.space.xs;
    if look.roundness <= 0.0 {
        assert_eq!(
            clear_inst.radii, [0.0; 4],
            "{tag}: square mode clear button must have 0px corners"
        );
    } else {
        let expected = (pill_radii[0] - inset).max(0.0);
        assert!(
            (clear_inst.radii[0] - expected).abs() <= 0.05,
            "{tag}: clear radius {:?} must match concentric pill radius {} - inset {} = {expected}",
            clear_inst.radii,
            pill_radii[0],
            inset
        );
    }
    h.pointer_move(0.0, 0.0);
    h.settle();
}

fn assert_initial_layout(els: &[ElementInfo], frame: [f32; 4], spec: FontSpec) {
    assert_filter_absent(els, spec.tag);
    assert_eq!(text_under(els, Part::CountLabel), "1 of 9");
    assert_eq!(text_under(els, Part::HintEscape), "EscCancel");
    assert_eq!(dot_count(els), 9, "{}: expected 9 dots", spec.tag);
    for part in [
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
    assert_eq!(text_under(&h.elements(), Part::CountLabel), "2 of 9");
    click_part(&mut h, Part::NavPrev);
    let after_prev = h.elements();
    assert_eq!(text_under(&after_prev, Part::CountLabel), "1 of 9");
    assert!(
        !after_prev
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some("harness-tooltip")),
        "{}: stale tooltip remained visible after nav-prev became disabled",
        spec.tag
    );

    type_query(&mut h, "dark");
    h.settle();
    let filtered = h.elements();
    let filtered_frame = h.element_rect(FRAME).expect("filtered modal frame rect");
    assert_eq!(text_under(&filtered, Part::FilterText), "dark");
    assert!(has_el(&filtered, Part::FilterClear));
    assert_pill_compact_above_stage(&filtered, filtered_frame, spec.tag);
    assert_pill_radii(&mut h, spec.tag);
    assert_eq!(text_under(&filtered, Part::CountLabel), "1 of 2");
    assert_eq!(text_under(&filtered, Part::HintEscape), "EscClear search");
    assert_eq!(dot_count(&filtered), 2, "{}: expected 2 dots", spec.tag);
    let dark_img = render_image(&h);
    assert_no_default_focus_ring(&dark_img);
    snap_if_requested(&dark_img, &format!("{}-dark.png", spec.tag));

    h.press_key(Key::Backspace);
    assert_eq!(text_under(&h.elements(), Part::FilterText), "dar");
    for _ in 0..3 {
        h.press_key(Key::Backspace);
    }
    let backspaced_empty = h.elements();
    assert_filter_absent(&backspaced_empty, &format!("{}-backspace", spec.tag));
    assert_eq!(text_under(&backspaced_empty, Part::HintEscape), "EscCancel");
    assert!(
        h.element_rect(FRAME).is_some(),
        "{}: Backspace to empty must keep modal open",
        spec.tag
    );

    type_query(&mut h, "dark");
    assert!(has_el(&h.elements(), Part::FilterPill));
    click_part(&mut h, Part::FilterClear);
    let after_clear_click = h.elements();
    assert_filter_absent(&after_clear_click, &format!("{}-clear-click", spec.tag));
    assert_eq!(
        text_under(&after_clear_click, Part::HintEscape),
        "EscCancel"
    );

    type_query(&mut h, "dark");
    assert!(has_el(&h.elements(), Part::FilterPill));
    h.press_key(Key::Escape);
    let cleared = h.elements();
    assert_filter_absent(&cleared, &format!("{}-esc", spec.tag));
    assert_eq!(text_under(&cleared, Part::CountLabel), "4 of 9");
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
    for (tag, roundness) in [("round-06", 0.6), ("round-20", 2.0)] {
        let mut h = picker_harness((1440.0, 900.0), ROUNDED_INTER);
        h.hub()
            .apply_theme_toml(&format!("preset = \"kylver\"\nroundness = {roundness}\n"))
            .expect("apply roundness");
        h.settle();
        type_query(&mut h, "dark");
        h.settle();
        let els = h.elements();
        let frame = h.element_rect(FRAME).expect("frame");
        assert_pill_compact_above_stage(&els, frame, tag);
        assert_pill_radii(&mut h, tag);
    }
}

#[test]
fn zero_match_and_narrow_scaled_layout_stay_clean() {
    let mut h = picker_harness((1440.0, 900.0), ROUNDED_INTER);
    type_query(&mut h, "zzzz");
    h.settle();
    let els = h.elements();
    let frame = h.element_rect(FRAME).expect("zero-match frame");
    assert_eq!(text_under(&els, Part::FilterText), "zzzz");
    assert_pill_compact_above_stage(&els, frame, "zero-match");
    // Default everfjord preset uses 0% roundness, verifying square corners on both pill and clear button.
    assert_pill_radii(&mut h, "zero-match-square");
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
    let cleared = h.elements();
    assert_filter_absent(&cleared, "empty-clear");
    assert_eq!(text_under(&cleared, Part::CountLabel), "1 of 9");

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
    assert_filter_absent(&n_els, "narrow-empty");
    let dots = find_el(&n_els, Part::DotRail).rect;
    let footer = find_el(&n_els, Part::FooterHints).rect;
    assert_contained(frame, dots, Part::DotRail);
    assert_contained(frame, footer, Part::FooterHints);
    assert!(
        dots[1] + dots[3] <= footer[1],
        "dots overlap footer: {dots:?} vs {footer:?}"
    );
    snap_if_requested(&render_image(&narrow), "narrow-scaled.png");

    type_query(
        &mut narrow,
        "dark-extra-long-filter-query-for-narrow-viewport",
    );
    narrow.settle();
    let nf_els = narrow.elements();
    let nf_frame = narrow.element_rect(FRAME).expect("narrow filtered frame");
    let pill = find_el(&nf_els, Part::FilterPill).rect;
    let nf_stage = find_el(&nf_els, Part::Stage).rect;
    let nf_dots = find_el(&nf_els, Part::DotRail).rect;
    let nf_footer = find_el(&nf_els, Part::FooterHints).rect;
    assert_contained(nf_frame, pill, Part::FilterPill);
    assert_contained(nf_frame, nf_dots, Part::DotRail);
    assert_contained(nf_frame, nf_footer, Part::FooterHints);
    assert!(
        pill[1] + pill[3] <= nf_stage[1] + 0.5,
        "narrow filter pill overlaps stage: {pill:?} vs {nf_stage:?}"
    );
    assert!(
        nf_dots[1] + nf_dots[3] <= nf_footer[1],
        "narrow filtered dots overlap footer: {nf_dots:?} vs {nf_footer:?}"
    );

    let mut tiny = picker_harness((320.0, 240.0), ROUNDED_INTER);
    tiny.hub()
        .apply_theme_toml("preset = \"kylver\"\n[typography]\nbase_size = 24.0\n")
        .expect("apply 2x font scale theme");
    tiny.settle();
    type_query(&mut tiny, "dark\nnewline-query-overflow-check");
    tiny.settle();
    let t_els = tiny.elements();
    let t_frame = tiny.element_rect(FRAME).expect("tiny frame");
    let t_pill = find_el(&t_els, Part::FilterPill).rect;
    let t_stage = find_el(&t_els, Part::Stage).rect;
    let t_clear = find_el(&t_els, Part::FilterClear).rect;
    assert_contained(t_frame, t_pill, Part::FilterPill);
    assert_contained(t_pill, t_clear, Part::FilterClear);
    assert!(
        t_pill[1] + t_pill[3] <= t_stage[1] + 0.5,
        "tiny filter pill overlaps stage: {t_pill:?} vs {t_stage:?}"
    );
    assert!(
        !text_under(&t_els, Part::FilterText).contains('\n'),
        "filter text must sanitize newlines"
    );
}
