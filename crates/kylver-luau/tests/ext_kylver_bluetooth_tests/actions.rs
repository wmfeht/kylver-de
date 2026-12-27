// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn actions_dispatch_power_scan_connect_disconnect_pair_trust_and_two_click_forget() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    {
        let mut s = bridge.lock_state();
        let mut paired = sample_device("11:22:33:44:55:01", "Sony WH-1000XM5");
        paired.icon = Some("audio-headphones".to_owned());
        paired.paired = true;
        paired.trusted = false;

        let mut nearby = sample_device("11:22:33:44:55:02", "Keychron K6");
        nearby.icon = Some("input-keyboard".to_owned());
        nearby.rssi = Some(-60);

        s.devices = vec![paired, nearby];
    }

    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    check_scan_and_connection(&mut mgr, &bridge);
    check_pairing(&mut mgr, &bridge);
    check_trust(&mut mgr, &bridge, &panel_ctx);
    check_forget_confirmation(&mut mgr, &bridge, &panel_ctx);
    check_power_action(&mut mgr, &bridge);
}

fn check_scan_and_connection(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_scan", Value::Null),
        "toggle_scan",
    );
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(true))
    );

    // Connect & Disconnect
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "connect_device",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "connect_device",
    );
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "connect" && *p == json!("11:22:33:44:55:01"))
    );

    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "disconnect_device",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "disconnect_device",
    );
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "disconnect" && *p == json!("11:22:33:44:55:01"))
    );
}

fn check_pairing(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "pair_device",
            json!({ "address": "11:22:33:44:55:02" }),
        ),
        "pair_device",
    );
    let pair_calls = bridge.bt_calls();
    assert!(
        pair_calls
            .iter()
            .any(|(m, p)| m == "pair" && *p == json!("11:22:33:44:55:02"))
    );
    assert!(
        pair_calls
            .iter()
            .any(|(m, p)| m == "set_trusted" && *p == json!(["11:22:33:44:55:02", true]))
    );
    assert!(
        pair_calls
            .iter()
            .any(|(m, p)| m == "connect" && *p == json!("11:22:33:44:55:02"))
    );
}

fn check_trust(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge, panel_ctx: &PanelCtx) {
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_paired_section", Value::Null),
        "expand paired section",
    );
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "toggle_device_expand",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "expand device",
    );
    let expanded_panel = assert_some(mgr.render_panel(EXT_ID, panel_ctx), "expanded panel");
    assert!(find_node_by_key(&expanded_panel, "bt_trust:11:22:33:44:55:01").is_some());
    assert!(find_node_by_key(&expanded_panel, "bt_forget:11:22:33:44:55:01").is_some());

    // Trust action
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "toggle_trust",
            json!({ "address": "11:22:33:44:55:01", "trusted": true }),
        ),
        "toggle_trust",
    );
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_trusted" && *p == json!(["11:22:33:44:55:01", true]))
    );
}

fn check_forget_confirmation(
    mgr: &mut ExtensionManager,
    bridge: &BluetoothMockBridge,
    panel_ctx: &PanelCtx,
) {
    // First click arms confirmation without calling remove.
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "forget_device",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "first forget click",
    );
    assert!(
        !bridge.bt_calls().iter().any(|(m, _)| m == "remove"),
        "first forget click must NOT invoke remove"
    );
    let confirm_panel = assert_some(mgr.render_panel(EXT_ID, panel_ctx), "confirm forget panel");
    assert!(find_node_by_key(&confirm_panel, "bt_forget_confirm:11:22:33:44:55:01").is_some());
    assert!(find_node_by_key(&confirm_panel, "bt_forget_cancel:11:22:33:44:55:01").is_some());

    // Cancel disarms confirmation
    assert_ok(
        mgr.dispatch_action(EXT_ID, "cancel_forget", Value::Null),
        "cancel_forget",
    );
    let cancelled_panel = assert_some(mgr.render_panel(EXT_ID, panel_ctx), "cancelled panel");
    assert!(find_node_by_key(&cancelled_panel, "bt_forget_confirm:11:22:33:44:55:01").is_none());

    // Re-arm and confirm with second click -> invokes remove!
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "forget_device",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "re-arm forget",
    );
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "forget_device",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "confirm forget",
    );
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "remove" && *p == json!("11:22:33:44:55:01")),
        "second forget click must invoke remove"
    );
}

fn check_power_action(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_power", json!({ "checked": false })),
        "power off",
    );
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_powered" && *p == json!(false))
    );
}

#[test]
fn ipc_commands_work_via_primary_id_and_bluetooth_alias() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    {
        let mut s = bridge.lock_state();
        let mut dev = sample_device("CC:DD:EE:FF:00:01", "Pixel Buds Pro");
        dev.paired = true;
        s.devices.push(dev);
    }
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));

    // status via alias "bluetooth"
    let status = assert_ok(mgr.on_ipc("bluetooth", "status", Vec::new()), "ipc status");
    assert_eq!(status["ok"], json!(true));
    assert_eq!(status["available"], json!(true));
    assert_eq!(status["powered"], json!(true));
    assert_initial_counts(&status);

    // scan on / off
    let scan_on = assert_ok(
        mgr.on_ipc("bluetooth", "scan", vec![json!("on")]),
        "ipc scan on",
    );
    assert_eq!(scan_on["ok"], json!(true));
    assert_eq!(scan_on["discovering"], json!(true));

    let scan_off = assert_ok(
        mgr.on_ipc(EXT_ID, "scan", vec![json!("off")]),
        "ipc scan off",
    );
    assert_eq!(scan_off["ok"], json!(true));
    assert_eq!(scan_off["discovering"], json!(false));

    check_device_ipc(&mut mgr, &bridge);
    check_power_ipc(&mut mgr);

    // Missing MAC returns structured error
    let bad_conn = assert_ok(
        mgr.on_ipc("bluetooth", "connect", Vec::new()),
        "ipc bad connect",
    );
    assert_eq!(bad_conn["ok"], json!(false));
}

fn assert_initial_counts(status: &Value) {
    assert_eq!(status["paired_count"], json!(1));
    assert_eq!(status["connected_count"], json!(0));
}

fn check_device_ipc(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge) {
    bridge.clear_calls();
    let conn = assert_ok(
        mgr.on_ipc("bluetooth", "connect", vec![json!("CC:DD:EE:FF:00:01")]),
        "ipc connect",
    );
    assert_eq!(conn["ok"], json!(true));
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "connect" && *p == json!("CC:DD:EE:FF:00:01"))
    );

    bridge.clear_calls();
    let disc = assert_ok(
        mgr.on_ipc(EXT_ID, "disconnect", vec![json!("CC:DD:EE:FF:00:01")]),
        "ipc disconnect",
    );
    assert_eq!(disc["ok"], json!(true));
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "disconnect" && *p == json!("CC:DD:EE:FF:00:01"))
    );

    bridge.clear_calls();
    let paired = assert_ok(
        mgr.on_ipc("bluetooth", "pair", vec![json!("CC:DD:EE:FF:00:01")]),
        "ipc pair",
    );
    assert_eq!(paired["ok"], json!(true));
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "pair" && *p == json!("CC:DD:EE:FF:00:01"))
    );

    bridge.clear_calls();
    let removed = assert_ok(
        mgr.on_ipc(EXT_ID, "remove", vec![json!("CC:DD:EE:FF:00:01")]),
        "ipc remove",
    );
    assert_eq!(removed["ok"], json!(true));
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "remove" && *p == json!("CC:DD:EE:FF:00:01"))
    );
}

fn check_power_ipc(mgr: &mut ExtensionManager) {
    let pwr_off = assert_ok(
        mgr.on_ipc("bluetooth", "power", vec![json!("off")]),
        "ipc power off",
    );
    assert_eq!(pwr_off["ok"], json!(true));
    assert_eq!(pwr_off["powered"], json!(false));

    let pwr_on = assert_ok(
        mgr.on_ipc(EXT_ID, "power", vec![json!("on")]),
        "ipc power on",
    );
    assert_eq!(pwr_on["ok"], json!(true));
    assert_eq!(pwr_on["powered"], json!(true));

    let pwr_toggle = assert_ok(
        mgr.on_ipc("bluetooth", "power", vec![json!("toggle")]),
        "ipc power toggle",
    );
    assert_eq!(pwr_toggle["ok"], json!(true));
    assert_eq!(pwr_toggle["powered"], json!(false));
}
