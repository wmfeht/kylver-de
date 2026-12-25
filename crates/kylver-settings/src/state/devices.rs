// SPDX-License-Identifier: MIT

use kylver_services::EditorTarget;
use kylver_tokens::InputConfig;

use super::{BluetoothAdapterPendingOp, BluetoothDevicePendingOp, SettingsPage, SettingsState};
use crate::host::ConfigFileKind;

impl SettingsState {
    /// Refreshes [`Self::input_config`] from [`Self::host`].
    pub fn refresh_input(&mut self) {
        self.input_config = self.host.load_input_config();
        self.config_health = self.host.config_health();
        self.sync_shortcut_conflicts();
    }

    /// Refreshes [`Self::network`] from [`Self::host`].
    pub fn refresh_network(&mut self) {
        self.network = self.host.load_network();
        self.hardware_ops
            .network
            .clear_resolved_failures(&self.network);
    }

    /// Refreshes [`Self::bluetooth`] from [`Self::host`].
    pub fn refresh_bluetooth(&mut self) {
        self.bluetooth = self.host.load_bluetooth();
        self.hardware_ops
            .bluetooth
            .clear_resolved_discovery_failure(&self.bluetooth);
    }

    /// Refreshes [`Self::audio`] from [`Self::host`].
    pub fn refresh_audio(&mut self) {
        self.audio = self.host.load_audio();
    }

    /// Refreshes [`Self::power_lock`] from [`Self::host`] and mirrors `stay_awake` into
    /// [`Self::diagnostics`].
    pub fn refresh_power_lock(&mut self) {
        self.power_lock = self.host.load_power_lock();
        self.diagnostics.stay_awake = self.power_lock.stay_awake;
    }

    /// Refreshes only the live hardware snapshot backing the currently active [`Self::page`],
    /// returning `true` when the cached snapshot actually changed (for adaptive polling).
    pub fn refresh_active_hardware_page(&mut self) -> bool {
        match self.page {
            SettingsPage::Audio => replace_changed(&mut self.audio, self.host.load_audio()),
            SettingsPage::Bluetooth => {
                replace_changed(&mut self.bluetooth, self.host.load_bluetooth())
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
            | SettingsPage::Windows
            | SettingsPage::Keybinds
            | SettingsPage::Extensions
            | SettingsPage::Input
            | SettingsPage::Startup
            | SettingsPage::System
            | SettingsPage::About => false,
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

    /// Persists an updated [`InputConfig`] to `input.toml`, notifies the compositor, and refreshes
    /// [`Self::input_config`].
    pub fn save_input_config(&mut self, config: InputConfig) {
        if !self.guard_config_write(ConfigFileKind::Input) {
            return;
        }
        let normalized = config.normalized();
        self.record_host_result(self.host.save_input_config(&normalized), None);
        self.refresh_input();
    }

    /// Clones the cached [`InputConfig`], applies `mutate`, and persists it via
    /// [`Self::save_input_config`].
    pub fn update_input_config(&mut self, mutate: impl FnOnce(&mut InputConfig)) {
        let mut next = self.input_config.config.clone();
        mutate(&mut next);
        self.save_input_config(next);
    }

    /// Resets `input.toml` back to [`InputConfig::default`] and refreshes [`Self::input_config`].
    pub fn reset_input_defaults(&mut self) {
        if !self.guard_config_write(ConfigFileKind::Input) {
            return;
        }
        self.record_host_result(
            self.host.save_input_config(&InputConfig::default()),
            Some("Reset input settings to defaults".to_owned()),
        );
        self.refresh_input();
    }

    /// Opens `~/.config/kylver/input.toml` in the resolved text editor.
    pub fn open_input_config_in_editor(&mut self) {
        let path = self.diagnostics.config_dir.join("input.toml");
        self.open_in_editor(&EditorTarget::File(path));
    }

    // ── Network & VPN Page Mutations ──────────────────────────────────────────

    /// Expands the inline Wi-Fi passphrase prompt for `ssid`, clearing any previously staged
    /// plaintext passphrase first.
    pub fn open_wifi_passphrase(&mut self, ssid: &str) {
        self.cancel_wifi_passphrase();
        self.wifi_passphrase_target_ssid = Some(ssid.to_owned());
        self.draft_edits.remove(&format!("wifi-passphrase-{ssid}"));
    }

    /// Dismisses the inline Wi-Fi passphrase prompt and clears all staged passphrase text from
    /// memory.
    pub fn cancel_wifi_passphrase(&mut self) {
        self.wifi_passphrase_target_ssid = None;
        self.wifi_passphrase_draft.clear();
        self.draft_edits
            .retain(|key, _| !key.starts_with("wifi-passphrase-"));
    }

    /// Enables or disables the Wi-Fi radio and refreshes [`Self::network`].
    pub fn network_set_wifi(&mut self, enabled: bool) {
        self.record_host_result(self.host.network_set_wifi(enabled), None);
        self.refresh_network();
    }

    /// Requests a fresh Wi-Fi access point scan and refreshes [`Self::network`].
    pub fn network_scan(&mut self) {
        self.record_host_result(
            self.host.network_scan(),
            Some("Scanning for Wi-Fi networks\u{2026}".to_owned()),
        );
        self.refresh_network();
    }

    /// Connects to Wi-Fi network `ssid` with an optional `passphrase`, clearing the passphrase
    /// prompt on success and refreshing [`Self::network`].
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

    /// Disconnects `iface` (or the active primary network interface when `None`).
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

    /// Forgets the saved network connection profile matching `uuid` and clears confirmation.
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

    /// Updates `connection.autoconnect` for saved NetworkManager profile `uuid`.
    pub fn network_set_autoconnect(&mut self, uuid: &str, autoconnect: bool) {
        self.record_host_result(self.host.network_set_autoconnect(uuid, autoconnect), None);
        self.refresh_network();
    }

    /// Connects (`active == true`) or disconnects (`active == false`) VPN profile `uuid`.
    pub fn network_vpn_toggle(&mut self, uuid: &str, active: bool) {
        self.record_host_result(self.host.network_vpn_toggle(uuid, active), None);
        self.refresh_network();
    }

    // ── Bluetooth Page Mutations ──────────────────────────────────────────────

    /// Arms two-step removal confirmation for paired Bluetooth device `addr`.
    pub fn arm_bluetooth_remove(&mut self, addr: &str) {
        self.bluetooth_remove_confirm_addr = Some(addr.to_owned());
    }

    /// Disarms any pending Bluetooth device removal confirmation.
    pub fn cancel_bluetooth_remove(&mut self) {
        self.bluetooth_remove_confirm_addr = None;
    }

    /// Powers the default Bluetooth adapter on or off and refreshes [`Self::bluetooth`].
    pub fn bluetooth_set_powered(&mut self, powered: bool) {
        self.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Power, move |host| {
            host.bluetooth_set_powered(powered)
        });
    }

    /// Sets whether the default Bluetooth adapter is discoverable by nearby peers.
    pub fn bluetooth_set_discoverable(&mut self, discoverable: bool) {
        self.run_bluetooth_adapter_op(BluetoothAdapterPendingOp::Discoverable, move |host| {
            host.bluetooth_set_discoverable(discoverable)
        });
    }

    /// Starts or stops active Bluetooth device discovery scanning.
    pub fn bluetooth_set_discovery(&mut self, discovering: bool) {
        self.run_bluetooth_discovery_op(discovering);
    }

    /// Retries the most recently failed Bluetooth discovery action.
    pub fn bluetooth_retry_discovery(&mut self) {
        if !self.bluetooth.default_adapter().is_some_and(|a| a.powered) {
            return;
        }
        let target = self
            .bluetooth_discovery_failure()
            .is_none_or(|f| f.discovering);
        self.run_bluetooth_discovery_op(target);
    }

    /// Connects to paired Bluetooth device `address`.
    pub fn bluetooth_connect(&mut self, address: &str) {
        self.run_bluetooth_device_op(
            address,
            BluetoothDevicePendingOp::Connecting,
            |host, addr| host.bluetooth_connect(addr),
        );
    }

    /// Disconnects Bluetooth device `address`.
    pub fn bluetooth_disconnect(&mut self, address: &str) {
        self.run_bluetooth_device_op(
            address,
            BluetoothDevicePendingOp::Disconnecting,
            |host, addr| host.bluetooth_disconnect(addr),
        );
    }

    /// Initiates pairing with nearby Bluetooth device `address`.
    pub fn bluetooth_pair(&mut self, address: &str) {
        self.run_bluetooth_device_op(address, BluetoothDevicePendingOp::Pairing, |host, addr| {
            host.bluetooth_pair(addr)
        });
    }

    /// Marks Bluetooth device `address` as trusted or untrusted.
    pub fn bluetooth_set_trusted(&mut self, address: &str, trusted: bool) {
        self.run_bluetooth_device_op(
            address,
            BluetoothDevicePendingOp::Trusting,
            move |host, addr| host.bluetooth_set_trusted(addr, trusted),
        );
    }

    /// Removes (forgets) Bluetooth device `address` and clears removal confirmation.
    pub fn bluetooth_remove(&mut self, address: &str) {
        self.bluetooth_remove_confirm_addr = None;
        self.run_bluetooth_device_op(address, BluetoothDevicePendingOp::Removing, |host, addr| {
            host.bluetooth_remove(addr)
        });
    }

    // ── Audio Page Mutations ──────────────────────────────────────────────────

    /// Switches the default audio output sink to PipeWire node `id`.
    pub fn audio_set_default_sink(&mut self, id: u32) {
        self.record_host_result(self.host.audio_set_default_sink(id), None);
        self.refresh_audio();
    }

    /// Switches the default audio input source to PipeWire node `id`.
    pub fn audio_set_default_source(&mut self, id: u32) {
        self.record_host_result(self.host.audio_set_default_source(id), None);
        self.refresh_audio();
    }

    /// Sets linear volume (`0.0..=1.5`) for audio sink or source `id`.
    pub fn audio_set_volume(&mut self, id: u32, volume: f64) {
        self.record_host_result(self.host.audio_set_volume(id, volume), None);
        self.refresh_audio();
    }

    /// Sets mute state for audio sink or source `id`.
    pub fn audio_set_muted(&mut self, id: u32, muted: bool) {
        self.record_host_result(self.host.audio_set_muted(id, muted), None);
        self.refresh_audio();
    }

    /// Sets linear volume (`0.0..=1.5`) for application audio stream `id`.
    pub fn audio_set_stream_volume(&mut self, id: u32, volume: f64) {
        self.record_host_result(self.host.audio_set_stream_volume(id, volume), None);
        self.refresh_audio();
    }

    /// Sets mute state for application audio stream `id`.
    pub fn audio_set_stream_muted(&mut self, id: u32, muted: bool) {
        self.record_host_result(self.host.audio_set_stream_muted(id, muted), None);
        self.refresh_audio();
    }

    /// Plays a brief test chime on the default audio output sink.
    pub fn audio_test_sound(&mut self) {
        self.record_host_result(
            self.host.audio_test_sound(),
            Some("Played test sound on default output".to_owned()),
        );
    }

    // ── Power & Lock Page Mutations ───────────────────────────────────────────

    /// Switches the active `power-profiles-daemon` profile (`"power-saver"`, `"balanced"`,
    /// `"performance"`).
    pub fn power_set_profile(&mut self, profile: &str) {
        self.record_host_result(self.host.power_set_profile(profile), None);
        self.refresh_power_lock();
    }

    /// Enables or disables the sysfs battery charge-threshold limit (`pct` clamped to `50..=95`).
    pub fn power_set_charge_limit(&mut self, enabled: bool, pct: u8) {
        self.record_host_result(self.host.power_set_charge_limit(enabled, pct), None);
        self.refresh_power_lock();
    }

    /// Enables or disables persistent stay-awake idle inhibition and refreshes
    /// [`Self::power_lock`].
    pub fn power_set_stay_awake(&mut self, enabled: bool) {
        self.record_host_result(self.host.power_set_stay_awake(enabled), None);
        self.refresh_power_lock();
    }

    /// Toggles whether the Power & Lock active sleep-inhibitor list shows all entries.
    pub fn toggle_power_inhibitors_expanded(&mut self) {
        self.power_inhibitors_expanded = !self.power_inhibitors_expanded;
    }
}

fn replace_changed<T: PartialEq>(current: &mut T, next: T) -> bool {
    if next == *current {
        return false;
    }
    *current = next;
    true
}
