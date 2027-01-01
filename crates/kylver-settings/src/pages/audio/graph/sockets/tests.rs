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

#[test]
fn dragged_device_socket_stays_interactive_when_sole_stream_unlinks_and_cancels_to_app_socket() {
    let (raw_host, mut state) = graph_state();
    state.audio_select_view(crate::state::AudioViewMode::Graph);
    let mut rt = rune::Runtime::new(
        state,
        |s: &SettingsState, cx: &mut rune::Cx<SettingsState>| crate::view(s, cx),
        (1280.0, 900.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let meta_63 = resolve_device_drag_meta(&rt.state, 42, AudioStreamDirection::Playback)
        .expect("firefox on 42");
    begin_socket_drag(&mut rt.state, [800.0, 200.0], &meta_63);
    rt.state.audio_routing.drag.as_mut().expect("drag").dragging = true;
    raw_host.mutate_audio_snapshot(|a| {
        a.routing
            .stream_meta
            .get_mut(&63)
            .expect("63")
            .observed_route = ObservedRoute::Unlinked;
    });
    rt.state.refresh_audio();
    rt.frame(0.016);

    let dev_socket = rt
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("audio-device-socket-42"))
        .expect("device socket 42");
    assert_eq!(dev_socket.role, "button");
    assert!(dev_socket.focusable);
    assert!(
        dev_socket
            .label
            .as_deref()
            .is_some_and(|l| l.contains("Firefox")),
        "expected active drag app label while target unlinked, got {:?}",
        dev_socket.label
    );

    let cancelled_up = Drag {
        phase: Phase::Up,
        x: 0.0,
        y: 0.0,
        w: 24.0,
        h: 24.0,
        start_x: 0.0,
        start_y: 0.0,
        dx: 0.0,
        dy: 0.0,
        data: 0.0,
        data_xy: [0.0; 2],
        data_rect: [0.0; 4],
        clicks: 1,
        cancelled: true,
        escaped: true,
        rtl: false,
        touch: false,
        window: [800.0, 200.0],
        screen: None,
        edge: None,
        press_mods: rune::Mods::default(),
        velocity: [0.0; 2],
        time: 0.016,
        frame_id: 2,
        telemetry: rune::el::PointerTelemetry::mouse(),
    };
    rt.update(|s, tx| {
        drive_socket_drag(s, &cancelled_up, tx, |state| {
            resolve_device_drag_meta(state, 42, AudioStreamDirection::Playback)
        });
    });
    rt.frame(0.016);
    assert!(rt.state.audio_routing.drag.is_none());
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.focused && el.key.as_deref() == Some("audio-socket-out-63")),
        "expected focus on audio-socket-out-63, got {:?}",
        rt.elements()
            .iter()
            .filter(|el| el.focused)
            .map(|el| el.key.as_deref())
            .collect::<Vec<_>>()
    );
}

#[test]
fn enter_and_space_on_restricted_device_socket_do_not_set_keyboard_wire_origin() {
    let (raw_host, mut state) = graph_state();
    state.audio_select_view(crate::state::AudioViewMode::Graph);
    raw_host.mutate_audio_snapshot(|a| {
        a.routing.capabilities.stream_routing = false;
    });
    state.refresh_audio();
    let mut rt = rune::Runtime::new(
        state,
        |s: &SettingsState, cx: &mut rune::Cx<SettingsState>| crate::view(s, cx),
        (1280.0, 900.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for key in [Key::Enter, Key::Text(" ".to_owned())] {
        rt.update(|s, tx| {
            let handled = handle_device_socket_key(
                s,
                &KeyEvent::from(key.clone()),
                tx,
                41,
                AudioStreamDirection::Playback,
            );
            assert!(!handled);
        });
        assert!(rt.state.audio_routing.keyboard_wire_origin.is_none());
    }

    // Re-enable routing but leave only one sink so no alternate device exists.
    rt.state.audio.routing.capabilities.stream_routing = true;
    rt.state.audio.sinks.retain(|d| d.id == 41);
    rt.update(|s, tx| {
        let handled = handle_device_socket_key(
            s,
            &KeyEvent::from(Key::Enter),
            tx,
            41,
            AudioStreamDirection::Playback,
        );
        assert!(!handled);
    });
    assert!(rt.state.audio_routing.keyboard_wire_origin.is_none());
}

#[test]
fn source_device_unplug_mid_drag_emits_feedback_and_external_move_updates_current_device() {
    let (raw_host, mut state) = graph_state();
    let meta_61 = resolve_device_drag_meta(&state, 41, AudioStreamDirection::Playback)
        .expect("discord on 41");
    begin_socket_drag(&mut state, [800.0, 100.0], &meta_61);
    if let Some(drag) = state.audio_routing.drag.as_mut() {
        drag.dragging = true;
        drag.snapped_device_id = Some(42);
    }

    // External move shifts stream 61 from 41 to 42 while dragging.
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
    let drag = state.audio_routing.drag.as_ref().expect("drag still alive");
    assert_eq!(drag.current_device_id, Some(42));
    assert_eq!(drag.snapped_device_id, None);

    // Unplug source device 41 mid-drag -> clears drag, emits feedback, focuses app socket.
    raw_host.mutate_audio_snapshot(|a| {
        a.sinks.retain(|d| d.id != 41);
        a.routing.device_meta.remove(&41);
    });
    state.refresh_audio();
    assert!(state.audio_routing.drag.is_none());
    let fb = state
        .audio_routing
        .feedback
        .as_ref()
        .expect("disconnect feedback");
    assert!(fb.is_error);
    assert!(fb.message.contains("Source device disconnected"));
    assert_eq!(
        state.nav.pending_focus_target.as_deref(),
        Some("audio-socket-out-61")
    );
}

#[test]
fn source_device_unplug_transfers_focus_from_device_socket_without_resize() {
    let (raw_host, mut state) = graph_state();
    state.audio_select_view(crate::state::AudioViewMode::Graph);
    let mut rt = rune::Runtime::new(
        state,
        |s: &SettingsState, cx: &mut rune::Cx<SettingsState>| crate::view(s, cx),
        (1280.0, 900.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("audio-device-socket-41", true));
    rt.frame(0.016);
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.focused && el.key.as_deref() == Some("audio-device-socket-41"))
    );

    let meta_61 = resolve_device_drag_meta(&rt.state, 41, AudioStreamDirection::Playback)
        .expect("discord on 41");
    begin_socket_drag(&mut rt.state, [800.0, 100.0], &meta_61);
    rt.state.audio_routing.drag.as_mut().expect("drag").dragging = true;
    raw_host.mutate_audio_snapshot(|a| {
        a.sinks.retain(|d| d.id != 41);
        a.routing.device_meta.remove(&41);
    });
    rt.update(|s, _| s.refresh_audio());
    rt.frame(0.016);
    rt.frame(0.016);
    assert!(
        rt.elements()
            .iter()
            .any(|el| el.focused && el.key.as_deref() == Some("audio-socket-out-61")),
        "expected focus on audio-socket-out-61, got {:?}",
        rt.elements()
            .iter()
            .filter(|el| el.focused)
            .map(|el| el.key.as_deref())
            .collect::<Vec<_>>()
    );
}
