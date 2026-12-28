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
