// SPDX-License-Identifier: MIT

//! Shared mock state. Each service owns its snapshots and mutations.
use kylver_luau::{HostResult, ServiceDomain, UiCommand};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Mutex};

mod bluetooth;
mod clipboard;
mod compositor;
mod desktop;
mod fixtures;
mod media;
mod network;
mod notifications;
mod pipewire;
mod power;
mod theme;

#[derive(Debug)]
pub(super) struct MockHostState {
    pub(super) active_workspace: u32,
    pub(super) active_layout: String,
    available_layouts: Vec<String>,
    clock_time_short: String,
    clock_time_seconds: String,
    clock_date_short: String,
    clock_date_iso: String,
    pub(super) sink_volume: f64,
    pub(super) sink_muted: bool,
    pub(super) default_sink_id: u32,
    pub(super) wireless_enabled: bool,
    pub(super) vpns: Vec<Value>,
    pub(super) active_profile: String,
    pub(super) charge_limit_supported: bool,
    charge_limit_writable: bool,
    pub(super) charge_limit_enabled: bool,
    charge_limit_percent: u32,
    top_up_active: bool,
    pub(super) dnd: bool,
    pub(super) unread_count: u32,
    pub(super) history: Vec<Value>,
    // Bluetooth state
    pub(super) bt_powered: bool,
    pub(super) bt_discovering: bool,
    pub(super) bt_devices: Vec<Value>,
    // Media (MPRIS2) state
    pub(super) media_active_key: String,
    pub(super) media_players: Vec<Value>,
    // Clipboard history state
    pub(super) clipboard_entries: Vec<Value>,
    // Fcitx5 state
    fcitx5_available: bool,
    pub(super) fcitx5_active_im: String,
    // Idle / stay-awake state
    pub(super) stay_awake: bool,
    // Theme catalog & preview state
    pub(super) themes: Vec<Value>,
    pub(super) active_theme: String,
    pub(super) preview_theme: Option<String>,
    pub(super) wallpapers: Option<Vec<Value>>,
    pub(super) wallpaper_dirs_info: Option<Value>,
    pub(super) wallpaper_mode: Option<String>,
    pub(super) wallpaper_outputs_info: Option<Value>,
    pub(super) fail_wallpaper_outputs: bool,
    // Compositor Night Light, brightness, XKB, Caps Lock
    pub(super) night_light_enabled: bool,
    night_light_kelvin: u32,
    brightness_dp1: u32,
    brightness_edp1: u32,
    pub(super) xkb_active_index: u32,
    pub(super) caps_lock: bool,
    // World clock timezone offsets & virtual filesystem
    tz_offsets: BTreeMap<String, i32>,
    pub(super) virtual_files: BTreeMap<String, String>,
    pub(super) configs: BTreeMap<String, Value>,
    pub(super) service_calls: Vec<(String, ServiceDomain, String, Value)>,
    pub(super) ui_commands: Vec<(String, UiCommand)>,
    pub(super) notification_calls: Vec<(String, String)>,
}

#[derive(Default)]
pub(super) struct RealisticMockHostBridge {
    state: Mutex<MockHostState>,
    pub(super) fail_timers: std::sync::atomic::AtomicBool,
}

impl RealisticMockHostBridge {
    pub(super) fn lock_state(&self) -> std::sync::MutexGuard<'_, MockHostState> {
        self.state.lock().expect("lock mock host state")
    }
}

fn extract_id_param(params: &Value, keys: &[&str]) -> Option<String> {
    params
        .as_str()
        .or_else(|| params.get(0).and_then(Value::as_str))
        .or_else(|| {
            keys.iter()
                .find_map(|key| params.get(*key).and_then(Value::as_str))
        })
        .map(str::to_owned)
}

fn ok() -> Value {
    json!({ "ok": true })
}

impl MockHostState {
    pub(super) fn dispatch(
        &mut self,
        domain: ServiceDomain,
        method: &str,
        params: &Value,
    ) -> HostResult<Value> {
        Ok(match domain {
            ServiceDomain::Compositor => self.compositor(method, params),
            ServiceDomain::Bluetooth => self.bluetooth(method, params),
            ServiceDomain::Media => self.media(method, params),
            ServiceDomain::Clipboard => self.clipboard(method, params),
            ServiceDomain::Fcitx5 => self.fcitx5(method, params),
            ServiceDomain::Idle => self.idle(method, params),
            ServiceDomain::Clock | ServiceDomain::Tray | ServiceDomain::Capture => {
                self.desktop_query(domain, method)
            }
            ServiceDomain::PipeWire => self.pipewire(method, params),
            ServiceDomain::Network => self.network(method, params),
            ServiceDomain::Power => self.power(method, params),
            ServiceDomain::Theme => return self.theme(method, params),
            _ => ok(),
        })
    }
}
