// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn eap_prompt_submits_identity_and_passphrase_to_network_bridge() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ap = json!({ "ssid": "CoffeeShop-Guest", "secured": true });
    for (action, payload) in [
        ("select_ap", ap),
        ("toggle_prompt_eap", json!({})),
        ("identity_change", json!({ "value": "guest" })),
        ("password_change", json!({ "value": "test-pass" })),
        ("password_submit", json!({})),
    ] {
        must_ok(mgr.dispatch_action(EXT_ID, action, payload), action);
    }
    let requests: Vec<_> = bridge
        .network_calls()
        .into_iter()
        .filter_map(|(method, params)| (method == "connect").then_some(params))
        .collect();
    assert_eq!(
        requests,
        [json!({ "ssid": "CoffeeShop-Guest", "identity": "guest", "password": "test-pass" })]
    );
    bridge.assert_zero_subprocesses();
}

#[test]
fn vpn_connect_disconnect_actions_ipc_and_status_zero_subprocesses() {
    let bridge = Arc::new(NetworkMockBridge::with_vpns(vec![
        MockVpn {
            uuid: "wg-uuid-1".to_owned(),
            name: "Work WireGuard".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: false,
            state: 0,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/1".to_owned()),
            active_path: None,
        },
        MockVpn {
            uuid: "ovpn-uuid-2".to_owned(),
            name: "Home OpenVPN".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 0,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/2".to_owned()),
            active_path: None,
        },
    ]));
    let mut mgr = load_manager(bridge.clone());
    bridge.clear_records();

    check_wireguard_actions(&mut mgr, &bridge);
    check_openvpn_ipc_by_name(&mut mgr, &bridge);
    check_connect_errors(&mut mgr, &bridge);
    bridge.assert_zero_subprocesses();
}

fn check_wireguard_actions(mgr: &mut ExtensionManager, bridge: &NetworkMockBridge) {
    must_ok(
        mgr.dispatch_action(EXT_ID, "vpn_connect", json!({ "uuid": "wg-uuid-1" })),
        "dispatch vpn_connect",
    );
    let calls_after_connect = bridge.network_calls();
    assert!(
        calls_after_connect
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "wg-uuid-1" })),
        "expected shell.network.vpn_connect(wg-uuid-1), got: {calls_after_connect:?}"
    );

    // IPC status reflects active_vpn and vpns list
    let status = must_ok(
        mgr.on_ipc(EXT_ID, "status", Vec::new()),
        "ipc status after connect",
    );
    assert_eq!(status["active_vpn"], json!("Work WireGuard"));
    assert_eq!(status["active_kind"], json!("wifi"));
    assert_eq!(status["active_ssid"], json!("KylverLab-5G"));
    let vpns_arr = must_some(status["vpns"].as_array(), "status.vpns array");
    assert_eq!(vpns_arr.len(), 2);
    assert_eq!(vpns_arr[0]["uuid"], json!("wg-uuid-1"));
    assert_eq!(vpns_arr[0]["active"], json!(true));
    assert_eq!(vpns_arr[0]["state"], json!(2));

    // Action dispatch: vpn_disconnect with { uuid = "wg-uuid-1" }
    bridge.clear_records();
    must_ok(
        mgr.dispatch_action(EXT_ID, "vpn_disconnect", json!({ "uuid": "wg-uuid-1" })),
        "dispatch vpn_disconnect",
    );
    let calls_after_disconnect = bridge.network_calls();
    assert!(
        calls_after_disconnect
            .iter()
            .any(|(m, p)| m == "vpn_disconnect" && *p == json!({ "uuid": "wg-uuid-1" })),
        "expected shell.network.vpn_disconnect(wg-uuid-1), got: {calls_after_disconnect:?}"
    );
    let status_off = must_ok(
        mgr.on_ipc(EXT_ID, "status", Vec::new()),
        "ipc status after disconnect",
    );
    assert!(
        status_off.get("active_vpn").is_none() || status_off["active_vpn"].is_null(),
        "active_vpn must clear after disconnect, got: {status_off:?}"
    );
}

fn check_openvpn_ipc_by_name(mgr: &mut ExtensionManager, bridge: &NetworkMockBridge) {
    bridge.clear_records();
    let ipc_conn = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_connect", vec![json!("Home OpenVPN")]),
        "ipc vpn_connect by name",
    );
    assert_eq!(ipc_conn["ok"], json!(true));
    assert_eq!(ipc_conn["active_vpn"], json!("Home OpenVPN"));
    let ipc_conn_calls = bridge.network_calls();
    assert!(
        ipc_conn_calls
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "ovpn-uuid-2" })),
        "IPC vpn_connect by name should resolve to UUID, got: {ipc_conn_calls:?}"
    );

    // IPC vpn_disconnect by name disconnects cleanly
    bridge.clear_records();
    let ipc_disc = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_disconnect", vec![json!("Home OpenVPN")]),
        "ipc vpn_disconnect by name",
    );
    assert_eq!(ipc_disc["ok"], json!(true));
    assert!(
        ipc_disc.get("active_vpn").is_none() || ipc_disc["active_vpn"].is_null(),
        "IPC vpn_disconnect should clear active_vpn, got: {ipc_disc:?}"
    );
}

fn check_connect_errors(mgr: &mut ExtensionManager, bridge: &NetworkMockBridge) {
    let missing_arg = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_connect", Vec::new()),
        "ipc vpn_connect missing arg",
    );
    assert_eq!(missing_arg["ok"], json!(false));

    bridge.lock_state().fail_vpn_calls = true;
    let failed_conn = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_connect", vec![json!("wg-uuid-1")]),
        "ipc vpn_connect failing backend",
    );
    assert_eq!(failed_conn["ok"], json!(false));
}
