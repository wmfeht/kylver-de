// SPDX-License-Identifier: MIT

//! Recording controls with synthetic capture and PipeWire snapshots.

use kylver_services::BarLayoutConfig;
use kylver_shell_core::BarEdge;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use kylver_tokens::Rgba;
use serde_json::json;

const CAPTURE: &str = "kylver.capture";
const HALO: &str = "luau-bar:kylver.capture:capture_rec_halo";
const PILL: &str = "luau-bar:kylver.capture:capture_rec_pill";
const AREA: &str = "luau:kylver.capture:capture_btn_record_overlay";

fn recording(edge: BarEdge, popup: bool) -> HeadlessHarness {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Recording),
        edge: Some(edge),
        viewport_size: (1440.0, 900.0),
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
        ),
        embedded_fonts: true,
        open_panel: popup.then(|| CAPTURE.into()),
        ..HarnessConfig::default()
    })
    .expect("recording fixture");
    if !popup {
        let mut config = harness.hub().snapshot().config;
        config.bar.layout = Some(BarLayoutConfig {
            left: Vec::new(),
            center_begin: Vec::new(),
            center: Vec::new(),
            center_end: Vec::new(),
            right: vec![CAPTURE.to_owned()],
        });
        harness.hub().set_config(config);
        harness.settle();
    }
    harness
}

fn element(harness: &HeadlessHarness, key: &str) -> rune::ElementInfo {
    harness
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
        .unwrap_or_else(|| panic!("missing {key}"))
}

#[test]
fn both_meters_start_at_current_peak_and_follow_pipewire_until_stop() {
    for (edge, max) in [(BarEdge::Top, 16.0), (BarEdge::Left, 14.0)] {
        let mut h = recording(edge, false);
        let diameter = |h: &HeadlessHarness| element(h, HALO).rect[2];
        let initial = diameter(&h);
        assert!(initial > 8.0 && initial < max, "{edge:?}: {initial}");
        for (peak, expected) in [
            (json!({"active": true, "dbfs": -15, "normalized": 1}), max),
            (json!({"active": false, "normalized": 1}), 8.0),
            (json!({"active": true, "dbfs": -30}), (8.0 + max) / 2.0),
            (
                json!({"active": true, "normalized": 0.02}),
                8.0 + (max - 8.0) * 0.02,
            ),
            (json!({"active": true, "dbfs": -96, "normalized": 0}), 8.0),
            (json!({"active": true, "normalized": 1}), max),
        ] {
            h.trigger_event("pipewire.changed", json!({"mic_peak": peak}));
            assert!((diameter(&h) - expected).abs() < 0.01, "{edge:?}: {peak}");
        }
        h.trigger_event("capture.changed", json!({"recording": false}));
        assert!(h.element_rect(HALO).is_none());
        h.trigger_event(
            "capture.changed",
            json!({"recording": true, "audio": "system"}),
        );
        assert_eq!(diameter(&h), 8.0);
        h.trigger_event(
            "capture.changed",
            json!({"recording": true, "audio": "both"}),
        );
        assert_eq!(diameter(&h), initial);
    }
}

#[test]
fn stop_button_names_follow_elapsed_time_on_both_edges() {
    for edge in [BarEdge::Top, BarEdge::Left] {
        let mut h = recording(edge, false);
        for elapsed in ["00:42", "00:43"] {
            let pill = element(&h, PILL);
            assert_eq!(pill.role, "button");
            let name = pill.accessible_name.expect("stop button name");
            assert!(name.contains("Stop Recording") && name.contains(elapsed));
            h.trigger_event("capture.elapsed_tick", json!({}));
        }
    }
}

#[test]
fn recording_area_stays_disabled_until_recording_stops() {
    let mut h = recording(BarEdge::Top, true);
    let area = element(&h, AREA);
    assert!(area.disabled);
    assert!(h.click_key(AREA));
    assert!(element(&h, AREA).disabled);
    h.trigger_event("capture.changed", json!({"recording": false}));
    let area = element(&h, AREA);
    assert!(!area.disabled);
}

#[test]
fn recording_border_is_behind_bar_and_centered_popup() {
    let h = recording(BarEdge::Top, true);
    let elements = h.elements();
    let index = |key| {
        elements
            .iter()
            .position(|el| el.key.as_deref() == Some(key))
            .expect("layer")
    };
    let hud = index("capture-hud-outline");
    assert!(hud < index("harness-bar-layer") && hud < index("harness-panel-layer"));
    let [x, y, w, hgt] = element(&h, "luau-panel-card:kylver.capture").rect;
    let [px, py, pw, ph] = element(&h, "luau:kylver.capture:capture_panel_root").rect;
    assert_eq!(px - x, x + w - px - pw);
    assert_eq!(py - y, y + hgt - py - ph);
}

fn assert_contrast(h: &HeadlessHarness, labels: &[&str]) {
    let png = h.render_software_png().expect("render recording");
    let image = image::load_from_memory(&png).expect("decode").to_rgba8();
    let pixel = |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let elements = h.elements();
    for &label in labels {
        let [x, y, w, height] = elements
            .iter()
            .find(|el| el.text.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("missing {label}"))
            .rect;
        let bg = pixel((x - 2.0) as u32, (y + height / 2.0) as u32);
        let mut ratio = 0.0_f32;
        for row in y.ceil() as u32..(y + height) as u32 {
            for col in x.ceil() as u32..(x + w) as u32 {
                ratio = ratio.max(pixel(col, row).contrast_ratio(bg));
            }
        }
        assert!(ratio >= 4.5, "{label}: {ratio}:1");
    }
}

#[test]
fn enabled_recording_labels_meet_text_contrast() {
    assert_contrast(
        &recording(BarEdge::Top, true),
        &[
            "Stop Recording",
            "Stop Rec",
            "Recording  00:42",
            "Select Area",
            "MP4",
            "PNG",
            "1920×1080 · 00:18",
        ],
    );
    assert_contrast(&recording(BarEdge::Top, false), &["REC 00:42"]);
}
