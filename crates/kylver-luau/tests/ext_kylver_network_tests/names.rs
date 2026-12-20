// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn ambiguous_vpn_names_are_not_rewritten_to_uuid() {
    let bridge = Arc::new(NetworkMockBridge::with_vpns(vec![
        MockVpn {
            uuid: "dup-exact-1".to_owned(),
            name: "Corp VPN".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: false,
            state: 0,
            settings_path: None,
            active_path: None,
        },
        MockVpn {
            uuid: "dup-exact-2".to_owned(),
            name: "Corp VPN".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 0,
            settings_path: None,
            active_path: None,
        },
        MockVpn {
            uuid: "dup-ci-1".to_owned(),
            name: "WorkVPN".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: false,
            state: 0,
            settings_path: None,
            active_path: None,
        },
        MockVpn {
            uuid: "dup-ci-2".to_owned(),
            name: "workvpn".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 0,
            settings_path: None,
            active_path: None,
        },
    ]));
    let mut mgr = load_manager(bridge.clone());

    check_ambiguous_connections(&mut mgr, &bridge);
    check_exact_match_precedence(&mut mgr, &bridge);
    check_ambiguous_disconnect(&mut mgr, &bridge);
    bridge.assert_zero_subprocesses();
}

fn check_ambiguous_connections(mgr: &mut ExtensionManager, bridge: &NetworkMockBridge) {
    bridge.clear_records();
    let res_exact = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_connect", vec![json!("Corp VPN")]),
        "ipc vpn_connect duplicate exact name",
    );
    assert_eq!(res_exact["ok"], json!(false));
    let exact_calls = bridge.network_calls();
    assert!(
        exact_calls
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "Corp VPN" })),
        "duplicate exact VPN name must be forwarded raw without UUID rewrite, got: {exact_calls:?}"
    );
    assert!(
        !exact_calls
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "dup-exact-1" })),
        "duplicate exact VPN name must never silently rewrite to first UUID"
    );

    // Duplicate case-insensitive name ("WORKVPN") must NOT be rewritten to "dup-ci-1"
    bridge.clear_records();
    let res_ci = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_connect", vec![json!("WORKVPN")]),
        "ipc vpn_connect duplicate case-insensitive name",
    );
    assert_eq!(res_ci["ok"], json!(false));
    let ci_calls = bridge.network_calls();
    assert!(
        ci_calls
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "WORKVPN" })),
        "duplicate case-insensitive VPN name must be forwarded raw, got: {ci_calls:?}"
    );
    assert!(
        !ci_calls
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "dup-ci-1" })),
        "duplicate case-insensitive VPN name must never silently rewrite to first UUID"
    );
}

fn check_exact_match_precedence(mgr: &mut ExtensionManager, bridge: &NetworkMockBridge) {
    bridge.clear_records();
    let res_unique = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_connect", vec![json!("WorkVPN")]),
        "ipc vpn_connect unique exact name",
    );
    assert_eq!(res_unique["ok"], json!(true));
    let unique_calls = bridge.network_calls();
    assert!(
        unique_calls
            .iter()
            .any(|(m, p)| m == "vpn_connect" && *p == json!({ "uuid": "dup-ci-1" })),
        "unique exact VPN name should resolve to its UUID, got: {unique_calls:?}"
    );
}

fn check_ambiguous_disconnect(mgr: &mut ExtensionManager, bridge: &NetworkMockBridge) {
    {
        let mut s = bridge.lock_state();
        s.vpns[0].active = true;
        s.vpns[0].state = 2;
        s.vpns[1].active = true;
        s.vpns[1].state = 2;
    }
    let snap = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", snap);
    bridge.clear_records();
    let res_disc = must_ok(
        mgr.on_ipc(EXT_ID, "vpn_disconnect", vec![json!("Corp VPN")]),
        "ipc vpn_disconnect duplicate exact name",
    );
    assert_eq!(res_disc["ok"], json!(false));
    let disc_calls = bridge.network_calls();
    assert!(
        disc_calls
            .iter()
            .any(|(m, p)| m == "vpn_disconnect" && *p == json!({ "uuid": "Corp VPN" })),
        "duplicate exact VPN name on disconnect must be forwarded raw, got: {disc_calls:?}"
    );
}
