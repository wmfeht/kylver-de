//! Integration tests for the bundled `kylver.network` `--!strict` Luau extension's
//! VPN Connections section, active VPN bar badge (horizontal & vertical), VPN action/IPC
//! dispatch, panel visibility sync, and preservation of existing Wi-Fi / Ethernet flows.

use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use kylver_luau::{
    ExtensionManager, HostBridge, HostError, HostResult, IconSource, MonitorCtx, PanelCtx,
    ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

const EXT_ID: &str = "kylver.network";
const VPN_SHIELD_GLYPH: &str = "󰦝";

#[derive(Clone, Debug)]
struct MockVpn {
    uuid: String,
    name: String,
    vpn_type: String,
    active: bool,
    state: u32,
    settings_path: Option<String>,
    active_path: Option<String>,
}

impl MockVpn {
    fn to_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("uuid".to_owned(), Value::String(self.uuid.clone()));
        obj.insert("name".to_owned(), Value::String(self.name.clone()));
        obj.insert("vpn_type".to_owned(), Value::String(self.vpn_type.clone()));
        obj.insert("active".to_owned(), Value::Bool(self.active));
        obj.insert("state".to_owned(), Value::from(self.state));
        if let Some(ref p) = self.settings_path {
            obj.insert("settings_path".to_owned(), Value::String(p.clone()));
        }
        if let Some(ref p) = self.active_path {
            obj.insert("active_path".to_owned(), Value::String(p.clone()));
        }
        Value::Object(obj)
    }
}

struct NetworkMockState {
    available: bool,
    wireless_enabled: bool,
    connectivity: String,
    active_kind: String,
    active_iface: Option<String>,
    active_ssid: Option<String>,
    signal_strength: u8,
    ethernet_speed_mbps: Option<u32>,
    ipv4_address: Option<String>,
    gateway: Option<String>,
    vpns: Vec<MockVpn>,
    fail_vpn_calls: bool,
    omit_vpns_in_status: bool,
    fail_status: bool,
    toggle_panel_visible: Option<bool>,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    process_calls: Vec<String>,
}

impl Default for NetworkMockState {
    fn default() -> Self {
        Self {
            available: true,
            wireless_enabled: true,
            connectivity: "full".to_owned(),
            active_kind: "wifi".to_owned(),
            active_iface: Some("wlan0".to_owned()),
            active_ssid: Some("KylverLab-5G".to_owned()),
            signal_strength: 84,
            ethernet_speed_mbps: None,
            ipv4_address: Some("192.168.1.42".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),
            vpns: Vec::new(),
            fail_vpn_calls: false,
            omit_vpns_in_status: false,
            fail_status: false,
            toggle_panel_visible: None,
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
            process_calls: Vec::new(),
        }
    }
}

impl NetworkMockState {
    fn active_vpn_name(&self) -> Option<String> {
        self.vpns
            .iter()
            .find(|v| v.active || v.state == 2)
            .map(|v| v.name.clone())
    }

    fn resolve_vpn_index(&self, target: &str) -> Result<usize, HostError> {
        if let Some(idx) = self.vpns.iter().position(|v| v.uuid == target) {
            return Ok(idx);
        }
        let exact: Vec<usize> = self
            .vpns
            .iter()
            .enumerate()
            .filter_map(|(i, v)| (v.name == target).then_some(i))
            .collect();
        match exact.as_slice() {
            [single] => return Ok(*single),
            [] => {}
            _ => {
                return Err(HostError::InvalidArgument(format!(
                    "ambiguous VPN name `{target}`; specify UUID instead"
                )));
            }
        }
        let ci: Vec<usize> = self
            .vpns
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.name.eq_ignore_ascii_case(target).then_some(i))
            .collect();
        match ci.as_slice() {
            [single] => Ok(*single),
            [] => Err(HostError::InvalidArgument(format!(
                "unknown VPN connection `{target}`"
            ))),
            _ => Err(HostError::InvalidArgument(format!(
                "ambiguous VPN name `{target}`; specify UUID instead"
            ))),
        }
    }

    fn snapshot_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("available".to_owned(), Value::Bool(self.available));
        obj.insert(
            "wireless_enabled".to_owned(),
            Value::Bool(self.wireless_enabled),
        );
        obj.insert(
            "connectivity".to_owned(),
            Value::String(self.connectivity.clone()),
        );
        obj.insert(
            "active_kind".to_owned(),
            Value::String(self.active_kind.clone()),
        );
        if let Some(ref iface) = self.active_iface {
            obj.insert("active_iface".to_owned(), Value::String(iface.clone()));
        }
        if let Some(ref ssid) = self.active_ssid {
            obj.insert("active_ssid".to_owned(), Value::String(ssid.clone()));
        }
        obj.insert(
            "signal_strength".to_owned(),
            Value::from(self.signal_strength),
        );
        if let Some(speed) = self.ethernet_speed_mbps {
            obj.insert("ethernet_speed_mbps".to_owned(), Value::from(speed));
        }
        if let Some(ref ip) = self.ipv4_address {
            obj.insert("ipv4_address".to_owned(), Value::String(ip.clone()));
        }
        if let Some(ref gw) = self.gateway {
            obj.insert("gateway".to_owned(), Value::String(gw.clone()));
        }
        let device_kind = if self.active_kind == "ethernet" {
            "ethernet"
        } else {
            "wifi"
        };
        let connected = self.active_kind != "disconnected";
        let mut dev = json!({
            "object_path": "/org/freedesktop/NetworkManager/Devices/1",
            "iface": self.active_iface.clone().unwrap_or_else(|| "wlan0".to_owned()),
            "kind": device_kind,
            "state": if connected { 100 } else { 20 },
            "connected": connected,
            "ipv4_address": self.ipv4_address,
            "gateway": self.gateway,
        });
        if let Some(speed) = self.ethernet_speed_mbps
            && let Some(map) = dev.as_object_mut()
        {
            map.insert("speed_mbps".to_owned(), Value::from(speed));
        }
        obj.insert("devices".to_owned(), Value::Array(vec![dev]));
        obj.insert(
            "access_points".to_owned(),
            json!([
                {
                    "ssid": "KylverLab-5G",
                    "bssid": "AA:BB:CC:DD:EE:01",
                    "strength": 84,
                    "frequency_mhz": 5180,
                    "band": "5ghz",
                    "secured": true,
                    "active": self.active_kind == "wifi" && self.wireless_enabled,
                    "known": true
                },
                {
                    "ssid": "CoffeeShop-Guest",
                    "bssid": "AA:BB:CC:DD:EE:02",
                    "strength": 62,
                    "frequency_mhz": 2437,
                    "band": "2.4ghz",
                    "secured": true,
                    "active": false,
                    "known": false
                }
            ]),
        );
        if !self.omit_vpns_in_status {
            obj.insert(
                "vpns".to_owned(),
                Value::Array(self.vpns.iter().map(MockVpn::to_json).collect()),
            );
            if let Some(active_vpn) = self.active_vpn_name() {
                obj.insert("active_vpn".to_owned(), Value::String(active_vpn));
            }
        }
        obj.insert(
            "stats".to_owned(),
            json!({
                "iface": self.active_iface.clone().unwrap_or_else(|| "wlan0".to_owned()),
                "rx_bytes": 12_582_912,
                "tx_bytes": 3_145_728,
                "rx_bytes_per_sec": 262_144.0,
                "tx_bytes_per_sec": 65_536.0
            }),
        );
        Value::Object(obj)
    }
}

#[derive(Default)]
struct NetworkMockBridge {
    state: Mutex<NetworkMockState>,
}

impl NetworkMockBridge {
    fn with_vpns(vpns: Vec<MockVpn>) -> Self {
        Self {
            state: Mutex::new(NetworkMockState {
                vpns,
                ..NetworkMockState::default()
            }),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, NetworkMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn clear_records(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.ui_commands.clear();
        s.process_calls.clear();
    }

    fn network_calls(&self) -> Vec<(String, Value)> {
        self.lock_state()
            .service_calls
            .iter()
            .filter(|(domain, _, _)| *domain == ServiceDomain::Network)
            .map(|(_, method, params)| (method.clone(), params.clone()))
            .collect()
    }

    fn assert_zero_subprocesses(&self) {
        let calls = self.lock_state().process_calls.clone();
        assert!(
            calls.is_empty(),
            "kylver.network must never spawn subprocesses, observed: {calls:?}"
        );
    }
}

impl HostBridge for NetworkMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self.lock_state();
        let visible = if matches!(command, UiCommand::TogglePanel { .. }) {
            s.toggle_panel_visible
        } else {
            None
        };
        s.ui_commands.push(command);
        if let Some(v) = visible {
            Ok(json!({ "ok": true, "visible": v }))
        } else {
            Ok(json!({ "ok": true }))
        }
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        self.lock_state()
            .process_calls
            .push(format!("run:{}", request.program));
        Err(HostError::Unsupported(
            "kylver.network must never spawn subprocesses".to_owned(),
        ))
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        self.lock_state()
            .process_calls
            .push(format!("spawn:{}", request.program));
        Err(HostError::Unsupported(
            "kylver.network must never spawn subprocesses".to_owned(),
        ))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((domain, method.to_owned(), params.clone()));

        if domain != ServiceDomain::Network {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "status" => {
                if s.fail_status {
                    return Err(HostError::OperationFailed(
                        "network.status temporarily unavailable".to_owned(),
                    ));
                }
                Ok(s.snapshot_json())
            }
            "wifi_list" => Ok(s.snapshot_json()["access_points"].clone()),
            "vpn_list" => Ok(Value::Array(s.vpns.iter().map(MockVpn::to_json).collect())),
            "stats" => Ok(s.snapshot_json()["stats"].clone()),
            "set_radio" => {
                if let Some(enabled) = params.as_bool() {
                    s.wireless_enabled = enabled;
                    if !enabled && s.active_kind == "wifi" {
                        s.active_kind = "disconnected".to_owned();
                        s.active_iface = None;
                        s.active_ssid = None;
                    } else if enabled && s.active_kind == "disconnected" {
                        s.active_kind = "wifi".to_owned();
                        s.active_iface = Some("wlan0".to_owned());
                        s.active_ssid = Some("KylverLab-5G".to_owned());
                    }
                }
                Ok(s.snapshot_json())
            }
            "vpn_connect" => {
                if s.fail_vpn_calls {
                    return Err(HostError::OperationFailed(
                        "NetworkManager system D-Bus not connected".to_owned(),
                    ));
                }
                let target = params
                    .get("uuid")
                    .and_then(Value::as_str)
                    .or_else(|| params.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let idx = s.resolve_vpn_index(&target)?;
                let vpn = &mut s.vpns[idx];
                vpn.active = true;
                vpn.state = 2;
                vpn.active_path =
                    Some("/org/freedesktop/NetworkManager/ActiveConnection/9".to_owned());
                let uuid = vpn.uuid.clone();
                Ok(json!({ "ok": true, "uuid": uuid, "pending": true }))
            }
            "vpn_disconnect" => {
                if s.fail_vpn_calls {
                    return Err(HostError::OperationFailed(
                        "NetworkManager system D-Bus not connected".to_owned(),
                    ));
                }
                let target = params
                    .get("uuid")
                    .and_then(Value::as_str)
                    .or_else(|| params.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let idx = s.resolve_vpn_index(&target)?;
                let vpn = &mut s.vpns[idx];
                vpn.active = false;
                vpn.state = 0;
                vpn.active_path = None;
                let uuid = vpn.uuid.clone();
                Ok(json!({ "ok": true, "uuid": uuid, "pending": true }))
            }
            "scan" | "connect" | "disconnect" | "forget" => Ok(json!({ "ok": true })),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn must_some<T>(opt: Option<T>, context: &str) -> T {
    match opt {
        Some(v) => v,
        None => panic!("expected Some for {context}"),
    }
}

fn must_ok<T, E: Debug>(res: Result<T, E>, context: &str) -> T {
    match res {
        Ok(v) => v,
        Err(err) => panic!("expected Ok for {context}, got Err({err:?})"),
    }
}

fn load_manager(bridge: Arc<NetworkMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn node_key(node: &ViewNode) -> Option<&str> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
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
    }
}

fn node_tooltip(node: &ViewNode) -> Option<&str> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Button { props, .. } => props.events.tooltip.as_deref(),
        _ => None,
    }
}

fn find_by_key<'a>(node: &'a ViewNode, target: &str) -> Option<&'a ViewNode> {
    if node_key(node) == Some(target) {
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
                if let Some(found) = find_by_key(child, target) {
                    return Some(found);
                }
            }
            None
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            trailing.as_deref().and_then(|t| find_by_key(t, target))
        }
        _ => None,
    }
}

fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.as_str()),
        ViewNode::Button { label, .. } => out.push(label.as_str()),
        ViewNode::SectionHeader {
            title, trailing, ..
        } => {
            out.push(title.as_str());
            if let Some(t) = trailing.as_deref() {
                collect_texts(t, out);
            }
        }
        ViewNode::BarIconButton {
            label: Some(lbl), ..
        } => out.push(lbl.as_str()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                collect_texts(c, out);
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
            if let Some(t) = trailing.as_deref() {
                collect_texts(t, out);
            }
        }
        _ => {}
    }
}

fn collect_icon_glyphs<'a>(node: &'a ViewNode, out: &mut Vec<(&'a str, Option<&'a str>)>) {
    match node {
        ViewNode::Icon {
            source: IconSource::Glyph(glyph),
            color,
            ..
        } => out.push((glyph.as_str(), color.as_deref())),
        ViewNode::BarIconButton {
            glyph: Some(glyph),
            color,
            ..
        } => out.push((glyph.as_str(), color.as_deref())),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                collect_icon_glyphs(c, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing.as_deref() {
                collect_icon_glyphs(t, out);
            }
        }
        _ => {}
    }
}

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

    // Horizontal bar with active VPN -> Row containing primary icon + accent shield badge (`󰦝`)
    let bar_h_vpn = must_some(mgr.render_bar(EXT_ID, &h_ctx), "horizontal bar with VPN");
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
    let bar_v_vpn = must_some(mgr.render_bar(EXT_ID, &v_ctx), "vertical bar with VPN");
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

    // Enabling show_ssid keeps SSID visible on horizontal bar alongside VPN badge
    must_ok(
        mgr.on_config_changed(EXT_ID, json!({ "show_ssid": true })),
        "on_config_changed show_ssid=true",
    );
    let bar_h_ssid_vpn = must_some(
        mgr.render_bar(EXT_ID, &h_ctx),
        "horizontal bar with SSID and VPN",
    );
    let mut h_texts = Vec::new();
    collect_texts(&bar_h_ssid_vpn, &mut h_texts);
    assert!(
        h_texts.contains(&"KylverLab-5G"),
        "expected SSID text alongside active VPN badge, got: {h_texts:?}"
    );
    assert!(find_by_key(&bar_h_ssid_vpn, "network_vpn_badge").is_some());

    // Ethernet + active VPN tooltip
    {
        let mut s = bridge.lock_state();
        s.active_kind = "ethernet".to_owned();
        s.active_iface = Some("enp0s3".to_owned());
        s.active_ssid = None;
        s.ethernet_speed_mbps = Some(1000);
    }
    let eth_snap = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", eth_snap);
    let bar_eth_vpn = must_some(mgr.render_bar(EXT_ID, &h_ctx), "ethernet bar with VPN");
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
        mgr.render_bar(EXT_ID, &h_ctx),
        "horizontal bar after VPN disconnect",
    );
    assert!(matches!(bar_h_after, ViewNode::BarIconButton { .. }));
    assert!(find_by_key(&bar_h_after, "network_vpn_badge").is_none());
    assert_eq!(node_tooltip(&bar_h_after), Some("Ethernet · 1000 Mbps"));

    bridge.assert_zero_subprocesses();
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
    assert!(empty_texts.contains(&"Wi-Fi Networks"));

    // 2. Mixed WireGuard (connected) + OpenVPN (connecting, disconnecting, disconnected).
    bridge.lock_state().vpns = sample_mixed_vpns();
    let snap = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", snap);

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

    // Verify section ordering: VPN sits between stats/addr and Wi-Fi Band/Networks.
    let ViewNode::Col { children, .. } = &panel else {
        panic!("expected network_panel_root Col, got: {panel:?}");
    };
    let pos_stats = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("network_stats_grid")),
        "network_stats_grid index",
    );
    let pos_vpn_hdr = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("vpn_section_header")),
        "vpn_section_header index",
    );
    let pos_vpn_list = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("vpn_list")),
        "vpn_list index",
    );
    let pos_wifi_scroll = must_some(
        children
            .iter()
            .position(|n| node_key(n) == Some("wifi_list_scroll")),
        "wifi_list_scroll index",
    );
    assert!(
        pos_stats < pos_vpn_hdr && pos_vpn_hdr < pos_vpn_list && pos_vpn_list < pos_wifi_scroll,
        "VPN section must sit between active link details/stats and Wi-Fi networks: stats={pos_stats}, vpn_hdr={pos_vpn_hdr}, vpn_list={pos_vpn_list}, wifi={pos_wifi_scroll}"
    );

    // Row 1: Work WireGuard (connected)
    let wg_row = must_some(find_by_key(&panel, "vpn:wg-uuid-1"), "WireGuard VPN row");
    let mut wg_texts = Vec::new();
    collect_texts(wg_row, &mut wg_texts);
    assert!(
        wg_texts.contains(&"Work WireGuard")
            && wg_texts.contains(&"WireGuard")
            && wg_texts.contains(&"Connected")
            && wg_texts.contains(&"Disconnect"),
        "unexpected WireGuard row texts: {wg_texts:?}"
    );
    let wg_btn = must_some(
        find_by_key(wg_row, "vpn_disconnect:wg-uuid-1"),
        "WireGuard Disconnect button",
    );
    let ViewNode::Button {
        disabled: wg_disabled,
        props: wg_btn_props,
        ..
    } = wg_btn
    else {
        panic!("expected Button for WireGuard disconnect");
    };
    assert!(!wg_disabled);
    let wg_action = must_some(wg_btn_props.events.on_press.as_ref(), "wg on_press");
    assert_eq!(wg_action.handler, "vpn_disconnect");
    assert_eq!(wg_action.payload, Some(json!({ "uuid": "wg-uuid-1" })));

    // Row 2: Office OpenVPN (connecting -> cancelable via vpn_disconnect)
    let connecting_row = must_some(
        find_by_key(&panel, "vpn:ovpn-uuid-2"),
        "Connecting OpenVPN row",
    );
    let mut conn_texts = Vec::new();
    collect_texts(connecting_row, &mut conn_texts);
    assert!(
        conn_texts.contains(&"Office OpenVPN")
            && conn_texts.contains(&"VPN")
            && conn_texts.contains(&"Connecting…"),
        "unexpected Connecting row texts: {conn_texts:?}"
    );
    let cancel_btn = must_some(
        find_by_key(connecting_row, "vpn_disconnect:ovpn-uuid-2"),
        "Connecting cancel button",
    );
    let ViewNode::Button {
        disabled: cancel_disabled,
        props: cancel_props,
        ..
    } = cancel_btn
    else {
        panic!("expected Button for connecting VPN cancel");
    };
    assert!(!cancel_disabled, "connecting VPN button must be cancelable");
    let cancel_action = must_some(cancel_props.events.on_press.as_ref(), "cancel on_press");
    assert_eq!(cancel_action.handler, "vpn_disconnect");
    assert_eq!(
        cancel_action.payload,
        Some(json!({ "uuid": "ovpn-uuid-2" }))
    );

    // Row 3: Lab Tunnel (disconnecting -> disabled Disconnect button)
    let disc_row = must_some(
        find_by_key(&panel, "vpn:ovpn-uuid-3"),
        "Disconnecting OpenVPN row",
    );
    let mut disc_texts = Vec::new();
    collect_texts(disc_row, &mut disc_texts);
    assert!(
        disc_texts.contains(&"Lab Tunnel")
            && disc_texts.contains(&"VPN")
            && disc_texts.contains(&"Disconnecting…"),
        "unexpected Disconnecting row texts: {disc_texts:?}"
    );
    let disc_btn = must_some(
        find_by_key(disc_row, "vpn_disconnect:ovpn-uuid-3"),
        "Disconnecting button",
    );
    let ViewNode::Button {
        disabled: disc_disabled,
        ..
    } = disc_btn
    else {
        panic!("expected Button for disconnecting VPN");
    };
    assert!(
        *disc_disabled,
        "disconnecting VPN button must be disabled while state == 3"
    );

    // Row 4: Home OpenVPN (disconnected -> Connect button)
    let off_row = must_some(
        find_by_key(&panel, "vpn:ovpn-uuid-4"),
        "Disconnected OpenVPN row",
    );
    let mut off_texts = Vec::new();
    collect_texts(off_row, &mut off_texts);
    assert!(
        off_texts.contains(&"Home OpenVPN")
            && off_texts.contains(&"VPN")
            && off_texts.contains(&"Disconnected")
            && off_texts.contains(&"Connect"),
        "unexpected Disconnected row texts: {off_texts:?}"
    );
    let connect_btn = must_some(
        find_by_key(off_row, "vpn_connect:ovpn-uuid-4"),
        "Disconnected Connect button",
    );
    let ViewNode::Button {
        disabled: connect_disabled,
        props: connect_props,
        ..
    } = connect_btn
    else {
        panic!("expected Button for disconnected VPN connect");
    };
    assert!(!connect_disabled);
    let connect_action = must_some(connect_props.events.on_press.as_ref(), "connect on_press");
    assert_eq!(connect_action.handler, "vpn_connect");
    assert_eq!(
        connect_action.payload,
        Some(json!({ "uuid": "ovpn-uuid-4" }))
    );

    // 3. Multiple active VPNs -> pill displays "2 active"; all inactive -> pill displays "Off".
    {
        let mut s = bridge.lock_state();
        s.vpns[3].active = true;
        s.vpns[3].state = 2;
    }
    let snap_two = bridge.lock_state().snapshot_json();
    let _ = mgr.deliver_event("network.changed", snap_two);
    let panel_two = must_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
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
        mgr.render_panel(EXT_ID, &panel_ctx),
        "panel with all VPNs off",
    );
    let pill_off = must_some(
        find_by_key(&panel_off, "vpn_status_pill_text"),
        "vpn_status_pill_text off",
    );
    let mut pill_off_texts = Vec::new();
    collect_texts(pill_off, &mut pill_off_texts);
    assert_eq!(pill_off_texts, vec!["Off"]);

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

    // 1. Action dispatch: vpn_connect with { uuid = "wg-uuid-1" }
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

    // 2. Action dispatch: vpn_disconnect with { uuid = "wg-uuid-1" }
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

    // 3. IPC vpn_connect by display name resolves UUID and connects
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

    // 4. IPC vpn_disconnect by name disconnects cleanly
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

    // 5. Missing argument and backend failure return structured error JSON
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

    bridge.assert_zero_subprocesses();
}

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
    assert!(prompt_texts.contains(&"Connect to CoffeeShop-Guest"));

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

    // 1. Duplicate exact name ("Corp VPN") must NOT be rewritten to "dup-exact-1"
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

    // 2. Duplicate case-insensitive name ("WORKVPN") must NOT be rewritten to "dup-ci-1"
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

    // 3. Unique exact match ("WorkVPN") resolves unambiguously to "dup-ci-1"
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

    // 4. Duplicate exact name on vpn_disconnect also forwards raw target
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

    bridge.assert_zero_subprocesses();
}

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

    // 3. Closing the panel via toggle_panel (visible = false) also clears status_message
    bridge.lock_state().fail_vpn_calls = true;
    must_ok(
        mgr.dispatch_action(EXT_ID, "vpn_connect", json!({ "uuid": "wg-uuid-1" })),
        "failed vpn_connect sets error status_message",
    );
    let panel_err = must_some(
        mgr.render_panel(EXT_ID, &panel_ctx),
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
        mgr.render_panel(EXT_ID, &panel_ctx),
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

    bridge.assert_zero_subprocesses();
}
