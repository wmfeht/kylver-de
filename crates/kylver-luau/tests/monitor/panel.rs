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
    let Some(dp_multi) = find_slider(&panel, "multi_brightness_slider:DP-1") else {
        panic!("expected DP-1 multi-monitor slider after monitor.changed");
    };
    assert_eq!(
        dp_multi.value, 55.0,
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
fn cancelled_arrangement_drag_does_not_apply_monitor_positions() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));
    let before = render_panel_or_panic(&mut mgr, "eDP-1");
    bridge.clear_records();
    for event in [
        json!({ "phase": "down", "x": 40, "y": 60 }),
        json!({ "phase": "move", "dx": 40, "dy": 30 }),
        json!({ "phase": "up", "dx": 40, "dy": 30, "cancelled": true }),
    ] {
        dispatch_or_panic(&mut mgr, "layout_drag", event);
    }
    let after = render_panel_or_panic(&mut mgr, "eDP-1");
    assert_eq!(after, before);
    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .all(|(_, method, _)| method != "set_monitor")
    );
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
    check_resolution_and_refresh(&s);

    check_scale_and_rotation(&s);
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("x").is_some()
            && p.get("y").is_some()
    }));
    assert!(
        s.ui_commands
            .iter()
            .any(|cmd| matches!(cmd, UiCommand::ClosePanel { .. })),
        "Escape when rotation menu is closed must close the monitor panel"
    );
}

fn check_display_sections(mgr: &mut ExtensionManager) {
    // Verify all existing C03 panel sections remain rendered cleanly.
    let panel = render_panel_or_panic(mgr, "eDP-1");
    let texts = collect_texts(&panel);
    for expected in [
        "Built-in Laptop",
        "Text Size",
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
            "expected C03 section '{expected}' in panel, got {texts:?}"
        );
    }
    assert!(has_key(&panel, "monitor_layout_canvas"));
}

fn check_resolution_and_refresh(s: &MonitorMockState) {
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("width") == Some(&json!(1920))
            && p.get("height") == Some(&json!(1200))
    }));
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("refresh_mhz") == Some(&json!(60_000))
    }));
}

fn check_scale_and_rotation(s: &MonitorMockState) {
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("scale_120") == Some(&json!(150))
    }));
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("transform") == Some(&json!(1))
    }));
}
