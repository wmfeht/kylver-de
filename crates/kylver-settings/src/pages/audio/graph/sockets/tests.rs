// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_services::{AudioStreamDirection, ObservedRoute};

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::pages::audio::model::build_ordered_app_entries;
use crate::state::SettingsPage;

fn graph_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();
    let state = SettingsState::new(host, SettingsPage::Audio);
    (raw_host, state)
}

#[test]
fn disambiguates_selected_then_topmost_for_output_and_input_devices() {
    let (_host, mut state) = graph_state();
    let entries = build_ordered_app_entries(&state.audio, &state.audio_routing.order);

    let out_none =
        resolve_device_socket_target(&state, &entries, 41, AudioStreamDirection::Playback)
            .expect("output 41 topmost");
    assert_eq!(out_none.1.id, 61);

    let in_none = resolve_device_socket_target(&state, &entries, 51, AudioStreamDirection::Record)
        .expect("input 51 topmost");
    assert_eq!(in_none.1.id, 72);

    assert!(
        resolve_device_socket_target(&state, &entries, 52, AudioStreamDirection::Record).is_none()
    );

    state.audio_routing.selected_entry_id = Some("stream-62".to_owned());
    let out_selected =
        resolve_device_socket_target(&state, &entries, 41, AudioStreamDirection::Playback)
            .expect("spotify selected on 41");
    assert_eq!(out_selected.1.id, 62);
    let in_fallback =
        resolve_device_socket_target(&state, &entries, 51, AudioStreamDirection::Record)
            .expect("spotify has no input on 51");
    assert_eq!(in_fallback.1.id, 72);

    state.audio_routing.selected_entry_id = Some("stream-71".to_owned());
    let in_selected =
        resolve_device_socket_target(&state, &entries, 51, AudioStreamDirection::Record)
            .expect("obs selected on 51");
    assert_eq!(in_selected.1.id, 71);
    let out_fallback =
        resolve_device_socket_target(&state, &entries, 41, AudioStreamDirection::Playback)
            .expect("obs has no output on 41");
    assert_eq!(out_fallback.1.id, 61);

    state.audio_routing.selected_entry_id = Some("stream-63".to_owned());
    let out_other_dev =
        resolve_device_socket_target(&state, &entries, 41, AudioStreamDirection::Playback)
            .expect("firefox on 42 falls back on 41");
    assert_eq!(out_other_dev.1.id, 61);

    state.audio_routing.selected_entry_id = Some("missing-entry".to_owned());
    let out_stale =
        resolve_device_socket_target(&state, &entries, 41, AudioStreamDirection::Playback)
            .expect("stale selection falls back on 41");
    assert_eq!(out_stale.1.id, 61);
}

#[test]
fn disambiguation_respects_stable_graph_order_before_selection_update() {
    let (_host, mut state) = graph_state();
    let mut keys = crate::pages::audio::app_order_keys(&state.audio);
    let spotify_idx = keys
        .iter()
        .position(|k| k.primary_stream_id == 62)
        .expect("spotify key");
    let spotify_key = keys.remove(spotify_idx);
    keys.insert(0, spotify_key);
    state.audio_routing.order = crate::state::AudioStableOrder::default();
    state.audio_routing.order.reconcile_apps(&keys);

    let meta = resolve_device_drag_meta(&state, 41, AudioStreamDirection::Playback)
        .expect("output 41 drag meta");
    assert_eq!(meta.stream_id, 62);
    assert_eq!(meta.entry_id, "stream-62");
    assert_eq!(meta.socket_key, "audio-device-socket-41");
    assert_eq!(state.audio_routing.selected_entry_id, None);
}

#[test]
fn dual_stream_selected_record_switches_direction_when_grabbing_output_socket() {
    let (_host, mut state) = graph_state();
    state.audio_routing.selected_entry_id = Some("call-72-61".to_owned());
    state.audio_routing.selected_direction = Some(AudioStreamDirection::Record);

    let meta = resolve_device_drag_meta(&state, 41, AudioStreamDirection::Playback)
        .expect("discord playback meta");
    assert_eq!(meta.stream_id, 61);
    begin_socket_drag(&mut state, [100.0, 100.0], &meta);

    assert_eq!(
        state.audio_routing.selected_direction,
        Some(AudioStreamDirection::Playback)
    );
    let drag = state.audio_routing.drag.as_ref().expect("active drag");
    assert_eq!(drag.stream.node_id, 61);
    assert_eq!(drag.direction, AudioStreamDirection::Playback);
    assert_eq!(drag.current_device_id, Some(41));
    assert_eq!(drag.source_socket_key, "audio-device-socket-41");
}

#[test]
fn device_drag_restrictions_block_unavailable_readonly_and_pending_streams() {
    let (host, mut state) = graph_state();
    let entries = build_ordered_app_entries(&state.audio, &state.audio_routing.order);
    assert_eq!(
        count_connected_device_entries(&state, &entries, 41, AudioStreamDirection::Playback),
        2
    );
    let meta_61 = resolve_device_drag_meta(&state, 41, AudioStreamDirection::Playback)
        .expect("discord output meta");
    assert!(can_start_wire_drag(&state, 61));

    state.audio.routing.capabilities.stream_routing = false;
    assert!(!can_start_wire_drag(&state, 61));
    begin_socket_drag(&mut state, [10.0, 10.0], &meta_61);
    assert!(state.audio_routing.drag.is_none());
    assert_eq!(
        state.audio_routing.selected_entry_id.as_deref(),
        Some("call-72-61")
    );

    state.audio.routing.capabilities.stream_routing = true;
    host.set_audio_defer_move_confirmation(true);
    state.audio_move_stream(AudioMoveIntent {
        stream_id: 61,
        direction: AudioStreamDirection::Playback,
        target_device_id: 42,
    });
    assert!(!can_start_wire_drag(&state, 61));
    assert!(can_start_wire_drag(&state, 62));

    let mut ro_state = graph_state().1;
    for route in [
        ObservedRoute::External {
            target_node_id: 99,
            target_name: "Loopback".to_owned(),
        },
        ObservedRoute::Multiple {
            device_ids: vec![41, 42],
        },
        ObservedRoute::Unknown,
    ] {
        ro_state
            .audio
            .routing
            .stream_meta
            .get_mut(&63)
            .expect("stream 63")
            .observed_route = route;
        assert!(!can_start_wire_drag(&ro_state, 63));
        assert!(resolve_device_drag_meta(&ro_state, 42, AudioStreamDirection::Playback).is_none());
    }

    assert_eq!(
        device_socket_a11y_label("HD 600", AudioStreamDirection::Playback, "Discord", 2),
        "HD 600 output socket, 2 connected, Discord"
    );
    assert_eq!(
        device_socket_a11y_label(
            "Built-in mic",
            AudioStreamDirection::Record,
            "OBS Studio",
            1
        ),
        "Built-in mic input socket, connected to OBS Studio"
    );
}
