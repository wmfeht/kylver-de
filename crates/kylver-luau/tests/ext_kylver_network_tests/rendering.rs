// SPDX-License-Identifier: MIT

use super::*;

fn sample_mixed_vpns() -> Vec<MockVpn> {
    vec![
        MockVpn {
            uuid: "wg-uuid-1".to_owned(),
            name: "Work WireGuard".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: true,
            state: 2,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/10".to_owned()),
            active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/10".to_owned()),
        },
        MockVpn {
            uuid: "ovpn-uuid-2".to_owned(),
            name: "Office OpenVPN".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 1,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/11".to_owned()),
            active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/11".to_owned()),
        },
        MockVpn {
            uuid: "ovpn-uuid-3".to_owned(),
            name: "Lab Tunnel".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 3,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/12".to_owned()),
            active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/12".to_owned()),
        },
        MockVpn {
            uuid: "ovpn-uuid-4".to_owned(),
            name: "Home OpenVPN".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 0,
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/13".to_owned()),
            active_path: None,
        },
    ]
}

#[test]
fn bar_badge_and_tooltip_horizontal_and_vertical_active_vs_disconnected() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());

    let h_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        bar_thickness: 32.0,
        ..MonitorCtx::default()
    };
    let v_ctx = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        vertical: true,
        bar_thickness: 34.0,
        ..MonitorCtx::default()
    };

    // 1. Disconnected VPN state: omit VPN badge in both horizontal & vertical bars.
    let bar_h_no_vpn = must_some(mgr.render_bar(EXT_ID, &h_ctx), "horizontal bar without VPN");
    assert!(
        matches!(bar_h_no_vpn, ViewNode::BarIconButton { .. }),
        "without active VPN, horizontal bar should preserve BarIconButton, got: {bar_h_no_vpn:?}"
    );
    assert!(find_by_key(&bar_h_no_vpn, "network_vpn_badge").is_none());
    assert_eq!(node_tooltip(&bar_h_no_vpn), Some("KylverLab-5G · 84%"));

    let bar_v_no_vpn = must_some(mgr.render_bar(EXT_ID, &v_ctx), "vertical bar without VPN");
    assert!(matches!(bar_v_no_vpn, ViewNode::BarIconButton { .. }));
    assert!(find_by_key(&bar_v_no_vpn, "network_vpn_badge").is_none());
    assert_eq!(node_tooltip(&bar_v_no_vpn), Some("KylverLab-5G · 84%"));

    // 2. Activate a WireGuard VPN via network.changed snapshot.
    bridge.lock_state().vpns = sample_mixed_vpns();
    let snap_active = bridge.lock_state().snapshot_json();
    let dirty = mgr.deliver_event("network.changed", snap_active);
    assert!(
        dirty.iter().any(|id| id == EXT_ID),
        "activating VPN must trigger immediate redraw, dirty={dirty:?}"
    );

    assert_active_bars(&mut mgr, &h_ctx, &v_ctx);
    assert_ssid_with_badge(&mut mgr, &h_ctx);
    check_ethernet_disconnect(&mut mgr, &bridge, &h_ctx);
    bridge.assert_zero_subprocesses();
}

fn assert_active_bars(mgr: &mut ExtensionManager, h_ctx: &MonitorCtx, v_ctx: &MonitorCtx) {
    let bar_h_vpn = must_some(mgr.render_bar(EXT_ID, h_ctx), "horizontal bar with VPN");
    assert!(
        matches!(bar_h_vpn, ViewNode::Row { .. }),
        "horizontal bar with active VPN must render Row, got: {bar_h_vpn:?}"
    );
    assert_eq!(
        node_tooltip(&bar_h_vpn),
        Some("KylverLab-5G · 84% · VPN: Work WireGuard")
    );
    let badge_h = must_some(
        find_by_key(&bar_h_vpn, "network_vpn_badge"),
        "horizontal VPN shield badge",
    );
    let mut badge_h_glyphs = Vec::new();
    collect_icon_glyphs(badge_h, &mut badge_h_glyphs);
    assert!(
        badge_h_glyphs
            .iter()
            .any(|(glyph, color)| *glyph == VPN_SHIELD_GLYPH && *color == Some("accent")),
        "horizontal VPN badge must contain accent shield glyph, got: {badge_h_glyphs:?}"
    );

    // Vertical bar with active VPN -> Col containing primary icon + accent shield badge (`󰦝`)
    let bar_v_vpn = must_some(mgr.render_bar(EXT_ID, v_ctx), "vertical bar with VPN");
    assert!(
        matches!(bar_v_vpn, ViewNode::Col { .. }),
        "vertical bar with active VPN must render Col, got: {bar_v_vpn:?}"
    );
    assert_eq!(
        node_tooltip(&bar_v_vpn),
        Some("KylverLab-5G · 84% · VPN: Work WireGuard")
    );
    let badge_v = must_some(
        find_by_key(&bar_v_vpn, "network_vpn_badge"),
        "vertical VPN shield badge",
    );
    let mut badge_v_glyphs = Vec::new();
    collect_icon_glyphs(badge_v, &mut badge_v_glyphs);
    assert!(
        badge_v_glyphs
            .iter()
            .any(|(glyph, color)| *glyph == VPN_SHIELD_GLYPH && *color == Some("accent")),
        "vertical VPN badge must contain accent shield glyph, got: {badge_v_glyphs:?}"
    );
}

fn assert_ssid_with_badge(mgr: &mut ExtensionManager, h_ctx: &MonitorCtx) {
    must_ok(
        mgr.on_config_changed(EXT_ID, json!({ "show_ssid": true })),
        "on_config_changed show_ssid=true",
    );
    let bar_h_ssid_vpn = must_some(
        mgr.render_bar(EXT_ID, h_ctx),
        "horizontal bar with SSID and VPN",
    );
    let mut h_texts = Vec::new();
    collect_texts(&bar_h_ssid_vpn, &mut h_texts);
    assert!(
        h_texts.contains(&"KylverLab-5G"),
        "expected SSID text alongside active VPN badge, got: {h_texts:?}"
    );
    assert!(find_by_key(&bar_h_ssid_vpn, "network_vpn_badge").is_some());
}

fn check_ethernet_disconnect(
    mgr: &mut ExtensionManager,
    bridge: &NetworkMockBridge,
    h_ctx: &MonitorCtx,
) {
    {
        let mut s = bridge.lock_state();
        s.active_kind = "ethernet".to_owned();
        s.active_iface = Some("enp0s3".to_owned());
        s.active_ssid = None;
        s.ethernet_speed_mbps = Some(1000);
    }
    let eth_snap = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", eth_snap);
    let bar_eth_vpn = must_some(mgr.render_bar(EXT_ID, h_ctx), "ethernet bar with VPN");
    assert_eq!(
        node_tooltip(&bar_eth_vpn),
        Some("Ethernet · 1000 Mbps · VPN: Work WireGuard")
    );

    // 3. Disconnect all VPNs: active_vpn disappears, badge is omitted cleanly again.
    {
        let mut s = bridge.lock_state();
        for vpn in &mut s.vpns {
            vpn.active = false;
            vpn.state = 0;
            vpn.active_path = None;
        }
    }
    let disconnected_snap = bridge.lock_state().snapshot_json();
    let dirty_off = mgr.deliver_event("network.changed", disconnected_snap);
    assert!(
        dirty_off.iter().any(|id| id == EXT_ID),
        "disconnecting VPN must trigger immediate redraw"
    );
    let bar_h_after = must_some(
        mgr.render_bar(EXT_ID, h_ctx),
        "horizontal bar after VPN disconnect",
    );
    assert!(matches!(bar_h_after, ViewNode::BarIconButton { .. }));
    assert!(find_by_key(&bar_h_after, "network_vpn_badge").is_none());
    assert_eq!(node_tooltip(&bar_h_after), Some("Ethernet · 1000 Mbps"));
}

#[test]
fn panel_vpn_section_renders_mixed_protocols_and_states_and_hides_when_empty() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 356.0,
        max_height: 600.0,
        ..PanelCtx::default()
    };

    // 1. Empty VPN list: VPN section is omitted cleanly.
    let empty_panel = must_some(mgr.render_panel(EXT_ID, &panel_ctx), "panel without VPNs");
    assert!(find_by_key(&empty_panel, "vpn_section_header").is_none());
    assert!(find_by_key(&empty_panel, "vpn_list").is_none());
    let mut empty_texts = Vec::new();
    collect_texts(&empty_panel, &mut empty_texts);
    assert!(!empty_texts.contains(&"VPN"));
    assert!(find_by_key(&empty_panel, "wifi_tab_switch").is_some());
    assert!(empty_texts.contains(&"Scan"));

    // 2. Mixed WireGuard (connected) + OpenVPN (connecting, disconnecting, disconnected).
    bridge.lock_state().vpns = sample_mixed_vpns();
    let snap = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", snap);

    let collapsed_panel = must_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
        "panel with collapsed VPN row",
    );
    assert!(find_by_key(&collapsed_panel, "vpn_section_header").is_some());
    assert!(find_by_key(&collapsed_panel, "vpn_list").is_none());

    must_ok(
        mgr.dispatch_action(EXT_ID, "toggle_vpn_section", json!({})),
        "expand VPN section",
    );
    let panel = must_some(mgr.render_panel(EXT_ID, &panel_ctx), "panel with VPNs");
    let vpn_header = must_some(
        find_by_key(&panel, "vpn_section_header"),
        "vpn_section_header",
    );
    let mut header_texts = Vec::new();
    collect_texts(vpn_header, &mut header_texts);
    assert!(
        header_texts.contains(&"VPN") && header_texts.contains(&"Connected"),
        "expected VPN header + Connected pill, got: {header_texts:?}"
    );

    assert_section_order(&panel);
    assert_connected_wireguard(&panel);
    assert_openvpn_controls(&panel);
    check_active_count(&mut mgr, &bridge, &panel_ctx);
    bridge.assert_zero_subprocesses();
}

fn assert_section_order(panel: &ViewNode) {
    let ViewNode::Col { children, .. } = panel else {
        panic!("expected network_panel_root Col, got: {panel:?}");
    };
    let pos_conn = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("conn_card:wlan0")),
        "conn_card:wlan0 index",
    );
    let pos_vpn = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("vpn_section_header")),
        "vpn_section_header index",
    );
    let pos_wifi_scroll = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("wifi_list_scroll")),
        "wifi_list_scroll index",
    );
    assert!(
        pos_conn < pos_vpn && pos_vpn < pos_wifi_scroll,
        "VPN section must sit between active connection card and Wi-Fi networks: conn={pos_conn}, vpn={pos_vpn}, wifi={pos_wifi_scroll}"
    );
    let vpn_card = &children[pos_vpn];
    assert!(find_by_key(vpn_card, "vpn_list").is_some());
}

fn vpn_button<'a>(
    row: &'a ViewNode,
    key: &str,
    label: &str,
    context: &str,
) -> (bool, &'a kylver_luau::NodeProps) {
    let node = must_some(find_by_key(row, key), label);
    let ViewNode::Button {
        disabled, props, ..
    } = node
    else {
        panic!("expected Button for {context}");
    };
    (*disabled, props)
}

fn assert_vpn_action(props: &kylver_luau::NodeProps, context: &str, handler: &str, uuid: &str) {
    let action = must_some(props.events.on_press.as_ref(), context);
    assert_eq!(action.handler, handler);
    assert_eq!(action.payload, Some(json!({ "uuid": uuid })));
}

fn assert_row_texts(row: &ViewNode, context: &str, expected: &[&str]) {
    let mut texts = Vec::new();
    collect_texts(row, &mut texts);
    assert!(
        expected.iter().all(|text| texts.contains(text)),
        "unexpected {context} row texts: {texts:?}"
    );
}

fn assert_connected_wireguard(panel: &ViewNode) {
    let wg_row = must_some(find_by_key(panel, "vpn:wg-uuid-1"), "WireGuard VPN row");
    assert_row_texts(
        wg_row,
        "WireGuard",
        &["Work WireGuard", "WireGuard", "Connected", "Disconnect"],
    );
    let (wg_disabled, wg_btn_props) = vpn_button(
        wg_row,
        "vpn_disconnect:wg-uuid-1",
        "WireGuard Disconnect button",
        "WireGuard disconnect",
    );
    assert!(!wg_disabled);
    assert_vpn_action(wg_btn_props, "wg on_press", "vpn_disconnect", "wg-uuid-1");
}

fn assert_openvpn_controls(panel: &ViewNode) {
    let connecting_row = must_some(
        find_by_key(panel, "vpn:ovpn-uuid-2"),
        "Connecting OpenVPN row",
    );
    assert_row_texts(
        connecting_row,
        "Connecting",
        &["Office OpenVPN", "VPN", "Connecting…"],
    );
    let (cancel_disabled, cancel_props) = vpn_button(
        connecting_row,
        "vpn_disconnect:ovpn-uuid-2",
        "Connecting cancel button",
        "connecting VPN cancel",
    );
    assert!(!cancel_disabled, "connecting VPN button must be cancelable");
    assert_vpn_action(
        cancel_props,
        "cancel on_press",
        "vpn_disconnect",
        "ovpn-uuid-2",
    );

    let disc_row = must_some(
        find_by_key(panel, "vpn:ovpn-uuid-3"),
        "Disconnecting OpenVPN row",
    );
    assert_row_texts(
        disc_row,
        "Disconnecting",
        &["Lab Tunnel", "VPN", "Disconnecting…"],
    );
    let (disc_disabled, _) = vpn_button(
        disc_row,
        "vpn_disconnect:ovpn-uuid-3",
        "Disconnecting button",
        "disconnecting VPN",
    );
    assert!(
        disc_disabled,
        "disconnecting VPN button must be disabled while state == 3"
    );

    let off_row = must_some(
        find_by_key(panel, "vpn:ovpn-uuid-4"),
        "Disconnected OpenVPN row",
    );
    assert_row_texts(
        off_row,
        "Disconnected",
        &["Home OpenVPN", "VPN", "Disconnected", "Connect"],
    );
    let (connect_disabled, connect_props) = vpn_button(
        off_row,
        "vpn_connect:ovpn-uuid-4",
        "Disconnected Connect button",
        "disconnected VPN connect",
    );
    assert!(!connect_disabled);
    assert_vpn_action(
        connect_props,
        "connect on_press",
        "vpn_connect",
        "ovpn-uuid-4",
    );
}

fn check_active_count(
    mgr: &mut ExtensionManager,
    bridge: &NetworkMockBridge,
    panel_ctx: &PanelCtx,
) {
    {
        let mut s = bridge.lock_state();
        s.vpns[3].active = true;
        s.vpns[3].state = 2;
    }
    let snap_two = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", snap_two);
    let panel_two = must_some(
        mgr.render_panel(EXT_ID, panel_ctx),
        "panel with 2 active VPNs",
    );
    let pill_two = must_some(
        find_by_key(&panel_two, "vpn_status_pill_text"),
        "vpn_status_pill_text",
    );
    let mut pill_two_texts = Vec::new();
    collect_texts(pill_two, &mut pill_two_texts);
    assert_eq!(pill_two_texts, vec!["2 active"]);

    {
        let mut s = bridge.lock_state();
        for vpn in &mut s.vpns {
            vpn.active = false;
            vpn.state = 0;
            vpn.active_path = None;
        }
    }
    let snap_off = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", snap_off);
    let panel_off = must_some(
        mgr.render_panel(EXT_ID, panel_ctx),
        "panel with all VPNs off",
    );
    let pill_off = must_some(
        find_by_key(&panel_off, "vpn_status_pill_text"),
        "vpn_status_pill_text off",
    );
    let mut pill_off_texts = Vec::new();
    collect_texts(pill_off, &mut pill_off_texts);
    assert_eq!(pill_off_texts, vec!["Off"]);
}
