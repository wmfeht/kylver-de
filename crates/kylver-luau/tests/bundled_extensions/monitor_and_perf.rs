// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn multi_monitor_render_bar_preserves_open_panel_state_and_timers() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(host.clone());
    let load_errors = mgr.discover_and_load();
    assert!(load_errors.is_empty(), "load errors: {load_errors:?}");

    let displays = PanelDisplays::new();
    displays.check_tray_menu(&mut mgr);
    displays.check_network_timer(&mut mgr, &host);
    displays.check_power_toggle(&mut mgr);
}

struct PanelDisplays {
    dp1_open: MonitorCtx,
    dp1_closed: MonitorCtx,
    dp2_closed: MonitorCtx,
    panel_ctx: PanelCtx,
}

impl PanelDisplays {
    fn new() -> Self {
        let dp1_open = MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: true,
            ..MonitorCtx::default()
        };
        let dp1_closed = MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: false,
            ..MonitorCtx::default()
        };
        let dp2_closed = MonitorCtx {
            monitor_name: "DP-2".to_owned(),
            panel_open: false,
            ..MonitorCtx::default()
        };
        let panel_ctx = PanelCtx {
            monitor_name: "DP-1".to_owned(),
            ..PanelCtx::default()
        };
        Self {
            dp1_open,
            dp1_closed,
            dp2_closed,
            panel_ctx,
        }
    }

    fn check_tray_menu(&self, mgr: &mut ExtensionManager) {
        mgr.dispatch_action(
            "kylver.tray",
            "item_context_menu",
            json!({
                "id": ":1.42/StatusNotifierItem",
                "item_id": "discord",
                "title": "Discord",
                "has_menu": true
            }),
        )
        .expect("open tray dbusmenu");
        let _ = mgr
            .render_bar("kylver.tray", &self.dp1_open)
            .expect("tray bar DP-1 open");
        let _ = mgr
            .render_bar("kylver.tray", &self.dp2_closed)
            .expect("tray bar DP-2 closed");

        let tray_panel_while_dp1_open = mgr
            .render_panel("kylver.tray", &self.panel_ctx)
            .expect("tray dbusmenu preserved across DP-2 render");
        assert_not_error_badge("kylver.tray", &tray_panel_while_dp1_open);
        let menu_texts = texts_in(&tray_panel_while_dp1_open);
        assert!(
            menu_texts.contains(&"Open Discord") && menu_texts.contains(&"Quit"),
            "expected DBusMenu to remain open after DP-2 render_bar, got {menu_texts:?}"
        );

        // Once DP-1 also closes, menu state clears cleanly back to Manage Tray.
        let _ = mgr
            .render_bar("kylver.tray", &self.dp1_closed)
            .expect("tray bar DP-1 closed");
        let tray_panel_after_close = mgr
            .render_panel("kylver.tray", &self.panel_ctx)
            .expect("tray manage fallback after close");
        let manage_texts = texts_in(&tray_panel_after_close);
        assert!(
            manage_texts.contains(&"System Tray"),
            "expected cleared menu to fall back to System Tray manager, got {manage_texts:?}"
        );
    }

    fn check_network_timer(&self, mgr: &mut ExtensionManager, host: &RealisticMockHostBridge) {
        let _ = mgr
            .render_bar("kylver.network", &self.dp1_open)
            .expect("network bar DP-1 open");
        let _ = mgr
            .render_bar("kylver.network", &self.dp2_closed)
            .expect("network bar DP-2 closed");

        let stats_calls_before = network_stats_calls(host);

        let fired = mgr.tick_timers(Instant::now() + Duration::from_millis(2_000));
        assert!(
            fired.iter().any(|id| id == "kylver.network"),
            "expected network.stats_tick timer to survive DP-2 render_bar"
        );

        let stats_calls_after = network_stats_calls(host);

        assert!(
            stats_calls_after > stats_calls_before,
            "expected live stats query on timer tick while DP-1 panel is open"
        );

        // Closing DP-1 cancels the stats timer so idle network extension stops polling.
        let _ = mgr
            .render_bar("kylver.network", &self.dp1_closed)
            .expect("network bar DP-1 closed");
        let fired_after_close = mgr.tick_timers(Instant::now() + Duration::from_millis(5_000));
        assert!(
            !fired_after_close.iter().any(|id| id == "kylver.network"),
            "network stats timer must be cancelled once all monitors close the panel"
        );
    }

    fn check_power_toggle(&self, mgr: &mut ExtensionManager) {
        let power_dp1 = mgr
            .render_bar("kylver.power", &self.dp1_open)
            .expect("power bar DP-1 open");
        assert!(matches!(
            power_dp1,
            ViewNode::BarIconButton { active: true, .. }
        ));
        let power_dp2 = mgr
            .render_bar("kylver.power", &self.dp2_closed)
            .expect("power bar DP-2 closed");
        assert!(matches!(
            power_dp2,
            ViewNode::BarIconButton { active: false, .. }
        ));
        // Toggling via IPC while DP-1 is open closes the panel (proving DP-2 didn't clobber panel_open to false).
        let toggle_res = mgr
            .on_ipc("kylver.power", "toggle", Vec::new())
            .expect("power ipc toggle");
        assert_eq!(toggle_res["open"], Value::Bool(false));
    }
}

fn network_stats_calls(host: &RealisticMockHostBridge) -> usize {
    host.lock_state()
        .service_calls
        .iter()
        .filter(|(ext, dom, method, _)| {
            ext == "kylver.network" && *dom == ServiceDomain::Network && method == "stats"
        })
        .count()
}

#[test]
fn perf_and_monitor_bundled_extensions_render_and_dispatch_actions() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "bundled extensions must load cleanly: {load_errors:?}"
    );

    let mon_ctx = MonitorCtx {
        width: 2560,
        height: 1440,
        ..default_test_monitor_ctx(false)
    };
    assert_perf_bar(&mut mgr, &mon_ctx);
    assert_monitor_controls(&mut mgr, &mon_ctx);
    adjust_display_settings(&mut mgr);
    assert_display_settings(&bridge);
}

fn assert_perf_bar(mgr: &mut ExtensionManager, mon_ctx: &MonitorCtx) {
    // 1. kylver.perf renders FPS and CPU% from CompositorSnapshot.
    let perf_bar = mgr
        .render_bar("kylver.perf", mon_ctx)
        .expect("kylver.perf bar node");
    let perf_texts = texts_in(&perf_bar);
    assert!(
        perf_texts.iter().any(|t| t.contains("144 FPS")),
        "expected FPS text, got {perf_texts:?}"
    );
    assert!(
        perf_texts.iter().any(|t| t.contains("3.4%")),
        "expected CPU% text, got {perf_texts:?}"
    );
}

#[test]
fn perf_single_metric_keeps_its_name_and_unit_after_config_changes() {
    let mut mgr = bundled_manager(Arc::new(RealisticMockHostBridge::default()));
    assert!(mgr.discover_and_load().is_empty());
    let horizontal = default_test_monitor_ctx(false);
    assert_perf_bar(&mut mgr, &horizontal);
    let vertical = MonitorCtx {
        vertical: true,
        bar_position: "left".to_owned(),
        bar_thickness: 32.0,
        ..default_test_monitor_ctx(false)
    };
    for ctx in [horizontal, vertical] {
        for (disabled, expected) in [("show_fps", "CPU 3.4%"), ("show_cpu", "144 FPS")] {
            mgr.on_config_changed("kylver.perf", json!({ (disabled): false }))
                .expect("change perf settings");
            let bar = mgr.render_bar("kylver.perf", &ctx).expect("single metric");
            assert_eq!(texts_in(&bar).join(" ").replace('\n', " "), expected);
        }
        mgr.on_config_changed("kylver.perf", json!({"show_cpu": false, "show_fps": false}))
            .expect("disable both metrics");
        assert!(mgr.render_bar("kylver.perf", &ctx).is_none());
    }
}

fn assert_monitor_controls(mgr: &mut ExtensionManager, mon_ctx: &MonitorCtx) {
    // 2. kylver.monitor renders bar icon + panel with Scale, Resolution, Refresh Rate, Arrangement.
    let monitor_bar = mgr
        .render_bar("kylver.monitor", mon_ctx)
        .expect("kylver.monitor bar node");
    assert!(count_nodes(&monitor_bar) >= 1);

    let panel_ctx = PanelCtx {
        panel_id: Some("kylver.monitor".to_owned()),
        monitor_name: "DP-1".to_owned(),
        width: 340.0,
        max_height: 540.0,
        font_scale: 1.0,
        reduce_motion: false,
    };
    let monitor_panel = mgr
        .render_panel("kylver.monitor", &panel_ctx)
        .expect("kylver.monitor panel node");
    let panel_texts = texts_in(&monitor_panel);
    for expected in [
        "Displays",
        "Brightness",
        "Studio Display DP-1",
        "All Displays",
        "Night Light",
        "Text size",
        "Display details",
    ] {
        assert!(
            panel_texts.contains(&expected),
            "expected '{expected}' in kylver.monitor panel, got {panel_texts:?}"
        );
    }

    mgr.on_action("kylver.monitor", "toggle_details", json!({}))
        .expect("expand display details");
    let expanded_panel = mgr
        .render_panel("kylver.monitor", &panel_ctx)
        .expect("expanded kylver.monitor panel node");
    let expanded_texts = texts_in(&expanded_panel);
    for expected in ["Scale", "Resolution", "Refresh Rate", "Arrangement"] {
        assert!(
            expanded_texts.contains(&expected),
            "expected '{expected}' in expanded kylver.monitor panel, got {expanded_texts:?}"
        );
    }
}

fn adjust_display_settings(mgr: &mut ExtensionManager) {
    // 3. Actions forward cleanly to shell.compositor.set_monitor, night_light_set, brightness_set,
    //    and shell.theme.set_text_size.
    mgr.on_action(
        "kylver.monitor",
        "set_scale",
        json!({ "monitor": "DP-1", "scale": 1.25, "scale_120": 150 }),
    )
    .expect("set_scale action");
    mgr.on_action("kylver.monitor", "text_size_commit", json!({ "value": 5 }))
        .expect("text_size_commit action");
    mgr.on_action(
        "kylver.monitor",
        "brightness_commit",
        json!({ "value": 64 }),
    )
    .expect("brightness_commit action");
    mgr.on_action(
        "kylver.monitor",
        "night_light_toggle",
        json!({ "checked": true }),
    )
    .expect("night_light_toggle action");
    mgr.on_action(
        "kylver.monitor",
        "night_light_temp_commit",
        json!({ "value": 3400 }),
    )
    .expect("night_light_temp_commit action");
}

fn monitor_calls<'a>(
    state: &'a mock_host::MockHostState,
    domain: ServiceDomain,
    method: &'a str,
) -> impl Iterator<Item = &'a Value> {
    state
        .service_calls
        .iter()
        .filter(move |(ext, dom, name, _)| {
            ext == "kylver.monitor" && *dom == domain && name == method
        })
        .map(|(_, _, _, params)| params)
}

fn assert_display_settings(bridge: &RealisticMockHostBridge) {
    let state = bridge.lock_state();
    let compositor = ServiceDomain::Compositor;
    assert!(
        monitor_calls(&state, compositor, "set_monitor")
            .next()
            .is_some()
    );
    assert!(
        monitor_calls(&state, compositor, "brightness_set")
            .any(|params| *params == json!([64, "DP-1"]))
    );
    assert!(
        monitor_calls(&state, compositor, "night_light_set").any(|params| {
            params.get("enabled") == Some(&json!(true))
                && params.get("temperature_k") == Some(&json!(3400))
        })
    );
    assert!(
        monitor_calls(&state, ServiceDomain::Theme, "set_text_size")
            .next()
            .is_some()
    );
}

#[test]
fn audio_and_monitor_wheel_actions_follow_positive_up_convention() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());
    check_volume_wheel(&mut mgr, &bridge);
    check_brightness_wheel(&mut mgr, &bridge);
}

fn check_volume_wheel(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // 1. Audio wheel UP (`steps_y = +1`, `direction = "up"`) increases volume; DOWN decreases it.
    let vol_before = bridge.lock_state().sink_volume;
    mgr.on_action(
        "kylver.audio",
        "wheel_volume",
        json!({ "dx": 0.0, "dy": 15.0, "delta_y": 15.0, "steps_y": 1, "step_y": 1, "direction": "up" }),
    )
    .expect("audio wheel up");
    let vol_after_up = bridge.lock_state().sink_volume;
    assert!(
        vol_after_up > vol_before + 0.01,
        "wheel UP must increase audio volume: before={vol_before}, after_up={vol_after_up}"
    );

    mgr.on_action(
        "kylver.audio",
        "wheel_volume",
        json!({ "dx": 0.0, "dy": -15.0, "delta_y": -15.0, "steps_y": -1, "step_y": -1, "direction": "down" }),
    )
    .expect("audio wheel down");
    let vol_after_down = bridge.lock_state().sink_volume;
    assert!(
        (vol_after_down - vol_before).abs() < 1e-3,
        "wheel DOWN must return audio volume to baseline: before={vol_before}, after_down={vol_after_down}"
    );
}

fn check_brightness_wheel(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // 2. Monitor brightness wheel UP (`steps_y = +1`) sends positive delta; DOWN sends negative delta.
    mgr.on_action(
        "kylver.monitor",
        "bar_wheel",
        json!({ "dx": 0.0, "dy": 15.0, "delta_y": 15.0, "steps_y": 1, "step_y": 1, "direction": "up" }),
    )
    .expect("monitor wheel up");
    mgr.on_action(
        "kylver.monitor",
        "bar_wheel",
        json!({ "dx": 0.0, "dy": -15.0, "delta_y": -15.0, "steps_y": -1, "step_y": -1, "direction": "down" }),
    )
    .expect("monitor wheel down");

    let state = bridge.lock_state();

    let deltas: Vec<i64> = monitor_calls(&state, ServiceDomain::Compositor, "brightness_adjust")
        .filter_map(|params| params.get("delta").and_then(Value::as_i64))
        .collect();

    assert_eq!(
        deltas,
        vec![5, -5],
        "monitor bar_wheel UP must emit +5 and DOWN must emit -5, got {deltas:?}"
    );
}

#[test]
fn monitor_extension_multi_output_ddc_brightness_night_light_and_head_toggles() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    // Push a 3-output CompositorSnapshot with mixed sysfs, DDC/CI, and unavailable brightness,
    // plus active Auto Solar Night Light yielded on DP-1.
    let multi_snap = multi_output_snapshot();
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());

    let panel_ctx = PanelCtx {
        panel_id: Some("kylver.monitor".to_owned()),
        monitor_name: "eDP-1".to_owned(),
        width: 340.0,
        max_height: 760.0,
        font_scale: 1.0,
        reduce_motion: false,
    };
    check_laptop_panel(&mut mgr, &panel_ctx, &multi_snap);
    check_ddc_panel(&mut mgr, &panel_ctx, &multi_snap);
    change_external_display(&mut mgr, &multi_snap);
    check_projector_panel(&mut mgr, &panel_ctx, multi_snap);
    assert_external_display_calls(&bridge);
}

fn multi_output_snapshot() -> Value {
    json!({
        "outputs": display_heads(),
        "brightness_by_connector": {
            "eDP-1": { "connector": "eDP-1", "available": true, "percent": 82, "backend": { "kind": "sysfs", "device": "intel_backlight" } },
            "DP-1": { "connector": "DP-1", "available": true, "percent": 55, "backend": { "kind": "ddc-ci", "bus": 7 } },
            "HDMI-A-1": { "connector": "HDMI-A-1", "available": false, "percent": 100, "backend": { "kind": "unavailable" } }
        },
        "night_light": {
            "enabled": true,
            "active": true,
            "mode": "auto-solar",
            "effective_kelvin": 3600,
            "target_night_kelvin": 3600,
            "hardware_ctm_active": true,
            "yielded_outputs": ["DP-1"]
        }
    })
}

fn display_heads() -> Value {
    json!([
        {
            "name": "eDP-1",
            "description": "Built-in Laptop",
            "internal": true,
            "focused": true,
            "enabled": true,
            "width": 2880,
            "height": 1800,
            "refresh_mhz": 120000,
            "scale_120": 180,
            "x": 0,
            "y": 0,
            "transform": 0,
            "gamma_controlled": false
        },
        {
            "name": "DP-1",
            "description": "External 4K DDC",
            "internal": false,
            "focused": false,
            "enabled": true,
            "width": 3840,
            "height": 2160,
            "refresh_mhz": 144000,
            "scale_120": 150,
            "x": 1920,
            "y": 0,
            "transform": 0,
            "gamma_controlled": true
        },
        {
            "name": "HDMI-A-1",
            "description": "Projector No-DDC",
            "internal": false,
            "focused": false,
            "enabled": true,
            "width": 1920,
            "height": 1080,
            "refresh_mhz": 60000,
            "scale_120": 120,
            "x": 4480,
            "y": 0,
            "transform": 0,
            "gamma_controlled": false
        }
    ])
}

fn check_laptop_panel(mgr: &mut ExtensionManager, panel_ctx: &PanelCtx, multi_snap: &Value) {
    // 1. Select eDP-1 (previous mock snapshot had DP-1 selected) and verify sysfs Brightness,
    //    Night Light Auto Solar, Display Enabled, and Mirror/Extend.
    mgr.on_action("kylver.monitor", "select_monitor", json!({ "index": 1 }))
        .expect("select eDP-1");
    mgr.on_action("kylver.monitor", "toggle_details", json!({}))
        .expect("expand display details");
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    let edp_panel = mgr
        .render_panel("kylver.monitor", panel_ctx)
        .expect("eDP-1 panel");
    let edp_texts = texts_in(&edp_panel);
    assert!(
        edp_texts.contains(&"Brightness"),
        "eDP-1 panel must show Brightness section, got {edp_texts:?}"
    );
    assert!(edp_texts.contains(&"82%"));
    assert_auto_solar(&edp_texts);
    assert_display_modes(&edp_texts);
}

fn assert_auto_solar(edp_texts: &[&str]) {
    assert!(edp_texts.contains(&"Auto Solar"));
    assert!(edp_texts.contains(&"3600 K"));
}

fn assert_display_modes(edp_texts: &[&str]) {
    assert!(edp_texts.contains(&"Display Enabled"));
    assert!(edp_texts.contains(&"Mirror"));
    assert!(edp_texts.contains(&"Extend"));
}

fn check_ddc_panel(mgr: &mut ExtensionManager, panel_ctx: &PanelCtx, multi_snap: &Value) {
    mgr.on_action("kylver.monitor", "select_monitor", json!({ "index": 2 }))
        .expect("select DP-1");
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    let dp_panel = mgr
        .render_panel("kylver.monitor", panel_ctx)
        .expect("DP-1 panel");
    let dp_texts = texts_in(&dp_panel);
    assert!(
        dp_texts.iter().any(|t| t.contains("DDC/CI")),
        "external DDC/CI monitor must display DDC/CI metadata, got {dp_texts:?}"
    );
    assert!(
        dp_texts
            .iter()
            .any(|t| t.contains("Yielded to gamma client")),
        "gamma-controlled DP-1 must note yielded Night Light status, got {dp_texts:?}"
    );
}

fn change_external_display(mgr: &mut ExtensionManager, multi_snap: &Value) {
    // Brightness slider on DP-1 targets connector DP-1 specifically.
    mgr.on_action(
        "kylver.monitor",
        "brightness_commit",
        json!({ "value": 42 }),
    )
    .expect("DP-1 brightness_commit");
    // Head enable toggle on DP-1 sends `enabled: false` via set_monitor.
    mgr.on_action(
        "kylver.monitor",
        "set_monitor_enabled",
        json!({ "checked": false }),
    )
    .expect("DP-1 disable");
    // Mirror mode sends `mirror_of` via set_monitor (restore 3-output snapshot after mock outputs() refresh).
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    mgr.on_action(
        "kylver.monitor",
        "set_mirror_mode",
        json!({ "value": "mirror" }),
    )
    .expect("mirror mode");
}

fn check_projector_panel(mgr: &mut ExtensionManager, panel_ctx: &PanelCtx, multi_snap: Value) {
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    mgr.on_action("kylver.monitor", "select_monitor", json!({ "index": 3 }))
        .expect("select HDMI-A-1");
    let _ = mgr.deliver_event("compositor.changed", multi_snap);
    let hdmi_panel = mgr
        .render_panel("kylver.monitor", panel_ctx)
        .expect("HDMI-A-1 panel");
    let hdmi_texts = texts_in(&hdmi_panel);
    assert!(
        hdmi_texts.iter().any(|t| t == &"3 · HDMI-A-1"),
        "HDMI-A-1 row must still appear for selection, got {hdmi_texts:?}"
    );
    assert!(
        !hdmi_texts.iter().any(|t| t.starts_with("Brightness ·")),
        "unavailable brightness output must not display a Brightness backend header, got {hdmi_texts:?}"
    );
}

fn assert_external_display_calls(bridge: &RealisticMockHostBridge) {
    let state = bridge.lock_state();
    let compositor = ServiceDomain::Compositor;
    assert!(
        monitor_calls(&state, compositor, "brightness_set")
            .any(|params| *params == json!([42, "DP-1"]))
    );
    assert!(
        monitor_calls(&state, compositor, "set_monitor").any(|params| {
            params.get("name") == Some(&json!("DP-1"))
                && params.get("enabled") == Some(&json!(false))
        })
    );
    assert!(
        monitor_calls(&state, compositor, "set_monitor")
            .any(|params| params.get("mirror_of") == Some(&json!("eDP-1")))
    );
}
