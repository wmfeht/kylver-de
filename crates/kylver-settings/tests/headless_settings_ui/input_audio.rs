// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::MicPeakSnapshot;
use kylver_settings::MIC_METER_SEGMENTS;
use kylver_tokens::AccelProfile;

#[test]
fn input_page_xkb_layouts_pointer_profile_touchpad_dwt_and_cursor_size() {
    let (host, mut rt) = open_page(SettingsPage::Input);
    let _ = step_expect_frame(&mut rt, "input initial");

    // 1. Add XKB layout `fr` to default `us,de` -> `us,de,fr`.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,de,fr".to_owned();
            cfg.keyboard.variant = ",,".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,de,fr");
    let _ = step_expect_frame(&mut rt, "input after add layout");

    // 2. Reorder XKB layouts (`us,de,fr` -> `us,fr,de`).
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,fr,de".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr,de");
    let _ = step_expect_frame(&mut rt, "input after reorder layout");

    // 3. Remove XKB layout `de` -> `us,fr`.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.keyboard.layout = "us,fr".to_owned();
            cfg.keyboard.variant = ",".to_owned();
        });
        true
    });
    assert_eq!(host.load_input_config().config.keyboard.layout, "us,fr");
    let _ = step_expect_frame(&mut rt, "input after remove layout");

    // 4. Toggle flat mouse profile, toggle touchpad DWT off -> on, and change cursor size.
    let initial_dwt = rt.inspect_state(|s| s.input_config.config.touchpad.dwt);
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.pointer.accel_profile = AccelProfile::Flat;
            cfg.touchpad.dwt = !initial_dwt;
            cfg.cursor.size = Some(32);
        });
        true
    });
    let persisted = host.load_input_config().config;
    assert_eq!(persisted.pointer.accel_profile, AccelProfile::Flat);
    assert_eq!(persisted.touchpad.dwt, !initial_dwt);
    assert_eq!(persisted.cursor.size, Some(32));
    let _ = step_expect_frame(&mut rt, "input after pointer/touchpad/cursor updates");

    // Toggle touchpad DWT back to verify bidirectional persistence & clean redraw.
    let _ = rt.update_state(|state, _| {
        state.update_input_config(|cfg| {
            cfg.touchpad.dwt = initial_dwt;
        });
        true
    });
    assert_eq!(host.load_input_config().config.touchpad.dwt, initial_dwt);
    let _ = step_expect_frame(&mut rt, "input after restoring touchpad dwt");
}

#[test]
fn audio_page_sinks_sources_overboost_mute_streams_and_live_mic_peak_meter() {
    let (host, mut rt) = open_page(SettingsPage::Audio);
    let _ = step_expect_frame(&mut rt, "audio initial");

    // 1. Switch default sink (42 -> 43) and default source (52 -> 53).
    let _ = rt.update_state(|state, _| {
        state.audio_set_default_sink(43);
        state.audio_set_default_source(53);
        true
    });
    let audio = host.load_audio();
    assert_eq!(audio.default_sink_id, Some(43));
    assert_eq!(audio.default_source_id, Some(53));
    let _ = step_expect_frame(&mut rt, "audio after sink/source switch");

    toggle_muted_boosted_sink(&mut rt, &host);
    adjust_streams_and_test_sound(&mut rt, &host);

    let clipping_lit = active_meter_lit_segments(&mut rt, "clipping", -16.0, 0.92);
    let nominal_lit = active_meter_lit_segments(&mut rt, "nominal", -30.0, 0.50);
    assert!(
        clipping_lit > nominal_lit && nominal_lit > 0,
        "expected clipping lit count ({clipping_lit}) > nominal lit count ({nominal_lit}) > 0"
    );
    let clipping_recheck = active_meter_lit_segments(&mut rt, "clipping-recheck", -16.0, 0.92);
    assert_eq!(clipping_recheck, clipping_lit);
    for idx in 0..nominal_lit {
        let key = format!("audio-mic-meter-seg-{idx}-lit");
        assert!(
            find_layout_width(&rt, &key).is_some(),
            "lower band segment {idx} must remain lit as peak rises"
        );
    }
    check_idle_meter(&mut rt);
}

#[test]
fn audio_page_distinguishes_muted_saved_level_across_output_switches() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Audio, (1440.0, 900.0));
    step_expect_frame(&mut rt, "audio muted initial");

    let _ = rt.update_state(|state, _| {
        state.audio_set_muted(42, true);
        true
    });
    step_expect_frame(&mut rt, "speakers muted at 65%");
    assert_muted_output_visible(&rt, "Built-in Speakers muted", "65%");

    let _ = rt.update_state(|state, _| {
        state.audio_set_volume(42, 0.55);
        true
    });
    step_expect_frame(&mut rt, "speakers volume adjusted while muted");
    assert_muted_output_visible(&rt, "Built-in Speakers muted", "55%");

    let _ = rt.update_state(|state, _| {
        state.audio_set_default_sink(43);
        true
    });
    step_expect_frame(&mut rt, "switched to unmuted headphones");
    let texts_headphones = visible_texts(&rt);
    assert!(
        texts_headphones.iter().any(|t| t == "Output volume"),
        "unmuted headphones must show Output volume heading"
    );
    assert!(
        texts_headphones.iter().any(|t| t == "80%"),
        "unmuted headphones must show 80%"
    );
    assert!(
        !texts_headphones
            .iter()
            .any(|t| t == "Built-in Speakers muted"),
        "stale muted speaker title must not remain after switching output"
    );

    let _ = rt.update_state(|state, _| {
        state.audio_set_default_sink(42);
        true
    });
    step_expect_frame(&mut rt, "returned to muted speakers");
    assert_muted_output_visible(&rt, "Built-in Speakers muted", "55%");
}

#[test]
fn audio_page_shows_live_mic_meter_while_input_is_muted() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Audio, (1440.0, 900.0));
    let _ = rt.update_state(|state, _| {
        state.audio_set_muted(52, true);
        state.audio.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs: -16.0,
            normalized: 0.92,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        };
        true
    });
    step_expect_frame(&mut rt, "mic muted with active live signal");
    let texts = visible_texts(&rt);
    assert!(texts.iter().any(|t| t == "Built-in Microphone muted"));
    assert!(texts.iter().any(|t| t == "Saved gain"));
    assert!(texts.iter().any(|t| t == "75%"));
    assert!(texts.iter().any(|t| t == "-16 dB"));
    assert!(texts.iter().any(|t| t == "OBS Studio \u{00B7} Input muted"));
    assert!(count_segments(&rt, "lit") > 0);
}

#[test]
fn audio_page_aligns_columns_and_handles_rounded_square_and_compact_widths() {
    for (label, width, height) in [
        ("wide-1440", 1440.0, 900.0),
        ("default-960", 960.0, 720.0),
        ("compact-760", 760.0, 520.0),
        ("narrow-620", 620.0, 560.0),
    ] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Audio, (width, height));
        let _ = rt.update_state(|state, _| {
            state.audio_set_muted(42, true);
            true
        });
        step_expect_frame(&mut rt, label);
        let els = rt.runtime().elements();
        let card = find_rect(&els, "audio-card-output");
        assert_audio_viewport_alignment(label, width, card, &els);
    }

    let (_host, mut rt) = open_page_at_size(SettingsPage::Audio, (1440.0, 900.0));
    let _ = rt.update_state(|state, tx| {
        state.theme_snapshot.tokens.roundness = 0.0;
        state.look.roundness = 0.0;
        state.look.families.sans = "FiraCode Nerd Font".to_owned();
        state.audio_set_muted(42, true);
        tx.live_only();
        true
    });
    step_expect_frame(&mut rt, "audio square mode with FiraCode Nerd Font");
    assert_eq!(rt.inspect_state(|s| s.look.round(6.0)), 0.0);
}

fn assert_audio_viewport_alignment(
    label: &str,
    width: f32,
    card: [f32; 4],
    els: &[rune::ElementInfo],
) {
    let out_slider = find_rect(els, "audio-output-volume-42-slider");
    let in_slider = find_rect(els, "audio-input-volume-52-slider");
    let meter = find_rect(els, "audio-mic-meter");
    let stream_slider = find_rect(els, "audio-stream-61-volume-slider");
    let out_picker = find_rect(els, "settings-choice-audio-default-output-toggle");
    let in_picker = find_rect(els, "settings-choice-audio-default-input-toggle");

    for (name, rect) in [
        ("output picker", out_picker),
        ("input picker", in_picker),
        ("output slider", out_slider),
        ("input slider", in_slider),
        ("mic meter", meter),
        ("stream slider", stream_slider),
    ] {
        assert!(
            rect[0] >= card[0] - 1.5 && rect[0] + rect[2] <= card[0] + card[2] + 1.5,
            "{label}: {name} {rect:?} overflowed card {card:?}"
        );
    }
    assert_aligned_x(label, "output vs input slider", in_slider[0], out_slider[0]);
    assert_aligned_x(
        label,
        "output vs stream slider",
        stream_slider[0],
        out_slider[0],
    );
    if width >= 1440.0 {
        assert_wide_column_alignment(label, els);
    } else if width >= 760.0 {
        assert_aligned_x(label, "mic meter vs slider", meter[0], out_slider[0]);
    }
    if width <= 760.0 {
        assert_compact_left_alignment(label, width, card[0] + 18.0, els);
    }
}

fn assert_wide_column_alignment(label: &str, els: &[rune::ElementInfo]) {
    let out_slider = find_rect(els, "audio-output-volume-42-slider");
    let in_slider = find_rect(els, "audio-input-volume-52-slider");
    let meter = find_rect(els, "audio-mic-meter");
    let out_picker = find_rect(els, "settings-choice-audio-default-output-toggle");
    let in_picker = find_rect(els, "settings-choice-audio-default-input-toggle");
    let test_btn = find_rect(els, "audio-test-sound-btn");
    let out_mute = find_rect(els, "audio-output-mute-42");
    let stream_61_mute = find_rect(els, "audio-stream-61-mute");
    let stream_71_mute = find_rect(els, "audio-stream-71-mute");
    let action_right = out_mute[0] + out_mute[2];

    assert_aligned_x(
        label,
        "output picker vs slider",
        out_picker[0],
        out_slider[0],
    );
    assert_aligned_x(label, "input picker vs slider", in_picker[0], in_slider[0]);
    assert_aligned_x(label, "mic meter vs slider", meter[0], out_slider[0]);
    assert_aligned_x(
        label,
        "test sound vs unmute right edge",
        test_btn[0] + test_btn[2],
        action_right,
    );
    assert_aligned_x(
        label,
        "playback vs unmute right edge",
        stream_61_mute[0] + stream_61_mute[2],
        action_right,
    );
    assert_aligned_x(
        label,
        "recording vs unmute right edge",
        stream_71_mute[0] + stream_71_mute[2],
        action_right,
    );
}

fn assert_compact_left_alignment(
    label: &str,
    width: f32,
    row_left: f32,
    els: &[rune::ElementInfo],
) {
    for (name, key) in [
        ("test sound", "audio-test-sound-btn"),
        ("output unmute", "audio-output-mute-42"),
        ("input mute", "audio-input-mute-52"),
        ("playback", "audio-stream-61-mute"),
        ("recording", "audio-stream-71-mute"),
    ] {
        let rect = find_rect(els, key);
        assert_aligned_x(label, &format!("{name} left edge"), rect[0], row_left);
    }
    if width <= 620.0 {
        for (name, key) in [
            ("mic meter", "audio-mic-meter"),
            ("output slider", "audio-output-volume-42-slider"),
            (
                "output picker",
                "settings-choice-audio-default-output-toggle",
            ),
        ] {
            let rect = find_rect(els, key);
            assert_aligned_x(label, &format!("{name} left edge"), rect[0], row_left);
        }
    }
}

fn toggle_muted_boosted_sink(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.audio_set_volume(43, 1.25);
        state.audio_set_muted(43, true);
        true
    });
    let sink43 = host
        .load_audio()
        .sinks
        .into_iter()
        .find(|s| s.id == 43)
        .expect("sink 43");
    assert_eq!(sink43.volume_pct, 125);
    assert!(sink43.muted);
    step_expect_frame(rt, "audio 125% muted");

    let _ = rt.update_state(|state, _| {
        state.audio_set_muted(43, false);
        true
    });
    assert!(
        !host
            .load_audio()
            .sinks
            .iter()
            .find(|s| s.id == 43)
            .expect("sink 43")
            .muted
    );
}

fn adjust_streams_and_test_sound(rt: &mut Panel, host: &InMemorySettingsHost) {
    let _ = rt.update_state(|state, _| {
        state.audio_set_stream_volume(61, 0.45);
        state.audio_set_stream_muted(62, true);
        state.audio_test_sound();
        true
    });
    let audio_streams = host.load_audio().streams;
    assert_eq!(
        audio_streams
            .iter()
            .find(|s| s.id == 61)
            .expect("stream 61")
            .volume_pct,
        45
    );
    assert!(
        audio_streams
            .iter()
            .find(|s| s.id == 62)
            .expect("stream 62")
            .muted
    );
    assert_eq!(host.audio_test_sounds(), 1);
    step_expect_frame(rt, "audio after per-app streams");
}

fn find_layout_width(rt: &Panel, key: &str) -> Option<f32> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .map(|e| e.target[2])
}

fn find_rect(els: &[rune::ElementInfo], key: &str) -> [f32; 4] {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect
}

fn assert_aligned_x(label: &str, check: &str, actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() <= 1.0,
        "{label}: {check} misaligned: actual={actual}, expected={expected}"
    );
}

fn visible_texts(rt: &Panel) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect()
}

fn assert_muted_output_visible(rt: &Panel, title: &str, saved_pct: &str) {
    let texts = visible_texts(rt);
    assert!(
        texts.iter().any(|t| t == title),
        "expected muted title `{title}` in {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "Saved volume"),
        "expected `Saved volume` label"
    );
    assert!(
        texts.iter().any(|t| t == "Unmute"),
        "expected `Unmute` button"
    );
    assert!(
        texts.iter().any(|t| t == saved_pct),
        "expected saved volume `{saved_pct}` to remain visible while muted"
    );
}

fn count_segments(rt: &Panel, state_tag: &str) -> usize {
    let suffix = format!("-{state_tag}");
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|e| {
            !e.exiting
                && e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("audio-mic-meter-seg-") && k.ends_with(&suffix))
        })
        .count()
}

fn active_meter_lit_segments(rt: &mut Panel, level: &str, dbfs: f64, normalized: f64) -> usize {
    let _ = rt.update_state(|state, _| {
        state.audio.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs,
            normalized,
            node_id: Some(71),
            recorder_app: Some("OBS Studio".to_owned()),
        };
        true
    });
    step_expect_frame(rt, &format!("audio mic peak {level}"));
    let width = find_layout_width(rt, "audio-mic-meter")
        .unwrap_or_else(|| panic!("{level} audio-mic-meter track must be laid out"));
    assert!(
        width > 120.0,
        "expected {level} audio-mic-meter track width > 120.0, got {width}"
    );
    let lit = count_segments(rt, "lit");
    let unlit = count_segments(rt, "unlit");
    assert_eq!(
        lit + unlit,
        MIC_METER_SEGMENTS,
        "{level}: expected {MIC_METER_SEGMENTS} total segments, got {lit} lit + {unlit} unlit"
    );
    lit
}

fn check_idle_meter(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.audio.mic_peak = MicPeakSnapshot::default();
        true
    });
    step_expect_frame(rt, "audio mic peak idle");
    let idle_track_w = find_layout_width(rt, "audio-mic-meter")
        .expect("idle audio-mic-meter track must remain laid out");
    assert!(
        idle_track_w > 120.0,
        "expected idle audio-mic-meter track width > 120.0, got {idle_track_w}"
    );
    assert_eq!(
        count_segments(rt, "lit"),
        0,
        "idle MicPeakSnapshot must have zero lit segments"
    );
    assert_eq!(
        count_segments(rt, "unlit"),
        MIC_METER_SEGMENTS,
        "idle MicPeakSnapshot must keep all segments neutral unlit"
    );
}

fn find_el_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing laid-out element `{key}`"))
        .rect
}

fn find_el_radius(rt: &Panel, key: &str) -> f32 {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .radius
}

fn live_focused_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

fn has_exact_text(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|e| !e.exiting && e.text.as_deref() == Some(needle))
}

fn has_text_matching(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn assert_wide_dual_summary(rt: &Panel) {
    assert_eq!(
        (
            has_exact_text(rt, "Mozc"),
            has_exact_text(rt, "Active input method"),
            has_exact_text(rt, "German (de)"),
            has_exact_text(rt, "Underlying XKB layout"),
        ),
        (true, true, true, true),
        "expected wide dual CURRENT INPUT copy"
    );
    let im_rect = find_el_rect(rt, "input-current-im");
    let xkb_rect = find_el_rect(rt, "input-current-xkb");
    assert!(
        im_rect[0] < xkb_rect[0] && (im_rect[1] - xkb_rect[1]).abs() <= 4.0,
        "expected side-by-side CURRENT INPUT at 1440x900: im={im_rect:?}, xkb={xkb_rect:?}"
    );
    assert!(
        (im_rect[2] - xkb_rect[2]).abs() <= 1.0,
        "expected equal 50/50 CURRENT INPUT widths at 1440x900: im={im_rect:?}, xkb={xkb_rect:?}"
    );
    assert!(has_exact_text(rt, "Active layout"));
    assert!(rt.runtime().find("input-xkb-active-layout-badge").is_some());
}

fn assert_single_summary(rt: &Panel, expected_layout: &str) {
    assert!(rt.runtime().find("input-current-single").is_some());
    assert!(
        rt.runtime().find("input-current-im").is_none()
            && rt.runtime().find("input-current-xkb").is_none(),
        "single summary must hide dual IM/XKB blocks"
    );
    assert!(
        has_exact_text(rt, "Active keyboard layout") && has_exact_text(rt, expected_layout),
        "expected single summary label for `{expected_layout}`"
    );
}

fn assert_conflict_visible(rt: &Panel) {
    assert!(
        rt.runtime()
            .find("input-xkb-layout-switch-conflicts")
            .is_some()
            && rt
                .runtime()
                .find("input-layout-switch-conflict-launcher_toggle")
                .is_some(),
        "expected layout switch conflict warning row and launcher conflict link"
    );
    assert!(
        has_text_matching(rt, "Mod is Super")
            && has_exact_text(rt, "Conflicts with")
            && has_exact_text(rt, "Toggle Launcher"),
        "expected complete conflict explanation copy"
    );
}

#[test]
fn input_current_card_reconciles_im_vs_xkb_wide_compact_and_single() {
    let (_host, mut wide) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = wide.update_state(|s, _| {
        s.input_config.active_input_method = Some("mozc".to_owned());
        s.input_config.active_layout_index = 1;
        true
    });
    let _ = step_expect_frame(&mut wide, "input current wide with Mozc + de");
    assert_wide_dual_summary(&wide);

    let (_host_c, mut compact) = open_page_at_size(SettingsPage::Input, (760.0, 720.0));
    let _ = compact.update_state(|s, _| {
        s.input_config.active_input_method = Some("mozc".to_owned());
        s.input_config.active_layout_index = 1;
        true
    });
    let _ = step_expect_frame(&mut compact, "input current compact stacked");
    let im_c = find_el_rect(&compact, "input-current-im");
    let xkb_c = find_el_rect(&compact, "input-current-xkb");
    assert!(
        im_c[1] + im_c[3] <= xkb_c[1] + 2.0,
        "expected stacked CURRENT INPUT below 880px: im={im_c:?}, xkb={xkb_c:?}"
    );

    for raw_im in [None, Some("keyboard-de")] {
        let _ = wide.update_state(|s, _| {
            s.input_config.active_input_method = raw_im.map(ToOwned::to_owned);
            true
        });
        let _ = step_expect_frame(&mut wide, "input current single summary");
        assert_single_summary(&wide, "German (de)");
    }

    let _ = wide.update_state(|s, _| {
        s.input_config.active_layout_index = 0;
        true
    });
    let _ = step_expect_frame(&mut wide, "input current single summary for us");
    assert_single_summary(&wide, "English (US)");
    assert!(!has_text_matching(&wide, "(us)"));
}

#[test]
fn input_conflict_explanation_persists_across_layout_reorder() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = step_expect_frame(&mut rt, "input initial conflict warning");
    assert_conflict_visible(&rt);

    click_control(
        &mut rt,
        "input-xkb-down-0",
        "reorder English down past German",
    );
    assert_eq!(
        rt.inspect_state(|s| s.input_config.config.keyboard.layout.clone()),
        "de,us"
    );
    let _ = step_expect_frame(&mut rt, "input after reorder preserves conflict");
    assert_conflict_visible(&rt);
}

#[test]
fn input_tap_off_shows_indented_disabled_drag_and_search_focuses_tap_without_enabling() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.update_input_config(|cfg| {
            cfg.touchpad.tap = false;
            cfg.touchpad.tap_and_drag = true;
        });
        true
    });
    let _ = step_expect_frame(
        &mut rt,
        "input touchpad tap off with indented disabled drag",
    );

    let tap_title = find_el_rect(&rt, "settings-row-title-input-touchpad-tap");
    let drag_title = find_el_rect(&rt, "settings-row-title-input-touchpad-tap-and-drag");
    assert!(
        drag_title[0] > tap_title[0] + 10.0,
        "expected Tap-and-Drag indented under Tap-to-Click: tap={tap_title:?}, drag={drag_title:?}"
    );
    assert!(has_exact_text(
        &rt,
        "Turn on Tap-to-Click to drag with a double-tap and hold."
    ));
    let drag_switch = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|e| {
            e.key.as_deref() == Some("settings-switch-input-touchpad-tap-and-drag") && !e.exiting
        })
        .expect("missing Tap-and-Drag switch");
    assert!(drag_switch.disabled);
    assert!(!drag_switch.focusable);

    let (dx, dy) = rt
        .runtime()
        .find("settings-switch-input-touchpad-tap-and-drag")
        .expect("drag switch coords");
    dispatch_pointer_button(&mut rt, dx, dy, PointerButton::Primary, true);
    dispatch_pointer_button(&mut rt, dx, dy, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "clicking disabled drag switch is noop");
    assert!(!host.load_input_config().config.touchpad.tap);
    assert!(host.load_input_config().config.touchpad.tap_and_drag);

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Appearance);
        s.search_query.replace_text("drag");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "search drag from Appearance");
    click_control(
        &mut rt,
        "settings-search-result-input-touchpad-tap-and-drag",
        "open drag match",
    );
    let _ = step_expect_frame(&mut rt, "drag match focuses Tap-to-Click");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Input);
    assert_eq!(
        live_focused_key(&rt).as_deref(),
        Some("settings-switch-input-touchpad-tap")
    );
    assert!(!host.load_input_config().config.touchpad.tap);
}

#[test]
fn input_page_respects_square_and_rounded_corner_radii() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Input, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.input_config.active_input_method = Some("mozc".to_owned());
        s.patch_theme(ThemeOverride {
            roundness: Some(1.0),
            ..ThemeOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "input rounded mode");
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(&mut rt, "input rounded settled");
    let keys = [
        "input-current-card",
        "settings-choice-input-xkb-add-layout-toggle",
        "settings-switch-input-touchpad-tap",
        "input-touchpad-click-method-0",
    ];
    for key in keys {
        assert!(
            find_el_radius(&rt, key) > 0.0,
            "expected rounded radius > 0.0 for `{key}`"
        );
    }

    let _ = rt.update_state(|s, _| {
        s.patch_theme(ThemeOverride {
            roundness: Some(0.0),
            ..ThemeOverride::default()
        });
        true
    });
    let _ = step_expect_frame(&mut rt, "input square mode");
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(&mut rt, "input square settled");
    for key in keys {
        assert_eq!(
            find_el_radius(&rt, key),
            0.0,
            "expected square radius == 0.0 for `{key}`"
        );
    }
}
