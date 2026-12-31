// SPDX-License-Identifier: MIT

use kylver_services::EditorTarget;
use kylver_tokens::InputConfig;

use super::{BluetoothAdapterPendingOp, BluetoothDevicePendingOp, SettingsPage, SettingsState};
use crate::host::{AudioTarget, ConfigFileKind};

impl SettingsState {
    pub fn refresh_input(&mut self) {
        self.input_config = self.host.load_input_config();
        self.config_health = self.host.config_health();
        self.sync_shortcut_conflicts();
    }

    pub fn refresh_network(&mut self) {
        self.network = self.host.load_network();
        self.hardware_ops
            .network
            .clear_resolved_failures(&self.network);
    }

    pub fn refresh_bluetooth(&mut self) {
        self.bluetooth = self.host.load_bluetooth();
        self.hardware_ops
            .bluetooth
            .clear_resolved_discovery_failure(&self.bluetooth);
        self.reconcile_bluetooth_remove_confirm();
    }

    pub fn refresh_audio(&mut self) {
        self.refresh_audio_snapshot();
    }

    pub fn refresh_power_lock(&mut self) {
        self.power_lock = self.host.load_power_lock();
        self.hardware_ops
            .saved_idle_delays
            .sync_from_idle_config(&self.shell_config.idle);
        self.diagnostics.stay_awake = self.power_lock.stay_awake;
    }

    pub fn refresh_active_hardware_page(&mut self) -> bool {
        match self.page {
            SettingsPage::Audio => self.poll_audio(),
            SettingsPage::Bluetooth => {
                let changed = replace_changed(&mut self.bluetooth, self.host.load_bluetooth());
                if changed {
                    self.hardware_ops
                        .bluetooth
                        .clear_resolved_discovery_failure(&self.bluetooth);
                }
                changed | self.reconcile_bluetooth_remove_confirm()
            }
            SettingsPage::Network => {
                let changed = replace_changed(&mut self.network, self.host.load_network());
                if changed {
                    self.hardware_ops
                        .network
                        .clear_resolved_failures(&self.network);
                }
                changed
            }
            SettingsPage::PowerLock => self.poll_power_lock(),
            SettingsPage::Displays => self.poll_displays(),
            SettingsPage::Appearance
            | SettingsPage::AppSync
            | SettingsPage::Bar
            | SettingsPage::Launcher
            | SettingsPage::Notifications
            | SettingsPage::WindowStyles
            | SettingsPage::Windows
            | SettingsPage::Keybinds
            | SettingsPage::Extensions
            | SettingsPage::Input
            | SettingsPage::Startup
            | SettingsPage::Updates
            | SettingsPage::System => false,
        }
    }

    fn poll_power_lock(&mut self) -> bool {
        let next = self.host.load_power_lock();
        if next == self.power_lock {
            return false;
        }
        self.diagnostics.stay_awake = next.stay_awake;
        self.power_lock = next;
        true
    }

    // ── Input Page Mutations ──────────────────────────────────────────────────

    pub fn save_input_config(&mut self, config: InputConfig) {
        if !self.guard_config_write(ConfigFileKind::Input) {
            return;
        }
        let normalized = config.normalized();
        self.record_host_result(self.host.save_input_config(&normalized), None);
        self.refresh_input();
    }

    pub fn update_input_config(&mut self, mutate: impl FnOnce(&mut InputConfig)) {
        let mut next = self.input_config.config.clone();
        mutate(&mut next);
        self.save_input_config(next);
    }

    pub fn reset_input_defaults(&mut self) {
        if !self.guard_config_write(ConfigFileKind::Input) {
            return;
        }
        self.clear_slider_holds();
        self.record_host_result(
            self.host.save_input_config(&InputConfig::default()),
            Some("Reset input settings to defaults".to_owned()),
        );
        self.refresh_input();
    }

    pub fn open_input_config_in_editor(&mut self) {
        let path = self.diagnostics.config_dir.join("input.toml");
        self.open_in_editor(&EditorTarget::File(path));
    }

    // ── Network & VPN Page Mutations ──────────────────────────────────────────

    pub fn open_wifi_passphrase(&mut self, ssid: &str) {
        self.cancel_wifi_passphrase();
        self.wifi_passphrase_target_ssid = Some(ssid.to_owned());
        self.draft_edits.remove(&format!("wifi-passphrase-{ssid}"));
    }

    pub fn open_wifi_passphrase_with_focus(&mut self, ssid: &str, tx: &mut rune::Tx) {
        self.open_wifi_passphrase(ssid);
        tx.focus(format!("settings-text-wifi-passphrase-{ssid}"), true);
    }

    pub fn cancel_wifi_passphrase(&mut self) {
        self.wifi_passphrase_target_ssid = None;
        self.wifi_passphrase_draft.clear();
        self.draft_edits
            .retain(|key, _| !key.starts_with("wifi-passphrase-"));
    }

    pub fn cancel_wifi_passphrase_with_focus(&mut self, tx: &mut rune::Tx) {
        let Some(ssid) = self.wifi_passphrase_target_ssid.clone() else {
            return;
        };
        self.cancel_wifi_passphrase();
        tx.focus(
            format!("network-wifi-connect-{ssid}"),
            tx.by_keys() || tx.focus_visible(),
        );
    }

    pub fn network_set_wifi(&mut self, enabled: bool) {
        self.record_host_result(self.host.network_set_wifi(enabled), None);
        self.refresh_network();
    }

    pub fn network_scan(&mut self) {
        self.record_host_result(
            self.host.network_scan(),
            Some("Scanning for Wi-Fi networks\u{2026}".to_owned()),
        );
        self.refresh_network();
    }

    pub fn network_connect(&mut self, ssid: &str, passphrase: Option<&str>) {
        self.record_host_result(self.host.network_connect(ssid, passphrase), None);
        if self.save_error.is_none() {
            self.cancel_wifi_passphrase();
        }
        self.refresh_network();
    }

    pub fn network_connect_profile(&mut self, ssid: &str, uuid: &str, passphrase: Option<&str>) {
        self.record_host_result(
            self.host.network_connect_profile(ssid, uuid, passphrase),
            None,
        );
        if self.save_error.is_none() {
            self.cancel_wifi_passphrase();
        }
        self.refresh_network();
    }

    pub fn network_disconnect(&mut self, iface: Option<&str>) {
        if let Some(target) = iface.map(str::trim).filter(|s| !s.is_empty()) {
            self.network_disconnect_device(target);
            return;
        }
        self.record_host_result(self.host.network_disconnect(None), None);
        self.refresh_network();
    }

    pub fn arm_network_forget(&mut self, uuid: &str) {
        let trimmed = uuid.trim();
        self.network_forget_confirm_uuid = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }

    pub fn cancel_network_forget(&mut self) {
        self.network_forget_confirm_uuid = None;
    }

    pub fn network_forget(&mut self, uuid: &str) {
        let trimmed = uuid.trim();
        let label = self
            .network
            .saved_profiles
            .iter()
            .find(|p| p.uuid == trimmed)
            .map_or_else(
                || trimmed.to_owned(),
                |p| format!("{} ({})", p.name, p.uuid),
            );
        self.network_forget_confirm_uuid = None;
        self.record_host_result(
            self.host.network_forget(trimmed),
            Some(format!("Forgot saved network `{label}`")),
        );
        self.refresh_network();
    }

    pub fn network_set_autoconnect(&mut self, uuid: &str, autoconnect: bool) {
        self.record_host_result(self.host.network_set_autoconnect(uuid, autoconnect), None);
        self.refresh_network();
    }

    pub fn network_vpn_toggle(&mut self, uuid: &str, active: bool) {
        self.record_host_result(self.host.network_vpn_toggle(uuid, active), None);
        self.refresh_network();
    }

    // ── Bluetooth Page Mutations ──────────────────────────────────────────────

    pub fn arm_bluetooth_remove(&mut self, addr: &str) {
        self.arm_bluetooth_remove_for("", addr);
    }

    pub fn arm_bluetooth_remove_device(&mut self, path: &str, addr: &str) {
        self.arm_bluetooth_remove_for(path, addr);
    }

    pub fn cancel_bluetooth_remove(&mut self) {
        self.cancel_bluetooth_remove_for();
    }

    pub fn bluetooth_set_powered(&mut self, powered: bool) {
        self.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Power, move |host| {
            host.bluetooth_set_powered(powered)
        });
    }

    pub fn bluetooth_set_discoverable(&mut self, discoverable: bool) {
        self.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Discoverable, move |host| {
            host.bluetooth_set_discoverable(discoverable)
        });
    }

    pub fn bluetooth_set_discovery(&mut self, discovering: bool) {
        self.run_bluetooth_discovery_op(discovering);
    }

    pub fn bluetooth_retry_discovery(&mut self) {
        self.retry_bluetooth_discovery(false);
    }

    pub fn bluetooth_connect(&mut self, address: &str) {
        self.run_bluetooth_device_op(
            address,
            BluetoothDevicePendingOp::Connecting,
            |host, addr| host.bluetooth_connect(addr),
        );
    }

    pub fn bluetooth_disconnect(&mut self, address: &str) {
        self.run_bluetooth_device_op(
            address,
            BluetoothDevicePendingOp::Disconnecting,
            |host, addr| host.bluetooth_disconnect(addr),
        );
    }

    pub fn bluetooth_pair(&mut self, address: &str) {
        self.run_bluetooth_device_op(address, BluetoothDevicePendingOp::Pairing, |host, addr| {
            host.bluetooth_pair(addr)
        });
    }

    pub fn bluetooth_set_trusted(&mut self, address: &str, trusted: bool) {
        self.run_bluetooth_device_op(
            address,
            BluetoothDevicePendingOp::Trusting,
            move |host, addr| host.bluetooth_set_trusted(addr, trusted),
        );
    }

    pub fn bluetooth_remove(&mut self, address: &str) {
        if self.confirm_bluetooth_remove_matches("", address) {
            self.clear_bluetooth_remove_confirm();
        }
        self.run_bluetooth_device_op(address, BluetoothDevicePendingOp::Removing, |host, addr| {
            host.bluetooth_remove(addr)
        });
    }

    pub fn bluetooth_remove_device(&mut self, path: &str, address: &str) {
        if self.confirm_bluetooth_remove_matches(path, address) {
            self.clear_bluetooth_remove_confirm();
        }
        self.run_bluetooth_device_op(address, BluetoothDevicePendingOp::Removing, |host, addr| {
            host.bluetooth_remove(addr)
        });
    }

    // ── Audio Page Mutations ──────────────────────────────────────────────────

    pub fn audio_set_default_sink(&mut self, id: u32) {
        self.record_host_result(self.host.audio_set_default_sink(id), None);
        self.refresh_audio();
    }

    pub fn audio_set_default_source(&mut self, id: u32) {
        self.record_host_result(self.host.audio_set_default_source(id), None);
        self.refresh_audio();
    }

    pub fn audio_set_volume(&mut self, id: u32, volume: f64) {
        self.audio_set_target_volume(AudioTarget::Device(id), volume);
    }

    pub fn audio_set_muted(&mut self, id: u32, muted: bool) {
        self.record_host_result(self.host.audio_set_muted(id, muted), None);
        self.refresh_audio();
    }

    pub fn audio_set_stream_volume(&mut self, id: u32, volume: f64) {
        self.audio_set_target_volume(AudioTarget::Stream(id), volume);
    }

    pub fn audio_set_stream_muted(&mut self, id: u32, muted: bool) {
        self.record_host_result(self.host.audio_set_stream_muted(id, muted), None);
        self.refresh_audio();
    }

    pub fn audio_test_sound(&mut self) {
        self.record_host_result(
            self.host.audio_test_sound(),
            Some("Played test sound on default output".to_owned()),
        );
    }

    pub fn audio_test_sound_device(&mut self, id: u32) {
        let label = crate::state::audio_routing::device_label(&self.audio, id);
        self.record_host_result(
            self.host.audio_test_sound_device(id),
            Some(format!("Played test sound on {label}")),
        );
    }

    pub(crate) fn stabilize_audio_snapshot(
        &mut self,
        snapshot: &mut kylver_services::PipeWireSnapshot,
    ) {
        self.audio_routing.order.reconcile_devices(
            &mut snapshot.sinks,
            &mut snapshot.sources,
            &snapshot.routing.device_meta,
        );
    }

    pub(crate) fn sync_audio_app_order(&mut self) {
        let keys = crate::pages::audio::app_order_keys(&self.audio);
        self.audio_routing.order.reconcile_apps(&keys);
    }

    pub(crate) fn sync_audio_order(&mut self) {
        self.audio_routing.order.reconcile_devices(
            &mut self.audio.sinks,
            &mut self.audio.sources,
            &self.audio.routing.device_meta,
        );
        self.sync_audio_app_order();
    }

    pub fn reconcile_audio_routing(&mut self) {
        let effects = self
            .audio_routing
            .reconcile_snapshot(&self.audio, std::time::Instant::now());
        if !effects.remember_updates.is_empty() {
            let req = kylver_services::RememberRouteRequest {
                updates: effects.remember_updates,
            };
            self.apply_audio_remember_request(req);
        }
    }

    pub fn audio_select_view(&mut self, view: super::AudioViewMode) {
        self.audio_routing.user_view = Some(view);
        self.audio_routing.drag = None;
        self.audio_routing.keyboard_wire_origin = None;
    }

    pub fn audio_move_stream(&mut self, intent: super::AudioMoveIntent) {
        let Some((req, pending)) = self.audio_routing.build_move_request(&self.audio, intent)
        else {
            return;
        };
        self.dispatch_audio_move(req, pending);
    }

    pub fn audio_undo_last_move(&mut self) {
        let Some(undo) = self.audio_routing.undo_entry.clone() else {
            return;
        };
        let intent = super::AudioMoveIntent {
            stream_id: undo.stream.node_id,
            direction: undo.direction,
            target_device_id: undo.previous_device.node_id,
        };
        let Some((req, mut pending)) = self.audio_routing.build_move_request(&self.audio, intent)
        else {
            self.audio_routing.undo_entry = None;
            return;
        };
        pending.was_undo = true;
        pending.restore_saved_route = undo.previous_saved_route;
        self.dispatch_audio_move(req, pending);
    }

    fn dispatch_audio_move(
        &mut self,
        req: kylver_services::AudioMoveRequest,
        pending: super::PendingAudioMove,
    ) {
        let stream_id = pending.stream.node_id;
        self.audio_routing.feedback = None;
        self.audio_routing.pending_moves.insert(stream_id, pending);
        match self.host.audio_move_stream(&req) {
            Ok(outcome) => {
                self.audio_routing.apply_move_outcome(stream_id, &outcome);
                self.refresh_audio();
            }
            Err(err) => {
                let to_id = self
                    .audio_routing
                    .pending_moves
                    .remove(&stream_id)
                    .map(|p| (p.direction, p.to_device.node_id));
                self.audio_routing.feedback = Some(super::RoutingFeedback {
                    stream_id: Some(stream_id),
                    is_error: true,
                    message: err,
                    retry_move: to_id.map(|(direction, target_device_id)| super::AudioMoveIntent {
                        stream_id,
                        direction,
                        target_device_id,
                    }),
                });
                self.refresh_audio();
            }
        }
    }

    pub fn audio_set_remember_routes(&mut self, request: kylver_services::RememberRouteRequest) {
        self.apply_audio_remember_request(request);
    }

    pub fn audio_retry_remember_routes(&mut self) {
        let Some(err) = self.audio_routing.pref_error.take() else {
            return;
        };
        self.apply_audio_remember_request(err.retry_request);
    }

    fn apply_audio_remember_request(&mut self, request: kylver_services::RememberRouteRequest) {
        match self.host.audio_set_remember_route(&request) {
            Ok(saved) => {
                self.audio_routing.pref_error = None;
                self.audio.routing.saved_routes = saved;
            }
            Err(message) => {
                self.audio_routing.pref_error = Some(super::RoutePrefError {
                    message,
                    retry_request: request,
                });
            }
        }
    }

    pub fn audio_forget_device_routes(&mut self, device_key: &str) {
        match self.host.audio_forget_device_routes(device_key) {
            Ok(saved) => {
                self.audio_routing.pref_error = None;
                self.audio.routing.saved_routes = saved;
                self.set_status_banner("Forgot saved routes for disconnected device".to_owned());
            }
            Err(err) => {
                self.save_error = Some(err);
            }
        }
    }

    // ── Power Page Mutations ──────────────────────────────────────────────────

    pub fn power_set_profile(&mut self, profile: &str) {
        self.record_host_result(self.host.power_set_profile(profile), None);
        self.refresh_power_lock();
    }

    pub fn power_set_charge_limit(&mut self, enabled: bool, pct: u8) {
        self.record_host_result(self.host.power_set_charge_limit(enabled, pct), None);
        self.refresh_power_lock();
    }

    pub fn power_set_stay_awake(&mut self, enabled: bool) {
        self.record_host_result(self.host.power_set_stay_awake(enabled), None);
        self.refresh_power_lock();
    }

    pub fn toggle_power_inhibitors_expanded(&mut self) {
        self.power_inhibitors_expanded = !self.power_inhibitors_expanded;
    }

    pub(super) fn dismiss_audio_routing(&mut self, tx: &mut rune::Tx) -> bool {
        if let Some(socket_key) = self.audio_routing.cancel_drag().or_else(|| {
            self.audio_routing
                .keyboard_wire_origin
                .take()
                .map(|o| o.socket_key)
        }) {
            tx.focus(socket_key, true);
            return true;
        }
        false
    }

    pub(crate) fn step_keyboard_wire_focus(&mut self, key: &rune::Key, tx: &mut rune::Tx) -> bool {
        let delta: isize = match key {
            rune::Key::Down | rune::Key::Right => 1,
            rune::Key::Up | rune::Key::Left => -1,
            _ => return false,
        };
        let Some(origin) = self.audio_routing.keyboard_wire_origin.as_mut() else {
            return false;
        };
        let current_id = self.audio.stream_route(origin.stream_id).direct_device_id();
        let candidates: Vec<u32> = match origin.direction {
            kylver_services::AudioStreamDirection::Playback => &self.audio.sinks,
            kylver_services::AudioStreamDirection::Record => &self.audio.sources,
        }
        .iter()
        .filter(|d| Some(d.id) != current_id)
        .map(|d| d.id)
        .collect();
        if candidates.is_empty() {
            return false;
        }
        let len = candidates.len() as isize;
        let next_idx = (origin.focused_index as isize + delta).rem_euclid(len) as usize;
        origin.focused_index = next_idx;
        tx.focus(format!("audio-use-device-{}", candidates[next_idx]), true);
        true
    }
}

fn replace_changed<T: PartialEq>(current: &mut T, next: T) -> bool {
    if next == *current {
        return false;
    }
    *current = next;
    true
}
