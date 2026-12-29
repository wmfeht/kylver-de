// SPDX-License-Identifier: MIT

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::ElementInfo;

fn element_text<'a>(panel: &'a [ElementInfo], key: &str) -> Option<&'a str> {
    let target = element(panel, key);
    if let Some(text) = target.text.as_deref() {
        return Some(text);
    }
    let [tx, ty, tw, th] = target.rect;
    panel
        .iter()
        .find(|el| {
            el.text.is_some()
                && el.rect[0] >= tx - 0.5
                && el.rect[1] >= ty - 0.5
                && el.rect[0] + el.rect[2] <= tx + tw + 0.5
                && el.rect[1] + el.rect[3] <= ty + th + 0.5
        })
        .and_then(|el| el.text.as_deref())
}

fn studio_harness(viewport_size: (f32, f32)) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(FixtureProfile::Stress),
        bar_mode: BarMode::LuauStatusBar,
        viewport_size,
        open_panel: Some("kylver.audio".into()),
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline audio panel")
}

fn studio_panel() -> Vec<ElementInfo> {
    studio_harness((1440.0, 900.0)).elements()
}

fn element<'a>(panel: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    let key = format!("luau:kylver.audio:{key}");
    panel
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn has_key(panel: &[ElementInfo], key: &str) -> bool {
    let full = format!("luau:kylver.audio:{key}");
    panel.iter().any(|el| el.key.as_deref() == Some(&full))
}

fn scroll_to_bottom(harness: &mut HeadlessHarness) {
    let scroll_rect = element(&harness.elements(), "audio_panel_scroll").rect;
    let cx = scroll_rect[0] + scroll_rect[2] * 0.5;
    let cy = scroll_rect[1] + scroll_rect[3] * 0.5;
    for _ in 0..6 {
        harness.scroll_point(cx, cy, 0.0, -1200.0);
    }
}

fn assert_unity_tick(panel: &[ElementInfo], key: &str, track: &ElementInfo) {
    let [x, y, w, _] = element(panel, &format!("{key}-tick-0")).rect;
    let thumb = element(panel, &format!("{key}-thumb")).rect;
    let unity = track.rect[0] + track.rect[2] * 2.0 / 3.0;
    assert!((x + w / 2.0 - unity).abs() <= 1.0);
    assert!(y >= thumb[1] + thumb[3]);
}

fn assert_slider(panel: &[ElementInfo], key: &str, name: &str) {
    let track = element(panel, &format!("{key}-track"));
    assert_eq!(track.role, "slider");
    assert!(
        track
            .accessible_name
            .as_deref()
            .is_some_and(|n| n.contains(name)),
        "expected {name} in {:?}",
        track.accessible_name
    );
    assert_eq!(element(panel, key).rect[1], track.rect[1]);
    assert!(!has_key(panel, &format!("{key}-tick-label-0")));
    if key != "input_volume_slider" {
        assert_unity_tick(panel, key, track);
    }
}

struct OutputExpect {
    sink_id: u32,
    pct: &'static str,
    action: &'static str,
    heading: &'static str,
}

const FOCUSRITE_MUTED: OutputExpect = OutputExpect {
    sink_id: 40,
    pct: "100%",
    action: "Unmute",
    heading: "Saved volume",
};

const HDMI_AUDIBLE: OutputExpect = OutputExpect {
    sink_id: 41,
    pct: "45%",
    action: "Mute",
    heading: "Volume",
};

fn assert_output_state(panel: &[ElementInfo], expected: OutputExpect) {
    assert!(has_key(
        panel,
        &format!("sink_active_check:{}", expected.sink_id)
    ));
    assert_eq!(
        element_text(panel, "output_volume_label"),
        Some(expected.pct)
    );
    let has_text = |needle: &str| panel.iter().any(|el| el.text.as_deref() == Some(needle));
    assert!(has_text(expected.action) && has_text(expected.heading));
}

fn assert_no_active_badges(panel: &[ElementInfo]) {
    let forbidden = [
        "sink_active_pill:40",
        "source_active_pill:51",
        "output_mute_btn",
    ];
    assert!(forbidden.iter().all(|key| !has_key(panel, key)));
    assert!(!panel.iter().any(|el| el.text.as_deref() == Some("Active")));
}

#[test]
fn mixer_names_each_slider_and_marks_unity_only_on_boosted_tracks() {
    let panel = studio_panel();
    for (key, name) in [
        ("output_volume_slider", "Output"),
        ("stream_volume:70", "Spotify"),
        ("stream_volume:71", "Firefox"),
        ("input_volume_slider", "Input"),
    ] {
        assert_slider(&panel, key, name);
    }
    assert!(!has_key(&panel, "input_volume_slider-tick-0"));
}

#[test]
fn compact_panel_uses_check_marks_and_separates_unmute_from_saved_volume() {
    let harness = studio_harness((320.0, 540.0));
    let panel = harness.elements();
    assert!(has_key(&panel, "source_active_check:51"));
    assert_no_active_badges(&panel);
    assert_output_state(&panel, FOCUSRITE_MUTED);

    let scroll = element(&panel, "audio_panel_scroll");
    for key in ["sink:40", "sink:41", "source:51", "stream:70", "stream:71"] {
        let el = element(&panel, key);
        let fits_card = el.visible[3] >= el.rect[3] - 1.5 && el.visible[2] >= el.rect[2] - 2.0;
        let inside_scroll = el.rect[1] + el.rect[3] <= scroll.rect[1] + scroll.rect[3] + 0.5;
        assert!(fits_card && inside_scroll, "{key} clipped at 320x540");
    }
    let bar = element(&panel, "audio_panel_scroll:scrollbar");
    assert!(bar.rect[3] <= 0.5, "expected no overflow at 320x540");
}

#[test]
fn switching_output_retains_each_devices_saved_level_and_mute_state() {
    let mut harness = studio_harness((320.0, 540.0));
    assert_output_state(&harness.elements(), FOCUSRITE_MUTED);

    assert!(harness.click_key("luau:kylver.audio:sink:41"));
    assert_output_state(&harness.elements(), HDMI_AUDIBLE);

    assert!(harness.click_key("luau:kylver.audio:sink:40"));
    assert_output_state(&harness.elements(), FOCUSRITE_MUTED);
}

#[test]
fn output_slider_snaps_lightly_to_unity_and_moves_freely_past_threshold() {
    let mut harness = studio_harness((320.0, 540.0));
    assert!(harness.click_key("luau:kylver.audio:sink:41"));
    assert_output_state(&harness.elements(), HDMI_AUDIBLE);

    let track = harness
        .element_rect("luau:kylver.audio:output_volume_slider-track")
        .expect("output volume slider track");
    let mid_y = track[1] + track[3] * 0.5;
    let x_for = |pct: f32| track[0] + track[2] * (pct / 150.0);

    harness.drag_points(x_for(45.0), mid_y, x_for(98.0), mid_y);
    harness.settle();
    assert_eq!(
        element_text(&harness.elements(), "output_volume_label"),
        Some("100%")
    );

    harness.drag_points(x_for(100.0), mid_y, x_for(102.0), mid_y);
    harness.settle();
    assert_eq!(
        element_text(&harness.elements(), "output_volume_label"),
        Some("100%")
    );

    harness.drag_points(x_for(100.0), mid_y, x_for(108.0), mid_y);
    harness.settle();
    assert_eq!(
        element_text(&harness.elements(), "output_volume_label"),
        Some("108%")
    );
}

#[test]
fn square_fira_and_scaled_text_keep_all_controls_reachable() {
    let mut square = studio_harness((320.0, 540.0));
    square
        .hub()
        .apply_theme_toml(
            "roundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\n",
        )
        .expect("apply square theme");
    square.settle();
    let sq_top = square.elements();
    assert!(has_key(&sq_top, "sink_active_check:40"));
    assert!(has_key(&sq_top, "source_active_check:51"));
    scroll_to_bottom(&mut square);
    let sq_bot = square.elements();
    let streams = element(&sq_bot, "audio_streams_section");
    assert_eq!(streams.visible, streams.rect, "square streams clipped");

    let mut scaled = studio_harness((320.0, 540.0));
    scaled
        .hub()
        .apply_theme_toml("[typography]\nbase_size = 14.4\n")
        .expect("apply scaled theme");
    scaled.settle();
    scroll_to_bottom(&mut scaled);
    let sc_bot = scaled.elements();
    let sc_streams = element(&sc_bot, "audio_streams_section");
    assert_eq!(
        sc_streams.visible, sc_streams.rect,
        "scaled streams clipped"
    );
}
