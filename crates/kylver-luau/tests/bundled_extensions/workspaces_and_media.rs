// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn kylver_workspaces_syncs_workspace_count_from_snapshot_and_config_live() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host);
    let errors = mgr.discover_and_load();
    assert!(errors.is_empty(), "load errors: {errors:?}");

    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        bar_thickness: 30.0,
        vertical: false,
        ..MonitorCtx::default()
    };

    check_workspace_snapshot(&mut mgr, &monitor_ctx);
    shrink_and_clamp_workspace_count(&mut mgr, &monitor_ctx);
}

fn check_workspace_snapshot(mgr: &mut ExtensionManager, monitor_ctx: &MonitorCtx) {
    // 1. Snapshot-driven workspace_count = 8 renders ws-1..ws-8 live.
    mgr.deliver_event(
        "compositor.changed",
        json!({
            "active_workspace": 1,
            "active_layout": "master",
            "workspace_count": 8,
            "workspaces": [
                { "id": 1, "name": "1", "layout_id": "master", "window_count": 1, "active": true, "urgent": false }
            ]
        }),
    );
    let bar8 = mgr
        .render_bar("kylver.workspaces", monitor_ctx)
        .expect("render 8 workspaces");
    assert_eq!(
        collect_ws_keys(&bar8),
        (1..=8).map(|i| format!("ws-{i}")).collect::<Vec<_>>()
    );
}

fn shrink_and_clamp_workspace_count(mgr: &mut ExtensionManager, monitor_ctx: &MonitorCtx) {
    // 2. Unified config update (`on_config_changed` with `workspace_count = 3`) shrinks empty slots
    //    while preserving an occupied higher workspace (ws 9).
    mgr.deliver_event(
        "compositor.changed",
        json!({
            "active_workspace": 1,
            "active_layout": "master",
            "workspace_count": 3,
            "workspaces": [
                { "id": 1, "name": "1", "layout_id": "master", "window_count": 1, "active": true, "urgent": false },
                { "id": 9, "name": "9", "layout_id": "master", "window_count": 2, "active": false, "urgent": false }
            ]
        }),
    );
    mgr.on_config_changed("kylver.workspaces", json!({ "workspace_count": 3 }))
        .expect("config update workspace_count = 3");
    let bar3 = mgr
        .render_bar("kylver.workspaces", monitor_ctx)
        .expect("render 3 + occupied 9");
    assert_eq!(collect_ws_keys(&bar3), vec!["ws-1", "ws-2", "ws-3", "ws-9"]);

    // 3. Out-of-range workspace_count values clamp cleanly into 1..=10.
    mgr.on_config_changed("kylver.workspaces", json!({ "workspace_count": 99 }))
        .expect("config update workspace_count = 99");
    let bar10 = mgr
        .render_bar("kylver.workspaces", monitor_ctx)
        .expect("render clamped 10");
    assert_eq!(
        collect_ws_keys(&bar10),
        (1..=10).map(|i| format!("ws-{i}")).collect::<Vec<_>>()
    );
}

#[test]
fn kylver_workspaces_highlights_only_each_monitors_own_workspace() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host);
    let errors = mgr.discover_and_load();
    assert!(errors.is_empty(), "load errors: {errors:?}");

    // eDP-1 shows the focused workspace 1 and HDMI-A-1 shows 4, so the compositor marks both
    // `active`. The snapshot carries the focused workspace as an object, like the shell sends it.
    mgr.deliver_event(
        "compositor.changed",
        json!({
            "active_workspace": { "id": 1, "name": "1", "layout_id": "master", "window_count": 1, "active": true, "urgent": false },
            "active_layout": "master",
            "workspace_count": 5,
            "workspaces": [
                { "id": 1, "name": "1", "layout_id": "master", "window_count": 1, "active": true, "urgent": false },
                { "id": 4, "name": "4", "layout_id": "master", "window_count": 2, "active": true, "urgent": false }
            ],
            "outputs": [
                { "name": "eDP-1", "active_workspace": 1 },
                { "name": "HDMI-A-1", "active_workspace": 4 }
            ]
        }),
    );
    for (monitor, expected) in [
        ("eDP-1", vec!["ws-1"]),
        ("HDMI-A-1", vec!["ws-4"]),
        ("DP-9", vec!["ws-1"]),
    ] {
        let bar = mgr
            .render_bar("kylver.workspaces", &monitor_ctx(monitor))
            .expect("render bar");
        assert_eq!(collect_active_ws_keys(&bar), expected, "bar on {monitor}");
    }
}

fn monitor_ctx(name: &str) -> MonitorCtx {
    MonitorCtx {
        monitor_name: name.to_owned(),
        bar_thickness: 30.0,
        vertical: false,
        ..MonitorCtx::default()
    }
}

fn collect_active_ws_keys(node: &ViewNode) -> Vec<String> {
    let mut keys = Vec::new();
    visit_ws_buttons(node, &mut |key, active| {
        if active {
            keys.push(key.to_owned());
        }
    });
    keys
}

fn visit_ws_buttons(node: &ViewNode, visit: &mut dyn FnMut(&str, bool)) {
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Scroll { children, .. } => {
            for child in children {
                visit_ws_buttons(child, visit);
            }
        }
        ViewNode::BarIconButton { props, active, .. } => {
            if let Some(key) = props
                .events
                .key
                .as_deref()
                .filter(|key| key.starts_with("ws-") && *key != "ws-layout-badge")
            {
                visit(key, *active);
            }
        }
        _ => {}
    }
}

fn collect_ws_keys(node: &ViewNode) -> Vec<String> {
    let mut keys = Vec::new();
    collect_workspace_buttons(node, &mut keys);
    keys
}

fn collect_workspace_buttons(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Scroll { children, .. } => {
            for child in children {
                collect_workspace_buttons(child, out);
            }
        }
        ViewNode::BarIconButton { props, .. } => {
            if let Some(key) = props
                .events
                .key
                .as_ref()
                .filter(|key| key.starts_with("ws-") && key.as_str() != "ws-layout-badge")
            {
                out.push(key.clone());
            }
        }
        _ => {}
    }
}

#[test]
fn media_extension_lifecycle_bar_panel_seek_player_switch_timer_hygiene_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    let mon_closed = default_test_monitor_ctx(false);
    let mon_open = default_test_monitor_ctx(true);
    let panel_ctx = default_test_panel_ctx("kylver.media");
    assert_playing_track(&mut mgr, &mon_closed);
    open_media_panel(&mut mgr, &mon_open, &panel_ctx);
    switch_players_and_seek(&mut mgr, &bridge);
    check_media_event(&mut mgr, &bridge);

    // Closing panel cancels the media seek timer completely.
    let _ = mgr
        .render_bar("kylver.media", &mon_closed)
        .expect("media bar closed");
    let fired_after_close = mgr.tick_timers(Instant::now() + Duration::from_millis(4_000));
    assert!(
        !fired_after_close.iter().any(|id| id == "kylver.media"),
        "media seek timer must be cancelled when panel closes"
    );

    assert_eq!(
        mgr.diagnostics("kylver.media").expect("media diag").errors,
        0
    );
}

fn assert_playing_track(mgr: &mut ExtensionManager, mon_closed: &MonitorCtx) {
    let bar_node = mgr
        .render_bar("kylver.media", mon_closed)
        .expect("kylver.media must render bar marquee when playing");
    assert_not_error_badge("kylver.media", &bar_node);
    let bar_count = count_nodes(&bar_node);
    assert_eq!(
        count_nodes(
            &mgr.render_bar("kylver.media", mon_closed)
                .expect("media bar rerender")
        ),
        bar_count
    );
    let bar_texts = texts_in(&bar_node);
    assert!(
        bar_texts.iter().any(|t| t.contains("Midnight City")),
        "expected Midnight City in media bar, got {bar_texts:?}"
    );
}

fn open_media_panel(mgr: &mut ExtensionManager, mon_open: &MonitorCtx, panel_ctx: &PanelCtx) {
    // Opening panel renders album metadata, player selector, and starts 1s seek interpolation timer.
    let _ = mgr
        .render_bar("kylver.media", mon_open)
        .expect("media bar open");
    let panel_node = mgr
        .render_panel("kylver.media", panel_ctx)
        .expect("kylver.media must render panel");
    assert_not_error_badge("kylver.media", &panel_node);
    let panel_texts = texts_in(&panel_node);
    assert!(
        panel_texts.iter().any(|t| t.contains("Midnight City"))
            && panel_texts.iter().any(|t| t.contains("M83")),
        "expected track title & artist in media panel, got {panel_texts:?}"
    );

    let fired_while_open = mgr.tick_timers(Instant::now() + Duration::from_millis(1_500));
    assert!(
        fired_while_open.iter().any(|id| id == "kylver.media"),
        "media seek interpolation timer must fire while playing with panel open"
    );
}

fn switch_players_and_seek(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // Player switch, transport controls, seek commit, event & IPC.
    mgr.dispatch_action("kylver.media", "select_source", json!({ "key": "firefox" }))
        .expect("select firefox player");
    assert_eq!(bridge.lock_state().media_active_key, "firefox");

    mgr.dispatch_action("kylver.media", "select_source", json!({ "key": "spotify" }))
        .expect("select spotify player");
    mgr.dispatch_action("kylver.media", "seek_commit", json!({ "value": 120 }))
        .expect("seek_commit");
    mgr.dispatch_action("kylver.media", "next", Value::Null)
        .expect("next track");
    mgr.dispatch_action("kylver.media", "previous", Value::Null)
        .expect("previous track");
    mgr.dispatch_action("kylver.media", "play_pause", Value::Null)
        .expect("play_pause");
}

fn check_media_event(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    if let Some(obj) = bridge.lock_state().media_players[0].as_object_mut() {
        obj.insert("title".to_owned(), Value::String("Outro".to_owned()));
    }
    let snap = bridge.lock_state().media_snapshot();
    let notified = mgr.deliver_event("media.changed", snap);
    assert!(notified.iter().any(|id| id == "kylver.media"));

    let ipc_res = mgr
        .on_ipc("kylver.media", "status", Vec::new())
        .expect("media ipc status");
    assert!(ipc_res.is_object());
}

#[test]
fn capture_extension_idle_bar_recording_pill_timer_and_panel_work() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host.clone());
    let load_errors = mgr.discover_and_load();
    assert!(load_errors.is_empty(), "load errors: {load_errors:?}");
    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    // Idle bar renders both Screenshot and Record toggle buttons in a compact Row.
    let idle_bar = mgr
        .render_bar("kylver.capture", &monitor_ctx)
        .expect("capture idle bar");
    assert!(
        matches!(idle_bar, ViewNode::Row { ref children, .. } if children.len() == 2),
        "expected idle capture bar row with 2 toggles (screenshot + record), got {idle_bar:?}"
    );

    start_recording(&mut mgr);
    assert_recording_pill(&mut mgr, &monitor_ctx);
    stop_recording(&mut mgr, &host);
    assert_capture_idle(&mut mgr);
    assert_capture_panel(&mut mgr);
}

fn start_recording(mgr: &mut ExtensionManager) {
    // Transitioning to active recording switches bar widget to the urgent REC pill and starts 1s timer.
    let touched = mgr.deliver_event(
        "capture.changed",
        json!({
            "status": {
                "recording": true,
                "audio": "mic",
                "fps": 60,
                "include_cursor": true,
                "encoder": "h264_nvenc",
                "region": [0, 0, 1920, 1080],
                "elapsed_ms": 5000,
                "frames_written": 300
            },
            "recent": []
        }),
    );
    assert!(touched.iter().any(|id| id == "kylver.capture"));

    let changed = mgr.deliver_event(
        "pipewire.changed",
        json!({ "mic_peak": { "active": true, "dbfs": -30.0, "normalized": 0.5 } }),
    );
    assert!(changed.iter().any(|id| id == "kylver.capture"));
}

fn halo_diameter(node: &ViewNode) -> Option<f32> {
    match node {
        ViewNode::Dot {
            props, diameter, ..
        } if props.events.key.as_deref() == Some("capture_rec_halo") => Some(*diameter),
        _ => view_children(node).iter().find_map(halo_diameter),
    }
}

fn assert_recording_pill(mgr: &mut ExtensionManager, monitor_ctx: &MonitorCtx) {
    // 1-second timer tick advances elapsed timer from 00:05 -> 00:06.
    let fired = mgr.tick_timers(Instant::now() + Duration::from_millis(1_100));
    assert!(fired.iter().any(|id| id == "kylver.capture"));

    let rec_bar = mgr
        .render_bar("kylver.capture", monitor_ctx)
        .expect("capture recording bar");
    let rec_texts = texts_in(&rec_bar);
    assert_eq!(halo_diameter(&rec_bar), Some(12.0));
    assert!(
        rec_texts.contains(&"REC 00:06"),
        "expected REC 00:06 pill text, got {rec_texts:?}"
    );
}

fn stop_recording(mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
    // Clicking stop triggers shell.capture.record_stop.
    mgr.on_action("kylver.capture", "stop_recording", Value::Null)
        .expect("stop_recording action");
    assert!(
        host.lock_state()
            .service_calls
            .iter()
            .any(|(ext, dom, m, _)| {
                ext == "kylver.capture" && *dom == ServiceDomain::Capture && m == "record_stop"
            }),
        "expected shell.capture.record_stop call"
    );
}

fn assert_capture_idle(mgr: &mut ExtensionManager) {
    // Returning to idle cancels the 1s timer so idle capture uses zero background ticks.
    let _ = mgr.deliver_event(
        "capture.changed",
        json!({
            "status": {
                "recording": false,
                "audio": "none",
                "fps": 0,
                "include_cursor": false,
                "elapsed_ms": 0,
                "frames_written": 0
            },
            "recent": [
                {
                    "kind": "recording",
                    "path": "/tmp/kylver-rec.mp4",
                    "filename": "kylver-rec.mp4",
                    "width": 1920,
                    "height": 1080,
                    "duration_ms": 6000
                }
            ]
        }),
    );
    let fired_idle = mgr.tick_timers(Instant::now() + Duration::from_millis(3_000));
    assert!(
        !fired_idle.iter().any(|id| id == "kylver.capture"),
        "capture timer must be cancelled once recording stops"
    );
}

fn assert_capture_panel(mgr: &mut ExtensionManager) {
    // Panel renders Quick Capture controls and recent capture entry.
    let panel = mgr
        .render_panel(
            "kylver.capture",
            &PanelCtx {
                width: 340.0,
                monitor_name: "DP-1".to_owned(),
                ..PanelCtx::default()
            },
        )
        .expect("capture panel render");
    let panel_texts = texts_in(&panel);
    assert!(
        panel_texts.contains(&"Screen & Video Capture"),
        "expected panel header, got {panel_texts:?}; node={panel:?}"
    );
}
