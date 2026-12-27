// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn monitor_changed_and_toggle_panel_sync_state() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Reactive `monitor.changed` updates sysfs brightness & Night Light without clobbering DDC/CI.
    let _ = mgr.deliver_event(
        "monitor.changed",
        json!({
            "display_backlight": {
                "available": true,
                "percent": 44,
                "device": "intel_backlight"
            },
            "kbd_backlight": {
                "available": false,
                "percent": 0
            },
            "night_light_enabled": true,
            "night_light_kelvin": 3200
        }),
    );

    let panel = render_panel_or_panic(&mut mgr, "eDP-1");
    let Some(edp_slider) = find_slider(&panel, "brightness_slider:eDP-1") else {
        panic!("expected eDP-1 brightness slider after monitor.changed");
    };
    assert_eq!(edp_slider.value, 44.0);
    let Some(dp_slider) = find_slider(&panel, "brightness_slider:DP-1") else {
        panic!("expected DP-1 brightness slider after monitor.changed");
    };
    assert_eq!(
        dp_slider.value, 55.0,
        "display_backlight update must not overwrite external DDC/CI brightness"
    );
    let Some(nl_slider) = find_slider(&panel, "night_light_temp_slider") else {
        panic!("expected Night Light slider enabled after monitor.changed");
    };
    assert_eq!(nl_slider.value, 3200.0);

    // toggle_panel & on_ipc("toggle") sync panel_open from res.visible returned by shell.ui.toggle_panel.
    bridge.clear_records();
    let ipc_open = match mgr.on_ipc("kylver.monitor", "toggle", vec![json!("DP-1")]) {
        Ok(val) => val,
        Err(err) => panic!("on_ipc(toggle) failed: {err}"),
    };
    assert_eq!(ipc_open.get("ok"), Some(&json!(true)));
    assert_eq!(ipc_open.get("visible"), Some(&json!(true)));

    let ipc_close = match mgr.on_ipc("kylver.monitor", "toggle", vec![]) {
        Ok(val) => val,
        Err(err) => panic!("second on_ipc(toggle) failed: {err}"),
    };
    assert_eq!(ipc_close.get("visible"), Some(&json!(false)));

    dispatch_or_panic(&mut mgr, "toggle_panel", json!({ "monitor": "eDP-1" }));
    let s = bridge.lock_state();
    assert_eq!(
        s.ui_commands
            .iter()
            .filter(|cmd| matches!(cmd, UiCommand::TogglePanel { .. }))
            .count(),
        3
    );
}

#[test]
fn empty_canvas_and_orphan_drag_events_do_not_move_displays() {
    assert_no_layout_change([
        json!({ "phase": "move", "dx": 30, "dy": 10 }),
        json!({ "phase": "up", "dx": 30, "dy": 10 }),
        json!({ "phase": "down", "x": 2, "y": 2 }),
        json!({ "phase": "move", "dx": 40, "dy": 58 }),
        json!({ "phase": "up", "dx": 40, "dy": 58 }),
    ]);
}

#[test]
fn releasing_at_the_origin_restores_the_preview_without_writing() {
    assert_no_layout_change([
        json!({ "phase": "down", "x": 40, "y": 60 }),
        json!({ "phase": "move", "dx": 40, "dy": 30 }),
        json!({ "phase": "up", "dx": 0, "dy": 0 }),
    ]);
}

#[test]
fn changing_a_display_invalidates_pending_drag_events() {
    for (field, value) in [
        ("name", json!("eDP-2")),
        ("y", json!(400)),
        ("serial", json!("replacement")),
        ("enabled", json!(false)),
    ] {
        let mut replacement = laptop();
        replacement[field] = value;
        check_invalidated_drag(replacement);
    }
}

fn check_invalidated_drag(replacement: serde_json::Value) {
    let name = replacement["name"].as_str().expect("connector");
    for phase in ["up", "cancel"] {
        let bridge = Arc::new(MonitorMockBridge::new(
            MonitorMockState::mixed_three_outputs(),
        ));
        let mut mgr = load_monitor_extension(Arc::clone(&bridge));
        dispatch_or_panic(
            &mut mgr,
            "layout_drag",
            json!({ "phase": "down", "x": 40, "y": 60 }),
        );
        let _ = mgr.deliver_event(
            "compositor.changed",
            json!({ "outputs": [replacement, studio_display(), projector()] }),
        );
        let before = render_panel_or_panic(&mut mgr, name);
        assert!(has_key(&before, &format!("select_monitor:{name}")));
        for event in ["move", phase] {
            dispatch_or_panic(
                &mut mgr,
                "layout_drag",
                json!({ "phase": event, "dx": 30, "dy": 20 }),
            );
            assert_eq!(monitor_writes(&bridge.lock_state()).next(), None);
            assert!(render_panel_or_panic(&mut mgr, name) == before);
        }
    }
}

#[test]
fn cancelled_arrangement_drag_does_not_apply_monitor_positions() {
    assert_no_layout_change([
        json!({ "phase": "down", "x": 40, "y": 60 }),
        json!({ "phase": "move", "dx": 40, "dy": 30 }),
        json!({ "phase": "up", "dx": 40, "dy": 30, "cancelled": true }),
    ]);
}

fn assert_no_layout_change(events: impl IntoIterator<Item = Value>) {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));
    let before = render_panel_or_panic(&mut mgr, "eDP-1");
    bridge.clear_records();
    for event in events {
        dispatch_or_panic(&mut mgr, "layout_drag", event);
    }
    assert_eq!(monitor_writes(&bridge.lock_state()).next(), None);
    let after = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(after == before, "arrangement preview changed");
}

#[test]
fn existing_resolution_refresh_scale_rotation_and_layout_map_regression_free() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    check_display_sections(&mut mgr);

    // Open rotation menu via keyboard 'r' and verify rotation menu renders; Escape closes menu first.
    dispatch_or_panic(&mut mgr, "panel_key", json!({ "key": "r", "ctrl": false }));
    let panel_rot = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(has_key(&panel_rot, "rotation_menu"));

    bridge.clear_records();
    dispatch_or_panic(
        &mut mgr,
        "set_resolution",
        json!({ "width": 1920, "height": 1200 }),
    );
    dispatch_or_panic(&mut mgr, "set_refresh", json!({ "refresh_mhz": 60_000 }));
    dispatch_or_panic(&mut mgr, "set_scale", json!({ "scale_120": 150 }));
    dispatch_or_panic(&mut mgr, "set_rotation", json!({ "transform": 1 }));
    dispatch_or_panic(
        &mut mgr,
        "layout_drag",
        json!({ "phase": "down", "x": 40, "y": 60 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "layout_drag",
        json!({ "phase": "move", "dx": 20, "dy": 0 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "layout_drag",
        json!({ "phase": "up", "dx": 20, "dy": 0 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "panel_key",
        json!({ "key": "escape", "ctrl": false }),
    );

    let s = bridge.lock_state();
    check_monitor_writes(&s);
    assert!(
        s.ui_commands
            .iter()
            .any(|cmd| matches!(cmd, UiCommand::ClosePanel { .. })),
        "Escape when rotation menu is closed must close the monitor panel"
    );
    drop(s);

    let reopened = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(
        !has_key(&reopened, "monitor_layout_canvas"),
        "reopening after Escape close must collapse Display details"
    );
    assert!(!has_key(&reopened, "rotation_menu"));
}

fn check_display_sections(mgr: &mut ExtensionManager) {
    let collapsed = render_panel_or_panic(mgr, "eDP-1");
    let collapsed_texts = collect_texts(&collapsed);
    for expected in [
        "Displays",
        "Brightness",
        "Built-in Laptop",
        "All Displays",
        "Night Light",
        "Text size",
        "Display details",
    ] {
        assert!(
            collapsed_texts.iter().any(|t| t == expected),
            "expected '{expected}' in collapsed panel, got {collapsed_texts:?}"
        );
    }
    assert!(!has_key(&collapsed, "monitor_layout_canvas"));

    dispatch_or_panic(mgr, "toggle_details", json!({}));
    let panel = render_panel_or_panic(mgr, "eDP-1");
    let texts = collect_texts(&panel);
    for expected in [
        "Scale",
        "Resolution",
        "Refresh Rate",
        "Display Enabled",
        "Extend",
        "Mirror",
        "Arrangement",
    ] {
        assert!(
            texts.iter().any(|t| t == expected),
            "expected '{expected}' in expanded details, got {texts:?}"
        );
    }
    assert!(has_key(&panel, "monitor_layout_canvas"));
}

fn monitor_writes(state: &MonitorMockState) -> impl Iterator<Item = &Value> {
    state
        .service_calls
        .iter()
        .filter(|(dom, method, _)| *dom == ServiceDomain::Compositor && method == "set_monitor")
        .map(|(_, _, params)| params)
}

fn check_monitor_writes(state: &MonitorMockState) {
    assert!(monitor_writes(state).any(|p| p["width"] == 1920 && p["height"] == 1200));
    assert!(monitor_writes(state).any(|p| p["refresh_mhz"] == 60_000));
    assert!(monitor_writes(state).any(|p| p["scale_120"] == 150));
    assert!(monitor_writes(state).any(|p| p["transform"] == 1));
    assert!(monitor_writes(state).any(|p| p["x"].is_number() && p["y"].is_number()));
}
