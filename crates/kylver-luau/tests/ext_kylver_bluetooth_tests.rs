// SPDX-License-Identifier: MIT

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
    async_pending: bool,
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
            async_pending: false,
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
            "set_powered" => Ok(s.set_powered(params.as_bool().unwrap_or(false))),
            "set_discovery" => s.set_discovery(&params),
            _ => Ok(s.device_call(method, &params)),
        }
    }
}

impl BluetoothMockState {
    fn set_powered(&mut self, powered: bool) -> Value {
        if self.async_pending {
            return json!({ "ok": true, "powered": powered, "pending": true });
        }
        if let Some(adapter) = self.adapters.first_mut() {
            adapter.powered = powered;
            if !powered {
                adapter.discovering = false;
            }
        }
        json!({ "ok": true, "powered": powered })
    }

    fn set_discovery(&mut self, params: &Value) -> HostResult<Value> {
        if self.fail_set_discovery {
            return Err(HostError::OperationFailed(
                "BlueZ SetDiscovery failed".to_owned(),
            ));
        }
        let discovering = params.as_bool().unwrap_or(false);
        if self.async_pending {
            return Ok(json!({ "ok": true, "discovering": discovering, "pending": true }));
        }
        if let Some(adapter) = self.adapters.first_mut() {
            adapter.discovering = discovering;
        }
        Ok(json!({ "ok": true, "discovering": discovering }))
    }

    fn device_mut(&mut self, addr: &str) -> Option<&mut MockDevice> {
        self.devices.iter_mut().find(|d| d.address == addr)
    }

    fn set_trusted(&mut self, params: &Value) {
        let Some(arr) = params.as_array() else {
            return;
        };
        let (Some(addr), Some(trusted)) = (
            arr.first().and_then(Value::as_str),
            arr.get(1).and_then(Value::as_bool),
        ) else {
            return;
        };
        if let Some(dev) = self.device_mut(addr) {
            dev.trusted = trusted;
        }
    }

    fn device_from_address(&mut self, params: &Value) -> Option<&mut MockDevice> {
        self.device_mut(params.as_str()?)
    }

    fn device_call(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "connect" => {
                if let Some(dev) = self.device_from_address(params) {
                    dev.connected = true;
                    dev.paired = true;
                }
            }
            "disconnect" => {
                if let Some(dev) = self.device_from_address(params) {
                    dev.connected = false;
                }
            }
            "pair" => {
                if let Some(dev) = self.device_from_address(params) {
                    dev.paired = true;
                }
            }
            "set_trusted" => self.set_trusted(params),
            "remove" => {
                if let Some(addr) = params.as_str() {
                    self.devices.retain(|d| d.address != addr);
                }
            }
            _ => return json!({ "ok": false }),
        }
        json!({ "ok": true })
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
    assert_bar_placement(manifest);
    assert_bluetooth_settings(manifest);
    assert_ipc_targets(&bridge);
}

fn assert_bar_placement(manifest: &kylver_luau::ExtensionManifest) {
    assert_eq!(manifest.defaults.get("section"), Some(&json!("right")));
    assert_eq!(manifest.defaults.get("priority"), Some(&json!(-15)));
}

fn assert_bluetooth_settings(manifest: &kylver_luau::ExtensionManifest) {
    assert_eq!(
        manifest.defaults.get("auto_scan_on_open"),
        Some(&json!(true))
    );
    assert_eq!(manifest.defaults.get("show_badge"), Some(&json!(true)));
    assert_eq!(manifest.settings_schema.len(), 2);
}

fn assert_ipc_targets(bridge: &BluetoothMockBridge) {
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
fn closed_bar_ignores_scanning_rssi_and_unpaired_device_floods() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));

    // Panel is closed; adding nearby unpaired devices and updating their RSSI must not redraw bar.
    {
        let mut s = bridge.lock_state();
        let mut nearby = sample_device("11:22:33:44:55:99", "Nearby Speaker");
        nearby.rssi = Some(-65);
        s.devices.push(nearby);
    }
    let first = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(
        !first.iter().any(|id| id == EXT_ID),
        "nearby unpaired device while panel is closed must not trigger bar redraw: {first:?}"
    );

    for rssi in -64..=-50 {
        bridge.lock_state().devices[0].rssi = Some(rssi);
        let res = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
        assert!(
            !res.iter().any(|id| id == EXT_ID),
            "RSSI change {rssi} while panel is closed must not trigger bar redraw: {res:?}"
        );
    }
}

#[test]
fn open_panel_ignores_invisible_ble_beacons_and_handles_async_error_and_daemon_recovery() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));

    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel",
    );

    // MAC-only and UUID-only BLE beacons are filtered out of panel rendering, so bursts return false.
    {
        let mut s = bridge.lock_state();
        let mut beacon = sample_device("DE:AD:BE:EF:10:01", "DE:AD:BE:EF:10:01");
        beacon.rssi = Some(-55);
        s.devices.push(beacon);
    }
    let beacon_added = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(
        !beacon_added.iter().any(|id| id == EXT_ID),
        "invisible MAC beacon must not trigger panel rebuild: {beacon_added:?}"
    );

    // Async error arrives on dedicated bluetooth.error topic and survives a plain bluetooth.changed.
    bridge.lock_state().adapters[0].powered = false;
    let err_notified = mgr.deliver_event(
        "bluetooth.error",
        json!({
            "error": "Bluetooth adapter is blocked by rfkill",
            "operation": "bluetooth.set_powered",
        }),
    );
    assert!(err_notified.iter().any(|id| id == EXT_ID));
    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };
    let err_panel = assert_some(mgr.render_panel(EXT_ID, &panel_ctx), "error panel");
    let mut texts = Vec::new();
    collect_texts(&err_panel, &mut texts);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Bluetooth adapter is blocked by rfkill")),
        "expected rfkill error banner to survive plain bluetooth.changed, got {texts:?}"
    );

    assert_daemon_recovery(&mut mgr, &bridge, &panel_ctx);
}

fn assert_daemon_recovery(
    mgr: &mut ExtensionManager,
    bridge: &BluetoothMockBridge,
    panel_ctx: &PanelCtx,
) {
    {
        let mut s = bridge.lock_state();
        s.available = false;
        s.adapters.clear();
        s.devices.clear();
    }
    let lost = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(lost.iter().any(|id| id == EXT_ID));

    {
        let mut s = bridge.lock_state();
        s.available = true;
        s.adapters.push(MockAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "recovered-bt".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        });
    }
    let recovered = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    assert!(recovered.iter().any(|id| id == EXT_ID));
    let recovered_panel = assert_some(mgr.render_panel(EXT_ID, panel_ctx), "recovered panel");
    let mut rec_texts = Vec::new();
    collect_texts(&recovered_panel, &mut rec_texts);
    assert!(rec_texts.contains(&"Bluetooth"));
    assert_eq!(
        node_tooltip(&recovered_panel, "bt_hero_identity"),
        Some("recovered-bt")
    );
    assert!(
        !rec_texts.iter().any(|t| t.contains("blocked by rfkill")),
        "stale error banner must clear on daemon recovery: {rec_texts:?}"
    );
}

#[test]
fn standalone_bluetooth_error_reverts_optimistic_state_and_clears_owned_discovery() {
    check_standalone_error_reverts_optimistic_power();
    check_standalone_error_reverts_optimistic_discovery_and_clears_owner();
    check_standalone_error_survives_recovery_clear();
}

fn bar_tooltip(mgr: &mut ExtensionManager) -> Option<String> {
    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };
    match mgr.render_bar(EXT_ID, &monitor_ctx) {
        Some(ViewNode::BarIconButton { props, .. }) => props.events.tooltip.clone(),
        _ => None,
    }
}

fn panel_texts(mgr: &mut ExtensionManager, panel_ctx: &PanelCtx) -> Vec<String> {
    let panel = assert_some(mgr.render_panel(EXT_ID, panel_ctx), "bluetooth panel");
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    texts.into_iter().map(str::to_owned).collect()
}

fn check_standalone_error_reverts_optimistic_power() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.adapters[0].powered = false;
        s.async_pending = true;
    }
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    // Panel closed: standalone bluetooth.error must revert optimistic bar power state and return dirty.
    let power_closed = assert_ok(
        mgr.on_ipc("bluetooth", "power", vec![json!("on")]),
        "optimistic ipc power on while closed",
    );
    assert_eq!(power_closed["ok"], json!(true));
    assert_eq!(
        bar_tooltip(&mut mgr).as_deref(),
        Some("Bluetooth · No devices connected")
    );
    let closed_err = mgr.deliver_event(
        "bluetooth.error",
        json!({
            "error": "rfkill soft block",
            "operation": "bluetooth.set_powered",
        }),
    );
    assert!(
        closed_err.iter().any(|id| id == EXT_ID),
        "standalone bluetooth.error reverting closed bar state must trigger redraw: {closed_err:?}"
    );
    assert_eq!(bar_tooltip(&mut mgr).as_deref(), Some("Bluetooth · Off"));

    // Panel open: optimistic set_powered(true) reverted without bluetooth.changed; banner survives later changed.
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel for power revert",
    );
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_power", json!({ "checked": true })),
        "optimistic power on",
    );
    let optimistic_texts = panel_texts(&mut mgr, &panel_ctx);
    assert!(
        optimistic_texts.iter().any(|t| t == "Discovery idle"),
        "expected optimistic powered-on state, got {optimistic_texts:?}"
    );
    let err_notified = mgr.deliver_event(
        "bluetooth.error",
        json!({
            "error": "Bluetooth adapter is blocked by rfkill",
            "operation": "bluetooth.set_powered",
        }),
    );
    assert!(err_notified.iter().any(|id| id == EXT_ID));

    let reverted_texts = panel_texts(&mut mgr, &panel_ctx);
    assert!(
        reverted_texts.iter().any(|t| t == "Bluetooth is off"),
        "expected panel to revert to off state, got {reverted_texts:?}"
    );
    assert!(
        reverted_texts
            .iter()
            .any(|t| t.contains("Bluetooth adapter is blocked by rfkill")),
        "expected error banner after standalone bluetooth.error, got {reverted_texts:?}"
    );
    assert_eq!(bar_tooltip(&mut mgr).as_deref(), Some("Bluetooth · Off"));

    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let after_changed_texts = panel_texts(&mut mgr, &panel_ctx);
    assert!(
        after_changed_texts
            .iter()
            .any(|t| t.contains("Bluetooth adapter is blocked by rfkill")),
        "plain bluetooth.changed must not clear error banner, got {after_changed_texts:?}"
    );
}

fn check_standalone_error_reverts_optimistic_discovery_and_clears_owner() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    bridge.lock_state().async_pending = true;
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };

    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel with auto scan pending",
    );
    let optimistic_texts = panel_texts(&mut mgr, &panel_ctx);
    assert!(
        optimistic_texts.iter().any(|t| t.contains("Scanning")),
        "expected optimistic Scanning state, got {optimistic_texts:?}"
    );
    assert_eq!(
        bar_tooltip(&mut mgr).as_deref(),
        Some("Bluetooth · Scanning…")
    );

    let err_notified = mgr.deliver_event(
        "bluetooth.error",
        json!({
            "error": "Discovery failed: adapter busy",
            "operation": "bluetooth.set_discovery",
        }),
    );
    assert!(err_notified.iter().any(|id| id == EXT_ID));

    let reverted_texts = panel_texts(&mut mgr, &panel_ctx);
    assert!(
        !reverted_texts.iter().any(|t| t.contains("Scanning")),
        "expected panel to revert out of Scanning state, got {reverted_texts:?}"
    );
    assert!(
        reverted_texts.iter().any(|t| t == "Discovery idle"),
        "expected Discovery idle after failed scan, got {reverted_texts:?}"
    );
    assert!(
        reverted_texts
            .iter()
            .any(|t| t.contains("Discovery failed: adapter busy")),
        "expected discovery error banner, got {reverted_texts:?}"
    );
    assert_eq!(
        bar_tooltip(&mut mgr).as_deref(),
        Some("Bluetooth · No devices connected")
    );

    let _ = mgr.deliver_event("bluetooth.changed", bridge.snapshot());
    let after_changed_texts = panel_texts(&mut mgr, &panel_ctx);
    assert!(
        after_changed_texts
            .iter()
            .any(|t| t.contains("Discovery failed: adapter busy")),
        "plain bluetooth.changed must not clear discovery error banner, got {after_changed_texts:?}"
    );

    // Closing the panel must NOT send set_discovery(false) because owns_discovery was cleared.
    bridge.clear_calls();
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "close panel after failed discovery",
    );
    let close_calls = bridge.bt_calls();
    assert!(
        !close_calls.iter().any(|(m, _)| m == "set_discovery"),
        "owns_discovery must be cleared on failed set_discovery; calls={close_calls:?}"
    );
}

fn check_standalone_error_survives_recovery_clear() {
    let bridge = Arc::new(BluetoothMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.available = false;
        s.adapters.clear();
    }
    let mut mgr = load_bluetooth_manager(Arc::clone(&bridge));
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        width: 350.0,
        max_height: 520.0,
        ..PanelCtx::default()
    };
    assert_ok(
        mgr.dispatch_action(EXT_ID, "toggle_panel", json!({ "monitor": "DP-1" })),
        "open panel while unavailable",
    );

    {
        let mut s = bridge.lock_state();
        s.available = true;
        s.adapters.push(MockAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "recovered-bt".to_owned(),
            powered: false,
            discovering: false,
            discoverable: false,
        });
    }
    let err_notified = mgr.deliver_event(
        "bluetooth.error",
        json!({
            "error": "initial probe failed",
            "operation": "bluetooth.set_powered",
        }),
    );
    assert!(err_notified.iter().any(|id| id == EXT_ID));

    let texts = panel_texts(&mut mgr, &panel_ctx);
    let panel = assert_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
        "recovered error panel",
    );
    assert!(
        texts.iter().any(|t| t == "Bluetooth"),
        "expected Bluetooth title, got {texts:?}"
    );
    assert_eq!(
        node_tooltip(&panel, "bt_hero_identity"),
        Some("recovered-bt"),
        "expected refreshed adapter alias in tooltip"
    );
    assert!(
        texts.iter().any(|t| t.contains("initial probe failed")),
        "recovery clear in apply_snapshot must not drop new bluetooth.error: {texts:?}"
    );
}

fn node_tooltip<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a str> {
    let found = find_node_by_key(node, target_key)?;
    match found {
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
        | ViewNode::Canvas { props, .. } => props.events.tooltip.as_deref(),
    }
}

#[path = "ext_kylver_bluetooth_tests/actions.rs"]
mod actions;
#[path = "ext_kylver_bluetooth_tests/discovery.rs"]
mod discovery;
#[path = "ext_kylver_bluetooth_tests/rendering.rs"]
mod rendering;
