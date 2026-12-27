// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use kylver_tokens::Rgba;
use rune::{ElementInfo, Key};

const CARD: &str = "luau-modal-card:kylver.emojis";

struct ThemeCase<'a> {
    tag: &'a str,
    theme_toml: &'a str,
    sans: &'a str,
    mono: &'a str,
}

fn emoji_picker(case: &ThemeCase<'_>, size: (f32, f32)) -> HeadlessHarness {
    let mut h = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Rich),
        viewport_size: size,
        scale: 1.0,
        bar_mode: BarMode::StatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        open_modal: Some("kylver.emojis".into()),
        embedded_fonts: false,
        ..HarnessConfig::default()
    })
    .expect("offline emoji picker");
    h.hub()
        .apply_theme_toml(case.theme_toml)
        .expect("apply theme override");
    h.set_font_families(case.sans, case.mono);
    h.settle();
    h
}

fn key(suffix: &str) -> String {
    format!("luau:kylver.emojis:emoji-{suffix}")
}

fn rect(h: &HeadlessHarness, suffix: &str) -> [f32; 4] {
    h.element_rect(&key(suffix))
        .unwrap_or_else(|| panic!("missing element {suffix}"))
}

fn inside([x, y, w, h]: [f32; 4], [left, top, width, height]: [f32; 4]) -> bool {
    x >= left - 0.5 && y >= top - 0.5 && x + w <= left + width + 0.5 && y + h <= top + height + 0.5
}

fn texts_inside(h: &HeadlessHarness, bounds: [f32; 4]) -> Vec<ElementInfo> {
    h.elements()
        .into_iter()
        .filter(|el| !el.exiting && el.text.is_some() && inside(el.rect, bounds))
        .collect()
}

fn text_joined(h: &HeadlessHarness, suffix: &str) -> String {
    texts_inside(h, rect(h, suffix))
        .into_iter()
        .filter_map(|el| el.text)
        .collect::<Vec<_>>()
        .join(" ")
}

fn press_text(h: &mut HeadlessHarness, s: &str) {
    h.press_key(Key::Text(s.into()));
    h.settle();
}

fn press_key(h: &mut HeadlessHarness, k: Key) {
    h.press_key(k);
    h.settle();
}

fn wait_rest(h: &mut HeadlessHarness) {
    for _ in 0..3 {
        h.step(0.2);
    }
    h.settle();
}

fn save_snap(h: &HeadlessHarness, name: &str) -> Vec<u8> {
    let png = h.render_software_png().expect("render emoji picker png");
    assert!(!png.is_empty(), "{name}: empty png");
    if let Ok(dir) = std::env::var("KYLVER_SNAP_DIR") {
        let out = PathBuf::from(dir).join(format!("{name}.png"));
        std::fs::write(out, &png).expect("write emoji picker png");
    }
    png
}

fn assert_no_footer_clipping(h: &HeadlessHarness, tag: &str) {
    let card = h.element_rect(CARD).expect("modal card");
    let body_key = if h.element_rect(&key("grid")).is_some() {
        "grid"
    } else {
        "empty"
    };
    for suffix in [
        "search-bar",
        "category-tabs",
        body_key,
        "footer-preview",
        "footer",
        "footer-hint",
    ] {
        let r = rect(h, suffix);
        assert!(
            inside(r, card),
            "{tag}: {suffix} {r:?} escaped card {card:?}"
        );
    }
    if h.element_rect(&key("footer-copy")).is_some() {
        let hint = rect(h, "footer-hint");
        let copy = rect(h, "footer-copy");
        assert!(inside(copy, card), "{tag}: footer-copy escaped card");
        assert!(
            hint[0] + hint[2] <= copy[0] + 0.5,
            "{tag}: footer-hint {hint:?} overlapped footer-copy {copy:?}"
        );
    }
}

fn assert_five_rows_of_ten(h: &HeadlessHarness, tag: &str) {
    let cells: Vec<String> = h
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.key)
        .filter(|k| k.starts_with("luau:kylver.emojis:emoji-cell:"))
        .collect();
    assert_eq!(cells.len(), 49, "{tag}: expected 49 cat matches");
    let r1 = rect(h, "cell:1");
    let r10 = rect(h, "cell:10");
    let r11 = rect(h, "cell:11");
    let r49 = rect(h, "cell:49");
    assert!((r1[1] - r10[1]).abs() <= 0.5, "{tag}: row 1 misaligned");
    assert!(r11[1] > r1[1] + r1[3], "{tag}: row 2 must sit below row 1");
    assert!((r1[0] - r11[0]).abs() <= 0.5, "{tag}: col 1 misaligned");
    assert!(r49[1] > r11[1], "{tag}: row 5 must sit below row 2");
}

fn check_cat_walkthrough(h: &mut HeadlessHarness, tag: &str) -> Vec<u8> {
    press_text(h, "cat");
    assert_eq!(text_joined(h, "match-count"), "49 of 1,502");
    assert!(h.element_rect(&key("search-clear")).is_some());
    assert_five_rows_of_ten(h, tag);

    press_key(h, Key::Right);
    assert_eq!(text_joined(h, "footer-name"), "Grinning cat");
    assert_eq!(
        text_joined(h, "footer-keywords"),
        "animal · cat · face · grinning · mouth · open"
    );
    assert!(text_joined(h, "footer-hint").contains("Clear"));
    assert!(text_joined(h, "footer-copy").contains("Copy"));
    assert_no_footer_clipping(h, tag);
    let png = save_snap(h, tag);

    press_key(h, Key::Down);
    assert_ne!(text_joined(h, "footer-name"), "Grinning cat");
    press_key(h, Key::Up);
    assert_eq!(text_joined(h, "footer-name"), "Grinning cat");
    if tag == "cat-rounded-inter" {
        press_key(h, Key::Down);
        save_snap(h, "cat-moved-down");
        press_key(h, Key::Up);
    }

    press_key(h, Key::Escape);
    assert_eq!(
        h.telemetry()["active_modal"].as_str(),
        Some("kylver.emojis")
    );
    assert_eq!(text_joined(h, "match-count"), "1,502");
    assert!(text_joined(h, "footer-hint").contains("Close"));
    assert!(h.element_rect(&key("search-clear")).is_none());
    png
}

#[test]
fn emoji_picker_matches_rounded_inter_and_square_firacode_states() {
    let cases = [
        ThemeCase {
            tag: "cat-rounded-inter",
            theme_toml: "roundness = 1.0\n[typography]\nsans = \"Inter\"\n[motion]\nanimations_enabled = false\n",
            sans: "Inter",
            mono: "ui-monospace",
        },
        ThemeCase {
            tag: "cat-square-firacode",
            theme_toml: "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\n[motion]\nanimations_enabled = false\n",
            sans: "FiraCode Nerd Font Propo",
            mono: "FiraCode Nerd Font Propo",
        },
    ];
    let mut renders = Vec::new();
    for case in &cases {
        let mut h = emoji_picker(case, (1440.0, 900.0));
        let png = check_cat_walkthrough(&mut h, case.tag);
        renders.push(png);
    }
    assert_ne!(
        renders[0], renders[1],
        "rounded Inter and square FiraCode renders must differ"
    );
}

#[test]
fn emoji_picker_zero_results_tab_and_escape_flow() {
    let case = ThemeCase {
        tag: "cat-zero-results",
        theme_toml: "roundness = 1.0\n[typography]\nsans = \"Inter\"\n[motion]\nanimations_enabled = false\n",
        sans: "Inter",
        mono: "ui-monospace",
    };
    let mut h = emoji_picker(&case, (1440.0, 900.0));
    press_text(&mut h, "zzzx");
    wait_rest(&mut h);
    assert_eq!(text_joined(&h, "match-count"), "0 of 1,502");
    assert_eq!(text_joined(&h, "empty-label"), "No matches for \"zzzx\"");
    assert!(h.element_rect(&key("footer-copy")).is_none());
    let zero_hint = text_joined(&h, "footer-hint");
    assert!(!zero_hint.contains("Move"));
    assert!(zero_hint.contains("Clear"));
    assert_no_footer_clipping(&h, "cat-zero-results");
    save_snap(&h, "cat-zero-results");

    press_key(&mut h, Key::Tab);
    wait_rest(&mut h);
    assert_eq!(text_joined(&h, "search-query"), "Search emojis...");
    assert!(h.element_rect(&key("footer-copy")).is_some());
    assert!(text_joined(&h, "footer-hint").contains("Close"));
    save_snap(&h, "after-tab-category");

    press_key(&mut h, Key::Escape);
    assert!(
        h.telemetry()["active_modal"].is_null(),
        "Escape on empty query must close the modal"
    );
}

fn pixel_rgba(img: &image::RgbaImage, x: f32, y: f32) -> Rgba {
    let px = x.round().clamp(0.0, (img.width() - 1) as f32) as u32;
    let py = y.round().clamp(0.0, (img.height() - 1) as f32) as u32;
    let [r, g, b, a] = img.get_pixel(px, py).0;
    Rgba::from_rgba8(r, g, b, a)
}

fn assert_keycap_border_contrast(h: &HeadlessHarness, png: &[u8], tag: &str) {
    let img = image::load_from_memory(png)
        .expect("decode emoji picker png")
        .to_rgba8();
    let cap = rect(h, "hint-tab:cap");
    let mid_x = cap[0] + cap[2] * 0.5;
    let border_px = pixel_rgba(&img, mid_x, cap[1] + 0.5);
    let card_px = pixel_rgba(&img, mid_x, cap[1] - 3.0);
    let fill_px = pixel_rgba(&img, mid_x, cap[1] + 2.5);
    let vs_card = border_px.contrast_ratio(card_px);
    let vs_fill = border_px.contrast_ratio(fill_px);
    assert!(
        vs_card >= 3.0,
        "{tag}: keycap border vs card contrast {vs_card:.2} < 3.0 (border={border_px:?}, card={card_px:?})"
    );
    assert!(
        vs_fill >= 3.0,
        "{tag}: keycap border vs fill contrast {vs_fill:.2} < 3.0 (border={border_px:?}, fill={fill_px:?})"
    );
}

fn visible_category_tabs(h: &HeadlessHarness) -> Vec<[f32; 4]> {
    h.elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter(|el| {
            el.key
                .as_deref()
                .is_some_and(|k| k.starts_with("luau:kylver.emojis:emoji-tab:"))
        })
        .map(|el| el.rect)
        .collect()
}

fn assert_track_and_preview_spacing(h: &HeadlessHarness, tag: &str) {
    let track = rect(h, "category-track");
    let tabs = visible_category_tabs(h);
    assert_eq!(tabs.len(), 3, "{tag}: expected 3 visible category tabs");
    for tab in tabs {
        assert!(
            tab[1] - track[1] >= 2.5 && (track[1] + track[3]) - (tab[1] + tab[3]) >= 2.5,
            "{tag}: category tab {tab:?} lacks vertical track padding inside {track:?}"
        );
    }
    let name = rect(h, "footer-name");
    let keywords = rect(h, "footer-keywords");
    assert!(
        keywords[1] - (name[1] + name[3]) >= 3.5,
        "{tag}: preview title {name:?} and keywords {keywords:?} gap < 4 px"
    );
}

#[test]
fn emoji_picker_keycap_border_contrast_in_dark_and_light_themes() {
    let cases = [
        ThemeCase {
            tag: "keycap-dark",
            theme_toml: "roundness = 1.0\n[typography]\nsans = \"Inter\"\n[motion]\nanimations_enabled = false\n",
            sans: "Inter",
            mono: "ui-monospace",
        },
        ThemeCase {
            tag: "keycap-light",
            theme_toml: "preset = \"kylver-light\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\n[motion]\nanimations_enabled = false\n",
            sans: "Inter",
            mono: "ui-monospace",
        },
    ];
    for case in &cases {
        let mut h = emoji_picker(case, (1440.0, 900.0));
        press_text(&mut h, "cat");
        let png = save_snap(&h, case.tag);
        assert_keycap_border_contrast(&h, &png, case.tag);
        assert_track_and_preview_spacing(&h, case.tag);
    }
}

#[test]
fn emoji_picker_scaled_text_keeps_inline_footer_and_three_tabs() {
    let cases = [
        ThemeCase {
            tag: "cat-base-size-15",
            theme_toml: "roundness = 1.0\n[typography]\nsans = \"Inter\"\nbase_size = 15.0\n[motion]\nanimations_enabled = false\n",
            sans: "Inter",
            mono: "ui-monospace",
        },
        ThemeCase {
            tag: "cat-base-size-15-firacode",
            theme_toml: "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nbase_size = 15.0\n[motion]\nanimations_enabled = false\n",
            sans: "FiraCode Nerd Font Propo",
            mono: "FiraCode Nerd Font Propo",
        },
    ];
    for case in &cases {
        let mut h = emoji_picker(case, (1440.0, 900.0));
        press_text(&mut h, "cat");
        press_key(&mut h, Key::Right);
        assert_no_footer_clipping(&h, case.tag);
        assert_track_and_preview_spacing(&h, case.tag);

        let hint = rect(&h, "footer-hint");
        let copy = rect(&h, "footer-copy");
        let hint_cy = hint[1] + hint[3] * 0.5;
        let copy_cy = copy[1] + copy[3] * 0.5;
        assert!(
            (hint_cy - copy_cy).abs() <= 1.5,
            "{}: footer must stay inline at base_size=15.0 (hint={hint:?}, copy={copy:?})",
            case.tag
        );
        assert!(
            copy[3] >= 33.0,
            "{}: Copy button height {} must scale >= 33 px at base_size=15.0",
            case.tag,
            copy[3]
        );
        let cap = rect(&h, "footer-copy-cap");
        assert!(
            cap[1] - copy[1] >= 2.0 && (copy[1] + copy[3]) - (cap[1] + cap[3]) >= 2.0,
            "{}: Copy keycap {cap:?} lacks vertical padding inside {copy:?}",
            case.tag
        );
        save_snap(&h, case.tag);
    }
}
