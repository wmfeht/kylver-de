// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn bar_rendering_covers_unavailable_off_horizontal_vertical_and_badges() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    bridge.lock_state().available = false;
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));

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

    // 1. Unavailable -> nil
    assert!(mgr.render_bar(EXT_ID, &h_ctx).is_none());

    // 2. Available but 0 adapters -> nil
    {
        let mut s = bridge.lock_state();
        s.available = true;
        s.adapters.clear();
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(mgr.render_bar(EXT_ID, &h_ctx).is_none());

    check_powered_off_bar(&mut mgr, &bridge, &h_ctx);
    check_battery_badges(&mut mgr, &bridge, &h_ctx, &v_ctx);
    check_count_badge(&mut mgr, &bridge, &h_ctx);
}

fn check_powered_off_bar(
    mgr: &mut ExtensionManager,
    bridge: &BluetoothMockBridge,
    h_ctx: &MonitorCtx,
) {
    {
        let mut s = bridge.lock_state();
        s.adapters.push(MockAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "kylver-laptop".to_owned(),
            powered: false,
            discovering: false,
            discoverable: false,
        });
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let off_bar = assert_some(mgr.render_bar(EXT_ID, h_ctx), "off bar node");
    match &off_bar {
        ViewNode::BarIconButton {
            glyph,
            label,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂲"));
            assert!(label.is_none());
            assert_off_style(props);
        }
        other => panic!("expected BarIconButton for off state, got {other:?}"),
    }
}

fn assert_off_style(props: &kylver_luau::NodeProps) {
    assert_eq!(props.style.opacity, Some(0.55));
    assert_eq!(props.events.tooltip.as_deref(), Some("Bluetooth · Off"));
}

fn assert_connected_style(props: &kylver_luau::NodeProps) {
    assert_eq!(props.style.color.as_deref(), Some("accent"));
    assert_eq!(props.style.opacity, Some(1.0));
}

fn check_battery_badges(
    mgr: &mut ExtensionManager,
    bridge: &BluetoothMockBridge,
    h_ctx: &MonitorCtx,
    v_ctx: &MonitorCtx,
) {
    {
        let mut s = bridge.lock_state();
        s.adapters[0].powered = true;
        let mut headphones = sample_device("AA:BB:CC:DD:EE:01", "WH-1000XM5");
        headphones.icon = Some("audio-headphones".to_owned());
        headphones.paired = true;
        headphones.trusted = true;
        headphones.connected = true;
        headphones.battery_pct = Some(85);
        s.devices.push(headphones);
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());

    let h_bar = assert_some(mgr.render_bar(EXT_ID, h_ctx), "horizontal connected bar");
    match &h_bar {
        ViewNode::BarIconButton {
            glyph,
            label,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂱"));
            assert_eq!(label.as_deref(), Some("85%"));
            assert_connected_style(props);
            let tip = assert_some(props.events.tooltip.as_deref(), "connected tooltip");
            assert!(
                tip.contains("WH-1000XM5") && tip.contains("85%"),
                "unexpected tooltip: {tip}"
            );
        }
        other => panic!("expected horizontal BarIconButton, got {other:?}"),
    }

    let v_bar = assert_some(mgr.render_bar(EXT_ID, v_ctx), "vertical connected bar");
    match &v_bar {
        ViewNode::Col {
            children, props, ..
        } => {
            assert_eq!(props.events.key.as_deref(), Some("bt_bar_btn"));
            assert_eq!(children.len(), 2);
            let mut texts = Vec::new();
            collect_texts(&v_bar, &mut texts);
            assert!(
                texts.contains(&"85%"),
                "expected vertical badge '85%', got {texts:?}"
            );
            let tip = assert_some(props.events.tooltip.as_deref(), "vertical tooltip");
            assert!(tip.contains("WH-1000XM5"));
        }
        other => panic!("expected vertical Col bar badge, got {other:?}"),
    }
}

fn check_count_badge(mgr: &mut ExtensionManager, bridge: &BluetoothMockBridge, h_ctx: &MonitorCtx) {
    {
        let mut s = bridge.lock_state();
        s.devices[0].battery_pct = None;
        let mut kb = sample_device("AA:BB:CC:DD:EE:02", "Keychron Q1");
        kb.icon = Some("input-keyboard".to_owned());
        kb.paired = true;
        kb.connected = true;
        s.devices.push(kb);
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let count_bar = assert_some(mgr.render_bar(EXT_ID, h_ctx), "connected count bar");
    match &count_bar {
        ViewNode::BarIconButton { label, .. } => {
            assert_eq!(label.as_deref(), Some("2"));
        }
        other => panic!("expected BarIconButton with count badge, got {other:?}"),
    }

    // Disabling show_badge hides badge label
    assert_ok(
        mgr.on_config_changed(EXT_ID, json!({ "show_badge": false })),
        "disable show_badge",
    );
    let no_badge_bar = assert_some(mgr.render_bar(EXT_ID, h_ctx), "no-badge bar");
    match &no_badge_bar {
        ViewNode::BarIconButton { label, .. } => assert!(label.is_none()),
        other => panic!("expected BarIconButton without badge, got {other:?}"),
    }
}

#[test]
fn panel_rendering_covers_states_device_categories_ble_filtering_and_reduce_motion() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    bridge.lock_state().adapters[0].powered = false;
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));

    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 350.0,
        max_height: 520.0,
        reduce_motion: false,
        ..PanelCtx::default()
    };

    // 1. Off state: hero with adapter alias, "Off", trailing power toggle, "Turn On" button
    let off_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "off panel");
    let mut off_texts = Vec::new();
    collect_texts(&off_panel, &mut off_texts);
    assert!(
        off_texts.contains(&"Bluetooth")
            && off_texts.contains(&"Bluetooth is off")
            && off_texts.contains(&"Turn On"),
        "unexpected off panel texts: {off_texts:?}"
    );
    assert_eq!(
        node_tooltip(&off_panel, "bt_hero_identity"),
        Some("kylver-laptop")
    );
    assert!(find_node_by_key(&off_panel, "bt_power_toggle").is_some());
    assert!(find_node_by_key(&off_panel, "bt_discovery_bar").is_none());

    // 2. Idle powered state (no devices, not scanning)
    bridge.lock_state().adapters[0].powered = true;
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let idle_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "idle panel");
    let mut idle_texts = Vec::new();
    collect_texts(&idle_panel, &mut idle_texts);
    assert!(
        idle_texts.contains(&"Discovery idle") && idle_texts.contains(&"Scan"),
        "unexpected idle panel texts: {idle_texts:?}"
    );
    let idle_indicator = assert_some(
        find_node_by_key(&idle_panel, "bt_scan_indicator"),
        "idle scan indicator",
    );
    match idle_indicator {
        ViewNode::Icon { props, .. } => assert!(props.style.loop_opacity.is_none()),
        other => panic!("expected Icon for bt_scan_indicator, got {other:?}"),
    }

    populate_scan(&bridge);
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let collapsed_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "collapsed panel");
    let mut collapsed_texts = Vec::new();
    collect_texts(&collapsed_panel, &mut collapsed_texts);
    assert!(
        collapsed_texts.contains(&"CONNECTED · 1")
            && collapsed_texts.contains(&"MX Master 3S")
            && collapsed_texts.contains(&"2 nearby"),
        "expected disclosure summaries while collapsed, got {collapsed_texts:?}"
    );
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_paired_section", Value::Null),
        "expand paired section",
    );
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_available_section", Value::Null),
        "expand available section",
    );
    let scan_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "scanning panel");
    assert_scan_categories(&scan_panel);
    assert_beacon_filtering(&scan_panel);
    assert_device_icons(&scan_panel);
    check_scan_motion(&mut mgr, &scan_panel, panel_ctx);
}

fn populate_scan(bridge: &BluetoothMockBridge) {
    {
        let mut s = bridge.lock_state();
        s.adapters[0].discovering = true;

        let mut connected_hp = sample_device("AA:11:22:33:44:01", "WH-1000XM5");
        connected_hp.icon = Some("audio-headphones".to_owned());
        connected_hp.paired = true;
        connected_hp.trusted = true;
        connected_hp.connected = true;
        connected_hp.battery_pct = Some(74);

        let mut paired_mouse = sample_device("AA:11:22:33:44:02", "MX Master 3S");
        paired_mouse.icon = Some("input-mouse".to_owned());
        paired_mouse.paired = true;

        let mut avail_pad = sample_device("AA:11:22:33:44:03", "8BitDo Pro 2");
        avail_pad.icon = Some("input-gaming".to_owned());
        avail_pad.rssi = Some(-52);

        // MAC-only BLE beacon (must be filtered out)
        let mut mac_beacon = sample_device("DE:AD:BE:EF:00:01", "DE-AD-BE-EF-00-01");
        mac_beacon.rssi = Some(-45);

        // UUID-only BLE beacon (must be filtered out)
        let mut uuid_beacon =
            sample_device("DE:AD:BE:EF:00:02", "550e8400-e29b-41d4-a716-446655440000");
        uuid_beacon.rssi = Some(-40);

        // Hex-ID BLE beacon (must be filtered out)
        let mut hex_beacon = sample_device("DE:AD:BE:EF:00:03", "0x1A2B3C4D");
        hex_beacon.rssi = Some(-41);

        // User-renamed device whose raw advertised name is MAC-like but alias is human-readable (must be kept!)
        let mut renamed_speaker = sample_device("DE:AD:BE:EF:00:09", "DE:AD:BE:EF:00:09");
        renamed_speaker.alias = "Living Room Speaker".to_owned();
        renamed_speaker.icon = Some("audio-speakers".to_owned());
        renamed_speaker.rssi = Some(-58);

        s.devices = vec![
            connected_hp,
            paired_mouse,
            avail_pad,
            mac_beacon,
            uuid_beacon,
            hex_beacon,
            renamed_speaker,
        ];
    }
}

fn assert_scan_categories(scan_panel: &ViewNode) {
    let mut scan_texts = Vec::new();
    collect_texts(scan_panel, &mut scan_texts);

    // Categories & human devices present
    for expected in [
        "CONNECTED · 1",
        "WH-1000XM5",
        "74%",
        "Paired",
        "MX Master 3S",
        "Available",
        "8BitDo Pro 2",
        "Living Room Speaker",
        "Stop",
        "Bluetooth settings",
    ] {
        assert!(
            scan_texts.iter().any(|t| t.contains(expected)),
            "expected '{expected}' in panel texts: {scan_texts:?}"
        );
    }
    // RSSI indicator present for available device
    assert!(
        scan_texts.iter().any(|t| t.contains("-52 dBm")),
        "expected RSSI dBm readout, got {scan_texts:?}"
    );
}

fn assert_beacon_filtering(scan_panel: &ViewNode) {
    for key in [
        "bt_dev_available:DE:AD:BE:EF:00:01",
        "bt_dev_available:DE:AD:BE:EF:00:02",
        "bt_dev_available:DE:AD:BE:EF:00:03",
    ] {
        assert!(find_node_by_key(scan_panel, key).is_none());
    }
    assert!(find_node_by_key(scan_panel, "bt_dev_available:DE:AD:BE:EF:00:09").is_some());
}

fn assert_device_icons(scan_panel: &ViewNode) {
    match assert_some(
        find_node_by_key(scan_panel, "bt_icon:AA:11:22:33:44:01"),
        "headphones icon",
    ) {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            ..
        } => assert_eq!(glyph.as_str(), "headphones"),
        other => panic!("expected Glyph Icon, got {other:?}"),
    }
    match assert_some(
        find_node_by_key(scan_panel, "bt_icon:AA:11:22:33:44:02"),
        "mouse icon",
    ) {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            ..
        } => assert_eq!(glyph.as_str(), "mouse"),
        other => panic!("expected Glyph Icon, got {other:?}"),
    }
    match assert_some(
        find_node_by_key(scan_panel, "bt_icon:AA:11:22:33:44:03"),
        "gamepad icon",
    ) {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            ..
        } => assert_eq!(glyph.as_str(), "󰊴"),
        other => panic!("expected Glyph Icon, got {other:?}"),
    }
}

fn check_scan_motion(mgr: &mut ExtensionManager, scan_panel: &ViewNode, panel_ctx: PanelCtx) {
    match assert_some(
        find_node_by_key(scan_panel, "bt_scan_indicator"),
        "scan indicator",
    ) {
        ViewNode::Icon { props, .. } => assert!(props.style.loop_opacity.is_some()),
        other => panic!("expected Icon, got {other:?}"),
    }

    let reduced_ctx = PanelCtx {
        reduce_motion: true,
        ..panel_ctx
    };
    let reduced_panel = assert_some(
        mgr.render_panel(EXT_ID, &reduced_ctx),
        "reduce_motion scanning panel",
    );
    match assert_some(
        find_node_by_key(&reduced_panel, "bt_scan_indicator"),
        "reduced scan indicator",
    ) {
        ViewNode::Icon { props, .. } => assert!(props.style.loop_opacity.is_none()),
        other => panic!("expected Icon, got {other:?}"),
    }
}
