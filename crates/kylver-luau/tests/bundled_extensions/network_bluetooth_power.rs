// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn bluetooth_extension_lifecycle_bar_panel_actions_events_ipc_and_destroy() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());
    assert_bluetooth_devices(&mut mgr);
    manage_devices(&mut mgr, &bridge);
    check_battery_event(&mut mgr, &bridge);

    mgr.dispatch_action("kylver.bluetooth", "panel_key", json!({ "key": "Escape" }))
        .expect("bluetooth panel_key Escape");

    mgr.dispatch_action(
        "kylver.bluetooth",
        "toggle_power",
        json!({ "checked": false }),
    )
    .expect("toggle_power off");
    assert!(!bridge.lock_state().bt_powered);

    assert_eq!(
        mgr.diagnostics("kylver.bluetooth").expect("bt diag").errors,
        0
    );
    mgr.set_enabled("kylver.bluetooth", false)
        .expect("destroy kylver.bluetooth");
    assert_eq!(
        mgr.extension_status("kylver.bluetooth"),
        Some(&ExtensionStatus::Disabled)
    );
}

fn assert_bluetooth_devices(mgr: &mut ExtensionManager) {
    let mon_ctx = default_test_monitor_ctx(false);
    let panel_ctx = default_test_panel_ctx("kylver.bluetooth");

    let bar_node = mgr
        .render_bar("kylver.bluetooth", &mon_ctx)
        .expect("kylver.bluetooth must render bar widget");
    assert_not_error_badge("kylver.bluetooth", &bar_node);
    let bar_texts = texts_in(&bar_node);
    assert!(
        bar_texts.contains(&"85%"),
        "expected connected headphones 85% battery badge, got {bar_texts:?}"
    );

    let panel_node = mgr
        .render_panel("kylver.bluetooth", &panel_ctx)
        .expect("kylver.bluetooth must render panel");
    assert_not_error_badge("kylver.bluetooth", &panel_node);
    let initial_nodes = count_nodes(&panel_node);
    assert!(initial_nodes >= 8);
    // Repeated render without state changes must produce identical deterministic node counts.
    let panel_node_again = mgr
        .render_panel("kylver.bluetooth", &panel_ctx)
        .expect("kylver.bluetooth deterministic rerender");
    assert_eq!(count_nodes(&panel_node_again), initial_nodes);

    let collapsed_texts = texts_in(&panel_node);
    for expected in ["Sony WH-1000XM5", "Keychron K3", "1 nearby"] {
        assert!(
            collapsed_texts.iter().any(|t| t.contains(expected)),
            "expected '{expected}' in collapsed bluetooth panel, got {collapsed_texts:?}"
        );
    }

    mgr.dispatch_action("kylver.bluetooth", "toggle_paired_section", Value::Null)
        .expect("expand paired section");
    mgr.dispatch_action("kylver.bluetooth", "toggle_available_section", Value::Null)
        .expect("expand available section");
    let expanded_node = mgr
        .render_panel("kylver.bluetooth", &panel_ctx)
        .expect("expanded bluetooth panel");
    let panel_texts = texts_in(&expanded_node);
    for expected in ["Sony WH-1000XM5", "Keychron K3", "JBL Flip 6"] {
        assert!(
            panel_texts.iter().any(|t| t.contains(expected)),
            "expected '{expected}' in bluetooth panel, got {panel_texts:?}"
        );
    }
}

fn manage_devices(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // Actions: scan, connect paired keyboard, disconnect headphones, pair & remove speaker, power toggle.
    mgr.dispatch_action("kylver.bluetooth", "toggle_scan", Value::Null)
        .expect("toggle_scan");
    assert!(bridge.lock_state().bt_discovering);

    mgr.dispatch_action(
        "kylver.bluetooth",
        "connect_device",
        json!({ "address": "AA:BB:CC:11:22:44" }),
    )
    .expect("connect_device");
    mgr.dispatch_action(
        "kylver.bluetooth",
        "disconnect_device",
        json!({ "address": "AA:BB:CC:11:22:33" }),
    )
    .expect("disconnect_device");
    mgr.dispatch_action(
        "kylver.bluetooth",
        "pair_device",
        json!({ "address": "AA:BB:CC:11:22:55" }),
    )
    .expect("pair_device");
    mgr.dispatch_action(
        "kylver.bluetooth",
        "remove_device",
        json!({ "address": "AA:BB:CC:11:22:55" }),
    )
    .expect("remove_device");
    assert_eq!(bridge.lock_state().bt_devices.len(), 2);
}

fn check_battery_event(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // Event + IPC + panel key + destroy lifecycle: push a changed battery snapshot via event.
    if let Some(obj) = bridge.lock_state().bt_devices[0].as_object_mut() {
        obj.insert("battery_pct".to_owned(), json!(72));
    }
    let updated_snap = bridge.lock_state().bluetooth_snapshot();
    let notified = mgr.deliver_event("bluetooth.changed", updated_snap);
    assert!(notified.iter().any(|id| id == "kylver.bluetooth"));

    let ipc_status = mgr
        .on_ipc("kylver.bluetooth", "status", Vec::new())
        .expect("bluetooth ipc status");
    assert!(ipc_status.is_object());
}

#[test]
fn network_vpn_and_power_charge_limit_profiles_lifecycle() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    switch_vpns(&mut mgr, &bridge);
    check_charge_limit_and_lock(&mut mgr, &bridge);
    remove_charge_limit_support(&mut mgr, &bridge);
}

fn switch_vpns(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // 1. Network VPN rendering + connect/disconnect mutations.
    mgr.dispatch_action("kylver.network", "toggle_vpn_section", json!({}))
        .expect("expand VPN section");
    let net_panel = mgr
        .render_panel("kylver.network", &default_test_panel_ctx("kylver.network"))
        .expect("network panel with VPNs");
    assert_not_error_badge("kylver.network", &net_panel);
    let net_texts = texts_in(&net_panel);
    assert!(
        net_texts.iter().any(|t| t.contains("Office WireGuard"))
            && net_texts.iter().any(|t| t.contains("Home OpenVPN")),
        "expected WireGuard and OpenVPN rows in expanded VPN section, got {net_texts:?}"
    );

    mgr.dispatch_action(
        "kylver.network",
        "vpn_connect",
        json!({ "uuid": "ovpn-home" }),
    )
    .expect("vpn_connect ovpn-home");
    mgr.dispatch_action(
        "kylver.network",
        "vpn_disconnect",
        json!({ "uuid": "wg-office" }),
    )
    .expect("vpn_disconnect wg-office");
    {
        let s = bridge.lock_state();
        let wg_active = s
            .vpns
            .iter()
            .find(|v| v["uuid"] == "wg-office")
            .and_then(|v| v["active"].as_bool());
        let ovpn_active = s
            .vpns
            .iter()
            .find(|v| v["uuid"] == "ovpn-home")
            .and_then(|v| v["active"].as_bool());
        assert_eq!(wg_active, Some(false));
        assert_eq!(ovpn_active, Some(true));
    }
}

fn check_charge_limit_and_lock(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // 2. Power charge_limit supported profile + session_action dispatch.
    let power_panel_supported = mgr
        .render_panel("kylver.power", &default_test_panel_ctx("kylver.power"))
        .expect("power panel supported charge limit");
    assert_not_error_badge("kylver.power", &power_panel_supported);
    let supported_texts = texts_in(&power_panel_supported);
    assert!(
        supported_texts
            .iter()
            .any(|t| t.contains("Battery Saver") || t.contains("Charge Limit")),
        "expected Battery Saver / Charge Limit controls when supported, got {supported_texts:?}"
    );
    assert!(
        !supported_texts
            .iter()
            .any(|t| *t == "Session" || *t == "Lock" || *t == "Shut Down"),
        "Power panel must not include Session controls, got {supported_texts:?}"
    );

    bridge.lock_state().service_calls.clear();
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "lock" }),
    )
    .expect("stale session_action ignored");
    assert!(
        !bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(ext, dom, m, _)| {
                ext == "kylver.power" && *dom == ServiceDomain::Power && m == "session_action"
            }),
        "kylver.power must ignore removed session_action dispatches"
    );
}

fn remove_charge_limit_support(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // 3. Power charge_limit unsupported profile hides Battery Saver controls cleanly.
    bridge.lock_state().charge_limit_supported = false;
    let unsupported_snap = bridge.lock_state().power_snapshot();
    let _ = mgr.deliver_event("power.changed", unsupported_snap);
    let power_panel_unsupported = mgr
        .render_panel("kylver.power", &default_test_panel_ctx("kylver.power"))
        .expect("power panel unsupported charge limit");
    assert_not_error_badge("kylver.power", &power_panel_unsupported);
    let unsupported_texts = texts_in(&power_panel_unsupported);
    assert!(
        !unsupported_texts.iter().any(|t| t.contains("Charge Limit")),
        "unsupported hardware must hide Charge Limit section cleanly, got {unsupported_texts:?}"
    );
}
