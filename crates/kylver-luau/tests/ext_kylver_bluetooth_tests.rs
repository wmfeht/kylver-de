//! Integration tests for the bundled `kylver.bluetooth` `--!strict` Luau extension
//! (bar badge, popup panel, owned-discovery lifecycle, actions, and IPC).

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use kylver_luau::{
    ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult,
    IconSource, MonitorCtx, PanelCtx, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

const EXT_ID: &str = "kylver.bluetooth";

#[derive(Debug, Clone)]
struct MockAdapter {
    path: String,
    alias: String,
    powered: bool,
    discovering: bool,
    discoverable: bool,
}

impl MockAdapter {
    fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "alias": self.alias,
            "powered": self.powered,
            "discovering": self.discovering,
            "discoverable": self.discoverable,
        })
    }
}

#[derive(Debug, Clone)]
struct MockDevice {
    path: String,
    address: String,
    name: String,
    alias: String,
    icon: Option<String>,
    paired: bool,
    trusted: bool,
    connected: bool,
    blocked: bool,
    rssi: Option<i16>,
    battery_pct: Option<u8>,
}

impl MockDevice {
    fn to_json(&self) -> Value {
        let mut obj = json!({
            "path": self.path,
            "address": self.address,
            "name": self.name,
            "alias": self.alias,
            "paired": self.paired,
            "trusted": self.trusted,
            "connected": self.connected,
            "blocked": self.blocked,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(icon) = &self.icon {
                map.insert("icon".to_owned(), Value::String(icon.clone()));
            }
            if let Some(rssi) = self.rssi {
                map.insert("rssi".to_owned(), json!(rssi));
            }
            if let Some(pct) = self.battery_pct {
                map.insert("battery_pct".to_owned(), json!(pct));
            }
        }
        obj
    }
}

#[derive(Debug)]
struct BluetoothMockState {
    available: bool,
    adapters: Vec<MockAdapter>,
    devices: Vec<MockDevice>,
    config: Value,
    panel_visible: bool,
    fail_set_discovery: bool,
    calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    ipc_targets: Vec<String>,
}

impl Default for BluetoothMockState {
    fn default() -> Self {
        Self {
            available: true,
            adapters: vec![MockAdapter {
                path: "/org/bluez/hci0".to_owned(),
                alias: "kylver-laptop".to_owned(),
                powered: true,
                discovering: false,
                discoverable: false,
            }],
            devices: Vec::new(),
            config: json!({}),
            panel_visible: false,
            fail_set_discovery: false,
            calls: Vec::new(),
            ui_commands: Vec::new(),
            ipc_targets: Vec::new(),
        }
    }
}

impl BluetoothMockState {
    fn snapshot(&self) -> Value {
        json!({
            "available": self.available,
            "adapters": self.adapters.iter().map(MockAdapter::to_json).collect::<Vec<_>>(),
            "devices": self.devices.iter().map(MockDevice::to_json).collect::<Vec<_>>(),
        })
    }
}

#[derive(Default)]
struct BluetoothMockBridge {
    state: Mutex<BluetoothMockState>,
}

impl BluetoothMockBridge {
    fn lock_state(&self) -> MutexGuard<'_, BluetoothMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn snapshot(&self) -> Value {
        self.lock_state().snapshot()
    }

    fn clear_calls(&self) {
        let mut s = self.lock_state();
        s.calls.clear();
        s.ui_commands.clear();
    }

    fn bt_calls(&self) -> Vec<(String, Value)> {
        self.lock_state()
            .calls
            .iter()
            .filter(|(domain, _, _)| *domain == ServiceDomain::Bluetooth)
            .map(|(_, method, params)| (method.clone(), params.clone()))
            .collect()
    }
}

impl HostBridge for BluetoothMockBridge {
    fn config_get(&self, _ext_id: &str) -> HostResult<Value> {
        Ok(self.lock_state().config.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.ui_commands.push(command.clone());
        match command {
            UiCommand::TogglePanel { panel_id, .. }
            | UiCommand::TogglePopup {
                popup_id: panel_id, ..
            } => {
                let owner = panel_id
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| ext_id.to_owned());
                s.panel_visible = !s.panel_visible;
                Ok(json!({
                    "panel_id": owner,
                    "visible": s.panel_visible,
                }))
            }
            UiCommand::OpenPanel { panel_id, .. }
            | UiCommand::OpenPopup {
                popup_id: panel_id, ..
            } => {
                let owner = panel_id
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| ext_id.to_owned());
                s.panel_visible = true;
                Ok(json!({
                    "panel_id": owner,
                    "visible": true,
                }))
            }
            UiCommand::ClosePanel { .. } | UiCommand::ClosePopup { .. } => {
                let closed = s.panel_visible;
                s.panel_visible = false;
                Ok(json!({ "closed": closed }))
            }
            _ => Ok(json!({ "ok": true })),
        }
    }

    fn ipc_register(&self, _ext_id: &str, target: &str) -> HostResult<()> {
        self.lock_state().ipc_targets.push(target.to_owned());
        Ok(())
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.calls.push((domain, method.to_owned(), params.clone()));

        if domain != ServiceDomain::Bluetooth {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "status" | "snapshot" | "read" => Ok(s.snapshot()),
            "set_powered" => {
                let powered = params.as_bool().unwrap_or(false);
                if let Some(adapter) = s.adapters.first_mut() {
                    adapter.powered = powered;
                    if !powered {
                        adapter.discovering = false;
                    }
                }
                Ok(json!({ "ok": true, "powered": powered }))
            }
            "set_discovery" => {
                if s.fail_set_discovery {
                    return Err(HostError::OperationFailed(
                        "BlueZ SetDiscovery failed".to_owned(),
                    ));
                }
                let discovering = params.as_bool().unwrap_or(false);
                if let Some(adapter) = s.adapters.first_mut() {
                    adapter.discovering = discovering;
                }
                Ok(json!({ "ok": true, "discovering": discovering }))
            }
            "connect" => {
                if let Some(addr) = params.as_str()
                    && let Some(dev) = s.devices.iter_mut().find(|d| d.address == addr)
                {
                    dev.connected = true;
                    dev.paired = true;
                }
                Ok(json!({ "ok": true }))
            }
            "disconnect" => {
                if let Some(addr) = params.as_str()
                    && let Some(dev) = s.devices.iter_mut().find(|d| d.address == addr)
                {
                    dev.connected = false;
                }
                Ok(json!({ "ok": true }))
            }
            "pair" => {
                if let Some(addr) = params.as_str()
                    && let Some(dev) = s.devices.iter_mut().find(|d| d.address == addr)
                {
                    dev.paired = true;
                }
                Ok(json!({ "ok": true }))
            }
            "set_trusted" => {
                if let Some(arr) = params.as_array()
                    && let (Some(addr), Some(trusted)) = (
                        arr.first().and_then(Value::as_str),
                        arr.get(1).and_then(Value::as_bool),
                    )
                    && let Some(dev) = s.devices.iter_mut().find(|d| d.address == addr)
                {
                    dev.trusted = trusted;
                }
                Ok(json!({ "ok": true }))
            }
            "remove" => {
                if let Some(addr) = params.as_str() {
                    s.devices.retain(|d| d.address != addr);
                }
                Ok(json!({ "ok": true }))
            }
            _ => Ok(json!({ "ok": false })),
        }
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_bluetooth_manager(bridge: Arc<BluetoothMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errors = mgr.discover_and_load();
    assert!(errors.is_empty(), "unexpected load errors: {errors:?}");
    assert_eq!(mgr.extension_status(EXT_ID), Some(&ExtensionStatus::Active));
    mgr
}

fn assert_ok<T, E: std::fmt::Debug>(res: Result<T, E>, context: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{context}: {err:?}"),
    }
}

fn assert_some<T>(opt: Option<T>, context: &str) -> T {
    match opt {
        Some(val) => val,
        None => panic!("{context}: expected Some, got None"),
    }
}

fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.as_str()),
        ViewNode::BarIconButton {
            label: Some(lbl), ..
        } => out.push(lbl.as_str()),
        ViewNode::Button { label, .. } => out.push(label.as_str()),
        ViewNode::Toggle {
            label, description, ..
        } => {
            out.push(label.as_str());
            if let Some(desc) = description {
                out.push(desc.as_str());
            }
        }
        ViewNode::PanelHero {
            title,
            subtitle,
            trailing,
            ..
        } => {
            out.push(title.as_str());
            if let Some(sub) = subtitle {
                out.push(sub.as_str());
            }
            if let Some(tr) = trailing {
                collect_texts(tr, out);
            }
        }
        ViewNode::SectionHeader {
            title, trailing, ..
        } => {
            out.push(title.as_str());
            if let Some(tr) = trailing {
                collect_texts(tr, out);
            }
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props.events.key.as_deref(),
    };
    if key == Some(target_key) {
        return Some(node);
    }

    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node_by_key(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => trailing
            .as_deref()
            .and_then(|tr| find_node_by_key(tr, target_key)),
        _ => None,
    }
}

fn sample_device(address: &str, name: &str) -> MockDevice {
    MockDevice {
        path: format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")),
        address: address.to_owned(),
        name: name.to_owned(),
        alias: name.to_owned(),
        icon: None,
        paired: false,
        trusted: false,
        connected: false,
        blocked: false,
        rssi: None,
        battery_pct: None,
    }
}

#[test]
fn manifest_declares_expected_metadata_and_ipc_targets() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mgr = load_bluetooth_manager(Arc::clone(&bridge));

    let manifest = assert_some(mgr.extension_manifest(EXT_ID), "bluetooth manifest");
    assert_eq!(manifest.id, EXT_ID);
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Panel));
    assert_eq!(manifest.defaults.get("section"), Some(&json!("right")));
    assert_eq!(manifest.defaults.get("priority"), Some(&json!(-15)));
    assert_eq!(
        manifest.defaults.get("auto_scan_on_open"),
        Some(&json!(true))
    );
    assert_eq!(manifest.defaults.get("show_badge"), Some(&json!(true)));
    assert_eq!(manifest.settings_schema.len(), 2);

    let targets = bridge.lock_state().ipc_targets.clone();
    assert!(
        targets.iter().any(|t| t == EXT_ID),
        "expected IPC target '{EXT_ID}', got {targets:?}"
    );
    assert!(
        targets.iter().any(|t| t == "bluetooth"),
        "expected IPC alias 'bluetooth', got {targets:?}"
    );
}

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

    // 3. Adapter powered off -> dimmed 0.55 with Off tooltip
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
    let off_bar = assert_some(mgr.render_bar(EXT_ID, &h_ctx), "off bar node");
    match &off_bar {
        ViewNode::BarIconButton {
            glyph,
            label,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂲"));
            assert!(label.is_none());
            assert_eq!(props.style.opacity, Some(0.55));
            assert_eq!(props.events.tooltip.as_deref(), Some("Bluetooth · Off"));
        }
        other => panic!("expected BarIconButton for off state, got {other:?}"),
    }

    // 4. Connected device with battery -> accent color + 85% badge + tooltip (horizontal & vertical)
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

    let h_bar = assert_some(mgr.render_bar(EXT_ID, &h_ctx), "horizontal connected bar");
    match &h_bar {
        ViewNode::BarIconButton {
            glyph,
            label,
            props,
            ..
        } => {
            assert_eq!(glyph.as_deref(), Some("󰂱"));
            assert_eq!(label.as_deref(), Some("85%"));
            assert_eq!(props.style.color.as_deref(), Some("accent"));
            assert_eq!(props.style.opacity, Some(1.0));
            let tip = assert_some(props.events.tooltip.as_deref(), "connected tooltip");
            assert!(
                tip.contains("WH-1000XM5") && tip.contains("85%"),
                "unexpected tooltip: {tip}"
            );
        }
        other => panic!("expected horizontal BarIconButton, got {other:?}"),
    }

    let v_bar = assert_some(mgr.render_bar(EXT_ID, &v_ctx), "vertical connected bar");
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

    // 5. Connected devices without battery -> connected count badge ("2")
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
    let count_bar = assert_some(mgr.render_bar(EXT_ID, &h_ctx), "connected count bar");
    match &count_bar {
        ViewNode::BarIconButton { label, .. } => {
            assert_eq!(label.as_deref(), Some("2"));
        }
        other => panic!("expected BarIconButton with count badge, got {other:?}"),
    }

    // 6. Disabling show_badge hides badge label
    assert_ok(
        mgr.on_config_changed(EXT_ID, json!({ "show_badge": false })),
        "disable show_badge",
    );
    let no_badge_bar = assert_some(mgr.render_bar(EXT_ID, &h_ctx), "no-badge bar");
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
        off_texts.contains(&"kylver-laptop")
            && off_texts.contains(&"Off")
            && off_texts.contains(&"Bluetooth is off")
            && off_texts.contains(&"Turn On"),
        "unexpected off panel texts: {off_texts:?}"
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
        idle_texts.contains(&"Ready") && idle_texts.contains(&"Scan"),
        "unexpected idle panel texts: {idle_texts:?}"
    );
    let idle_indicator = assert_some(
        find_node_by_key(&idle_panel, "bt_scan_indicator"),
        "idle scan indicator",
    );
    match idle_indicator {
        ViewNode::Icon { props, .. } => assert!(props.style.loop_rotate.is_none()),
        other => panic!("expected Icon for bt_scan_indicator, got {other:?}"),
    }

    // 3. Scanning + populated devices (including BLE MAC-only & UUID-only beacons that must be filtered!)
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
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());

    let scan_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "scanning panel");
    let mut scan_texts = Vec::new();
    collect_texts(&scan_panel, &mut scan_texts);

    // Categories & human devices present
    for expected in [
        "Connected",
        "WH-1000XM5",
        "󰁹 74%",
        "Paired",
        "MX Master 3S",
        "Available",
        "8BitDo Pro 2",
        "Living Room Speaker",
        "Stop",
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
    // Raw BLE beacons filtered out, while alias-renamed device is preserved!
    assert!(find_node_by_key(&scan_panel, "bt_dev_available:DE:AD:BE:EF:00:01").is_none());
    assert!(find_node_by_key(&scan_panel, "bt_dev_available:DE:AD:BE:EF:00:02").is_none());
    assert!(find_node_by_key(&scan_panel, "bt_dev_available:DE:AD:BE:EF:00:03").is_none());
    assert!(find_node_by_key(&scan_panel, "bt_dev_available:DE:AD:BE:EF:00:09").is_some());

    // Icon heuristics verified
    match assert_some(
        find_node_by_key(&scan_panel, "bt_icon:AA:11:22:33:44:01"),
        "headphones icon",
    ) {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            ..
        } => assert_eq!(glyph.as_str(), "󰋋"),
        other => panic!("expected Glyph Icon, got {other:?}"),
    }
    match assert_some(
        find_node_by_key(&scan_panel, "bt_icon:AA:11:22:33:44:02"),
        "mouse icon",
    ) {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            ..
        } => assert_eq!(glyph.as_str(), "󰍽"),
        other => panic!("expected Glyph Icon, got {other:?}"),
    }
    match assert_some(
        find_node_by_key(&scan_panel, "bt_icon:AA:11:22:33:44:03"),
        "gamepad icon",
    ) {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            ..
        } => assert_eq!(glyph.as_str(), "󰊴"),
        other => panic!("expected Glyph Icon, got {other:?}"),
    }

    // loop_rotate enabled when scanning and reduce_motion == false
    match assert_some(
        find_node_by_key(&scan_panel, "bt_scan_indicator"),
        "scan indicator",
    ) {
        ViewNode::Icon { props, .. } => assert!(props.style.loop_rotate.is_some()),
        other => panic!("expected Icon, got {other:?}"),
    }
    match assert_some(
        find_node_by_key(&scan_panel, "bt_scan_progress"),
        "scan progress",
    ) {
        ViewNode::Progress { pulsing, .. } => assert!(*pulsing),
        other => panic!("expected Progress, got {other:?}"),
    }

    // 4. reduce_motion == true disables loop_rotate and pulsing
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
        ViewNode::Icon { props, .. } => assert!(props.style.loop_rotate.is_none()),
        other => panic!("expected Icon, got {other:?}"),
    }
    match assert_some(
        find_node_by_key(&reduced_panel, "bt_scan_progress"),
        "reduced scan progress",
    ) {
        ViewNode::Progress { pulsing, .. } => assert!(!*pulsing),
        other => panic!("expected Progress, got {other:?}"),
    }
}

#[test]
fn fingerprint_dedupes_redundant_events_and_zero_idle_timers_exist() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));

    // Identical snapshot returns false -> ExtensionManager skips redraw.
    let same = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(
        !same.iter().any(|id| id == EXT_ID),
        "identical snapshot must not trigger redraw: {same:?}"
    );

    // Mutated snapshot returns true -> ExtensionManager marks dirty.
    bridge.lock_state().adapters[0].discovering = true;
    let changed = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(
        changed.iter().any(|id| id == EXT_ID),
        "changed snapshot must trigger redraw: {changed:?}"
    );

    // Zero timers scheduled even far into the future.
    let fired = mgr.tick_timers(Instant::now() + Duration::from_secs(60));
    assert!(
        !fired.iter().any(|id| id == EXT_ID),
        "kylver.bluetooth must have zero idle polling timers"
    );
}

#[test]
fn owned_discovery_starts_and_stops_cleanly_without_clobbering_external_scan() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    bridge.clear_calls();

    // Case 1: Adapter is powered and NOT discovering -> opening panel starts owned discovery.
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

    // Case 2: External scan ALREADY running -> opening & closing panel MUST NOT clobber it!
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

    // Case 3: Power-off while owned discovery is active stops owned discovery first.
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

    // Case 4: Host-driven panel close via render_bar(panel_open = false) stops owned discovery.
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

    // Case 5: auto_scan_on_open = false skips auto-scan on panel open.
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

    // Case 6: destroy() stops owned discovery cleanly.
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
    // 1. Host-side Escape/backdrop dismissal desync regression:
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

    // Simulate host-side Escape / backdrop dismissal without any intermediate render_bar(true)
    // and with BlueZ discovery stopped externally.
    {
        let mut s = bridge.lock_state();
        s.panel_visible = false;
        s.adapters[0].discovering = false;
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    bridge.clear_calls();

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

    // Simulate another host-side dismissal, then invoke IPC `toggle`:
    // host toggles false -> true, so IPC must return `{ ok: true, open: true }` and start discovery.
    {
        let mut s = bridge.lock_state();
        s.panel_visible = false;
        s.adapters[0].discovering = false;
    }
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    bridge.clear_calls();

    let ipc_reopen = assert_ok(
        mgr.on_ipc("bluetooth", "toggle", Vec::new()),
        "ipc toggle after host dismissal",
    );
    assert_eq!(ipc_reopen["ok"], json!(true));
    assert_eq!(ipc_reopen["open"], json!(true));
    assert!(bridge.lock_state().panel_visible);
    assert!(bridge.lock_state().adapters[0].discovering);

    // Next IPC `toggle` toggles true -> false and stops owned discovery.
    bridge.clear_calls();
    let ipc_close = assert_ok(
        mgr.on_ipc("bluetooth", "toggle", Vec::new()),
        "ipc toggle close",
    );
    assert_eq!(ipc_close["ok"], json!(true));
    assert_eq!(ipc_close["open"], json!(false));
    assert!(!bridge.lock_state().panel_visible);
    assert!(
        bridge
            .bt_calls()
            .iter()
            .any(|(m, p)| m == "set_discovery" && *p == json!(false)),
        "closing via ipc toggle must stop owned discovery; calls={:?}",
        bridge.bt_calls()
    );

    // 2. CLI/IPC-initiated scan (`on_ipc("scan", ["on"])`) must NOT be owned by the popup,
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
    assert_eq!(ipc_open["ok"], json!(true));
    assert_eq!(ipc_open["open"], json!(true));
    let ipc_close_after_cli = assert_ok(mgr.on_ipc("bluetooth", "close", Vec::new()), "ipc close");
    assert_eq!(ipc_close_after_cli["ok"], json!(true));
    assert_eq!(ipc_close_after_cli["open"], json!(false));
    assert!(
        !bridge.bt_calls().iter().any(|(m, _)| m == "set_discovery"),
        "closing popup must not stop CLI-initiated scan; calls={:?}",
        bridge.bt_calls()
    );
    assert!(bridge.lock_state().adapters[0].discovering);

    // 3. destroy() when adapters list is empty succeeds cleanly without errors.
    {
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

    // 4. destroy() when set_discovery returns an error succeeds cleanly without failing.
    {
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
}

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

    // 1. Scan toggle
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

    // 2. Connect & Disconnect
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

    // 3. Pair nearby device -> pair + set_trusted(true) + connect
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

    // 4. Expand device row -> reveals Trust & Forget secondary actions
    assert_ok(
        mgr.dispatch_action(
            EXT_ID,
            "toggle_device_expand",
            json!({ "address": "11:22:33:44:55:01" }),
        ),
        "expand device",
    );
    let expanded_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "expanded panel");
    assert!(find_node_by_key(&expanded_panel, "bt_trust:11:22:33:44:55:01").is_some());
    assert!(find_node_by_key(&expanded_panel, "bt_forget:11:22:33:44:55:01").is_some());

    // 5. Trust action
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

    // 6. 2-click Forget confirmation: first click arms confirmation without calling remove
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
    let confirm_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "confirm forget panel");
    assert!(find_node_by_key(&confirm_panel, "bt_forget_confirm:11:22:33:44:55:01").is_some());
    assert!(find_node_by_key(&confirm_panel, "bt_forget_cancel:11:22:33:44:55:01").is_some());

    // Cancel disarms confirmation
    assert_ok(
        mgr.dispatch_action(EXT_ID, "cancel_forget", Value::Null),
        "cancel_forget",
    );
    let cancelled_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "cancelled panel");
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

    // 7. Power action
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
    assert_eq!(status["paired_count"], json!(1));
    assert_eq!(status["connected_count"], json!(0));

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

    // connect / disconnect / pair / remove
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

    // power off / on / toggle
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

    // Missing MAC returns structured error
    let bad_conn = assert_ok(
        mgr.on_ipc("bluetooth", "connect", Vec::new()),
        "ipc bad connect",
    );
    assert_eq!(bad_conn["ok"], json!(false));
}
