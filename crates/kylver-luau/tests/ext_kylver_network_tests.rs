// SPDX-License-Identifier: MIT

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

    fn link_details(&self) -> serde_json::Map<String, Value> {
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
        obj
    }

    fn device_json(&self) -> Value {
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
        dev
    }

    fn snapshot_json(&self) -> Value {
        let mut obj = self.link_details();
        obj.insert("devices".to_owned(), Value::Array(vec![self.device_json()]));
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
            "status" if s.fail_status => Err(HostError::OperationFailed(
                "network.status temporarily unavailable".to_owned(),
            )),
            "status" => Ok(s.snapshot_json()),
            "wifi_list" => Ok(s.snapshot_json()["access_points"].clone()),
            "vpn_list" => Ok(Value::Array(s.vpns.iter().map(MockVpn::to_json).collect())),
            "stats" => Ok(s.snapshot_json()["stats"].clone()),
            "set_radio" => {
                if let Some(enabled) = params.as_bool() {
                    s.set_radio(enabled);
                }
                Ok(s.snapshot_json())
            }
            "vpn_connect" => s.set_vpn_active(&params, true),
            "vpn_disconnect" => s.set_vpn_active(&params, false),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

impl NetworkMockState {
    fn set_radio(&mut self, enabled: bool) {
        self.wireless_enabled = enabled;
        if !enabled && self.active_kind == "wifi" {
            self.active_kind = "disconnected".to_owned();
            self.active_iface = None;
            self.active_ssid = None;
        } else if enabled && self.active_kind == "disconnected" {
            self.active_kind = "wifi".to_owned();
            self.active_iface = Some("wlan0".to_owned());
            self.active_ssid = Some("KylverLab-5G".to_owned());
        }
    }

    fn set_vpn_active(&mut self, params: &Value, active: bool) -> HostResult<Value> {
        if self.fail_vpn_calls {
            return Err(HostError::OperationFailed(
                "NetworkManager system D-Bus not connected".to_owned(),
            ));
        }
        let target = params
            .get("uuid")
            .and_then(Value::as_str)
            .or_else(|| params.as_str())
            .unwrap_or_default();
        let idx = self.resolve_vpn_index(target)?;
        let vpn = &mut self.vpns[idx];
        vpn.active = active;
        vpn.state = if active { 2 } else { 0 };
        vpn.active_path =
            active.then(|| "/org/freedesktop/NetworkManager/ActiveConnection/9".to_owned());
        Ok(json!({ "ok": true, "uuid": vpn.uuid, "pending": true }))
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

fn node_events(node: &ViewNode) -> Option<&kylver_luau::ActionBinding> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::TextField { props, .. } => Some(&props.events),
        _ => None,
    }
}

fn node_a11y_label(node: &ViewNode) -> Option<&str> {
    node_events(node).and_then(|e| e.a11y_label.as_deref())
}

fn node_tooltip(node: &ViewNode) -> Option<&str> {
    node_events(node).and_then(|e| e.tooltip.as_deref())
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

#[path = "ext_kylver_network_tests/actions.rs"]
mod actions;
#[path = "ext_kylver_network_tests/details.rs"]
mod details;
#[path = "ext_kylver_network_tests/events.rs"]
mod events;
#[path = "ext_kylver_network_tests/names.rs"]
mod names;
#[path = "ext_kylver_network_tests/rendering.rs"]
mod rendering;
#[path = "ext_kylver_network_tests/status.rs"]
mod status;
