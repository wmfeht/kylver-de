// SPDX-License-Identifier: MIT

use crate::*;

#[test]
fn hex_parsing_supports_3_6_and_8_digits_and_rejects_invalid() {
    let short = Rgba::from_hex("#f0a").expect("3-digit hex must parse");
    assert_eq!(short, Rgba::from_rgb8(0xff, 0x00, 0xaa));
    assert_eq!(short.to_hex_rgb(), "#ff00aa");
    assert_eq!(short.to_hex_rgba(), "#ff00aaff");

    let rgb = Rgba::from_hex("  #5E9cFf \n").expect("6-digit hex must parse");
    assert_eq!(rgb, Rgba::from_rgb8(94, 156, 255));
    assert_eq!(rgb.to_hex_rgb(), "#5e9cff");

    let rgba = Rgba::from_hex("#14171ef8").expect("8-digit hex must parse");
    assert_eq!(rgba, Rgba::from_rgba8(20, 23, 30, 248));
    assert_eq!(rgba.to_hex_rgba(), "#14171ef8");
    assert_color_display(rgba, rgb);

    for invalid in [
        "",
        "#",
        "5e9cff",
        "#12",
        "#1234",
        "#12345",
        "#1234567",
        "#123456789",
        "#gggggg",
        "#12345z",
        "#+a+b+c",
        "#+1+2+3+4",
        "#🔥12345",
    ] {
        let err = Rgba::from_hex(invalid).expect_err("malformed hex must fail");
        assert_eq!(err, TokenError::InvalidHexColor(invalid.to_owned()));
    }
}

#[test]
fn blend_interpolates_and_clamps_alpha() {
    let black = Rgba::from_rgb8(0, 0, 0);
    let white = Rgba::from_rgb8(255, 255, 255);

    assert_eq!(black.blend(white, 0.0), black);
    assert_eq!(black.blend(white, 1.0), white);
    assert_blend_clamping(black, white);

    let mid = black.blend(white, 0.5);
    assert_midpoint_rgb(mid);
    assert!((mid.a - 1.0).abs() < 1e-6);
}

fn assert_midpoint_rgb(mid: Rgba) {
    assert!((mid.r - 0.5).abs() < 1e-6);
    assert!((mid.g - 0.5).abs() < 1e-6);
    assert!((mid.b - 0.5).abs() < 1e-6);
}

#[test]
fn luminance_is_light_and_contrast_ratio_follow_wcag() {
    let black = Rgba::from_rgb8(0, 0, 0);
    let white = Rgba::from_rgb8(255, 255, 255);

    assert!(black.luminance().abs() < 1e-6);
    assert!((white.luminance() - 1.0).abs() < 1e-6);
    assert_polarity(black, white);

    let max_contrast = black.contrast_ratio(white);
    assert!((max_contrast - 21.0).abs() < 1e-4);
    assert!((white.contrast_ratio(black) - max_contrast).abs() < 1e-6);
    assert!((black.contrast_ratio(black) - 1.0).abs() < 1e-6);

    let dark_bg = SemanticTokens::dark_default().surface.base;
    let strong_fg = SemanticTokens::dark_default().text.strong;
    assert!(!dark_bg.is_light());
    assert!(strong_fg.is_light());
    assert!(dark_bg.contrast_ratio(strong_fg) >= 12.0);
}

#[test]
fn bundled_presets_lookup_polarity_and_readability() {
    let presets = bundled_presets();
    assert_eq!(presets.len(), 9);
    assert_eq!(presets.len(), bundled_preset_names().len());

    for name in bundled_preset_names() {
        let preset = preset_by_name(name).expect("named preset must resolve");
        assert_eq!(preset.name, *name);
        assert_eq!(preset.is_light, preset.surface.base.is_light());
        assert_readability(name, &preset);
    }

    assert_eq!(
        preset_by_name("  Tokyo_Night ").map(|t| t.name),
        Some("tokyo-night".to_owned())
    );
    assert!(preset_by_name("does-not-exist").is_none());
    assert_eq!(preset_by_name("everfjord"), Some(SemanticTokens::default()));
    assert_eq!(preset_by_name("kylver"), Some(SemanticTokens::default()));
    assert_kylver_polarity();

    // Verify `everfjord` (Arctic Dusk) preserves Everforest Dark Medium's luminance ramp
    // and low-glare high-legibility contrast across surfaces, text, and maritime accent.
    let k = everfjord();
    assert_surface_luminance(&k);
    assert_elevated_and_text_luminance(&k);
    assert_base_contrast(&k);
    assert!(k.surface.base.b > k.surface.base.r && k.surface.base.b > k.surface.base.g);
}

fn assert_color_display(rgba: Rgba, rgb: Rgba) {
    assert_eq!(rgba.to_string(), "#14171ef8");
    assert_eq!(rgb.to_string(), "#5e9cff");
}

fn assert_blend_clamping(black: Rgba, white: Rgba) {
    assert_eq!(black.blend(white, -1.0), black);
    assert_eq!(black.blend(white, 2.5), white);
    assert_eq!(black.blend(white, f32::NAN), black);
}

fn assert_polarity(black: Rgba, white: Rgba) {
    assert!(!black.is_light());
    assert!(white.is_light());
}

fn assert_readability(name: &str, preset: &SemanticTokens) {
    assert!(
        preset.surface.base.contrast_ratio(preset.text.strong) >= 7.0,
        "preset `{name}` text.strong must meet WCAG AAA"
    );
    assert!(
        preset.surface.base.contrast_ratio(preset.text.base) >= 4.5,
        "preset `{name}` text.base must meet WCAG AA"
    );
    assert!(
        preset.surface.base.contrast_ratio(preset.text.muted) >= 3.5,
        "preset `{name}` text.muted must remain legible"
    );
}

fn assert_kylver_polarity() {
    assert!(!preset_by_name("kylver").expect("default preset").is_light);
    assert!(
        preset_by_name("kylver-light")
            .expect("light preset")
            .is_light
    );
    assert!(!preset_by_name("kylver-dark").expect("dark preset").is_light);
}

fn assert_surface_luminance(k: &SemanticTokens) {
    assert!(
        (k.surface.bar.luminance() - 0.0221).abs() < 0.002,
        "bar luminance should match Everforest bg_dim"
    );
    assert!(
        (k.surface.base.luminance() - 0.0342).abs() < 0.002,
        "base luminance should match Everforest bg0"
    );
    assert!(
        (k.surface.raised.luminance() - 0.0470).abs() < 0.002,
        "raised luminance should match Everforest bg1"
    );
}

fn assert_elevated_and_text_luminance(k: &SemanticTokens) {
    assert!(
        (k.surface.elevated.luminance() - 0.0616).abs() < 0.002,
        "elevated luminance should match Everforest bg2"
    );
    assert!(
        (k.text.base.luminance() - 0.5714).abs() < 0.01,
        "text.base luminance should match Everforest fg"
    );
}

fn assert_base_contrast(k: &SemanticTokens) {
    assert!(k.surface.base.contrast_ratio(k.text.base) >= 7.0);
    assert!(k.surface.base.contrast_ratio(k.text.muted) >= 4.5);
    assert!(k.surface.base.contrast_ratio(k.surface.accent) >= 4.5);
}
