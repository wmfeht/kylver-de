// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::MicPeakSnapshot;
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

    let clipping_fill_w = active_meter_width(&mut rt, "clipping", -3.0, 0.95);
    let nominal_fill_w = active_meter_width(&mut rt, "nominal", -30.0, 0.50);
    assert!(
        clipping_fill_w > nominal_fill_w && nominal_fill_w > 0.0,
        "expected clipping fill width ({clipping_fill_w}) > nominal fill width ({nominal_fill_w}) > 0.0"
    );
    check_idle_meter(&mut rt);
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

fn active_meter_width(rt: &mut Panel, level: &str, dbfs: f64, normalized: f64) -> f32 {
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
        width > 100.0,
        "expected {level} audio-mic-meter track width > 100.0, got {width}"
    );
    find_layout_width(rt, "audio-mic-meter-fill")
        .unwrap_or_else(|| panic!("{level} audio-mic-meter-fill bar must be laid out"))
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
        idle_track_w > 100.0,
        "expected idle audio-mic-meter track width > 100.0, got {idle_track_w}"
    );
    assert!(
        find_layout_width(rt, "audio-mic-meter-fill").is_none()
            && rt.runtime().find("audio-mic-meter-fill").is_none(),
        "idle MicPeakSnapshot must omit live audio-mic-meter-fill"
    );
}
