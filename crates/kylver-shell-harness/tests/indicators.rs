// SPDX-License-Identifier: MIT

//! Exercise the bundled indicators through the actual Luau bar layout and input path.

use std::time::Duration;

use kylver_services::BarBackgroundMode;
use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use kylver_tokens::Rgba;
use serde_json::json;

const STACK: &str = "luau-bar:kylver.indicators:indicator.screen_recording";
const BUTTON: &str = "luau-bar:kylver.indicators:indicator.screen_recording.btn";
const PULSE: &str = "luau-bar:kylver.indicators:indicator.screen_recording.mic_pulse";
const CAPS: &str = "luau-bar:kylver.indicators:indicator.caps_lock";

fn stress_config(edge: BarEdge) -> HarnessConfig {
    HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        edge: Some(edge),
        viewport_size: (1280.0, 720.0),
        embedded_fonts: true,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        ..HarnessConfig::default()
    }
}

fn stress_bar(edge: BarEdge) -> HeadlessHarness {
    HeadlessHarness::new(stress_config(edge)).expect("mount stress bar")
}

fn check_slot(bar: &HeadlessHarness, edge: BarEdge, expected_slot: f32) {
    let axis = usize::from(edge.is_vertical());
    let clock = bar
        .element_rect("luau-bar:kylver.clock:kylver.clock.bar")
        .expect("clock");
    let button = bar.element_rect(BUTTON).expect("recording button");
    let caps = bar.element_rect(CAPS).expect("Caps Lock");
    assert_eq!(bar.element_rect(STACK), Some(button));
    assert_eq!(button[axis + 2], expected_slot);
    assert!(clock[axis] + clock[axis + 2] <= button[axis] + 0.001);
    assert!(button[axis] + button[axis + 2] <= caps[axis]);
    let pulse = bar.element_rect(PULSE).expect("mic pulse");
    for i in 0..2 {
        let center = button[i] + button[i + 2] * 0.5;
        assert!((pulse[i] + pulse[i + 2] * 0.5 - center).abs() < 0.01);
    }
}

#[test]
fn recording_reserves_the_scaled_button_on_both_axes() {
    for edge in [BarEdge::Top, BarEdge::Left] {
        let mut bar = stress_bar(edge);
        check_slot(&bar, edge, 24.0);
        bar.hub()
            .apply_theme_toml("[typography]\nbase_size = 15.0\n")
            .expect("increase font scale");
        bar.advance(Duration::from_millis(400));
        check_slot(&bar, edge, 30.0);
    }
}

#[test]
fn recording_ink_contrasts_with_the_pulse_from_silence_to_peak() {
    check_recording_contrast(stress_bar(BarEdge::Top));
}

#[test]
fn transparent_bar_keeps_recording_legible_on_matching_wallpaper() {
    let dir = tempfile::tempdir().expect("wallpaper directory");
    let path = dir.path().join("wallpaper.png");
    // The stress theme's bar.fg in sRGB. Without a backing the glyph disappears.
    image::RgbImage::from_pixel(8, 8, image::Rgb([210, 222, 228]))
        .save(&path)
        .expect("write matching wallpaper");
    let bar = HeadlessHarness::new(HarnessConfig {
        bar_background: Some(BarBackgroundMode::Transparent),
        wallpaper_path: Some(path),
        ..stress_config(BarEdge::Top)
    })
    .expect("mount transparent bar");
    check_recording_contrast(bar);
}

fn check_recording_contrast(mut bar: HeadlessHarness) {
    for (level, diameter) in [(0.0, 8.0), (0.5, 13.0), (0.95, 17.5), (1.0, 18.0)] {
        bar.trigger_event(
            "pipewire.changed",
            json!({"mic_peak": {"normalized": level}}),
        );
        bar.advance(Duration::from_millis(400));
        let [x, y, w, h] = bar.element_rect(PULSE).expect("mic pulse");
        assert!((w - diameter).abs() < 0.01, "mic level {level}: width {w}");
        let png = bar.render_software_png().expect("render bar");
        let image = image::load_from_memory(&png).expect("decode bar");
        // Sample only the symbol's center, excluding button edges and the active underline.
        let left = (x + w / 2.0).round() as u32 - 4;
        let top = (y + h / 2.0).round() as u32 - 4;
        let center = image.crop_imm(left, top, 8, 8).to_rgb8();
        let luminance = center.pixels().map(|pixel| {
            let [r, g, b] = pixel.0;
            Rgba::from_rgb8(r, g, b).luminance()
        });
        let (dark, light) =
            luminance.fold((1.0_f32, 0.0_f32), |(lo, hi), l| (lo.min(l), hi.max(l)));
        let contrast = (light + 0.05) / (dark + 0.05);
        assert!(contrast >= 3.0, "mic level {level}: contrast {contrast}");
    }
}

#[test]
fn caps_lock_is_a_named_status_with_a_tooltip() {
    for edge in [BarEdge::Top, BarEdge::Left] {
        let mut bar = stress_bar(edge);
        let caps = bar
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(CAPS))
            .expect("Caps Lock");
        assert_eq!(caps.role, "status");
        assert_eq!(caps.label.as_deref(), Some("Caps Lock: On"));
        // A zero wheel delta moves the pointer without pressing any button.
        let [x, y, w, h] = caps.rect;
        bar.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, 0.0);
        bar.advance(Duration::from_millis(400));
        assert!(
            bar.elements()
                .iter()
                .any(|el| el.text.as_deref() == Some("Caps Lock: On"))
        );
        let hovered = bar
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(CAPS))
            .expect("hovered Caps Lock");
        assert_eq!(hovered.fill, caps.fill, "unexpected button hover feedback");
    }
}
