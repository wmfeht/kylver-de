// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn refresh_status_vpn_list_fallback_clears_stale_active_vpn() {
    let bridge = Arc::new(NetworkMockBridge::with_vpns(vec![MockVpn {
        uuid: "wg-uuid-1".to_owned(),
        name: "Work WireGuard".to_owned(),
        vpn_type: "wireguard".to_owned(),
        active: true,
        state: 2,
        settings_path: None,
        active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned()),
    }]));
    let mut mgr = load_manager(bridge.clone());

    let h_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        bar_thickness: 32.0,
        ..MonitorCtx::default()
    };
    let bar_initial = must_some(mgr.render_bar(EXT_ID, &h_ctx), "initial bar with VPN");
    assert!(find_by_key(&bar_initial, "network_vpn_badge").is_some());

    // Simulate status() failing while vpn_list() returns disconnected VPNs -> must clear stale active_vpn!
    {
        let mut s = bridge.lock_state();
        s.fail_status = true;
        s.vpns[0].active = false;
        s.vpns[0].state = 0;
        s.vpns[0].active_path = None;
    }
    let dirty = mgr.deliver_event("network.changed", json!({ "reason": "vpn_fallback" }));
    assert!(
        dirty.iter().any(|id| id == EXT_ID),
        "fallback vpn_list clearing active_vpn must trigger redraw"
    );
    let status = must_ok(
        mgr.on_ipc(EXT_ID, "status", Vec::new()),
        "ipc status after fallback",
    );
    assert!(
        status.get("active_vpn").is_none() || status["active_vpn"].is_null(),
        "stale active_vpn must be cleared by vpn_list fallback, got: {status:?}"
    );
    let bar_after = must_some(
        mgr.render_bar(EXT_ID, &h_ctx),
        "bar after fallback disconnect",
    );
    assert!(find_by_key(&bar_after, "network_vpn_badge").is_none());

    // Re-activate via vpn_list fallback when status() omits vpns/active_vpn, then clear with empty vpn_list
    {
        let mut s = bridge.lock_state();
        s.fail_status = false;
        s.omit_vpns_in_status = true;
        s.vpns[0].active = true;
        s.vpns[0].state = 2;
    }
    let _ = mgr.deliver_event("network.changed", json!({ "reason": "vpn_up" }));
    let status_up = must_ok(
        mgr.on_ipc(EXT_ID, "status", Vec::new()),
        "ipc status after fallback up",
    );
    assert_eq!(status_up["active_vpn"], json!("Work WireGuard"));

    bridge.lock_state().vpns.clear();
    let _ = mgr.deliver_event("network.changed", json!({ "reason": "vpn_empty" }));
    let status_empty = must_ok(
        mgr.on_ipc(EXT_ID, "status", Vec::new()),
        "ipc status after fallback empty",
    );
    assert!(
        status_empty.get("active_vpn").is_none() || status_empty["active_vpn"].is_null(),
        "empty vpn_list fallback must clear stale active_vpn, got: {status_empty:?}"
    );

    bridge.assert_zero_subprocesses();
}

#[test]
fn transient_status_message_clears_on_network_event_and_panel_close() {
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
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 356.0,
        max_height: 600.0,
        ..PanelCtx::default()
    };

    // 1. Trigger vpn_connect -> sets transient status_message in hero subtitle
    must_ok(
        mgr.dispatch_action(EXT_ID, "vpn_connect", json!({ "uuid": "wg-uuid-1" })),
        "vpn_connect sets status_message",
    );
    let panel_connecting = must_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
        "panel showing transient status_message",
    );
    let sub_connecting = must_some(
        find_by_key(&panel_connecting, "network_hero_subtitle"),
        "hero subtitle during connect",
    );
    let mut sub_texts = Vec::new();
    collect_texts(sub_connecting, &mut sub_texts);
    assert_eq!(sub_texts, vec!["Connecting to Work WireGuard"]);

    // 2. Delivering a network.changed event that changes state clears status_message
    {
        let mut s = bridge.lock_state();
        s.vpns[0].active = false;
        s.vpns[0].state = 0;
        s.vpns[0].active_path = None;
    }
    let changed_snap = bridge.lock_state().snapshot_json();
    let dirty = mgr.deliver_event("network.changed", changed_snap);
    assert!(dirty.iter().any(|id| id == EXT_ID));

    let panel_after_event = must_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
        "panel after network.changed",
    );
    let sub_after = must_some(
        find_by_key(&panel_after_event, "network_hero_subtitle"),
        "hero subtitle after event",
    );
    let mut sub_after_texts = Vec::new();
    collect_texts(sub_after, &mut sub_after_texts);
    assert_ne!(
        sub_after_texts,
        vec!["Connecting to Work WireGuard"],
        "transient status_message must clear once network.changed reports state update"
    );

    check_error_clears_on_close(&mut mgr, &bridge, &panel_ctx);
    bridge.assert_zero_subprocesses();
}

fn check_error_clears_on_close(
    mgr: &mut ExtensionManager,
    bridge: &NetworkMockBridge,
    panel_ctx: &PanelCtx,
) {
    bridge.lock_state().fail_vpn_calls = true;
    must_ok(
        mgr.dispatch_action(EXT_ID, "vpn_connect", json!({ "uuid": "wg-uuid-1" })),
        "failed vpn_connect sets error status_message",
    );
    let panel_err = must_some(
        mgr.render_panel(EXT_ID, panel_ctx),
        "panel with failed status_message",
    );
    let sub_err = must_some(
        find_by_key(&panel_err, "network_hero_subtitle"),
        "hero subtitle with error",
    );
    let mut sub_err_texts = Vec::new();
    collect_texts(sub_err, &mut sub_err_texts);
    assert_eq!(sub_err_texts, vec!["Failed to connect to Work WireGuard"]);

    bridge.lock_state().toggle_panel_visible = Some(false);
    must_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "close panel clears status_message",
    );
    let panel_after_close = must_some(
        mgr.render_panel(EXT_ID, panel_ctx),
        "panel after close_panel_state",
    );
    let sub_closed = must_some(
        find_by_key(&panel_after_close, "network_hero_subtitle"),
        "hero subtitle after close",
    );
    let mut sub_closed_texts = Vec::new();
    collect_texts(sub_closed, &mut sub_closed_texts);
    assert_ne!(
        sub_closed_texts,
        vec!["Failed to connect to Work WireGuard"],
        "closing panel must clear transient status_message"
    );
}
