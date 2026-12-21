// SPDX-License-Identifier: MIT

//! Cross-profile scene transitions and software-rendered pixel checks.

use std::collections::HashSet;

use image::{Rgba, RgbaImage};
use kylver_shell_harness::HeadlessHarness;
use kylver_shell_harness::fixtures::FixtureProfile;
use serde_json::json;

use super::DEFAULT_RIGHT_ZONE;

const PANELS: [(&str, &str); 4] = [
    ("panel-bluetooth", "kylver.bluetooth"),
    ("panel-media", "kylver.media"),
    ("panel-clock", "kylver.clock"),
    ("panel-keyboard-layout", "kylver.keyboard-layout"),
];
const MODALS: [(&str, &str, &str); 3] = [
    (
        "modal-clipboard",
        "kylver.clipboard",
        "luau-modal-card:kylver.clipboard",
    ),
    (
        "modal-theme-picker",
        "kylver.theme-picker",
        "luau-modal-frameless:kylver.theme-picker",
    ),
    (
        "modal-emojis",
        "kylver.emojis",
        "luau-modal-card:kylver.emojis",
    ),
];

pub(super) fn assert_scenes_registered() {
    let scene_names: Vec<&str> = kylver_shell_harness::scenes::SCENES
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        scene_names.len(),
        26,
        "expected all 26 harness scenes to be registered, got {scene_names:?}"
    );
    let panels = PANELS.iter().map(|panel| panel.0);
    let modals = MODALS.iter().map(|modal| modal.0);
    for required in panels.chain(modals) {
        assert!(
            scene_names.contains(&required),
            "missing required scene `{required}` in SCENES"
        );
    }
}

pub(super) fn check_scenes(harness: &mut HeadlessHarness, profile: FixtureProfile) {
    let telem = harness.telemetry();
    assert_eq!(
        telem["extension_load_errors"].as_array().map(Vec::len),
        Some(0),
        "zero extension load errors required for {profile:?}: {telem:?}"
    );
    assert_eq!(
        telem["loaded_extensions"].as_array().map(Vec::len),
        Some(23),
        "all 23 bundled extensions must load cleanly in {profile:?}"
    );

    harness.set_scene("bar-luau-full");
    assert!(harness.element_rect("harness-bar-layer").is_some());
    if profile == FixtureProfile::Stress {
        assert_default_anchors(harness);
    }
    if matches!(profile, FixtureProfile::Rich | FixtureProfile::Stress) {
        assert_non_blank_software_png(harness, "bar-luau-full", None);
    }
    for panel in PANELS {
        check_panel(harness, profile, panel);
    }
    for modal in MODALS {
        check_modal(harness, profile, modal);
    }
}

fn assert_default_anchors(harness: &HeadlessHarness) {
    // Stress activates both indicators and MPRIS media, so all 11 bundled widgets render.
    let other_zones = [
        "kylver.workspaces",
        "kylver.media",
        "kylver.clock",
        "kylver.indicators",
    ];
    for default_id in other_zones.into_iter().chain(DEFAULT_RIGHT_ZONE) {
        let anchor = harness
            .anchor_rect(default_id)
            .unwrap_or_else(|| panic!("default 5-zone bar missing anchor for `{default_id}`"));
        assert!(
            anchor.width > 0.0 && anchor.height > 0.0,
            "default 5-zone bar widget `{default_id}` has zero anchor: {anchor:?}"
        );
    }
}

fn fits_viewport([x, y, width, height]: [f32; 4]) -> bool {
    x >= -0.5 && y >= -0.5 && x + width <= 1280.5 && y + height <= 800.5
}

fn check_panel(
    harness: &mut HeadlessHarness,
    profile: FixtureProfile,
    (scene, ext_id): (&str, &str),
) {
    harness.set_scene(scene);
    // With no MPRIS players, render_panel returns nil and the popup self-dismisses.
    let hidden = scene == "panel-media" && profile == FixtureProfile::Minimal;
    assert_eq!(
        harness.telemetry().get("active_popout"),
        Some(&json!((!hidden).then_some(ext_id))),
        "unexpected active popout for `{scene}` ({profile:?})"
    );
    let card_key = format!("luau-panel-card:{ext_id}");
    if hidden {
        assert!(
            harness.element_rect(&card_key).is_none(),
            "panel-media must auto-hide in Minimal profile when no players exist"
        );
        return;
    }
    let card_rect = harness
        .element_rect(&card_key)
        .unwrap_or_else(|| panic!("scene `{scene}` ({profile:?}) missing `{card_key}`"));
    assert!(
        card_rect[2] > 0.0 && card_rect[3] > 0.0 && fits_viewport(card_rect),
        "scene `{scene}` ({profile:?}) popup overflowed viewport: {card_rect:?}"
    );
    if matches!(profile, FixtureProfile::Rich | FixtureProfile::Stress) {
        assert_non_blank_software_png(harness, scene, Some(card_rect));
    }
}

fn check_modal(
    harness: &mut HeadlessHarness,
    profile: FixtureProfile,
    (scene, ext_id, inner_key): (&str, &str, &str),
) {
    harness.set_scene(scene);
    assert_eq!(
        harness.telemetry()["active_modal"].as_str(),
        Some(ext_id),
        "scene `{scene}` ({profile:?}) must open `{ext_id}` modal"
    );
    let inner_rect = harness.element_rect(inner_key).unwrap_or_else(|| {
        panic!("scene `{scene}` ({profile:?}) missing inner modal element `{inner_key}`")
    });
    assert!(
        inner_rect[2] >= 120.0 && inner_rect[3] >= 80.0 && fits_viewport(inner_rect),
        "scene `{scene}` ({profile:?}) inner modal `{inner_key}` has invalid/overflowing bounds: {inner_rect:?}"
    );
    if matches!(profile, FixtureProfile::Rich | FixtureProfile::Minimal) {
        assert_non_blank_software_png(harness, scene, Some(inner_rect));
        if scene == "modal-emojis" {
            assert_emoji_cells_visible(harness);
        }
    }
}

fn assert_emoji_cells_visible(harness: &HeadlessHarness) {
    let png_bytes = harness
        .render_software_png()
        .unwrap_or_else(|err| panic!("modal-emojis software PNG render failed: {err}"));
    let decoded = image::load_from_memory(&png_bytes)
        .expect("modal-emojis PNG decode")
        .to_rgba8();
    let has_emoji = kylver_kit::fonts::has_emoji_font();
    let has_color_emoji = has_emoji && kylver_kit::fonts::has_color_emoji_font();
    for idx in 1..=8 {
        let cell_key = format!("luau:kylver.emojis:emoji-cell:{idx}");
        let cell = harness
            .element_rect(&cell_key)
            .unwrap_or_else(|| panic!("missing `{cell_key}`"));
        assert_cell_has_rendered_content(&decoded, &cell_key, cell, has_color_emoji);
    }
    if has_emoji {
        let footer = harness
            .element_rect("luau:kylver.emojis:emoji-footer-glyph")
            .expect("missing emoji-footer-glyph");
        assert_cell_has_rendered_content(&decoded, "emoji-footer-glyph", footer, has_color_emoji);
    } else {
        assert!(
            harness
                .element_rect("luau:kylver.emojis:emoji-footer-glyph")
                .is_none(),
            "footer raw glyph must be hidden without an emoji font"
        );
    }
}

fn assert_cell_has_rendered_content(
    decoded: &RgbaImage,
    label: &str,
    [rx, ry, rw, rh]: [f32; 4],
    expect_color: bool,
) {
    let (w, h) = decoded.dimensions();
    let inset = 4.0;
    let x0 = ((rx + inset).max(0.0).floor() as u32).min(w);
    let y0 = ((ry + inset).max(0.0).floor() as u32).min(h);
    let x1 = ((rx + rw - inset).ceil() as u32).min(w);
    let y1 = ((ry + rh - inset).ceil() as u32).min(h);
    assert!(
        x1 > x0 && y1 > y0,
        "{label} rect is empty: [{rx},{ry},{rw},{rh}]"
    );
    let bg = decoded.get_pixel(x0, y0).0;
    let (non_bg, colorful) = count_cell_pixels(decoded, x0..x1, y0..y1, bg);
    assert!(
        non_bg >= 20,
        "{label} appears blank inside [{rx:.1},{ry:.1},{rw:.1},{rh:.1}]: non_bg={non_bg}"
    );
    if expect_color {
        assert!(
            colorful >= 10,
            "{label} lacks color emoji pixels inside [{rx:.1},{ry:.1},{rw:.1},{rh:.1}]: colorful={colorful} non_bg={non_bg}"
        );
    }
}

fn count_cell_pixels(
    decoded: &RgbaImage,
    xs: std::ops::Range<u32>,
    ys: std::ops::Range<u32>,
    bg: [u8; 4],
) -> (usize, usize) {
    let mut non_bg = 0usize;
    let mut colorful = 0usize;
    let pixels = ys.flat_map(|y| xs.clone().map(move |x| decoded.get_pixel(x, y).0));
    for px in pixels {
        let diff = u16::from(px[0].abs_diff(bg[0]))
            + u16::from(px[1].abs_diff(bg[1]))
            + u16::from(px[2].abs_diff(bg[2]));
        if diff <= 12 {
            continue;
        }
        non_bg += 1;
        if px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]) >= 40 {
            colorful += 1;
        }
    }
    (non_bg, colorful)
}

fn assert_non_blank_software_png(
    harness: &HeadlessHarness,
    scene: &str,
    required_region: Option<[f32; 4]>,
) {
    assert!(
        harness.instance_count() > 0,
        "scene `{scene}` must emit Rune draw instances"
    );
    for inst in harness.instances() {
        assert!(
            inst.rect.iter().all(|v| v.is_finite()),
            "scene `{scene}` emitted non-finite instance rect: {:?}",
            inst.rect
        );
    }

    let png_bytes = harness
        .render_software_png()
        .unwrap_or_else(|err| panic!("scene `{scene}` software PNG render failed: {err}"));
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "scene `{scene}` output must have valid PNG signature"
    );
    let decoded = image::load_from_memory(&png_bytes)
        .unwrap_or_else(|err| panic!("scene `{scene}` PNG decode failed: {err}"))
        .to_rgba8();
    assert_eq!(
        decoded.dimensions(),
        (1280, 800),
        "scene `{scene}` PNG dimensions mismatch"
    );

    let colors = sampled_colors(decoded.pixels().step_by(7));
    assert!(
        colors >= 8,
        "scene `{scene}` software PNG looks blank/flat (only {colors} distinct sampled colors)"
    );
    if let Some(region) = required_region {
        assert_non_blank_region(&decoded, scene, region);
    }
}

fn assert_non_blank_region(decoded: &RgbaImage, scene: &str, [rx, ry, rw, rh]: [f32; 4]) {
    let expected_size = decoded.dimensions();
    let x0 = (rx.max(0.0).floor() as u32).min(expected_size.0);
    let y0 = (ry.max(0.0).floor() as u32).min(expected_size.1);
    let x1 = ((rx + rw).ceil() as u32).min(expected_size.0);
    let y1 = ((ry + rh).ceil() as u32).min(expected_size.1);
    assert!(
        x1 > x0 && y1 > y0,
        "scene `{scene}` required region {rx},{ry},{rw},{rh} is empty inside {expected_size:?}"
    );
    let pixels = (y0..y1)
        .step_by(2)
        .flat_map(|y| (x0..x1).step_by(2).map(move |x| decoded.get_pixel(x, y)));
    let colors = sampled_colors(pixels);
    assert!(
        colors >= 8,
        "scene `{scene}` inner rendered region [{rx:.1},{ry:.1},{rw:.1},{rh:.1}] looks blank/flat (only {colors} distinct colors)"
    );
}

fn sampled_colors<'a>(pixels: impl Iterator<Item = &'a Rgba<u8>>) -> usize {
    let mut colors = HashSet::new();
    for px in pixels {
        colors.insert(px.0);
        if colors.len() >= 12 {
            break;
        }
    }
    colors.len()
}
