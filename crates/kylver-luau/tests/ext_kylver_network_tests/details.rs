// SPDX-License-Identifier: MIT

use super::*;

fn panel_ctx() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 320.0,
        max_height: 540.0,
        ..PanelCtx::default()
    }
}

fn node_texts(node: &ViewNode) -> Vec<&str> {
    let mut out = Vec::new();
    collect_texts(node, &mut out);
    out
}

fn assert_key_text(panel: &ViewNode, key: &str, expected: &str) {
    let target = must_some(find_by_key(panel, key), key);
    assert_eq!(
        node_texts(target),
        vec![expected],
        "text mismatch for {key}"
    );
}

fn assert_a11y(panel: &ViewNode, key: &str, expected: &str) {
    let target = must_some(find_by_key(panel, key), key);
    assert_eq!(node_a11y_label(target), Some(expected), "a11y for {key}");
}

fn eth_device(default_route: bool) -> Value {
    json!({
        "object_path": "/org/freedesktop/NetworkManager/Devices/1",
        "iface": "enp4s0",
        "kind": "ethernet",
        "state": 100,
        "connected": true,
        "default_route": default_route,
        "speed_mbps": 1000,
        "ipv4_address": "192.168.1.10",
        "gateway": "192.168.1.1",
        "stats": {
            "iface": "enp4s0",
            "rx_bytes": 18_000_000_000u64,
            "tx_bytes": 2_400_000_000u64,
            "rx_bytes_per_sec": 34_183_577.6,
            "tx_bytes_per_sec": 4_928_307.2,
            "packet_loss_pct": 0.0
        }
    })
}

fn wifi_device(connected: bool, default_route: bool, stats: Value) -> Value {
    let addr = connected.then_some("192.168.1.42");
    let gw = connected.then_some("192.168.1.1");
    json!({
        "object_path": "/org/freedesktop/NetworkManager/Devices/2",
        "iface": "wlan0",
        "kind": "wifi",
        "state": if connected { 100 } else { 20 },
        "connected": connected,
        "default_route": default_route,
        "ipv4_address": addr,
        "gateway": gw,
        "stats": stats
    })
}

fn wifi_stats_sample() -> Value {
    json!({
        "iface": "wlan0",
        "rx_bytes": 1_503_238_553u64,
        "tx_bytes": 310_000_000u64,
        "rx_bytes_per_sec": 1_887_436.8,
        "tx_bytes_per_sec": 420_044.8,
        "packet_loss_pct": 0.2
    })
}

fn dual_link_snapshot(eth_default: bool, wifi_on: bool) -> Value {
    let wifi_stats = if wifi_on {
        wifi_stats_sample()
    } else {
        Value::Null
    };
    json!({
        "available": true,
        "wireless_enabled": wifi_on,
        "connectivity": "full",
        "active_kind": if eth_default { "ethernet" } else { "wifi" },
        "active_iface": if eth_default { "enp4s0" } else { "wlan0" },
        "active_ssid": wifi_on.then_some("Studio-5G"),
        "signal_strength": if wifi_on { 84 } else { 0 },
        "ethernet_speed_mbps": 1000,
        "ipv4_address": if eth_default { "192.168.1.10" } else { "192.168.1.42" },
        "gateway": "192.168.1.1",
        "devices": [
            eth_device(eth_default),
            wifi_device(wifi_on, !eth_default && wifi_on, wifi_stats)
        ],
        "access_points": [
            { "ssid": "Studio-5G", "bssid": "AA:BB:CC:11:22:01", "strength": 84, "frequency_mhz": 5180, "band": "5ghz", "secured": true, "active": wifi_on, "known": true },
            { "ssid": "Studio-6E", "bssid": "AA:BB:CC:11:22:02", "strength": 76, "frequency_mhz": 6115, "band": "6ghz", "secured": true, "active": false, "known": false }
        ],
        "vpns": [
            { "uuid": "wg-1", "name": "Office WireGuard", "vpn_type": "wireguard", "active": true, "state": 2 },
            { "uuid": "ovpn-2", "name": "Frankfurt OpenVPN", "vpn_type": "vpn", "active": true, "state": 2 }
        ]
    })
}

fn ethernet_only_snapshot(wifi_on: bool) -> Value {
    json!({
        "available": true,
        "wireless_enabled": wifi_on,
        "connectivity": "full",
        "active_kind": "ethernet",
        "active_iface": "enp4s0",
        "ethernet_speed_mbps": 1000,
        "ipv4_address": "192.168.1.10",
        "gateway": "192.168.1.1",
        "devices": [eth_device(true)],
        "access_points": [],
        "vpns": [
            { "uuid": "wg-1", "name": "Office WireGuard", "vpn_type": "wireguard", "active": false, "state": 0 }
        ]
    })
}

fn assert_metrics(panel: &ViewNode, iface: &str, expected: (&str, &str, &str)) {
    let (rx, tx, loss) = expected;
    assert_key_text(panel, &format!("metric_value:{iface}:rx"), rx);
    assert_key_text(panel, &format!("metric_value:{iface}:tx"), tx);
    assert_key_text(panel, &format!("metric_value:{iface}:loss"), loss);
}

#[test]
fn connection_details_disclosure_hides_totals_ip_gw_until_expanded() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ctx = panel_ctx();

    let collapsed = must_some(mgr.render_panel(EXT_ID, &ctx), "collapsed panel");
    assert_metrics(&collapsed, "wlan0", ("256.0 KB/s", "64.0 KB/s", "—"));
    assert!(find_by_key(&collapsed, "conn_details:wlan0").is_none());
    let texts = node_texts(&collapsed);
    assert!(!texts.iter().any(|t| t.contains("192.168.1.42")));
    assert!(!texts.contains(&"Downloaded"));

    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "toggle_connection_details",
            json!({ "iface": "wlan0" }),
        ),
        "expand wlan0 details",
    );
    let expanded = must_some(mgr.render_panel(EXT_ID, &ctx), "expanded panel");
    let details = must_some(find_by_key(&expanded, "conn_details:wlan0"), "conn_details");
    let expected = [
        "Downloaded",
        "12.0 MB",
        "Uploaded",
        "3.0 MB",
        "IP 192.168.1.42",
        "GW 192.168.1.1",
        "Disconnect KylverLab-5G",
    ];
    let details_texts = node_texts(details);
    assert!(expected.iter().all(|item| details_texts.contains(item)));
    assert!(find_by_key(details, "wifi_band_pills").is_some());

    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "toggle_connection_details",
            json!({ "iface": "wlan0" }),
        ),
        "collapse wlan0 details",
    );
    let recollapsed = must_some(mgr.render_panel(EXT_ID, &ctx), "recollapsed panel");
    assert!(find_by_key(&recollapsed, "conn_details:wlan0").is_none());
    bridge.assert_zero_subprocesses();
}

#[test]
fn ethernet_with_wifi_off_shows_link_speed_and_hides_wifi_list() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let _ = mgr.deliver_event("network.changed", ethernet_only_snapshot(false));
    let panel = must_some(mgr.render_panel(EXT_ID, &panel_ctx()), "ethernet panel");

    assert_key_text(&panel, "network_header_title", "Network");
    assert_key_text(&panel, "conn_status:enp4s0", "Connected");
    assert_key_text(&panel, "vpn_status_pill_text", "Off");
    assert!(find_by_key(&panel, "wifi_toolbar").is_none());
    assert!(find_by_key(&panel, "wifi_list_scroll").is_none());

    let eth_texts = node_texts(must_some(
        find_by_key(&panel, "conn_card:enp4s0"),
        "enp4s0 card",
    ));
    assert!(eth_texts.iter().any(|t| t.contains("enp4s0 · 1 Gbps")));
    assert_metrics(&panel, "enp4s0", ("32.6 MB/s", "4.7 MB/s", "0%"));
    bridge.assert_zero_subprocesses();
}

fn check_dual_link_and_route_flip(mgr: &mut ExtensionManager, ctx: &PanelCtx) {
    let _ = mgr.deliver_event("network.changed", dual_link_snapshot(true, true));
    let both = must_some(mgr.render_panel(EXT_ID, ctx), "dual link panel");
    assert_key_text(&both, "conn_status:enp4s0", "Default route");
    assert_key_text(&both, "conn_status:wlan0", "Connected");
    assert_metrics(&both, "enp4s0", ("32.6 MB/s", "4.7 MB/s", "0%"));
    assert_metrics(&both, "wlan0", ("1.8 MB/s", "410.2 KB/s", "0.2%"));
    assert_key_text(&both, "vpn_status_pill_text", "2 active");

    let _ = mgr.deliver_event("network.changed", dual_link_snapshot(false, true));
    let flipped = must_some(mgr.render_panel(EXT_ID, ctx), "flipped route panel");
    assert_key_text(&flipped, "conn_status:wlan0", "Default route");
    assert_key_text(&flipped, "conn_status:enp4s0", "Connected");
}

fn check_wifi_off_and_unplug(mgr: &mut ExtensionManager, ctx: &PanelCtx) {
    let _ = mgr.deliver_event("network.changed", dual_link_snapshot(true, false));
    let eth_only = must_some(mgr.render_panel(EXT_ID, ctx), "eth only after wifi off");
    assert!(find_by_key(&eth_only, "conn_card:enp4s0").is_some());
    assert!(find_by_key(&eth_only, "conn_card:wlan0").is_none());
    assert_key_text(&eth_only, "conn_status:enp4s0", "Connected");

    let unplug_stats = json!({
        "iface": "wlan0",
        "rx_bytes": 1_000_000,
        "tx_bytes": 200_000,
        "rx_bytes_per_sec": 512_000.0,
        "tx_bytes_per_sec": 128_000.0
    });
    let _ = mgr.deliver_event(
        "network.changed",
        json!({
            "available": true,
            "wireless_enabled": true,
            "connectivity": "full",
            "active_kind": "wifi",
            "active_iface": "wlan0",
            "active_ssid": "Studio-5G",
            "signal_strength": 84,
            "devices": [
                { "object_path": "/org/freedesktop/NetworkManager/Devices/1", "iface": "enp4s0", "kind": "ethernet", "state": 20, "connected": false },
                wifi_device(true, false, unplug_stats)
            ]
        }),
    );
    let wifi_only = must_some(mgr.render_panel(EXT_ID, ctx), "wifi only after unplug");
    assert!(find_by_key(&wifi_only, "conn_card:enp4s0").is_none());
    assert_key_text(&wifi_only, "conn_status:wlan0", "Connected");
    assert_key_text(&wifi_only, "metric_value:wlan0:loss", "—");
}

#[test]
fn dual_link_keeps_independent_readings_moves_default_marker_and_isolates_wifi_toggle() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ctx = panel_ctx();
    check_dual_link_and_route_flip(&mut mgr, &ctx);
    check_wifi_off_and_unplug(&mut mgr, &ctx);
    bridge.assert_zero_subprocesses();
}

fn sample_vpn_pair() -> Vec<MockVpn> {
    vec![
        MockVpn {
            uuid: "wg-1".to_owned(),
            name: "Office WireGuard".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: true,
            state: 2,
            settings_path: None,
            active_path: None,
        },
        MockVpn {
            uuid: "ovpn-2".to_owned(),
            name: "Home OpenVPN".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: false,
            state: 0,
            settings_path: None,
            active_path: None,
        },
    ]
}

#[test]
fn target_qualified_a11y_labels_match_626_across_prompt_and_vpn() {
    let bridge = Arc::new(NetworkMockBridge::with_vpns(sample_vpn_pair()));
    let mut mgr = load_manager(bridge.clone());
    for (action, payload) in [
        (
            "select_ap",
            json!({ "ssid": "CoffeeShop-Guest", "secured": true, "known": false }),
        ),
        ("toggle_vpn_section", json!({})),
        ("toggle_connection_details", json!({ "iface": "wlan0" })),
    ] {
        must_ok(mgr.dispatch_action(EXT_ID, action, payload), action);
    }
    let panel = must_some(mgr.render_panel(EXT_ID, &panel_ctx()), "panel");

    let expected = [
        ("disconnect:wlan0", "Disconnect KylverLab-5G"),
        ("prompt_cancel", "Cancel joining CoffeeShop-Guest"),
        ("prompt_connect", "Join CoffeeShop-Guest"),
        ("vpn_disconnect:wg-1", "Disconnect Office WireGuard"),
        ("vpn_connect:ovpn-2", "Connect to Home OpenVPN"),
    ];
    for (key, label) in expected {
        assert_a11y(&panel, key, label);
    }
    bridge.assert_zero_subprocesses();
}

fn segmented_selected<'a>(panel: &'a ViewNode, key: &str) -> Option<&'a str> {
    match must_some(find_by_key(panel, key), key) {
        ViewNode::Segmented { selected, .. } => selected.as_deref(),
        other => panic!("expected Segmented for {key}, got {other:?}"),
    }
}

fn ap_border_color<'a>(panel: &'a ViewNode, key: &str) -> Option<&'a str> {
    match must_some(find_by_key(panel, key), key) {
        ViewNode::Row { props, .. } => props.style.border_color.as_deref(),
        other => panic!("expected Row for {key}, got {other:?}"),
    }
}

fn send_key(mgr: &mut ExtensionManager, key: &str) {
    must_ok(
        mgr.dispatch_action(EXT_ID, "panel_key", json!({ "key": key })),
        key,
    );
}

fn tab_nav_snapshot() -> Value {
    json!({
        "available": true,
        "wireless_enabled": true,
        "connectivity": "full",
        "active_kind": "wifi",
        "active_iface": "wlan0",
        "active_ssid": "Known-A",
        "signal_strength": 82,
        "devices": [wifi_device(true, true, wifi_stats_sample())],
        "access_points": [
            { "ssid": "Known-A", "bssid": "AA:00:00:00:00:01", "strength": 82, "frequency_mhz": 5180, "band": "5ghz", "secured": true, "active": true, "known": true },
            { "ssid": "Known-B", "bssid": "AA:00:00:00:00:02", "strength": 70, "frequency_mhz": 5240, "band": "5ghz", "secured": true, "active": false, "known": true },
            { "ssid": "Other-1", "bssid": "AA:00:00:00:00:03", "strength": 55, "frequency_mhz": 2412, "band": "2.4ghz", "secured": true, "active": false, "known": false }
        ]
    })
}

#[test]
fn band_preference_accepts_segmented_value_and_band_payloads() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ctx = panel_ctx();

    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "toggle_connection_details",
            json!({ "iface": "wlan0" }),
        ),
        "expand details",
    );
    must_ok(
        mgr.dispatch_action(EXT_ID, "set_band", json!({ "value": "5ghz", "index": 2 })),
        "set_band via segmented value",
    );
    let panel = must_some(mgr.render_panel(EXT_ID, &ctx), "panel after 5ghz");
    assert_eq!(segmented_selected(&panel, "wifi_band_pills"), Some("5ghz"));

    must_ok(
        mgr.dispatch_action(EXT_ID, "set_band", json!({ "band": "6ghz" })),
        "set_band via band key",
    );
    let panel = must_some(mgr.render_panel(EXT_ID, &ctx), "panel after 6ghz");
    assert_eq!(segmented_selected(&panel, "wifi_band_pills"), Some("6ghz"));

    bridge.clear_records();
    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "select_ap",
            json!({ "ssid": "OpenGuest", "bssid": "AA:BB:CC:00:00:99", "secured": false, "known": false }),
        ),
        "connect with selected band",
    );
    let connect = must_some(
        bridge
            .network_calls()
            .into_iter()
            .find(|(method, _)| method == "connect"),
        "connect call",
    );
    assert_eq!(connect.1["band"], json!("6ghz"));
    bridge.assert_zero_subprocesses();
}

#[test]
fn keyboard_ap_navigation_stays_within_active_tab() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ctx = panel_ctx();
    let _ = mgr.deliver_event("network.changed", tab_nav_snapshot());

    send_key(&mut mgr, "j");
    send_key(&mut mgr, "Down");
    let available = must_some(mgr.render_panel(EXT_ID, &ctx), "available tab");
    assert_eq!(ap_border_color(&available, "ap:Other-1"), Some("accent"));

    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "set_network_tab",
            json!({ "value": "known", "index": 1 }),
        ),
        "switch to known tab",
    );
    send_key(&mut mgr, "j");
    send_key(&mut mgr, "j");
    let known = must_some(mgr.render_panel(EXT_ID, &ctx), "known tab at end");
    assert_eq!(ap_border_color(&known, "ap:Known-A"), None);
    assert_eq!(ap_border_color(&known, "ap:Known-B"), Some("accent"));

    send_key(&mut mgr, "k");
    let back = must_some(mgr.render_panel(EXT_ID, &ctx), "known tab back at start");
    assert_eq!(ap_border_color(&back, "ap:Known-A"), Some("accent"));
    assert_eq!(ap_border_color(&back, "ap:Known-B"), None);
    bridge.assert_zero_subprocesses();
}

fn assert_eye_button_text(panel: &ViewNode, expected: &str) {
    match must_some(find_by_key(panel, "toggle_password_eye"), "eye button") {
        ViewNode::Button { label, icon, .. } => {
            assert_eq!(label, expected);
            assert!(icon.is_none(), "eye button must not use PUA icon glyph");
        }
        other => panic!("expected Button for toggle_password_eye, got {other:?}"),
    }
}

#[test]
fn escape_clears_prompt_bssid_and_identity_and_eye_button_uses_text() {
    let bridge = Arc::new(NetworkMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ctx = panel_ctx();

    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "select_ap",
            json!({ "ssid": "Corp", "bssid": "AA:BB:CC:DD:EE:01", "secured": true, "known": false, "eap": true }),
        ),
        "open EAP prompt",
    );
    let prompt = must_some(mgr.render_panel(EXT_ID, &ctx), "initial prompt");
    assert_eye_button_text(&prompt, "Show");
    must_ok(
        mgr.dispatch_action(EXT_ID, "toggle_password_visibility", json!({})),
        "reveal password",
    );
    let revealed = must_some(mgr.render_panel(EXT_ID, &ctx), "revealed prompt");
    assert_eye_button_text(&revealed, "Hide");
    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "identity_change",
            json!({ "value": "alice@example.com" }),
        ),
        "enter identity",
    );

    send_key(&mut mgr, "Escape");
    let after_escape = must_some(mgr.render_panel(EXT_ID, &ctx), "after escape");
    assert!(find_by_key(&after_escape, "passphrase_prompt").is_none());

    must_ok(
        mgr.dispatch_action(
            EXT_ID,
            "select_ap",
            json!({ "ssid": "Cafe", "secured": true, "known": false, "eap": true }),
        ),
        "reopen EAP prompt without bssid",
    );
    bridge.clear_records();
    must_ok(
        mgr.dispatch_action(EXT_ID, "password_submit", json!({ "value": "pw" })),
        "submit reopened prompt",
    );
    let connect = must_some(
        bridge
            .network_calls()
            .into_iter()
            .find(|(method, _)| method == "connect"),
        "connect call after reopen",
    );
    assert!(connect.1.get("bssid").is_none());
    assert!(connect.1.get("identity").is_none());
    bridge.assert_zero_subprocesses();
}
