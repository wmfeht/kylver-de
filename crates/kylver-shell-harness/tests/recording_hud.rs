// SPDX-License-Identifier: MIT

use std::path::Path;
use std::time::Duration;

use image::{Rgba, RgbaImage};
use kylver_shell_harness::fixtures::{FixtureProfile, build_compositor_snapshot};
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use kylver_shell_ui::linear_contrast_ratio;
use rune::Color;
use serde_json::json;
use tempfile::TempDir;

const RECORDING_REGION: [i32; 4] = [120, 96, 1120, 680];
const DEFAULT_VIEWPORT: (f32, f32) = (1440.0, 900.0);
const MIN_BOUNDARY_CONTRAST: f32 = 3.0;

const EXPECTED_BAR_KEYS: [&str; 16] = [
    "capture-hud-halo-top",
    "capture-hud-halo-bottom",
    "capture-hud-halo-left",
    "capture-hud-halo-right",
    "capture-hud-outline-top",
    "capture-hud-outline-bottom",
    "capture-hud-outline-left",
    "capture-hud-outline-right",
    "capture-hud-tl-h",
    "capture-hud-tl-v",
    "capture-hud-tr-h",
    "capture-hud-tr-v",
    "capture-hud-bl-h",
    "capture-hud-bl-v",
    "capture-hud-br-h",
    "capture-hud-br-v",
];

fn write_solid_wallpaper(dir: &TempDir, name: &str, rgb: [u8; 3]) -> std::path::PathBuf {
    let path = dir.path().join(format!("{name}.png"));
    let img = RgbaImage::from_pixel(16, 16, Rgba([rgb[0], rgb[1], rgb[2], 255]));
    img.save(&path).expect("save wallpaper");
    path
}

fn recording_harness(
    viewport: (f32, f32),
    scale: f32,
    theme_preset: Option<&str>,
    wallpaper: Option<&Path>,
) -> HeadlessHarness {
    let cfg = HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Recording),
        bar_mode: BarMode::StatusBar,
        viewport_size: viewport,
        scale,
        show_capture_hud: true,
        theme_preset: theme_preset.map(str::to_owned),
        wallpaper_path: wallpaper.map(Path::to_path_buf),
        ..HarnessConfig::default()
    };
    let mut harness = HeadlessHarness::new(cfg).expect("init recording harness");
    harness.settle();
    harness
}

fn rect_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    let eps = 1e-3;
    a[0] < b[0] + b[2] - eps
        && a[0] + a[2] > b[0] + eps
        && a[1] < b[1] + b[3] - eps
        && a[1] + a[3] > b[1] + eps
}

fn painted_hud_bars(h: &HeadlessHarness) -> Vec<rune::ElementInfo> {
    h.elements()
        .into_iter()
        .filter(|el| {
            !el.exiting
                && el
                    .key
                    .as_deref()
                    .is_some_and(|k| EXPECTED_BAR_KEYS.contains(&k))
        })
        .collect()
}

fn assert_bars_outside_region(h: &HeadlessHarness, region: [i32; 4], viewport: (f32, f32)) {
    let cap = [
        region[0] as f32,
        region[1] as f32,
        region[2] as f32,
        region[3] as f32,
    ];
    for bar in painted_hud_bars(h) {
        let key = bar.key.as_deref().unwrap_or("<unnamed>");
        assert!(
            !rect_overlaps(bar.rect, cap),
            "{key} {:?} overlaps captured region {cap:?}",
            bar.rect
        );
        assert!(
            bar.rect[0] >= -1e-2
                && bar.rect[1] >= -1e-2
                && bar.rect[0] + bar.rect[2] <= viewport.0 + 1e-2
                && bar.rect[1] + bar.rect[3] <= viewport.1 + 1e-2,
            "{key} {:?} escapes viewport {viewport:?}",
            bar.rect
        );
    }
}

fn pixel_color(img: &RgbaImage, x: u32, y: u32) -> Color {
    let [r, g, b, _] = img.get_pixel(x, y).0;
    Color::srgb_u8(r, g, b)
}

fn band_max_contrast(
    img: &RgbaImage,
    xs: std::ops::Range<u32>,
    ys: std::ops::Range<u32>,
    bg: Color,
) -> f32 {
    let mut best = 0.0_f32;
    for y in ys {
        for x in xs.clone() {
            best = best.max(linear_contrast_ratio(pixel_color(img, x, y), bg));
        }
    }
    best
}

fn assert_rendered_perimeter(img: &RgbaImage, region: [i32; 4], bg_rgb: [u8; 3], label: &str) {
    let [rx, ry, rw, rh] = region.map(|v| v as u32);
    let bg = Color::srgb_u8(bg_rgb[0], bg_rgb[1], bg_rgb[2]);

    // Interior edges of the captured region must contain zero border pixels.
    for x in (rx + 40)..(rx + rw - 40) {
        assert_eq!(
            img.get_pixel(x, ry).0,
            [bg_rgb[0], bg_rgb[1], bg_rgb[2], 255],
            "{label}: top interior pixel leaked at ({x}, {ry})"
        );
        assert_eq!(
            img.get_pixel(x, ry + rh - 1).0,
            [bg_rgb[0], bg_rgb[1], bg_rgb[2], 255],
            "{label}: bottom interior pixel leaked at ({x}, {})",
            ry + rh - 1
        );
    }
    for y in (ry + 40)..(ry + rh - 40) {
        assert_eq!(
            img.get_pixel(rx, y).0,
            [bg_rgb[0], bg_rgb[1], bg_rgb[2], 255],
            "{label}: left interior pixel leaked at ({rx}, {y})"
        );
        assert_eq!(
            img.get_pixel(rx + rw - 1, y).0,
            [bg_rgb[0], bg_rgb[1], bg_rgb[2], 255],
            "{label}: right interior pixel leaked at ({}, {y})",
            rx + rw - 1
        );
    }

    let mid_x = rx + rw / 2;
    let mid_y = ry + rh / 2;
    let sides = [
        (
            "top",
            band_max_contrast(img, mid_x..mid_x + 1, (ry - 4)..ry, bg),
        ),
        (
            "bottom",
            band_max_contrast(img, mid_x..mid_x + 1, (ry + rh)..(ry + rh + 4), bg),
        ),
        (
            "left",
            band_max_contrast(img, (rx - 4)..rx, mid_y..mid_y + 1, bg),
        ),
        (
            "right",
            band_max_contrast(img, (rx + rw)..(rx + rw + 4), mid_y..mid_y + 1, bg),
        ),
    ];
    for (side, ratio) in sides {
        assert!(
            ratio >= MIN_BOUNDARY_CONTRAST,
            "{label} ({side}): max stroke contrast {ratio:.2}:1 < {MIN_BOUNDARY_CONTRAST}:1"
        );
    }
    eprintln!(
        "{label}: top={:.2}:1 bottom={:.2}:1 left={:.2}:1 right={:.2}:1",
        sides[0].1, sides[1].1, sides[2].1, sides[3].1
    );
}

#[test]
fn recording_hud_bars_sit_strictly_outside_region_across_scales_and_styles() {
    for scale in [1.0, 1.25, 2.0] {
        for roundness in [1.0, 0.0] {
            let mut h = recording_harness(DEFAULT_VIEWPORT, scale, Some("kylver"), None);
            h.hub()
                .apply_theme_toml(&format!("preset = \"kylver\"\nroundness = {roundness}\n"))
                .expect("apply theme");
            h.settle();

            let bars = painted_hud_bars(&h);
            assert_eq!(
                bars.len(),
                EXPECTED_BAR_KEYS.len(),
                "scale={scale} roundness={roundness}: expected all 16 HUD bars"
            );
            assert_bars_outside_region(&h, RECORDING_REGION, DEFAULT_VIEWPORT);

            let elements = h.elements();
            let pos = |key| {
                elements
                    .iter()
                    .position(|el| el.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key}"))
            };
            assert!(pos("capture-hud-halo") < pos("harness-bar-layer"));
            assert!(pos("capture-hud-outline") < pos("harness-bar-layer"));
        }
    }
}

#[test]
fn recording_hud_double_stroke_pixels_meet_contrast_on_varied_backgrounds() {
    let tmp = TempDir::new().expect("tempdir");
    let backgrounds = [
        ("white", [0xff, 0xff, 0xff]),
        ("dark", [0x11, 0x18, 0x27]),
        ("mid-gray", [0x77, 0x77, 0x77]),
        ("arctic-danger", [0xe4, 0x7f, 0x84]),
        ("light-danger", [0xdc, 0x26, 0x26]),
    ];

    for theme in ["kylver", "kylver-light"] {
        for (name, rgb) in backgrounds {
            let wp = write_solid_wallpaper(&tmp, name, rgb);
            let h = recording_harness(DEFAULT_VIEWPORT, 1.0, Some(theme), Some(&wp));
            let png = h.render_software_png().expect("render recording hud");
            let img = image::load_from_memory(&png)
                .expect("decode png")
                .to_rgba8();
            assert_rendered_perimeter(&img, RECORDING_REGION, rgb, &format!("{theme}/{name}"));
        }
    }
}

#[test]
fn recording_hud_edge_clamped_and_narrow_viewports_never_leak_into_capture() {
    let cases = [
        ("left-edge", (800.0, 600.0), [0, 96, 500, 300]),
        ("top-edge", (800.0, 600.0), [100, 0, 500, 300]),
        ("fullscreen", (800.0, 600.0), [0, 0, 800, 600]),
        ("narrow", (320.0, 320.0), [40, 48, 240, 200]),
    ];
    let tmp = TempDir::new().expect("tempdir");
    let wp = write_solid_wallpaper(&tmp, "white", [0xff, 0xff, 0xff]);

    for (label, viewport, region) in cases {
        let mut h = recording_harness(viewport, 1.0, Some("kylver"), Some(&wp));
        let mut snap = build_compositor_snapshot(FixtureProfile::Recording, viewport, 1.0);
        snap.capture.region = Some(region);
        h.hub().update_compositor_snapshot(snap);
        h.settle();

        assert_bars_outside_region(&h, region, viewport);
        if label == "fullscreen" {
            assert!(
                painted_hud_bars(&h).is_empty(),
                "fullscreen recording must emit zero border bars"
            );
            let png = h.render_software_png().expect("render fullscreen");
            let img = image::load_from_memory(&png).expect("decode").to_rgba8();
            assert_eq!(img.get_pixel(0, img.height() - 1).0, [255, 255, 255, 255]);
            assert_eq!(
                img.get_pixel(img.width() - 1, img.height() - 1).0,
                [255, 255, 255, 255]
            );
        }
    }
}

#[test]
fn recording_hud_stays_visible_after_transient_osd_dismisses() {
    let tmp = TempDir::new().expect("tempdir");
    let wp = write_solid_wallpaper(&tmp, "white", [0xff, 0xff, 0xff]);
    let mut h = recording_harness(DEFAULT_VIEWPORT, 1.0, Some("kylver"), Some(&wp));

    h.trigger_event(
        "osd.volume",
        json!({ "percent": 65, "muted": false, "label": "Volume" }),
    );
    assert!(
        h.elements()
            .iter()
            .any(|el| el.text.as_deref().is_some_and(|t| t.contains("65%"))),
        "OSD should be visible before advancing"
    );

    h.advance(Duration::from_millis(2500));
    assert!(
        !h.elements()
            .iter()
            .any(|el| el.text.as_deref().is_some_and(|t| t.contains("65%"))),
        "OSD should auto-dismiss after timeout"
    );

    assert_eq!(
        painted_hud_bars(&h).len(),
        EXPECTED_BAR_KEYS.len(),
        "recording HUD bars must remain after OSD dismissal"
    );
    let png = h.render_software_png().expect("render after osd");
    let img = image::load_from_memory(&png).expect("decode").to_rgba8();
    assert_rendered_perimeter(
        &img,
        RECORDING_REGION,
        [0xff, 0xff, 0xff],
        "after-osd/white",
    );
}
