// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{AudioStreamDirection, MicPeakSnapshot, ObservedRoute};
use kylver_settings::state::{AudioMoveIntent, AudioViewMode};
use kylver_settings::{APP_ID, MIC_METER_SEGMENTS};

fn open_fixture_runtime(
    snapshot: kylver_services::PipeWireSnapshot,
    size: (f32, f32),
) -> (Arc<InMemorySettingsHost>, Panel) {
    let host = Arc::new(InMemorySettingsHost::new());
    host.set_audio_snapshot(snapshot);
    let dyn_host: Arc<dyn KylverSettingsHost> = host.clone();
    let state = SettingsState::new(dyn_host, SettingsPage::Audio);
    let mut rt =
        CpuPanelRuntime::new(APP_ID, state, view, size, 1.0).expect("create Audio CpuPanelRuntime");
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    (host, rt)
}

fn open_graph_fixture(size: (f32, f32)) -> (Arc<InMemorySettingsHost>, Panel) {
    open_fixture_runtime(InMemorySettingsHost::routing_graph_fixture(), size)
}

fn find_rect_opt(els: &[rune::ElementInfo], key: &str) -> Option<[f32; 4]> {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .map(|e| e.rect)
}

fn find_rect(els: &[rune::ElementInfo], key: &str) -> [f32; 4] {
    find_rect_opt(els, key).unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn visible_texts(rt: &Panel) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect()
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

fn click_key(rt: &mut Panel, key: &str) {
    let (x, y) = rt
        .runtime()
        .find(key)
        .unwrap_or_else(|| panic!("missing clickable element `{key}`"));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
}

fn assert_discord_moved_to_desk(host: &InMemorySettingsHost) {
    let reqs = host.audio_move_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        (
            reqs[0].stream.node_id,
            reqs[0].target_device.node_id,
            reqs[0].direction,
        ),
        (61, 42, AudioStreamDirection::Playback)
    );
    let snap = host.load_audio();
    assert_eq!(
        (
            snap.connected_apps_for_device(41, AudioStreamDirection::Playback)
                .len(),
            snap.connected_apps_for_device(42, AudioStreamDirection::Playback)
                .len(),
            snap.default_sink_id,
            snap.default_source_id,
        ),
        (1, 2, Some(41), Some(51))
    );
    assert_eq!(
        (
            snap.stream_route(72).direct_device_id(),
            snap.stream_route(62).direct_device_id(),
            snap.stream_route(63).direct_device_id(),
        ),
        (Some(51), Some(41), Some(42))
    );
}

#[test]
fn move_discord_playback_via_device_button_and_undo_restores_graph() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    step_expect_frame(&mut rt, "graph initial");
    click_key(&mut rt, "audio-graph-app-call-72-61");
    step_expect_frame(&mut rt, "discord selected");
    click_key(&mut rt, "audio-use-device-42");
    step_expect_frame(&mut rt, "moved via button");

    assert_discord_moved_to_desk(&host);

    click_key(&mut rt, "audio-undo-route-btn");
    step_expect_frame(&mut rt, "after undo");
    assert_eq!(
        host.load_audio().stream_route(61).direct_device_id(),
        Some(41)
    );
}

#[test]
fn move_discord_playback_via_socket_drag_respects_threshold_and_snap() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    step_expect_frame(&mut rt, "drag initial 1");
    step_expect_frame(&mut rt, "drag initial 2");
    let (sx, sy) = rt
        .runtime()
        .find("audio-socket-out-61")
        .expect("discord playback socket");
    let desk_rect = find_rect(&rt.runtime().elements(), "audio-graph-device-42");
    let tx = desk_rect[0] + desk_rect[2] * 0.5;
    let ty = desk_rect[1] + desk_rect[3] * 0.5;

    rt.pointer_move(sx, sy);
    rt.pointer_button(sx, sy, PointerButton::Primary, true);
    rt.pointer_move(sx + 3.0, sy);
    step_expect_frame(&mut rt, "drag 3px");
    assert!(!rt.inspect_state(|s| s.audio_routing.is_dragging()));

    rt.pointer_move(sx + 5.0, sy);
    step_expect_frame(&mut rt, "drag 5px");
    assert!(rt.inspect_state(|s| s.audio_routing.is_dragging()));

    rt.pointer_move(tx, ty);
    step_expect_frame(&mut rt, "drag snapped");
    assert_eq!(
        rt.inspect_state(|s| s
            .audio_routing
            .drag
            .as_ref()
            .and_then(|d| d.snapped_device_id)),
        Some(42)
    );
    let desk_vol_before = host.load_audio().sinks[1].volume_pct;
    rt.pointer_button(tx, ty, PointerButton::Primary, false);
    step_expect_frame(&mut rt, "drag released");
    assert_discord_moved_to_desk(&host);
    assert_eq!(host.load_audio().sinks[1].volume_pct, desk_vol_before);
}

#[test]
fn move_discord_playback_via_list_matches_button_and_drag() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::List);
        true
    });
    step_expect_frame(&mut rt, "list view");
    let _ = rt.update_state(|s, _| {
        s.audio_move_stream(AudioMoveIntent {
            stream_id: 61,
            direction: AudioStreamDirection::Playback,
            target_device_id: 42,
        });
        true
    });
    assert_discord_moved_to_desk(&host);
}

#[test]
fn move_discord_capture_then_playback_preserves_obs_and_leaves_spotify_playback_only() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    step_expect_frame(&mut rt, "initial");
    let els = rt.runtime().elements();
    assert!(find_rect_opt(&els, "audio-socket-out-62").is_some());
    assert!(find_rect_opt(&els, "audio-socket-in-62").is_none());

    let _ = rt.update_state(|s, _| {
        s.audio_move_stream(AudioMoveIntent {
            stream_id: 72,
            direction: AudioStreamDirection::Record,
            target_device_id: 52,
        });
        s.audio_move_stream(AudioMoveIntent {
            stream_id: 61,
            direction: AudioStreamDirection::Playback,
            target_device_id: 42,
        });
        true
    });
    step_expect_frame(&mut rt, "both moved");
    let snap = host.load_audio();
    assert_eq!(
        (
            snap.stream_route(71).direct_device_id(),
            snap.stream_route(72).direct_device_id(),
            snap.stream_route(61).direct_device_id(),
            snap.stream_route(62).direct_device_id(),
        ),
        (Some(51), Some(52), Some(42), Some(41))
    );
}

#[test]
fn drag_cancel_invalid_drop_and_device_disappearance_write_nothing() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    step_expect_frame(&mut rt, "init 1");
    step_expect_frame(&mut rt, "init 2");
    let (sx, sy) = rt
        .runtime()
        .find("audio-socket-out-61")
        .expect("discord playback socket");

    rt.pointer_move(sx, sy);
    rt.pointer_button(sx, sy, PointerButton::Primary, true);
    rt.pointer_move(sx + 25.0, sy + 20.0);
    step_expect_frame(&mut rt, "dragging in empty space");
    rt.pointer_button(sx + 25.0, sy + 20.0, PointerButton::Primary, false);
    step_expect_frame(&mut rt, "released in empty space");
    assert!(host.audio_move_requests().is_empty());

    let desk_rect = find_rect(&rt.runtime().elements(), "audio-graph-device-42");
    rt.pointer_move(sx, sy);
    rt.pointer_button(sx, sy, PointerButton::Primary, true);
    rt.pointer_move(desk_rect[0] + 40.0, desk_rect[1] + 40.0);
    step_expect_frame(&mut rt, "snapped before disconnect");
    assert_eq!(
        rt.inspect_state(|s| s
            .audio_routing
            .drag
            .as_ref()
            .and_then(|d| d.snapped_device_id)),
        Some(42)
    );
    host.mutate_audio_snapshot(|a| a.sinks.retain(|s| s.id != 42));
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "after disconnect mid-drag");
    assert_eq!(
        rt.inspect_state(|s| s
            .audio_routing
            .drag
            .as_ref()
            .and_then(|d| d.snapped_device_id)),
        None
    );
    assert!(rt.inspect_state(|s| {
        s.audio_routing
            .feedback
            .as_ref()
            .is_some_and(|f| f.is_error)
    }));
    rt.pointer_button(
        desk_rect[0] + 40.0,
        desk_rect[1] + 40.0,
        PointerButton::Primary,
        false,
    );
    assert!(host.audio_move_requests().is_empty());
}

#[test]
fn list_filter_empty_disconnected_and_unavailable_states_remain_distinct() {
    let (host, mut rt) =
        open_fixture_runtime(InMemorySettingsHost::routing_list_fixture(), (860.0, 640.0));
    step_expect_frame(&mut rt, "auto list on 8 streams");

    let _ = rt.update_state(|s, _| {
        s.audio_routing.selected_entry_id = Some("call-72-61".to_owned());
        s.audio_routing.filter_query.replace_text("nonexistent-app");
        true
    });
    step_expect_frame(&mut rt, "filtered to zero");
    let texts = visible_texts(&rt);
    assert!(texts.iter().any(|t| t.contains("No streams match")));
    assert!(!texts.iter().any(|t| t == "No active apps"));

    click_key(&mut rt, "audio-filter-empty-clear");
    step_expect_frame(&mut rt, "cleared filter");
    assert_eq!(
        rt.inspect_state(|s| s.audio_routing.selected_entry_id.clone()),
        Some("call-72-61".to_owned())
    );

    host.mutate_audio_snapshot(|a| {
        a.streams.clear();
        a.mic_peak = MicPeakSnapshot::default();
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "no active apps");
    assert!(visible_texts(&rt).iter().any(|t| t == "No active apps"));

    host.mutate_audio_snapshot(|a| a.available = false);
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "service unavailable");
    let els = rt.runtime().elements();
    assert!(find_rect_opt(&els, "audio-retry-btn").is_some());
    assert!(find_rect_opt(&els, "audio-card-system").is_some());
}

#[test]
fn audio_devices_view_meters_muted_saved_levels_and_responsive_widths() {
    let (_host, mut rt) = open_fixture_runtime(
        InMemorySettingsHost::routing_devices_muted_fixture(),
        (1440.0, 940.0),
    );
    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Devices);
        true
    });
    step_expect_frame(&mut rt, "devices initial");
    let texts = visible_texts(&rt);
    for expected in [
        "Default input",
        "Default output",
        "Muted \u{00B7} 60% saved",
        "-6 dB",
    ] {
        assert!(texts.iter().any(|t| t == expected), "missing `{expected}`");
    }
    let lit = count_segments(&rt, "lit");
    assert!(lit > 0);
    assert_eq!(lit + count_segments(&rt, "unlit"), MIC_METER_SEGMENTS);

    for (label, width, height) in [
        ("1440x940", 1440.0, 940.0),
        ("1200x760", 1200.0, 760.0),
        ("860x640", 860.0, 640.0),
        ("620x560", 620.0, 560.0),
    ] {
        let (_h, mut r) = open_graph_fixture((width, height));
        step_expect_frame(&mut r, label);
    }

    let (_h, mut sq) = open_graph_fixture((1280.0, 824.0));
    let _ = sq.update_state(|s, tx| {
        s.theme_snapshot.tokens.roundness = 0.0;
        s.look.roundness = 0.0;
        s.look.families.sans = "FiraCode Nerd Font".to_owned();
        tx.live_only();
        true
    });
    step_expect_frame(&mut sq, "square mode FiraCode");
    assert_eq!(sq.inspect_state(|s| s.look.round(6.0)), 0.0);

    let mut old_snap = InMemorySettingsHost::routing_graph_fixture();
    old_snap.routing.capabilities.stream_routing = false;
    old_snap.routing.capabilities.unavailable_reason =
        Some("WirePlumber session manager is not running".to_owned());
    for m in old_snap.routing.stream_meta.values_mut() {
        m.observed_route = ObservedRoute::Unknown;
    }
    let (_oh, mut old_rt) = open_fixture_runtime(old_snap, (1200.0, 760.0));
    step_expect_frame(&mut old_rt, "older backend");
    assert!(find_rect_opt(&old_rt.runtime().elements(), "audio-routing-limitation").is_some());
}

#[test]
fn graph_and_devices_views_render_live_source_mic_peak_and_return_to_idle() {
    let (host, mut rt) = open_graph_fixture((1440.0, 940.0));
    host.mutate_audio_snapshot(|a| {
        a.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs: -24.0,
            normalized: 0.7,
            node_id: Some(51),
            recorder_app: None,
        };
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "graph live mic peak");
    let graph_texts = visible_texts(&rt);
    assert!(graph_texts.iter().any(|t| t == "-24 dB"));
    assert!(count_segments(&rt, "lit") > 0);

    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Devices);
        true
    });
    step_expect_frame(&mut rt, "devices live mic peak");
    let device_texts = visible_texts(&rt);
    assert!(device_texts.iter().any(|t| t == "-24 dB"));
    assert!(count_segments(&rt, "lit") > 0);

    host.mutate_audio_snapshot(|a| {
        a.mic_peak = MicPeakSnapshot::default();
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "devices idle mic peak");
    assert!(visible_texts(&rt).iter().any(|t| t == "Idle"));
    assert_eq!(count_segments(&rt, "lit"), 0);

    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Graph);
        true
    });
    step_expect_frame(&mut rt, "graph idle mic peak");
    assert!(visible_texts(&rt).iter().any(|t| t == "Idle"));
    assert_eq!(count_segments(&rt, "lit"), 0);
}

#[test]
fn mic_monitor_lifecycle_tracks_audio_page_source_changes_close_and_drop() {
    let raw_host = Arc::new(InMemorySettingsHost::new());
    raw_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let host: Arc<dyn KylverSettingsHost> = raw_host.clone();

    let mut state = SettingsState::new(host, SettingsPage::Appearance);
    assert!(raw_host.audio_mic_monitor_calls().is_empty());

    state.navigate_to(SettingsPage::Audio);
    assert_eq!(raw_host.audio_mic_monitor_calls(), vec![(true, Some(51))]);

    state.audio_set_default_source(52);
    assert_eq!(
        raw_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (true, Some(52))]
    );

    // Unchanged poll must not emit redundant monitor commands.
    let _ = state.refresh_active_hardware_page();
    assert_eq!(raw_host.audio_mic_monitor_calls().len(), 2);

    state.navigate_to(SettingsPage::Displays);
    assert_eq!(
        raw_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (true, Some(52)), (false, None)]
    );

    // Focus loss pauses monitoring on Audio and refocus resumes it.
    state.navigate_to(SettingsPage::Audio);
    state.set_window_active(false);
    state.set_window_active(true);
    assert_eq!(
        &raw_host.audio_mic_monitor_calls()[3..],
        &[(true, Some(52)), (false, None), (true, Some(52))]
    );

    let raw_drop_host = Arc::new(InMemorySettingsHost::new());
    raw_drop_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let drop_state = SettingsState::new(raw_drop_host.clone(), SettingsPage::Audio);
    assert_eq!(
        raw_drop_host.audio_mic_monitor_calls(),
        vec![(true, Some(51))]
    );
    drop(drop_state);
    assert_eq!(
        raw_drop_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (false, None)]
    );

    let raw_close_host = Arc::new(InMemorySettingsHost::new());
    raw_close_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    let close_state = SettingsState::new(raw_close_host.clone(), SettingsPage::Audio);
    let mut rt = rune::Runtime::new(
        close_state,
        |_: &SettingsState, _: &mut rune::Cx<SettingsState>| rune::el(),
        (100.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    rt.update(|s, tx| s.close(tx));
    assert_eq!(
        raw_close_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (false, None)]
    );
    drop(rt);
    assert_eq!(
        raw_close_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (false, None)]
    );
}

#[test]
fn muted_default_mic_renders_muted_instead_of_live_db_and_failed_start_retries() {
    let (host, mut rt) = open_graph_fixture((1440.0, 940.0));
    host.mutate_audio_snapshot(|a| {
        if let Some(src) = a.sources.iter_mut().find(|s| s.id == 51) {
            src.muted = true;
        }
        a.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs: -96.0,
            normalized: 0.0,
            node_id: Some(51),
            recorder_app: None,
        };
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "graph muted default mic");
    assert!(visible_texts(&rt).iter().any(|t| t == "Muted"));
    assert_eq!(count_segments(&rt, "lit"), 0);

    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Devices);
        true
    });
    step_expect_frame(&mut rt, "devices muted default mic");
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "Muted \u{00B7} 75% saved")
    );
    assert_eq!(count_segments(&rt, "lit"), 0);

    let retry_host = Arc::new(InMemorySettingsHost::new());
    retry_host.set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
    retry_host.set_audio_fail_next_mic_monitor(Some("transient ipc error".to_owned()));
    let mut state = SettingsState::new(retry_host.clone(), SettingsPage::Audio);
    assert_eq!(retry_host.audio_mic_monitor_calls(), vec![(true, Some(51))]);

    let _ = state.refresh_active_hardware_page();
    assert_eq!(
        retry_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (true, Some(51))]
    );
    drop(state);
    assert_eq!(
        retry_host.audio_mic_monitor_calls(),
        vec![(true, Some(51)), (true, Some(51)), (false, None)]
    );
}

#[test]
fn keyboard_socket_wiring_and_escape_cancel_restore_socket_focus() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    rt.set_keyboard_focus(true);
    step_expect_frame(&mut rt, "kbd init");

    let _ = rt.update_state(|_, tx| {
        tx.focus("audio-socket-out-61", true);
        true
    });
    step_expect_frame(&mut rt, "socket focused");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-socket-out-61")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    step_expect_frame(&mut rt, "enter socket");
    step_expect_frame(&mut rt, "device button focused");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-use-device-42")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    step_expect_frame(&mut rt, "escape back to socket");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-socket-out-61")
    );
    assert!(host.audio_move_requests().is_empty());

    let _ = rt.key_event(KeyEvent::from(Key::Text(" ".to_owned())), true, false);
    step_expect_frame(&mut rt, "space socket");
    step_expect_frame(&mut rt, "device button focused again");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-use-device-42")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    step_expect_frame(&mut rt, "confirm keyboard wire");
    assert_discord_moved_to_desk(&host);
}

#[test]
fn escape_cancels_active_drag_and_slider_drag_does_not_start_wiring() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    rt.set_keyboard_focus(true);
    step_expect_frame(&mut rt, "esc drag init 1");
    step_expect_frame(&mut rt, "esc drag init 2");

    let (sx, sy) = rt
        .runtime()
        .find("audio-socket-out-61")
        .expect("discord playback socket");
    rt.pointer_move(sx, sy);
    rt.pointer_button(sx, sy, PointerButton::Primary, true);
    rt.pointer_move(sx + 30.0, sy + 10.0);
    step_expect_frame(&mut rt, "dragging");
    assert!(rt.inspect_state(|s| s.audio_routing.is_dragging()));

    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    step_expect_frame(&mut rt, "escape cancels drag");
    assert!(!rt.inspect_state(|s| s.audio_routing.is_dragging()));
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-socket-out-61")
    );
    rt.pointer_button(sx + 30.0, sy + 10.0, PointerButton::Primary, false);
    assert!(host.audio_move_requests().is_empty());

    let slider_rect = find_rect(&rt.runtime().elements(), "audio-output-volume-42-slider");
    let before = host.load_audio().sinks[1].volume_pct;
    let y = slider_rect[1] + slider_rect[3] * 0.5;
    let x0 = slider_rect[0] + slider_rect[2] * 0.25;
    let x1 = slider_rect[0] + slider_rect[2] * 0.75;
    rt.pointer_move(x0, y);
    rt.pointer_button(x0, y, PointerButton::Primary, true);
    rt.pointer_move(x1, y);
    step_expect_frame(&mut rt, "slider dragged");
    assert!(!rt.inspect_state(|s| s.audio_routing.is_dragging()));
    rt.pointer_button(x1, y, PointerButton::Primary, false);
    step_expect_frame(&mut rt, "slider released");
    assert_ne!(host.load_audio().sinks[1].volume_pct, before);
    assert!(host.audio_move_requests().is_empty());
}

#[test]
fn pending_move_remember_error_retry_and_forget_disconnected_device() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    host.set_audio_defer_move_confirmation(true);
    step_expect_frame(&mut rt, "pending init");
    click_key(&mut rt, "audio-graph-app-call-72-61");
    step_expect_frame(&mut rt, "select discord");
    click_key(&mut rt, "audio-use-device-42");
    step_expect_frame(&mut rt, "move pending");

    assert!(visible_texts(&rt).iter().any(|t| t.contains("Connecting")));
    assert!(find_rect_opt(&rt.runtime().elements(), "audio-connecting-42").is_some());

    host.mutate_audio_snapshot(|a| {
        if let Some(m) = a.routing.stream_meta.get_mut(&61) {
            m.observed_route = ObservedRoute::Direct {
                device_id: 42,
                device_serial: Some(420),
            };
        }
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(&mut rt, "move confirmed");
    assert!(find_rect_opt(&rt.runtime().elements(), "audio-undo-route-btn").is_some());

    host.set_audio_fail_next_remember(Some("disk full".to_owned()));
    click_key(&mut rt, "audio-remember-route-switch");
    step_expect_frame(&mut rt, "remember failed");
    assert!(find_rect_opt(&rt.runtime().elements(), "audio-retry-remember-btn").is_some());
    assert_eq!(
        host.load_audio().stream_route(61).direct_device_id(),
        Some(42)
    );

    click_key(&mut rt, "audio-retry-remember-btn");
    step_expect_frame(&mut rt, "remember retried");
    assert!(find_rect_opt(&rt.runtime().elements(), "audio-retry-remember-btn").is_none());
    assert!(!host.load_audio().routing.saved_routes.is_empty());

    host.mutate_audio_snapshot(|a| a.sinks.retain(|s| s.id != 42));
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        s.audio_select_view(AudioViewMode::Devices);
        true
    });
    step_expect_frame(&mut rt, "disconnected saved route in devices");
    let forget_key = "audio-forget-device-alsa_output.pci-0000_00_1f.3.analog-stereo";
    assert!(find_rect_opt(&rt.runtime().elements(), forget_key).is_some());
    click_key(&mut rt, forget_key);
    step_expect_frame(&mut rt, "forgot disconnected saved route");
    assert!(find_rect_opt(&rt.runtime().elements(), forget_key).is_none());
}

#[test]
fn muted_devices_and_streams_can_unmute_and_sliders_show_nominal_mark() {
    let (host, mut rt) = open_fixture_runtime(
        InMemorySettingsHost::routing_devices_muted_fixture(),
        (1280.0, 824.0),
    );
    step_expect_frame(&mut rt, "muted graph init");

    assert!(host.load_audio().sources[1].muted);
    let els = rt.runtime().elements();
    let marks: Vec<_> = els
        .iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("mark-nominal"))
        .collect();
    assert!(
        marks.len() >= 4,
        "expected 100% nominal marks on audio sliders"
    );
    for mark in &marks {
        let mark_cx = mark.rect[0] + mark.rect[2] * 0.5;
        if let Some(thumb) = els.iter().find(|e| {
            !e.exiting
                && e.key.as_deref() == Some("thumb")
                && (e.rect[1] - mark.rect[1]).abs() < 24.0
                && (e.rect[0] + e.rect[2] * 0.5 - mark_cx).abs() < 200.0
        }) {
            assert!(
                mark.rect[1] >= thumb.rect[1] + thumb.rect[3],
                "nominal mark {:?} must sit below thumb {:?}",
                mark.rect,
                thumb.rect
            );
        }
    }

    click_key(&mut rt, "audio-input-mute-52");
    step_expect_frame(&mut rt, "unmuted mic 52");
    assert!(!host.load_audio().sources[1].muted);

    click_key(&mut rt, "audio-stream-61-mute");
    step_expect_frame(&mut rt, "muted stream 61");
    assert!(
        host.load_audio()
            .streams
            .iter()
            .find(|s| s.id == 61)
            .expect("stream 61")
            .muted
    );

    click_key(&mut rt, "audio-stream-61-mute");
    step_expect_frame(&mut rt, "unmuted stream 61");
    assert!(
        !host
            .load_audio()
            .streams
            .iter()
            .find(|s| s.id == 61)
            .expect("stream 61")
            .muted
    );
}

#[test]
fn keyboard_socket_wiring_cycles_multiple_compatible_devices_with_arrow_keys() {
    let mut snap = InMemorySettingsHost::routing_graph_fixture();
    let mut third_sink = snap.sinks[1].clone();
    third_sink.id = 43;
    third_sink.name = "alsa_output.hdmi".to_owned();
    third_sink.description = "Studio HDMI".to_owned();
    snap.sinks.push(third_sink);
    snap.routing.device_meta.insert(
        43,
        kylver_services::AudioDeviceIdentity {
            object_serial: Some(430),
            device_key: "alsa_output.hdmi".to_owned(),
            port_key: Some("HDMI".to_owned()),
            can_test_sound: true,
        },
    );

    let (host, mut rt) = open_fixture_runtime(snap, (1280.0, 824.0));
    rt.set_keyboard_focus(true);
    step_expect_frame(&mut rt, "arrow kbd init");

    let _ = rt.update_state(|_, tx| {
        tx.focus("audio-socket-out-61", true);
        true
    });
    step_expect_frame(&mut rt, "socket focused");
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    step_expect_frame(&mut rt, "enter socket");
    step_expect_frame(&mut rt, "first alt focused");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-use-device-42")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Down), true, false);
    step_expect_frame(&mut rt, "arrow down to second alt");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-use-device-43")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Up), true, false);
    step_expect_frame(&mut rt, "arrow up back to first alt");
    assert_eq!(
        rt.runtime().presented_focus_key(),
        Some("audio-use-device-42")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Down), true, false);
    step_expect_frame(&mut rt, "arrow down again");
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    step_expect_frame(&mut rt, "activate third sink");
    assert_eq!(
        host.load_audio().stream_route(61).direct_device_id(),
        Some(43)
    );
}

#[test]
fn list_keeps_dual_streams_distinct_and_feedback_and_mic_meter_stay_scoped() {
    let (host, mut rt) = open_graph_fixture((1280.0, 824.0));
    step_expect_frame(&mut rt, "init");

    let _ = rt.update_state(|s, _| {
        s.audio_routing.selected_entry_id = Some("call-72-61".to_owned());
        s.audio_routing.selected_direction = Some(AudioStreamDirection::Record);
        s.audio_select_view(AudioViewMode::List);
        true
    });
    step_expect_frame(&mut rt, "list with record direction selected");
    let els = rt.runtime().elements();
    let rec_mute_count = els
        .iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("audio-stream-72-mute"))
        .count();
    let play_mute_count = els
        .iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("audio-stream-61-mute"))
        .count();
    assert_eq!((rec_mute_count, play_mute_count), (1, 1));

    let _ = rt.update_state(|s, _| {
        s.audio_move_stream(AudioMoveIntent {
            stream_id: 71,
            direction: AudioStreamDirection::Record,
            target_device_id: 52,
        });
        s.audio_select_view(AudioViewMode::Graph);
        true
    });
    step_expect_frame(&mut rt, "obs moved to non-default mic");
    let meter_count = rt
        .runtime()
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some("audio-mic-meter"))
        .count();
    assert_eq!(meter_count, 1);

    click_key(&mut rt, "audio-graph-app-stream-62");
    step_expect_frame(&mut rt, "selected spotify after obs move");
    assert!(
        !visible_texts(&rt)
            .iter()
            .any(|t| t.contains("Route changed"))
    );
    assert_eq!(
        host.load_audio().stream_route(71).direct_device_id(),
        Some(52)
    );
}

fn sorted_keys_by_y(els: &[rune::ElementInfo], prefix: &str) -> Vec<String> {
    let mut matched: Vec<(f32, String)> = els
        .iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| {
            let key = e.key.as_deref()?;
            key.starts_with(prefix).then(|| (e.rect[1], key.to_owned()))
        })
        .collect();
    matched.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    matched.into_iter().map(|(_, k)| k).collect()
}

fn graph_sink_order(rt: &Panel) -> Vec<String> {
    sorted_keys_by_y(&rt.runtime().elements(), "audio-graph-device-")
        .into_iter()
        .filter(|k| k.ends_with("-41") || k.ends_with("-42") || k.ends_with("-30"))
        .collect()
}

fn graph_source_order(rt: &Panel) -> Vec<String> {
    sorted_keys_by_y(&rt.runtime().elements(), "audio-graph-device-")
        .into_iter()
        .filter(|k| k.ends_with("-51") || k.ends_with("-52"))
        .collect()
}

#[test]
fn graph_list_and_devices_views_keep_stable_order_across_mutations_and_recreation() {
    use kylver_services::{AudioDeviceIdentity, AudioStream, AudioStreamRouting};

    let (host, mut rt) = open_graph_fixture((1280.0, 900.0));
    step_expect_frame(&mut rt, "stable graph init");
    let init_sinks = graph_sink_order(&rt);
    let init_sources = graph_source_order(&rt);
    let init_apps = sorted_keys_by_y(&rt.runtime().elements(), "audio-graph-app-");
    assert_eq!(
        init_sinks,
        vec!["audio-graph-device-41", "audio-graph-device-42"]
    );
    assert_eq!(
        init_sources,
        vec!["audio-graph-device-51", "audio-graph-device-52"]
    );
    assert_eq!(
        init_apps,
        vec![
            "audio-graph-app-call-72-61",
            "audio-graph-app-stream-63",
            "audio-graph-app-stream-71",
            "audio-graph-app-stream-62",
        ]
    );

    host.mutate_audio_snapshot(|a| {
        a.sinks.reverse();
        a.sources.reverse();
        for s in &mut a.sinks {
            s.is_default = s.id == 42;
        }
        a.default_sink_id = Some(42);
        for s in &mut a.sources {
            s.is_default = s.id == 52;
        }
        a.default_source_id = Some(52);
        if let Some(st) = a.streams.iter_mut().find(|s| s.id == 61) {
            st.muted = true;
            st.volume = 0.5;
            st.volume_pct = 50;
        }
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        s.audio_move_stream(AudioMoveIntent {
            stream_id: 61,
            direction: AudioStreamDirection::Playback,
            target_device_id: 42,
        });
        true
    });
    step_expect_frame(&mut rt, "after default mute volume and routing changes");
    assert_eq!(graph_sink_order(&rt), init_sinks);
    assert_eq!(graph_source_order(&rt), init_sources);
    assert_eq!(
        sorted_keys_by_y(&rt.runtime().elements(), "audio-graph-app-"),
        init_apps
    );

    host.mutate_audio_snapshot(|a| {
        let mut usb = a.sinks[0].clone();
        usb.id = 30;
        usb.name = "alsa_output.usb".to_owned();
        usb.description = "USB DAC".to_owned();
        usb.is_default = false;
        a.sinks.insert(0, usb);
        a.routing.device_meta.insert(
            30,
            AudioDeviceIdentity {
                object_serial: Some(300),
                device_key: "alsa_output.usb".to_owned(),
                port_key: Some("USB".to_owned()),
                can_test_sound: true,
            },
        );
        if let Some(sp) = a.streams.iter_mut().find(|s| s.id == 62) {
            sp.id = 95;
        }
        if let Some(meta) = a.routing.stream_meta.remove(&62) {
            a.routing.stream_meta.insert(95, meta);
        }
        a.streams.push(AudioStream {
            id: 10,
            name: "audacity".to_owned(),
            description: "Recording".to_owned(),
            app_name: Some("Audacity".to_owned()),
            sec_pid: None,
            direction: AudioStreamDirection::Record,
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            state: "running".to_owned(),
        });
        a.routing.stream_meta.insert(
            10,
            AudioStreamRouting {
                app_id: Some("org.audacityteam.Audacity".to_owned()),
                media_role: Some("Production".to_owned()),
                stream_discriminator: Some("Production".to_owned()),
                observed_route: ObservedRoute::Direct {
                    device_id: 52,
                    device_serial: Some(520),
                },
                ..AudioStreamRouting::default()
            },
        );
    });
    let _ = rt.update_state(|s, _| {
        s.refresh_audio();
        true
    });
    step_expect_frame(
        &mut rt,
        "graph after new lower-id device and recreated stream",
    );
    assert_eq!(
        graph_sink_order(&rt),
        vec![
            "audio-graph-device-41",
            "audio-graph-device-42",
            "audio-graph-device-30",
        ]
    );
    assert_eq!(
        sorted_keys_by_y(&rt.runtime().elements(), "audio-graph-app-"),
        vec![
            "audio-graph-app-call-72-61",
            "audio-graph-app-stream-63",
            "audio-graph-app-stream-71",
            "audio-graph-app-stream-95",
            "audio-graph-app-stream-10",
        ]
    );

    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::List);
        true
    });
    step_expect_frame(&mut rt, "list view stable order");
    assert_eq!(
        sorted_keys_by_y(&rt.runtime().elements(), "audio-list-row-"),
        vec![
            "audio-list-row-call-72-61",
            "audio-list-row-stream-63",
            "audio-list-row-stream-71",
            "audio-list-row-stream-95",
            "audio-list-row-stream-10",
        ]
    );

    let _ = rt.update_state(|s, _| {
        s.audio_select_view(AudioViewMode::Devices);
        true
    });
    step_expect_frame(&mut rt, "devices view stable order");
    assert_eq!(
        sorted_keys_by_y(&rt.runtime().elements(), "audio-device-row-"),
        vec![
            "audio-device-row-51",
            "audio-device-row-52",
            "audio-device-row-41",
            "audio-device-row-42",
            "audio-device-row-30",
        ]
    );
}
