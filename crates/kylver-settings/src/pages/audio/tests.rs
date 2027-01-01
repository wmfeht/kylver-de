// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Instant;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    AudioMoveErrorCode, AudioStreamDirection, MicPeakSnapshot, ObservedRoute, SystemBellMode,
};
use kylver_shell_core::CpuPanelRuntime;
use rune::FontSmoothing;

use super::model::{build_app_entries, mic_peak_source_id, remember_status_for_entry};
use super::search::TEST_SOUND_META;
use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{AudioGraphGeometry, AudioMoveIntent, AudioViewMode, SettingsPage};
use crate::{APP_ID, view};

#[test]
fn graph_fixture_groups_discord_call_and_preserves_both_stream_ids() {
    let snap = InMemorySettingsHost::routing_graph_fixture();
    let entries = build_app_entries(&snap);
    assert_eq!(entries.len(), 4);
    let discord = entries
        .iter()
        .find(|e| e.app_name == "Discord")
        .expect("Discord entry");
    assert_eq!(discord.record_stream.expect("rec").id, 72);
    assert_eq!(discord.playback_stream.expect("play").id, 61);

    let list_snap = InMemorySettingsHost::routing_list_fixture();
    let list_entries = build_app_entries(&list_snap);
    // 8 rows: Discord Voice call (paired), Discord Screen share, OBS Mic/Aux, OBS Monitor,
    // Spotify Music, Firefox Video playback, Firefox Meet · Studio (paired), Firefox Radio.
    assert_eq!(list_entries.len(), 8);
}

#[test]
fn pairing_ignores_stream_id_order_and_single_side_mute() {
    use super::model::build_ordered_app_entries;
    use kylver_services::{AudioStream, AudioStreamRouting};

    let mut snap = InMemorySettingsHost::routing_graph_fixture();
    snap.streams.sort_by_key(|s| s.id);
    snap.routing.stream_meta.clear();
    snap.routing.stream_meta.insert(
        61,
        AudioStreamRouting {
            app_id: Some("com.discordapp.Discord".to_owned()),
            stream_discriminator: Some("discord-playback".to_owned()),
            ..AudioStreamRouting::default()
        },
    );
    snap.routing.stream_meta.insert(
        72,
        AudioStreamRouting {
            app_id: Some("com.discordapp.Discord".to_owned()),
            stream_discriminator: Some("discord-capture".to_owned()),
            ..AudioStreamRouting::default()
        },
    );

    let entries = build_app_entries(&snap);
    assert_eq!(entries.len(), 4);
    let discord = entries
        .iter()
        .find(|e| e.app_name == "Discord")
        .expect("single paired Discord entry");
    assert_eq!(discord.record_stream.expect("rec").id, 72);
    assert_eq!(discord.playback_stream.expect("play").id, 61);

    let order_before = app_order_keys(&snap);
    if let Some(play) = snap.streams.iter_mut().find(|s| s.id == 61) {
        play.muted = true;
    }
    let after_entries = build_app_entries(&snap);
    assert_eq!(after_entries.len(), 4);
    let order_after = app_order_keys(&snap);
    assert_eq!(
        order_before
            .iter()
            .map(|k| (&k.app_key, &k.purpose_key))
            .collect::<Vec<_>>(),
        order_after
            .iter()
            .map(|k| (&k.app_key, &k.purpose_key))
            .collect::<Vec<_>>()
    );

    snap.streams.push(AudioStream {
        id: 10,
        name: "audacity".to_owned(),
        description: "Recording".to_owned(),
        app_name: Some("Audacity".to_owned()),
        app_id: None,
        media_role: None,
        sec_pid: None,
        direction: AudioStreamDirection::Record,
        volume: 1.0,
        volume_pct: 100,
        muted: false,
        state: "running".to_owned(),
    });
    let mut stable = crate::state::AudioStableOrder::default();
    stable.reconcile_apps(&order_before);
    let ordered_names: Vec<String> = build_ordered_app_entries(&snap, &stable)
        .into_iter()
        .map(|e| e.app_name)
        .collect();
    assert_eq!(
        ordered_names,
        vec!["Discord", "Firefox", "OBS Studio", "Spotify", "Audacity"]
    );
}

#[test]
fn leaving_and_reopening_audio_page_resets_stable_order() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    let initial_sinks: Vec<u32> = state.audio.sinks.iter().map(|d| d.id).collect();
    assert_eq!(initial_sinks, vec![41, 42]);

    raw_host.mutate_audio_snapshot(|a| {
        let mut usb = a.sinks[1].clone();
        usb.id = 30;
        usb.name = "alsa_output.usb".to_owned();
        usb.description = "USB DAC".to_owned();
        a.sinks.push(usb);
        a.routing.device_meta.insert(
            30,
            kylver_services::AudioDeviceIdentity {
                object_serial: Some(300),
                device_key: "alsa_output.usb".to_owned(),
                port_key: Some("USB".to_owned()),
                can_test_sound: true,
            },
        );
        a.sinks.reverse();
    });
    state.refresh_audio();
    assert_eq!(
        state.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>(),
        vec![41, 42, 30]
    );

    state.navigate_to(SettingsPage::Appearance);
    state.navigate_to(SettingsPage::Audio);
    assert_eq!(
        state.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>(),
        vec![30, 41, 42]
    );
}

#[test]
fn snap_geometry_prefers_direct_hit_then_nearest_within_12px_and_rejects_ties() {
    let mut geo = AudioGraphGeometry::default();
    geo.record_device_card(41, [100.0, 100.0, 200.0, 100.0]);
    geo.record_device_card(42, [100.0, 220.0, 200.0, 100.0]);

    // Inside card 42 -> direct hit wins even if near margin.
    assert_eq!(
        geo.resolve_snap_target([150.0, 225.0], &[41, 42], Some(41)),
        Some(42)
    );
    // Within 12 px margin above card 42 (y=210 -> 10 px away from 42, 10 px away from 41).
    // With 41 excluded, 42 wins.
    assert_eq!(
        geo.resolve_snap_target([150.0, 210.0], &[41, 42], Some(41)),
        Some(42)
    );
    // Exact tie between 41 and 42 (y=210, 10 px from each) -> None.
    assert_eq!(
        geo.resolve_snap_target([150.0, 210.0], &[41, 42], None),
        None
    );
    // Outside 12 px margin -> None.
    assert_eq!(
        geo.resolve_snap_target([80.0, 250.0], &[41, 42], Some(41)),
        None
    );
}

#[test]
fn delayed_confirmation_keeps_pending_and_reconciles_on_observation() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    raw_host.set_audio_defer_move_confirmation(true);
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    // Move Discord playback (61) from HD 600 (41) to Desk speakers (42).
    state.audio_move_stream(AudioMoveIntent {
        stream_id: 61,
        direction: AudioStreamDirection::Playback,
        target_device_id: 42,
    });
    assert!(state.audio_routing.has_pending_move(61));
    // Route still shows HD 600 until observed!
    assert_eq!(state.audio.stream_route(61).direct_device_id(), Some(41));
    assert_eq!(
        state
            .audio
            .connected_apps_for_device(41, AudioStreamDirection::Playback)
            .len(),
        2
    );
    // Duplicate move while pending is blocked.
    state.audio_move_stream(AudioMoveIntent {
        stream_id: 61,
        direction: AudioStreamDirection::Playback,
        target_device_id: 42,
    });
    assert_eq!(raw_host.audio_move_requests().len(), 1);

    // Intermediate unlinked observation keeps move pending as UnlinkedHistorical.
    raw_host.mutate_audio_snapshot(|a| {
        a.routing
            .stream_meta
            .get_mut(&61)
            .expect("61")
            .observed_route = ObservedRoute::Unlinked;
    });
    state.refresh_audio();
    assert!(state.audio_routing.has_pending_move(61));

    // Observed direct link to Desk speakers confirms once and offers Undo.
    raw_host.mutate_audio_snapshot(|a| {
        a.routing
            .stream_meta
            .get_mut(&61)
            .expect("61")
            .observed_route = ObservedRoute::Direct {
            device_id: 42,
            device_serial: Some(420),
        };
    });
    state.refresh_audio();
    assert!(!state.audio_routing.has_pending_move(61));
    assert!(state.audio_routing.undo_entry.is_some());
    assert!(state.audio_routing.active_pulse(Instant::now()).is_some());
    // Defaults stayed completely untouched.
    assert_eq!(state.audio.default_sink_id, Some(41));
    assert_eq!(state.audio.default_source_id, Some(51));
}

#[test]
fn move_failure_and_remember_error_stay_distinct_from_live_routes() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    raw_host.set_audio_fail_next_move(Some((
        AudioMoveErrorCode::CommandFailed,
        "WirePlumber refused move".to_owned(),
    )));
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    state.audio_move_stream(AudioMoveIntent {
        stream_id: 61,
        direction: AudioStreamDirection::Playback,
        target_device_id: 42,
    });
    assert!(!state.audio_routing.has_pending_move(61));
    assert!(
        state
            .audio_routing
            .feedback
            .as_ref()
            .is_some_and(|f| f.is_error)
    );
    assert!(state.audio_routing.undo_entry.is_none());

    // Now succeed the live move, then fail saving Remember route.
    state.audio_move_stream(AudioMoveIntent {
        stream_id: 61,
        direction: AudioStreamDirection::Playback,
        target_device_id: 42,
    });
    assert_eq!(state.audio.stream_route(61).direct_device_id(), Some(42));
    assert!(state.audio_routing.undo_entry.is_some());

    raw_host.set_audio_fail_next_remember(Some("Disk full".to_owned()));
    let entries = build_app_entries(&state.audio);
    let discord = entries
        .iter()
        .find(|e| e.app_name == "Discord")
        .expect("discord");
    let status = remember_status_for_entry(&state.audio, discord);
    assert!(status.available && !status.enabled);
    // WirePlumber is active, so must NOT promise "This session only".
    assert!(status.scope_label.contains("Kylver won't save this route"));
    state.audio_set_remember_routes(status.toggle_request.expect("toggle req"));
    assert!(state.audio_routing.pref_error.is_some());
    // Live route remains Desk speakers despite pref write failure!
    assert_eq!(state.audio.stream_route(61).direct_device_id(), Some(42));

    // Retry saving succeeds.
    state.audio_retry_remember_routes();
    assert!(state.audio_routing.pref_error.is_none());
    assert_eq!(state.audio.routing.saved_routes.len(), 2);
}

#[test]
fn mic_peak_attributes_only_to_recording_source() {
    let snap = InMemorySettingsHost::routing_graph_fixture();
    // OBS stream 71 is linked to Scarlett 2i2 (51).
    assert_eq!(mic_peak_source_id(&snap), Some(51));
}

#[test]
fn audio_mutations_and_sound_preferences_persist_via_in_memory_host() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host.clone(), SettingsPage::Audio);

    state.audio_set_default_sink(43);
    assert_eq!(state.audio.default_sink_id, Some(43));
    state.audio_set_default_source(53);
    assert_eq!(state.audio.default_source_id, Some(53));

    state.audio_set_volume(43, 1.25);
    state.audio_set_muted(43, true);
    let sink = state
        .audio
        .sinks
        .iter()
        .find(|s| s.id == 43)
        .expect("sink 43");
    assert_eq!(sink.volume_pct, 125);
    assert!(sink.muted);

    state.audio_set_stream_volume(61, 0.40);
    state.audio_set_stream_muted(61, true);
    assert!(
        host.load_audio()
            .streams
            .iter()
            .find(|s| s.id == 61)
            .expect("61")
            .muted
    );

    state.audio_test_sound();
    assert_eq!(raw_host.audio_test_sounds(), 1);
    state.audio_test_sound_device(43);
    assert_eq!(raw_host.audio_test_sound_targets(), vec![None, Some(43)]);

    state.update_shell_config(|cfg| cfg.audio.system_bell_mode = SystemBellMode::Visual);
    assert_eq!(
        host.shell_config().audio.system_bell_mode,
        SystemBellMode::Visual
    );
}

#[test]
fn search_matches_keywords_dynamic_entities_and_test_sound_availability() {
    let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    for needle in [
        "audio",
        "volume",
        "speaker",
        "microphone",
        "meter",
        "mixer",
        "stream",
        "pipewire",
        "bell",
        "chime",
        "sony",
        "spotify",
        "obs",
        "routing",
    ] {
        assert!(
            matches_search(&state, needle),
            "expected match for `{needle}`"
        );
    }
    assert!(!matches_search(&state, "zzzz-no-such-audio-setting"));

    let with_sink = search_hits(&state, &SearchQuery::parse("test sound"))
        .into_iter()
        .find(|r| r.id == TEST_SOUND_META.id)
        .expect("test sound hit");
    assert_eq!(with_sink.focus_key, "audio-test-sound-btn");

    state.audio.sinks.clear();
    let no_sink = search_hits(&state, &SearchQuery::parse("test sound"))
        .into_iter()
        .find(|r| r.id == TEST_SOUND_META.id)
        .expect("no sink hit");
    assert!(no_sink.focus_key.is_empty());
    assert!(no_sink.unavailable.is_some());
}

#[test]
fn headless_cpu_panel_runtime_renders_graph_list_devices_empty_and_unavailable() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host;
    let state = SettingsState::new(host, SettingsPage::Audio);

    let mut rt = CpuPanelRuntime::new(APP_ID, state, view, (1280.0, 824.0), 1.0)
        .expect("create CpuPanelRuntime for Audio page");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

    // Graph view
    let graph_meta = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("graph frame")
        .expect("graph meta");
    assert!(graph_meta.instance_count > 20);
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("audio-routing-graph"))
    );

    // List view
    rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::List);
        true
    });
    let list_meta = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("list frame")
        .expect("meta");
    assert!(list_meta.instance_count > 20);

    // Devices view
    rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Devices);
        true
    });
    let dev_meta = rt
        .step_frame(0.032, PanelGlassSpec::default())
        .expect("devices frame")
        .expect("meta");
    assert!(dev_meta.instance_count > 20);

    // Empty streams in Graph view
    rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Graph);
        s.audio.streams.clear();
        s.audio.mic_peak = MicPeakSnapshot::default();
        true
    });
    let empty_meta = rt
        .step_frame(0.048, PanelGlassSpec::default())
        .expect("empty frame")
        .expect("meta");
    assert!(empty_meta.instance_count > 20);

    // Service unavailable
    rt.update_state(|s, _| {
        s.audio.available = false;
        true
    });
    let unavail_meta = rt
        .step_frame(0.064, PanelGlassSpec::default())
        .expect("unavail frame")
        .expect("meta");
    assert!(unavail_meta.instance_count > 20);
}

fn sink_volume_pct(state: &SettingsState, id: u32) -> u16 {
    state
        .audio
        .sinks
        .iter()
        .find(|d| d.id == id)
        .expect("sink")
        .volume_pct
}

fn stream_volume_pct(state: &SettingsState, id: u32) -> u16 {
    state
        .audio
        .streams
        .iter()
        .find(|s| s.id == id)
        .expect("stream")
        .volume_pct
}

fn set_audio_fixture_volumes(raw_host: &InMemorySettingsHost, dev_vol: f64, stream_vol: f64) {
    raw_host.mutate_audio_snapshot(|a| {
        let dev = a.sinks.iter_mut().find(|d| d.id == 41).expect("41");
        dev.volume = dev_vol;
        dev.volume_pct = kylver_services::pipewire::volume_to_percent(dev_vol);
        let st = a.streams.iter_mut().find(|s| s.id == 61).expect("61");
        st.volume = stream_vol;
        st.volume_pct = kylver_services::pipewire::volume_to_percent(stream_vol);
    });
}

#[test]
fn optimistic_audio_volume_holds_suppress_stale_poll_and_release_on_external() {
    use crate::host::AudioTarget;

    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    let orig_dev = state
        .audio
        .sinks
        .iter()
        .find(|d| d.id == 41)
        .expect("sink 41")
        .volume;
    let orig_stream = state
        .audio
        .streams
        .iter()
        .find(|s| s.id == 61)
        .expect("stream 61")
        .volume;

    state.audio_set_volume(41, 0.35);
    state.audio_set_stream_volume(61, 0.42);
    assert_eq!(
        (sink_volume_pct(&state, 41), stream_volume_pct(&state, 61)),
        (35, 42)
    );

    set_audio_fixture_volumes(&raw_host, orig_dev, orig_stream);
    assert!(!state.refresh_active_hardware_page());
    assert_eq!(
        (sink_volume_pct(&state, 41), stream_volume_pct(&state, 61)),
        (35, 42)
    );

    set_audio_fixture_volumes(&raw_host, orig_dev, 0.77);
    assert!(state.refresh_active_hardware_page());
    assert_eq!(stream_volume_pct(&state, 61), 77);
    assert!(
        !state
            .hardware_ops
            .slider_sync
            .audio_volume_holds
            .contains_key(&AudioTarget::Stream(61))
    );
}

#[test]
fn audio_volume_holds_reconcile_on_async_and_immediate_errors() {
    use crate::host::AudioTarget;

    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    let orig_dev = state
        .audio
        .sinks
        .iter()
        .find(|d| d.id == 41)
        .expect("sink 41")
        .volume;
    let orig_pct = kylver_services::pipewire::volume_to_percent(orig_dev);
    state.audio_set_volume(41, 0.35);

    set_audio_fixture_volumes(&raw_host, orig_dev, 0.50);
    raw_host.push_async_audio_volume_error(AudioTarget::Device(41), "pipewire busy".to_owned());
    assert!(state.refresh_active_hardware_page());
    assert_eq!(state.save_error.as_deref(), Some("pipewire busy"));
    assert_eq!(sink_volume_pct(&state, 41), orig_pct);
    assert!(state.hardware_ops.slider_sync.audio_volume_holds.is_empty());

    state.save_error = None;
    state.audio_set_volume(41, 0.60);
    raw_host.set_audio_volume_held(AudioTarget::Device(41), true);
    raw_host.push_async_audio_volume_error(AudioTarget::Device(41), "old failure".to_owned());
    assert!(state.refresh_active_hardware_page());
    assert_eq!(state.save_error.as_deref(), Some("old failure"));
    assert_eq!(sink_volume_pct(&state, 41), 60);

    raw_host.set_audio_volume_held(AudioTarget::Device(41), false);
    raw_host.set_audio_volume_error(Some("write failed".to_owned()));
    state.audio_set_volume(41, 0.15);
    assert_eq!(sink_volume_pct(&state, 41), 60);
    assert_eq!(state.save_error.as_deref(), Some("write failed"));
}

#[test]
fn failed_audio_writes_clear_slider_field_hold_and_intermediate_echoes_stay_suppressed() {
    use crate::controls::{Range, SliderFieldState};
    use crate::host::AudioTarget;
    use kylver_services::pipewire::volume_to_percent;
    use std::time::Instant;

    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    let orig_dev = state
        .audio
        .sinks
        .iter()
        .find(|d| d.id == 41)
        .expect("sink 41")
        .volume;
    let key = "audio-output-volume-41".to_owned();
    let range = Range::new(0.0, 150.0, 1.0);
    let mut sf = SliderFieldState::new(f64::from(volume_to_percent(orig_dev)), range, "%");
    sf.drag
        .on_discrete_change(45.0, f64::from(volume_to_percent(orig_dev)), Instant::now());
    state.slider_fields.insert(key.clone(), sf);

    // Intermediate write 45 -> 80; delayed echo of 45 must NOT release hold on 80.
    state.audio_set_volume(41, 0.45);
    state.audio_set_volume(41, 0.80);
    set_audio_fixture_volumes(&raw_host, 0.45, 0.50);
    let _ = state.refresh_active_hardware_page();
    assert_eq!(sink_volume_pct(&state, 41), 80);

    // Settled async error clears both audio_volume_holds and slider_fields hold.
    raw_host.push_async_audio_volume_error(AudioTarget::Device(41), "pipewire failed".to_owned());
    let _ = state.refresh_active_hardware_page();
    assert!(
        !state
            .slider_fields
            .get(&key)
            .expect("slider field")
            .drag
            .has_active_hold(Instant::now())
    );

    // Immediate host write error also clears slider_fields hold.
    state
        .slider_fields
        .get_mut(&key)
        .expect("slider field")
        .drag
        .on_discrete_change(15.0, 45.0, Instant::now());
    raw_host.set_audio_volume_error(Some("rejected".to_owned()));
    state.audio_set_volume(41, 0.15);
    assert!(
        !state
            .slider_fields
            .get(&key)
            .expect("slider field")
            .drag
            .has_active_hold(Instant::now())
    );
}

#[test]
fn audio_volume_sliders_render_and_drag_locally_across_graph_devices_and_list_views() {
    let cases = [
        (AudioViewMode::Graph, "audio-output-volume-41-slider"),
        (AudioViewMode::Graph, "audio-stream-61-volume-slider"),
        (AudioViewMode::Devices, "audio-output-volume-41-slider"),
        (AudioViewMode::List, "audio-stream-61-volume-slider"),
    ];

    for (mode, slider_key) in cases {
        let raw_host = Arc::new(InMemorySettingsHost::new());
        raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
        let host: Arc<dyn KylverSettingsHost> = raw_host;
        let mut state = SettingsState::new(host, SettingsPage::Audio);
        state.audio_select_view(mode);
        let mut rt = rune::Runtime::new(
            state,
            |s: &SettingsState, cx: &mut rune::Cx<SettingsState>| view(s, cx),
            (1280.0, 1400.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let (rect, slider_label) = rt
            .elements()
            .iter()
            .find(|el| el.key.as_deref() == Some(slider_key))
            .map(|el| (el.rect, el.label.clone().expect("slider label")))
            .unwrap_or_else(|| panic!("missing slider {slider_key} in {mode:?}"));
        let y = rect[1] + rect[3] / 2.0;
        let x_start = rect[0] + rect[2] * 0.50;
        let x_end = rect[0] + rect[2] * 0.90;

        rt.pointer_move(x_start, y);
        rt.pointer_down(x_start, y);
        rt.frame(0.0);
        rt.pointer_move(rect[0] + rect[2] * 0.65, y);
        rt.pointer_move(rect[0] + rect[2] * 0.78, y);
        rt.pointer_move(x_end, y);
        rt.frame(0.0);

        let field_key = slider_key.trim_end_matches("-slider");
        let live_val = rt
            .state
            .slider_fields
            .get(field_key)
            .unwrap_or_else(|| panic!("missing slider_fields[{field_key}]"))
            .slider
            .value();
        assert!(
            live_val > 110.0,
            "expected dragged value > 110% for {slider_key} in {mode:?} (rect={rect:?}), got {live_val}"
        );

        let readout = rt
            .accessibility_tree()
            .nodes
            .into_iter()
            .map(|(_, node)| node)
            .find(|node| node.label() == Some(slider_label.as_str()))
            .and_then(|node| node.value().map(str::to_owned))
            .expect("slider a11y value");
        assert_eq!(
            readout,
            format!("{live_val:.0}%"),
            "rendered readout must reflect local drag immediately for {slider_key} in {mode:?}"
        );

        rt.pointer_up(x_end, y);
        rt.frame(0.0);
        assert!(
            !rt.state.has_pending_slider_commits(),
            "release must flush final commit for {slider_key} in {mode:?}"
        );
    }
}

#[test]
fn volume_only_poll_updates_in_place_without_reordering_or_reconciling_routing() {
    use crate::state::ActiveAudioWireDrag;

    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);

    let initial_sinks: Vec<u32> = state.audio.sinks.iter().map(|d| d.id).collect();
    let initial_sources: Vec<u32> = state.audio.sources.iter().map(|d| d.id).collect();
    let initial_streams: Vec<u32> = state.audio.streams.iter().map(|s| s.id).collect();

    // Seed an active drag pointing at a disconnected device socket so reconcile_active_drag
    // would clear it and emit feedback if volume-only polling erroneously called reconcile_audio_routing.
    state.audio_routing.drag = Some(ActiveAudioWireDrag {
        stream: state.audio.stream_handle(61).expect("stream 61"),
        direction: AudioStreamDirection::Playback,
        entry_id: "call-72-61".to_owned(),
        app_label: "Discord".to_owned(),
        source_socket_key: "audio-device-socket-999".to_owned(),
        current_device_id: Some(41),
        start_window: [0.0, 0.0],
        pointer_window: [10.0, 10.0],
        dragging: true,
        snapped_device_id: None,
    });
    // Also reverse state.audio.sinks relative to order to prove reconcile_device_slots is skipped.
    state.audio.sinks.reverse();
    let reversed_sinks: Vec<u32> = state.audio.sinks.iter().map(|d| d.id).collect();
    assert_ne!(reversed_sinks, initial_sinks);
    raw_host.mutate_audio_snapshot(|a| {
        a.sinks.reverse();
        for d in &mut a.sinks {
            d.volume = 0.63;
            d.volume_pct = 63;
        }
        for s in &mut a.sources {
            s.muted = true;
        }
        for st in &mut a.streams {
            st.volume = 0.28;
            st.volume_pct = 28;
        }
    });

    assert!(state.poll_audio());
    assert_eq!(
        state.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>(),
        reversed_sinks
    );
    assert_eq!(
        state.audio.sources.iter().map(|d| d.id).collect::<Vec<_>>(),
        initial_sources
    );
    assert_eq!(
        state.audio.streams.iter().map(|s| s.id).collect::<Vec<_>>(),
        initial_streams
    );
    assert!(state.audio.sinks.iter().all(|d| d.volume_pct == 63));
    assert!(state.audio.sources.iter().all(|s| s.muted));
    assert!(state.audio.streams.iter().all(|st| st.volume_pct == 28));
    assert!(
        state.audio_routing.drag.is_some(),
        "volume-only poll must skip reconcile_audio_routing"
    );
    assert!(state.audio_routing.feedback.is_none());
    assert!(!state.poll_audio());

    // Host order staying flipped relative to seeded UI order must remain a no-op poll.
    state.audio.sinks.reverse();
    assert!(!state.poll_audio());
    assert_eq!(
        state.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>(),
        initial_sinks
    );
}

#[test]
fn navigating_to_audio_refreshes_host_so_lower_id_device_seeds_sorted() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let mut state = SettingsState::new(host, SettingsPage::Audio);
    state.navigate_to(SettingsPage::Appearance);

    raw_host.mutate_audio_snapshot(|a| {
        let mut usb = a.sinks[0].clone();
        usb.id = 25;
        usb.name = "alsa_output.usb_dac".to_owned();
        usb.description = "USB DAC".to_owned();
        a.sinks.push(usb);
        a.routing.device_meta.insert(
            25,
            kylver_services::AudioDeviceIdentity {
                object_serial: Some(250),
                device_key: "alsa_output.usb_dac".to_owned(),
                port_key: Some("USB".to_owned()),
                can_test_sound: true,
            },
        );
    });

    state.navigate_to(SettingsPage::Audio);
    assert_eq!(
        state.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>(),
        vec![25, 41, 42]
    );
}
