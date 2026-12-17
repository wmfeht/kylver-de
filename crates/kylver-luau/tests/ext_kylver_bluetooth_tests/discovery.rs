// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn owned_discovery_starts_and_stops_cleanly_without_clobbering_external_scan() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    bridge.clear_calls();

    check_owned_scan(&mut mgr, &bridge);
    check_external_scan(&mut mgr, &bridge);
    check_power_off_during_scan(&mut mgr, &bridge);
    check_host_close(&mut mgr, &bridge);
    check_auto_scan_and_destroy(&mut mgr, &bridge);
}

fn check_owned_scan(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel",
    );
    let calls_after_open = bridge.bt_calls();
    assert!(
        calls_after_open
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(true)),
        "opening panel must start owned discovery; calls={calls_after_open:?}"
    );
    assert!(bridge.lock_state().adapters[0].discovering);

    // Closing panel stops owned discovery.
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "close panel",
    );
    let calls_after_close = bridge.bt_calls();
    assert!(
        calls_after_close
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "closing panel must stop owned discovery; calls={calls_after_close:?}"
    );
    assert!(!bridge.lock_state().adapters[0].discovering);
}

fn check_external_scan(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.lock_state().adapters[0].discovering = true;
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    bridge.clear_calls();

    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel during external scan",
    );
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "close panel during external scan",
    );
    let external_calls = bridge.bt_calls();
    assert!(
        !external_calls.iter().any(|(m, _)| m == "set_discovery"),
        "must not start or stop pre-existing external scan; calls={external_calls:?}"
    );
    assert!(bridge.lock_state().adapters[0].discovering);
}

fn check_power_off_during_scan(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.lock_state().adapters[0].discovering = false;
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    bridge.clear_calls();

    // Open via host-driven render_bar(panel_open = true)
    let _ = mgr.render_bar(
        EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: true,
            ..MonitorCtx::default()
        },
    );
    assert!(bridge.lock_state().adapters[0].discovering);

    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_power", json!({ "checked": false })),
        "power off during owned discovery",
    );
    let power_off_calls = bridge.bt_calls();
    assert!(
        power_off_calls
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "powering off during owned discovery must stop discovery; calls={power_off_calls:?}"
    );
    assert!(
        power_off_calls
            .iter()
            .any(|(m, p)| m == "set_powered" && *p == json!(false)),
        "powering off must invoke set_powered(false); calls={power_off_calls:?}"
    );
}

fn check_host_close(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.lock_state().adapters[0].powered = true;
    bridge.lock_state().adapters[0].discovering = false;
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let _ = mgr.render_bar(
        EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: false,
            ..MonitorCtx::default()
        },
    );
    bridge.clear_calls();
    let _ = mgr.render_bar(
        EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: true,
            ..MonitorCtx::default()
        },
    );
    assert!(bridge.lock_state().adapters[0].discovering);
    bridge.clear_calls();
    let _ = mgr.render_bar(
        EXT_ID,
        &MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            panel_open: false,
            ..MonitorCtx::default()
        },
    );
    let host_close_calls = bridge.bt_calls();
    assert!(
        host_close_calls
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "host-driven panel close must stop owned discovery; calls={host_close_calls:?}"
    );
}

fn check_auto_scan_and_destroy(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    assert_ok(
        mgr.on_config_changed(EXT_ID, json!({ "auto_scan_on_open": false })),
        "disable auto_scan_on_open",
    );
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel with auto_scan_on_open=false",
    );
    assert!(
        !bridge.bt_calls().iter().any(|(m, _)| m == "set_discovery"),
        "auto_scan_on_open=false must not start discovery"
    );
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "close panel with auto_scan_on_open=false",
    );

    // destroy() stops owned discovery cleanly.
    assert_ok(
        mgr.on_config_changed(EXT_ID, json!({ "auto_scan_on_open": true })),
        "re-enable auto_scan_on_open",
    );
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel before destroy",
    );
    assert!(bridge.lock_state().adapters[0].discovering);
    bridge.clear_calls();
    assert_ok(mgr.set_enabled(EXT_ID, false), "disable/destroy extension");
    let destroy_calls = bridge.bt_calls();
    assert!(
        destroy_calls
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "destroy must stop owned discovery; calls={destroy_calls:?}"
    );
    assert!(!bridge.lock_state().adapters[0].discovering);
}

#[test]
fn panel_toggle_syncs_host_visible_cli_scan_and_destroy_edge_cases() {
    // Host-side Escape/backdrop dismissal desync regression:
    //    `panel_visible` becomes false on the host without `render_bar(panel_open = true)`.
    //    Both `toggle_panel` action and `on_ipc("toggle")` MUST sync from `{ visible }`
    //    instead of inverting stale local `state.panel_open`.
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    bridge.clear_calls();

    // Open panel via bar button -> host toggles panel_visible to true, owned discovery starts.
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "initial toggle_panel open",
    );
    assert!(bridge.lock_state().panel_visible);
    assert!(bridge.lock_state().adapters[0].discovering);

    dismiss_on_host(&mut mgr, &bridge);
    check_bar_reopen(&mut mgr, &bridge);
    dismiss_on_host(&mut mgr, &bridge);
    check_ipc_toggles(&mut mgr, &bridge);
    check_cli_scan(&mut mgr, &bridge);
    check_destroy_after_adapter_removal();
    check_destroy_on_discovery_failure();
}

fn dismiss_on_host(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    {
        let mut s = bridge.lock_state();
        s.panel_visible = false;
        s.adapters[0].discovering = false;
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    bridge.clear_calls();
}

fn check_bar_reopen(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    // Clicking the bar button again: host toggles panel_visible false -> true and returns
    // `{ panel_id, visible: true }`. Extension must sync to open and start owned discovery.
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "re-open after host dismissal",
    );
    assert!(bridge.lock_state().panel_visible);
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(true)),
        "re-opening after host dismissal must start owned discovery; calls={:?}",
        bridge.bt_calls()
    );
}

fn assert_panel_response(response: &Value, open: bool) {
    assert_eq!(response["ok"], json!(true));
    assert_eq!(response["open"], json!(open));
}

fn check_ipc_toggles(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    let ipc_reopen = assert_ok(
        mgr.on_ipc("bluetooth", "toggle", Vec::new()),
        "ipc toggle after host dismissal",
    );
    assert_panel_response(&ipc_reopen, true);
    assert!(bridge.lock_state().panel_visible);
    assert!(bridge.lock_state().adapters[0].discovering);

    // Next IPC `toggle` toggles true -> false and stops owned discovery.
    bridge.clear_calls();
    let ipc_close = assert_ok(
        mgr.on_ipc("bluetooth", "toggle", Vec::new()),
        "ipc toggle close",
    );
    assert_panel_response(&ipc_close, false);
    assert!(!bridge.lock_state().panel_visible);
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "closing via ipc toggle must stop owned discovery; calls={:?}",
        bridge.bt_calls()
    );
}

fn check_cli_scan(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    // CLI/IPC-initiated scan (`on_ipc("scan", ["on"])`) must NOT be owned by the popup,
    //    so opening and closing the popup must leave the CLI scan running.
    bridge.clear_calls();
    let cli_scan = assert_ok(
        mgr.on_ipc("bluetooth", "scan", vec![json!("on")]),
        "cli scan on",
    );
    assert_eq!(cli_scan["ok"], json!(true));
    assert_eq!(cli_scan["discovering"], json!(true));
    bridge.clear_calls();

    let ipc_open = assert_ok(mgr.on_ipc("bluetooth", "open", Vec::new()), "ipc open");
    assert_panel_response(&ipc_open, true);
    let ipc_close_after_cli = assert_ok(mgr.on_ipc("bluetooth", "close", Vec::new()), "ipc close");
    assert_panel_response(&ipc_close_after_cli, false);
    assert!(
        !bridge.bt_calls().iter().any(|(m, _)| m == "set_discovery"),
        "closing popup must not stop CLI-initiated scan; calls={:?}",
        bridge.bt_calls()
    );
    assert!(bridge.lock_state().adapters[0].discovering);
}

fn check_destroy_after_adapter_removal() {
    let bridge_empty = Arc::new(BluetoothMockBridge::default());
    let mut mgr_empty = load_bluetooth_manager(Arc::clone(&bridge_empty));
    assert_ok(
        mgr_empty.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel before adapter removal",
    );
    bridge_empty.lock_state().adapters.clear();
    let _ = mgr_empty.deliver_event("bluetooth.changed", bridge_empty.snapshot());
    bridge_empty.clear_calls();
    assert_ok(
        mgr_empty.set_enabled(EXT_ID, false),
        "destroy with empty adapters",
    );
    assert!(
        !bridge_empty
            .bt_calls()
            .iter()
            .any(|(m, _)| m == "set_discovery"),
        "destroy with empty adapters must not call set_discovery"
    );
}

fn check_destroy_on_discovery_failure() {
    let bridge_err = Arc::new(BluetoothMockBridge::default());
    let mut mgr_err = load_bluetooth_manager(Arc::clone(&bridge_err));
    assert_ok(
        mgr_err.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel before failing destroy",
    );
    bridge_err.lock_state().fail_set_discovery = true;
    bridge_err.clear_calls();
    assert_ok(
        mgr_err.set_enabled(EXT_ID, false),
        "destroy when set_discovery fails",
    );
    assert!(
        bridge_err
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "destroy should still attempt set_discovery(false) safely"
    );
}
