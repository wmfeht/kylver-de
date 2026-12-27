// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn network_changed_fingerprint_repaints_on_vpn_transitions_and_dedups_identical() {
    let bridge = Arc::new(NetworkMockBridge::with_vpns(vec![MockVpn {
        uuid: "wg-uuid-1".to_owned(),
        name: "Work WireGuard".to_owned(),
        vpn_type: "wireguard".to_owned(),
        active: false,
        state: 0,
        settings_path: None,
        active_path: None,
    }]));
    let mut mgr = load_manager(bridge.clone());

    // Identical snapshot to initial load -> no redundant redraw
    let snap_idle = bridge.lock_state().snapshot_json();
    let dirty_noop = mgr.deliver_event("network.changed", snap_idle);
    assert!(
        !dirty_noop.iter().any(|id| id == EXT_ID),
        "identical snapshot should not trigger redundant redraw, dirty={dirty_noop:?}"
    );

    // Transition 0 -> 1 (activating) -> must repaint immediately
    bridge.lock_state().vpns[0].state = 1;
    let snap_activating = bridge.lock_state().snapshot_json();
    let dirty_activating = mgr.deliver_event("network.changed", snap_activating);
    assert!(dirty_activating.iter().any(|id| id == EXT_ID));

    // Transition 1 -> 2 (activated) -> must repaint immediately
    {
        let mut s = bridge.lock_state();
        s.vpns[0].state = 2;
        s.vpns[0].active = true;
    }
    let snap_activated = bridge.lock_state().snapshot_json();
    let dirty_activated = mgr.deliver_event("network.changed", snap_activated);
    assert!(dirty_activated.iter().any(|id| id == EXT_ID));

    // Transition 2 -> 3 (deactivating) -> must repaint immediately
    {
        let mut s = bridge.lock_state();
        s.vpns[0].state = 3;
        s.vpns[0].active = false;
    }
    let snap_deactivating = bridge.lock_state().snapshot_json();
    let dirty_deactivating = mgr.deliver_event("network.changed", snap_deactivating);
    assert!(dirty_deactivating.iter().any(|id| id == EXT_ID));

    bridge.assert_zero_subprocesses();
}

#[test]
fn toggle_panel_syncs_visible_and_preserves_existing_wifi_flows() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());

    // Sync state.panel_open strictly from host's `res.visible` on IPC toggle and toggle_panel action
    bridge.lock_state().toggle_panel_visible = Some(true);
    let t1 = must_ok(
        mgr.on_ipc(EXT_ID, "toggle", Vec::new()),
        "ipc toggle -> visible true",
    );
    assert_eq!(t1["open"], json!(true));

    // Even if invoked again while host reports visible = true, panel_open stays true
    let t2 = must_ok(
        mgr.on_ipc(EXT_ID, "toggle", Vec::new()),
        "ipc toggle -> still visible true",
    );
    assert_eq!(t2["open"], json!(true));

    bridge.lock_state().toggle_panel_visible = Some(false);
    must_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "toggle_panel action -> visible false",
    );
    let t3 = must_ok(
        mgr.on_ipc(EXT_ID, "toggle", Vec::new()),
        "ipc toggle -> visible false",
    );
    assert_eq!(t3["open"], json!(false));

    // Existing Wi-Fi flows remain intact (select_ap -> passphrase prompt -> password_submit -> toggle_radio)
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 356.0,
        max_height: 600.0,
        ..PanelCtx::default()
    };
    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "select_ap",
            json!({
                "ssid": "CoffeeShop-Guest",
                "bssid": "AA:BB:CC:DD:EE:02",
                "secured": true,
                "known": false
            }),
        ),
        "select_ap",
    );
    let panel_prompt = must_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
        "panel with passphrase prompt",
    );
    let mut prompt_texts = Vec::new();
    collect_texts(&panel_prompt, &mut prompt_texts);
    assert!(prompt_texts.contains(&"Password for ") && prompt_texts.contains(&"CoffeeShop-Guest"));

    must_ok(
        mgr.dispatch_action(EXT_ID, "password_submit", json!({ "value": "secret-pass" })),
        "password_submit",
    );
    must_ok(
        mgr.dispatch_action(EXT_ID, "toggle_radio", json!({ "checked": false })),
        "toggle_radio off",
    );
    assert!(!bridge.lock_state().wireless_enabled);

    bridge.assert_zero_subprocesses();
}
