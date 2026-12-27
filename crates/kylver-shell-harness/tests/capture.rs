// SPDX-License-Identifier: MIT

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
const RECORD_SCREEN: &str = "luau:kylver.capture:capture_btn_record_screen";
const STOP: &str = "luau:kylver.capture:capture_stop_btn";
const OVERLAY_SHOT: &str = "luau:kylver.capture:capture_btn_overlay";
const FULLSCREEN_SHOT: &str = "luau:kylver.capture:capture_btn_fullscreen";
const ACTIVE_HERO: &str = "luau:kylver.capture:capture_active_hero";
const ACTIVE_ELAPSED: &str = "luau:kylver.capture:capture_active_elapsed";
const ACTIVE_META: &str = "luau:kylver.capture:capture_active_meta";
const ACTIVE_AUDIO: &str = "luau:kylver.capture:capture_active_audio";
const NEXT_GROUP: &str = "luau:kylver.capture:capture_next_recording_group";
const NEXT_TOGGLE: &str = "luau:kylver.capture:capture_next_recording_toggle";
const NEXT_HEADER: &str = "luau:kylver.capture:capture_next_recording_header";
const NEXT_SUMMARY: &str = "luau:kylver.capture:capture_next_recording_summary";
const OPT_AUDIO: &str = "luau:kylver.capture:capture_opt_audio";
const OPT_FPS: &str = "luau:kylver.capture:capture_opt_fps";

fn harness_at(
    profile: FixtureProfile,
    edge: BarEdge,
    popup: bool,
    viewport_size: (f32, f32),
) -> HeadlessHarness {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        edge: Some(edge),
        viewport_size,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
        ),
        embedded_fonts: true,
        open_panel: popup.then(|| CAPTURE.into()),
        ..HarnessConfig::default()
    })
    .expect("capture fixture");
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

fn harness_with(profile: FixtureProfile, edge: BarEdge, popup: bool) -> HeadlessHarness {
    harness_at(profile, edge, popup, (1440.0, 900.0))
}

fn recording(edge: BarEdge, popup: bool) -> HeadlessHarness {
    harness_with(FixtureProfile::Recording, edge, popup)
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

fn assert_keys_present(h: &HeadlessHarness, keys: &[&str]) {
    for &key in keys {
        assert!(h.element_rect(key).is_some(), "expected {key}");
    }
}

fn assert_keys_absent(h: &HeadlessHarness, keys: &[&str]) {
    for &key in keys {
        assert!(h.element_rect(key).is_none(), "unexpected {key}");
    }
}

#[test]
fn idle_recording_actions_replace_active_card_after_recording_stops() {
    let mut h = recording(BarEdge::Top, true);
    assert_keys_present(&h, &[ACTIVE_HERO, STOP]);
    assert_keys_absent(&h, &[AREA, RECORD_SCREEN]);

    h.trigger_event("capture.changed", json!({"recording": false}));
    assert_keys_absent(&h, &[ACTIVE_HERO, STOP]);
    assert!(!element(&h, AREA).disabled && !element(&h, RECORD_SCREEN).disabled);
    assert_eq!(
        element(&h, RECORD_SCREEN).accessible_name.as_deref(),
        Some("Record screen")
    );
}

fn panel_texts(h: &HeadlessHarness) -> Vec<String> {
    h.elements()
        .into_iter()
        .filter(|el| {
            !el.exiting
                && el
                    .key
                    .as_deref()
                    .is_none_or(|k| k.starts_with("luau:kylver.capture:"))
        })
        .filter_map(|el| el.text)
        .collect()
}

fn stop_buttons(h: &HeadlessHarness) -> Vec<rune::ElementInfo> {
    h.elements()
        .into_iter()
        .filter(|el| {
            !el.exiting
                && el.role == "button"
                && el
                    .key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("luau:kylver.capture:"))
                && el
                    .accessible_name
                    .as_deref()
                    .is_some_and(|name| name.to_ascii_lowercase().contains("stop"))
        })
        .collect()
}

fn assert_contains_rect(outer: [f32; 4], inner: [f32; 4]) {
    assert!(inner[0] >= outer[0] - 0.5 && inner[1] >= outer[1] - 0.5);
    assert!(inner[0] + inner[2] <= outer[0] + outer[2] + 0.5);
    assert!(inner[1] + inner[3] <= outer[1] + outer[3] + 0.5);
}

fn text_child(h: &HeadlessHarness, key: &str) -> rune::ElementInfo {
    h.elements()
        .into_iter()
        .find(|el| !el.exiting && el.path.ends_with(&format!("{key}/#0")))
        .unwrap_or_else(|| panic!("missing {key} label"))
}

fn active_audio(h: &HeadlessHarness) -> rune::ElementInfo {
    text_child(h, ACTIVE_AUDIO)
}

fn assert_next_audio_cycles_without_changing_active(h: &mut HeadlessHarness) {
    for expected in [
        "Audio: No audio",
        "Audio: System audio",
        "Audio: Microphone",
        "Audio: System + Microphone",
        "Audio: No audio",
    ] {
        let btn = element(h, OPT_AUDIO);
        assert_eq!(btn.accessible_name.as_deref(), Some(expected));
        let lbl = h
            .elements()
            .into_iter()
            .find(|el| !el.exiting && el.text.as_deref() == Some(expected))
            .unwrap_or_else(|| panic!("missing {expected}"));
        assert_contains_rect(btn.rect, lbl.rect);
        assert_eq!(active_audio(h).text.as_deref(), Some("System + Microphone"));
        assert!(h.click_key(OPT_AUDIO));
    }
}

fn assert_active_card_layout(h: &HeadlessHarness, stop: &rune::ElementInfo) {
    let hero = element(h, ACTIVE_HERO).rect;
    let elapsed = text_child(h, ACTIVE_ELAPSED);
    let meta = text_child(h, ACTIVE_META);
    let audio = active_audio(h);
    assert_eq!(
        [
            elapsed.text.as_deref(),
            meta.text.as_deref(),
            audio.text.as_deref(),
        ],
        [
            Some("01:23"),
            Some("320×540 · 60 FPS · h264_vaapi"),
            Some("System + Microphone"),
        ]
    );

    for inner in [elapsed.rect, meta.rect, audio.rect, stop.rect] {
        assert_contains_rect(hero, inner);
    }
    let stacked = [
        (elapsed.rect, meta.rect),
        (meta.rect, audio.rect),
        (audio.rect, stop.rect),
    ];
    for (above, below) in stacked {
        assert!(above[1] + above[3] <= below[1] + 1.0);
    }
    assert!((stop.rect[2] - (hero[2] - 24.0)).abs() <= 1.0);
}

fn assert_next_recording_defaults(h: &mut HeadlessHarness) {
    let initial_texts = panel_texts(h);
    assert!(!initial_texts.iter().any(|t| t == "Stop Rec"));
    assert!(!initial_texts.iter().any(|t| t.contains("Sys + Mic")));
    assert_eq!(
        text_child(h, NEXT_SUMMARY).text.as_deref(),
        Some("No audio · 60 FPS")
    );
    assert!(initial_texts.iter().any(|t| t == "Next recording"));
    assert_keys_absent(h, &[OPT_AUDIO]);

    assert!(h.click_key(NEXT_TOGGLE));
    let next_group = element(h, NEXT_GROUP).rect;
    for key in [NEXT_HEADER, NEXT_SUMMARY, OPT_AUDIO, OPT_FPS] {
        assert_contains_rect(next_group, element(h, key).rect);
    }
    assert_next_audio_cycles_without_changing_active(h);

    assert_eq!(
        element(h, OPT_FPS).accessible_name.as_deref(),
        Some("60 FPS")
    );
    assert!(h.click_key(OPT_FPS));
    assert_eq!(
        [
            element(h, OPT_FPS).accessible_name.as_deref(),
            text_child(h, NEXT_SUMMARY).text.as_deref(),
            text_child(h, ACTIVE_META).text.as_deref(),
        ],
        [
            Some("30 FPS"),
            Some("System audio · 30 FPS"),
            Some("320×540 · 60 FPS · h264_vaapi"),
        ]
    );
}

#[test]
fn stress_panel_stacks_active_metadata_inside_card_at_320px() {
    let mut h = harness_at(FixtureProfile::Stress, BarEdge::Top, true, (320.0, 540.0));
    let stops = stop_buttons(&h);
    assert_eq!(stops.len(), 1);
    assert_eq!(
        [stops[0].key.as_deref(), stops[0].accessible_name.as_deref()],
        [Some(STOP), Some("Stop recording")]
    );

    assert_active_card_layout(&h, &stops[0]);
    assert_next_recording_defaults(&mut h);
}

fn stress_with_fonts(theme_toml: &str, sans_family: &str, mono_family: &str) -> HeadlessHarness {
    let mut harness = HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        edge: Some(BarEdge::Top),
        viewport_size: (320.0, 540.0),
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
        ),
        embedded_fonts: false,
        open_panel: Some(CAPTURE.into()),
        ..HarnessConfig::default()
    })
    .expect("capture fixture");
    harness
        .hub()
        .apply_theme_toml(theme_toml)
        .expect("apply theme override");
    harness.set_font_families(sans_family, mono_family);
    harness
}

fn assert_button_label_untruncated(h: &HeadlessHarness, key: &str, expected: &str) {
    let btn = element(h, key);
    assert_eq!(btn.accessible_name.as_deref(), Some(expected));
    let lbl = h
        .elements()
        .into_iter()
        .find(|el| {
            !el.exiting
                && el.text.is_some()
                && el.path.contains(&format!("{key}/"))
                && el.text.as_deref() != Some("")
        })
        .unwrap_or_else(|| panic!("missing label text for {key}"));
    assert_eq!(
        lbl.text.as_deref(),
        Some(expected),
        "{key} truncated to {:?}",
        lbl.text
    );
    assert_contains_rect(btn.rect, lbl.rect);
}

fn assert_stacked_pair(h: &HeadlessHarness, first: (&str, &str), second: (&str, &str)) {
    let first_rect = element(h, first.0).rect;
    let second_rect = element(h, second.0).rect;
    assert!(
        first_rect[1] + first_rect[3] <= second_rect[1] + 1.0,
        "scaled FiraCode buttons should stack: {first_rect:?} vs {second_rect:?}"
    );
    assert_button_label_untruncated(h, first.0, first.1);
    assert_button_label_untruncated(h, second.0, second.1);
}

fn assert_scaled_active_and_options(h: &mut HeadlessHarness) {
    let hero = element(h, ACTIVE_HERO).rect;
    let card = element(h, "luau-panel-card:kylver.capture").rect;
    assert_contains_rect(card, hero);
    for key in [ACTIVE_ELAPSED, ACTIVE_META, ACTIVE_AUDIO, STOP] {
        assert_contains_rect(hero, element(h, key).rect);
    }
    assert_stacked_pair(
        h,
        (OVERLAY_SHOT, "Select area"),
        (FULLSCREEN_SHOT, "Full screen"),
    );

    assert!(h.click_key(NEXT_TOGGLE));
    assert_contains_rect(card, element(h, NEXT_GROUP).rect);
    for key in [OPT_AUDIO, OPT_FPS] {
        assert_contains_rect(element(h, NEXT_GROUP).rect, element(h, key).rect);
    }
    assert_button_label_untruncated(h, OPT_AUDIO, "Audio: No audio");
    assert_button_label_untruncated(h, OPT_FPS, "60 FPS");
    for _ in 0..3 {
        assert!(h.click_key(OPT_AUDIO));
    }
    assert_eq!(
        element(h, OPT_AUDIO).accessible_name.as_deref(),
        Some("Audio: System + Microphone")
    );
}

#[test]
fn square_mode_and_scaled_text_keep_capture_metadata_inside_card() {
    let rounded = stress_with_fonts(
        "roundness = 1.0\n[typography]\nsans = \"Inter\"\nmono = \"ui-monospace\"\nbase_size = 12.0\n",
        "Inter",
        "ui-monospace",
    );
    let square_12 = stress_with_fonts(
        "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\nbase_size = 12.0\n",
        "FiraCode Nerd Font Propo",
        "FiraCode Nerd Font Propo",
    );

    let rounded_select = element(&rounded, OVERLAY_SHOT).rect;
    let rounded_full = element(&rounded, FULLSCREEN_SHOT).rect;
    assert!(
        (rounded_select[1] - rounded_full[1]).abs() <= 1.0
            && rounded_select[0] + rounded_select[2] <= rounded_full[0] + 1.0,
        "resting 320px/12px action pair should remain side-by-side: {rounded_select:?} vs {rounded_full:?}"
    );
    assert_button_label_untruncated(&rounded, OVERLAY_SHOT, "Select area");
    assert_button_label_untruncated(&rounded, FULLSCREEN_SHOT, "Full screen");

    let inter_w = text_child(&rounded, ACTIVE_AUDIO).rect[2];
    let fira_w = text_child(&square_12, ACTIVE_AUDIO).rect[2];
    assert!(
        (inter_w - fira_w).abs() > 1.0,
        "expected glyph width difference between Inter ({inter_w}) and FiraCode ({fira_w})"
    );

    let mut h = stress_with_fonts(
        "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\nbase_size = 15.0\n",
        "FiraCode Nerd Font Propo",
        "FiraCode Nerd Font Propo",
    );
    assert_scaled_active_and_options(&mut h);

    h.trigger_event("capture.changed", json!({"recording": false}));
    assert_stacked_pair(&h, (AREA, "Record area"), (RECORD_SCREEN, "Record screen"));
}

#[test]
fn stress_panel_controls_are_focusable_with_accessible_names_and_bounds() {
    let mut h = harness_at(FixtureProfile::Stress, BarEdge::Top, true, (320.0, 540.0));
    for (key, expected_name) in [
        (STOP, "Stop recording"),
        (OVERLAY_SHOT, "Select area"),
        (FULLSCREEN_SHOT, "Full screen"),
        ("luau:kylver.capture:capture_open_folder_btn", "Folder"),
    ] {
        let el = element(&h, key);
        assert_eq!(el.role, "button", "{key} role");
        assert_eq!(
            el.accessible_name.as_deref(),
            Some(expected_name),
            "{key} name"
        );
        assert!(el.focusable, "{key} must be focusable");
        assert_eq!(el.visible, el.rect, "{key} clipped");
    }

    let toggle = element(&h, NEXT_TOGGLE);
    assert_eq!(toggle.role, "button");
    assert!(toggle.focusable, "Next recording toggle must be focusable");
    assert_contains_rect(toggle.visible, element(&h, NEXT_HEADER).rect);
    assert_contains_rect(toggle.visible, element(&h, NEXT_SUMMARY).rect);

    assert!(h.click_key(NEXT_TOGGLE));
    for key in [OPT_AUDIO, OPT_FPS] {
        let el = element(&h, key);
        assert_eq!(el.role, "button", "{key} role");
        assert!(el.focusable, "{key} must be focusable");
    }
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

fn label_rect_in_bounds(
    elements: &[rune::ElementInfo],
    prefix: &str,
    label: &str,
    image_size: (u32, u32),
) -> [f32; 4] {
    let el = elements
        .iter()
        .find(|el| !el.exiting && el.path.contains(prefix) && el.text.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing {label}"));
    let [x, y, w, height] = el.rect;
    assert!(
        x >= 2.0 && x + w <= image_size.0 as f32 && y >= 0.0 && y + height <= image_size.1 as f32,
        "{label} ({}) out of bounds {:?} in {}x{}",
        el.path,
        el.rect,
        image_size.0,
        image_size.1
    );
    el.rect
}

fn max_contrast_in_rect(image: &image::RgbaImage, rect: [f32; 4]) -> f32 {
    let pixel = |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let [x, y, w, height] = rect;
    let bg = pixel((x - 2.0) as u32, (y + height / 2.0) as u32);
    let mut ratio = 0.0_f32;
    for row in y.ceil() as u32..(y + height) as u32 {
        for col in x.ceil() as u32..(x + w) as u32 {
            ratio = ratio.max(pixel(col, row).contrast_ratio(bg));
        }
    }
    ratio
}

fn assert_contrast(h: &HeadlessHarness, prefix: &str, labels: &[&str]) {
    let png = h.render_software_png().expect("render recording");
    let image = image::load_from_memory(&png).expect("decode").to_rgba8();
    let elements = h.elements();
    let size = (image.width(), image.height());
    for &label in labels {
        let rect = label_rect_in_bounds(&elements, prefix, label, size);
        let ratio = max_contrast_in_rect(&image, rect);
        assert!(ratio >= 4.5, "{label}: {ratio}:1");
    }
}

#[test]
fn enabled_recording_labels_meet_text_contrast() {
    let panel = "luau:kylver.capture:";
    assert_contrast(
        &recording(BarEdge::Top, true),
        panel,
        &[
            "Capture",
            "Folder",
            "Recording",
            "00:42",
            "Microphone",
            "Stop recording",
            "Next recording",
            "No audio · 60 FPS",
            "Select area",
            "Full screen",
            "kylver-demo-1035.mp4",
            "00:18",
            "kylver-shot-1040.png",
            "2560×1440",
        ],
    );
    let mut stress = harness_at(FixtureProfile::Stress, BarEdge::Top, true, (320.0, 540.0));
    assert_contrast(
        &stress,
        panel,
        &[
            "Recording",
            "01:23",
            "320×540 · 60 FPS · h264_vaapi",
            "System + Microphone",
            "Stop recording",
            "Next recording",
            "No audio · 60 FPS",
        ],
    );
    assert!(stress.click_key(NEXT_TOGGLE));
    for _ in 0..3 {
        assert!(stress.click_key(OPT_AUDIO));
    }
    assert_contrast(&stress, panel, &["Audio: System + Microphone", "60 FPS"]);
}

#[test]
fn light_theme_idle_and_bar_labels_meet_text_contrast() {
    let panel = "luau:kylver.capture:";
    let mut light = harness_at(FixtureProfile::Stress, BarEdge::Top, true, (320.0, 540.0));
    light
        .hub()
        .preview_theme_preset(Some("kylver-light"))
        .expect("kylver-light preset");
    light.settle();
    assert_contrast(
        &light,
        panel,
        &[
            "Recording",
            "01:23",
            "320×540 · 60 FPS · h264_vaapi",
            "System + Microphone",
            "Stop recording",
            "Next recording",
            "No audio · 60 FPS",
            "Select area",
            "Full screen",
        ],
    );

    let idle = harness_at(FixtureProfile::Rich, BarEdge::Top, true, (320.0, 540.0));
    assert_contrast(&idle, panel, &["Record area", "Record screen"]);
    assert_contrast(
        &recording(BarEdge::Top, false),
        "luau-bar:kylver.capture:",
        &["REC 00:42"],
    );
}

fn hover_key(h: &mut HeadlessHarness, key: &str) {
    let [x, y, w, height] = element(h, key).rect;
    h.pointer_move(x + w / 2.0, y + height / 2.0);
}

#[test]
fn hovered_next_recording_options_meet_text_contrast() {
    let panel = "luau:kylver.capture:";
    for preset in [None, Some("kylver-light")] {
        let mut h = harness_at(FixtureProfile::Stress, BarEdge::Top, true, (320.0, 540.0));
        if let Some(name) = preset {
            h.hub().preview_theme_preset(Some(name)).expect("preset");
            h.settle();
        }
        assert!(h.click_key(NEXT_TOGGLE));
        h.advance(std::time::Duration::from_millis(500));
        hover_key(&mut h, OPT_AUDIO);
        h.advance(std::time::Duration::from_millis(300));
        assert_contrast(&h, panel, &["Audio: No audio"]);
        for _ in 0..3 {
            assert!(h.click_key(OPT_AUDIO));
        }
        h.advance(std::time::Duration::from_millis(300));
        hover_key(&mut h, OPT_AUDIO);
        h.advance(std::time::Duration::from_millis(300));
        assert_contrast(&h, panel, &["Audio: System + Microphone"]);
        hover_key(&mut h, OPT_FPS);
        h.advance(std::time::Duration::from_millis(300));
        assert_contrast(&h, panel, &["60 FPS"]);
    }
}
