// SPDX-License-Identifier: MIT

//! Host contract and shared input validation for live settings and headless fixtures.

use kylver_luau::{
    LockscreenKeybindPolicy, UniversalCopyPastePolicy, WorkspaceLayoutConfig, format_key_chord,
    validate_chord,
};
use kylver_protocol::ipc::{
    HdrPresetTarget, HdrSaveScope, MonitorCommand, OutputSummary, SyncPreviewReport,
    SyncRevertMode, SyncRunReport, SyncStatusSnapshot, SyncTargetMode, SyncTargetRunOutcome,
    SyncToneOverride, WindowRuleSummary,
};
use kylver_services::bluetooth::validate_bluetooth_address;
use kylver_services::{
    AutostartEntry, BacklightStatus, BluetoothSnapshot, DesktopApp, EditorTarget,
    MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT, NewAutostartSpec, PipeWireSnapshot,
    ShellConfig, SyncPluginDescriptor,
};
use kylver_tokens::hdr::{
    CaptureHdrConfig, CaptureHdrPatch, HdrContentPatch, OutputHdrConfig, OutputHdrPatch,
    ResolvedWindowHdr, SdrToHdrPatch, WindowHdrRule,
};
use kylver_tokens::{
    InputConfig, RuleMutationOutcome, ThemeOverride, ThemeSnapshot, ThemeTone,
    TransparencyRuleUpsert, WallpaperFit, WallpaperMode,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

use super::audio::{AudioTarget, DefaultDevice};
use crate::host::{
    CalibrationPatchSetRequest, CalibrationPreflightReport, ConfigFileKind, ConfigHealth,
    DecorationPackSummary, DisplaysSnapshot, ExtensionSettingsDescriptor, HdrSettingsSnapshot,
    InputConfigSnapshot, KeybindEntry, LayoutPluginSummary, LuauConfigEntry,
    NetworkSettingsSnapshot, NightLightSettings, NotificationsRuntimeStatus,
    OutputCalibrationStatusSnapshot, PinnedItemSummary, PowerLockSnapshot, ReloadAllReport,
    ResetSelection, SettingsDiagnostics, TestNotificationOutcome, ThemeCatalogEntry,
};

// Rust requires a single impl per trait and type. Declare the contract once, grouped by
// domain, and forward each call to the corresponding backend module. This keeps the
// public trait object-safe without requiring new supertraits from external implementors.
// An optional forwarding target lets related methods share a typed backend operation
// (for example, device and stream volume) while retaining their public signatures.
macro_rules! settings_host {
    (@call $backend:ident, $domain:ident, $host:ident, $method:ident($($arg:ident),*)) => {
        super::$backend::$domain::$method($host $(, $arg)*)
    };
    (@call $backend:ident, $domain:ident, $host:ident, $method:ident($($arg:ident),*) => $op:ident($($value:expr),*)) => {
        super::$backend::$domain::$op($host $(, $value)*)
    };
    ($(
        $domain:ident {
            $(
                $(#[$doc:meta])*
                fn $method:ident(&self $(, $arg:ident: $ty:ty)* $(,)?) -> $result:ty $(=> $op:ident($($value:expr),*))?;
            )*
        }
    )*) => {
        /// Decoupled host interface backing all Kylver Settings pages.
        pub trait KylverSettingsHost: Send + Sync {
            $($(
                $(#[$doc])*
                fn $method(&self $(, $arg: $ty)*) -> $result;
            )*)*
        }

        impl KylverSettingsHost for super::LiveSettingsHost {
            $($(
                fn $method(&self $(, $arg: $ty)*) -> $result {
                    settings_host!(@call live, $domain, self, $method($($arg),*) $(=> $op($($value),*))?)
                }
            )*)*
        }

        impl KylverSettingsHost for super::InMemorySettingsHost {
            $($(
                fn $method(&self $(, $arg: $ty)*) -> $result {
                    settings_host!(@call in_memory, $domain, self, $method($($arg),*) $(=> $op($($value),*))?)
                }
            )*)*
        }
    };
}

settings_host! {
    themes {
        /// Returns the current merged [`ThemeSnapshot`].
        fn theme_snapshot(&self) -> ThemeSnapshot;

        /// Returns all available built-in and custom themes for the Theme Library.
        fn theme_catalog(&self) -> Vec<ThemeCatalogEntry>;

        /// Switches the active theme preset to `slug`, persisting to `theme.toml` and notifying `kylver`.
        ///
        /// # Errors
        /// Returns a human-readable error string if switching or persisting fails.
        fn set_theme_preset(&self, slug: &str) -> Result<(), String>;

        /// Atomically merges sparse overrides from `patch` into `theme.toml` and reloads live tokens.
        ///
        /// # Errors
        /// Returns a human-readable error string on persistence failure.
        fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String>;

        /// Clears all sparse overrides in `theme.toml` while preserving the active preset.
        ///
        /// # Errors
        /// Returns a human-readable error string on persistence failure.
        fn reset_theme_overrides(&self) -> Result<(), String>;

        /// Updates wallpaper scaling/alignment fit mode for the active theme target.
        ///
        /// # Errors
        /// Returns a human-readable error string if persisting or notifying the compositor fails.
        fn set_wallpaper_fit(
            &self,
            mode: WallpaperMode,
            target_output: Option<&str>,
            fit: WallpaperFit,
        ) -> Result<(), String>;

        fn set_wallpaper_mode(&self, mode: WallpaperMode) -> Result<(), String>;

        /// Clears the active theme's wallpaper back to the solid `surface.base` backdrop.
        ///
        /// # Errors
        /// Returns a human-readable error string if clearing fails.
        fn clear_wallpaper(&self) -> Result<(), String>;

        fn clear_output_wallpaper(&self, output: &str) -> Result<(), String>;

        /// Opens the interactive `kylver-shell` wallpaper picker modal.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC dispatch fails.
        fn open_wallpaper_picker(&self) -> Result<(), String>;
    }

    shell {
        /// Returns the current [`ShellConfig`] snapshot.
        fn shell_config(&self) -> ShellConfig;

        /// Atomically persists `cfg` to `shell.toml` and requests shell reload where needed.
        ///
        /// # Errors
        /// Returns a human-readable error string if saving fails.
        fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String>;

        /// Persists a single shell variant without reloading the committed theme.
        ///
        /// # Errors
        /// Returns a human-readable error string if saving fails.
        fn save_theme_variant(&self, slug: &str, tone: ThemeTone) -> Result<(), String>;

        /// Returns live pinned launcher items from `pins.toml`.
        fn pinned_items(&self) -> Vec<PinnedItemSummary>;

        fn launcher_provider_diagnostics(&self) -> kylver_services::LauncherProviderDiagnostics;

        /// Removes `id` from `pins.toml` and refreshes launcher providers.
        ///
        /// # Errors
        /// Returns a human-readable error string if updating `pins.toml` fails.
        fn unpin_item(&self, id: &str) -> Result<(), String>;

        /// Moves `id` by `delta` slots within its container (top-level or enclosing folder)
        /// in `pins.toml`, preserving custom labels and folder membership.
        ///
        /// # Errors
        /// Returns a human-readable error string if updating `pins.toml` fails.
        fn move_pin(&self, id: &str, delta: isize) -> Result<(), String>;

        /// Reorders `id` before or after `target_id` in `pins.toml`, preserving custom labels
        /// and folder membership.
        ///
        /// # Errors
        /// Returns a human-readable error string if updating `pins.toml` fails.
        fn reorder_pin(&self, id: &str, target_id: &str, after: bool) -> Result<(), String>;

        /// Requests `kylver-shell` to refresh launcher `.desktop` apps, pins, and recent files.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or provider rescan fails.
        fn reload_launcher(&self) -> Result<super::LauncherReloadStatus, String>;

        /// Shows or hides the status bar via compositor IPC.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn set_bar_visible(&self, visible: bool) -> Result<(), String>;
    }

    decorations {
        /// Lists discovered `.luau` window decoration packs.
        fn list_decorations(&self) -> Vec<DecorationPackSummary>;

        /// Activates window decoration pack `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if switching fails.
        fn set_decoration(&self, id: &str) -> Result<(), String>;

        /// Reloads `.luau` window decoration packs on the compositor.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn reload_decorations(&self) -> Result<(), String>;

        /// Activates workspace layout plugin `id` on the compositor.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn set_layout(&self, id: &str) -> Result<(), String>;
    }

    layouts {
        fn list_layouts(&self) -> Vec<LayoutPluginSummary>;

        fn reload_layouts(&self) -> Result<(), String>;

        fn workspace_layouts(&self) -> WorkspaceLayoutConfig;

        fn set_workspace_layout_assignment(
            &self,
            workspace: u32,
            layout_id: Option<&str>,
        ) -> Result<(), String>;

        fn update_layout_default(&self, id: &str, key: &str, value: Value) -> Result<(), String>;
    }

    keybinds {
        /// Lists all declarative built-in keybinds resolved against `keybinds.toml` with conflicts.
        fn keybinds(&self) -> Vec<KeybindEntry>;

        /// Returns the active window resize step in logical pixels (`16..=160`).
        fn resize_step_px(&self) -> i32;

        /// Returns the active lock-screen hardware keybind allowlist policy (`[lockscreen]`).
        fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy;

        fn universal_copy_paste_policy(&self) -> UniversalCopyPastePolicy;

        /// Validates and persists a chord override for `id` in `keybinds.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `chord` is invalid or persistence fails.
        fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String>;

        /// Restores `id` back to its built-in default chord in `keybinds.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if persistence fails.
        fn reset_keybind(&self, id: &str) -> Result<(), String>;

        /// Persists `resize_step_px` in `keybinds.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if persistence fails.
        fn set_resize_step_px(&self, px: i32) -> Result<(), String>;

        /// Persists the `[lockscreen]` hardware keybind allowlist policy in `keybinds.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if persistence fails.
        fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String>;

        fn set_universal_copy_paste_policy(&self, policy: UniversalCopyPastePolicy) -> Result<(), String>;

        /// Clears all overrides in `keybinds.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if persistence fails.
        fn reset_all_keybinds(&self) -> Result<(), String>;

        /// Triggers compositor workflow reload after `keybinds.toml` or `keybinds.luau` edits.
        ///
        /// # Errors
        /// Returns a human-readable error string if reload signaling fails.
        fn reload_workflows(&self) -> Result<(), String>;
    }

    extensions {
        /// Lists discovered `.luau` shell extensions and their runtime health & setting values.
        fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor>;

        /// Enables or disables extension `id` both in `shell.toml` and live via shell IPC.
        ///
        /// # Errors
        /// Returns a human-readable error string on failure.
        fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;

        /// Hot-reloads extension `id` via shell IPC.
        ///
        /// # Errors
        /// Returns a human-readable error string on failure.
        fn reload_extension(&self, id: &str) -> Result<(), String>;

        /// Updates setting `key` for extension `id` in `shell.toml` and pushes live via shell IPC.
        ///
        /// # Errors
        /// Returns a human-readable error string on failure.
        fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;
    }

    notifications {
        /// Queries live `org.freedesktop.Notifications` daemon status.
        fn notifications_status(&self) -> NotificationsRuntimeStatus;

        /// Toggles Do Not Disturb mode on the live notification daemon.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn set_dnd(&self, enabled: bool) -> Result<(), String>;

        /// Sends a sample test toast notification through `kylver-shell`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn send_test_notification(&self) -> Result<TestNotificationOutcome, String>;

        /// Toggles stay-awake idle inhibition.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn set_stay_awake(&self, enabled: bool) -> Result<(), String>;
    }

    maintenance {
        /// Lists discovered programmatic `.luau` artifacts (workflows, layouts, decorations).
        fn luau_configs(&self) -> Vec<LuauConfigEntry>;

        /// Opens `target` in the resolved native text editor (performing safe copy-on-edit for
        /// bundled plugins), returning a short status banner message on success.
        ///
        /// # Errors
        /// Returns a human-readable error string if opening the editor fails.
        fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String>;

        /// Opens a theme `.toml` file in the resolved native text editor, performing non-destructive
        /// copy-on-edit into the user's `themes/` directory whenever `source_path` resides outside it
        /// (for example under `/usr/share/kylver/themes/`).
        ///
        /// # Errors
        /// Returns a human-readable error string if copy-on-edit or opening the editor fails.
        fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String>;

        /// Returns aggregate runtime & filesystem path diagnostics.
        fn diagnostics(&self) -> SettingsDiagnostics;

        /// Reloads compositor, shell, workflows, input, and theme configuration and returns
        /// per-subsystem outcomes.
        fn reload_all_report(&self) -> ReloadAllReport;

        /// Reloads theme, shell config, extensions, decorations, and workflows across the desktop.
        ///
        /// # Errors
        /// Returns a human-readable error string if reloading fails or any service is unreachable.
        fn reload_all(&self) -> Result<(), String>;

        /// Resets defaults for `scope` (`Some("appearance" | "bar" | "bar_layout" | "launcher" |
        /// "notifications" | "keybinds")` or `None` for all settings).
        ///
        /// # Errors
        /// Returns a human-readable error string if resetting fails.
        fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String>;

        /// Backs up existing selected config files into a timestamped backup directory, then
        /// resets the selected groups to defaults. Returns `Some(backup_dir)` when any existing
        /// file was backed up.
        ///
        /// # Errors
        /// Returns a human-readable error string (including the backup directory path when one
        /// was created) if validation, backup, or writing fails.
        fn reset_selected_defaults(
            &self,
            selection: ResetSelection,
        ) -> Result<Option<PathBuf>, String>;

        /// Requests compositor focus for the running `org.kylver.Settings` window.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn focus_settings_window(&self) -> Result<(), String>;

        /// Resolves `(sans, mono)` CSS font family stacks preserving any registered Nerd Font
        /// fallback.
        fn resolve_font_families(
            &self,
            sans: Option<&str>,
            mono: Option<&str>,
        ) -> Option<(String, String)>;
    }

    input {
        /// Loads the resolved `input.toml` configuration along with discovered XCursor themes and
        /// live compositor input device metadata.
        fn load_input_config(&self) -> InputConfigSnapshot;

        /// Persists `config` atomically to `input.toml` and notifies the compositor to reload input
        /// settings live.
        ///
        /// # Errors
        /// Returns a human-readable error string if saving `input.toml` fails.
        fn save_input_config(&self, config: &InputConfig) -> Result<(), String>;
    }

    displays {
        /// Loads connected display outputs, Night Light settings, sysfs backlight status, and
        /// external DDC/CI monitor brightness values.
        fn load_displays(&self) -> DisplaysSnapshot;

        /// Dispatches a single [`MonitorCommand`] to the compositor, returning the resulting
        /// [`OutputSummary`].
        ///
        /// # Errors
        /// Returns a human-readable error string if the compositor rejects or fails the update.
        fn apply_monitor_command(&self, command: MonitorCommand) -> Result<OutputSummary, String>;

        /// Applies and persists the full multi-monitor layout (`outputs`) via compositor IPC.
        ///
        /// # Errors
        /// Returns a human-readable error string if any output update fails.
        fn save_display_layout(&self, outputs: &[OutputSummary]) -> Result<(), String>;

        /// Sets the internal display panel backlight brightness percentage (`1..=100`).
        ///
        /// # Errors
        /// Returns a human-readable error string if no backlight device is available or writing fails.
        fn set_backlight_percent(&self, percent: u32) -> Result<BacklightStatus, String>;

        /// Sets external monitor brightness (`0..=100`) for `connector` via DDC/CI.
        ///
        /// # Errors
        /// Returns a human-readable error string if the connector is unsupported or IPC fails.
        fn set_ddc_brightness(&self, connector: &str, percent: u32) -> Result<u32, String>;

        /// Drains any asynchronous brightness write errors (`(None, err)` for backlight or
        /// `(Some(connector), err)` for DDC/CI) reported since the previous poll.
        fn take_brightness_errors(&self) -> Vec<(Option<String>, String)>;

        /// Returns `true` when the host is still holding an optimistic brightness value for
        /// backlight (`None`) or DDC/CI (`Some(connector)`).
        fn is_brightness_held(&self, connector: Option<&str>) -> bool;

        /// Applies and persists Night Light settings via compositor IPC.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails or the compositor rejects the settings.
        fn set_night_light(&self, settings: &NightLightSettings) -> Result<NightLightSettings, String>;

        /// Confirms a pending 15-second HDR display confirmation on connector `name`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails or the compositor rejects the confirm.
        fn confirm_monitor(&self, name: &str) -> Result<OutputSummary, String>;

        /// Immediately reverts a pending 15-second HDR display confirmation on connector `name`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails or the compositor rejects the revert.
        fn revert_monitor(&self, name: &str) -> Result<OutputSummary, String>;
    }

    hdr {
        /// Loads HDR status, defaults, capture policy, per-output calibration, rules, open windows,
        /// and built-in presets.
        fn load_hdr_settings(&self) -> HdrSettingsSnapshot;

        /// Queries calibration and default overrides for a single output connector.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails or the output payload is invalid.
        fn hdr_output_get(&self, output: &str) -> Result<OutputHdrConfig, String>;

        /// Applies a sparse [`OutputHdrPatch`] onto output connector `output`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation or IPC fails.
        fn hdr_output_set(&self, output: &str, patch: &OutputHdrPatch) -> Result<(), String>;

        /// Updates global `[defaults.sdr]` and/or `[defaults.hdr]` in `hdr.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation or IPC fails.
        fn hdr_defaults_set(
            &self,
            sdr: Option<&SdrToHdrPatch>,
            hdr: Option<&HdrContentPatch>,
        ) -> Result<(), String>;

        /// Returns current `[capture]` HDR screenshot and recording configuration.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails or the payload is invalid.
        fn hdr_capture_get(&self) -> Result<CaptureHdrConfig, String>;

        /// Updates `[capture]` HDR screenshot and recording configuration.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation or IPC fails.
        fn hdr_capture_set(&self, patch: &CaptureHdrPatch) -> Result<(), String>;

        /// Queries resolved HDR profile and provenance for `window_id` (or the focused window).
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails or the window payload is invalid.
        fn hdr_window_get(&self, window_id: Option<u64>) -> Result<ResolvedWindowHdr, String>;

        /// Applies a live Tier 3 session override patch onto `window_id` (or the focused window).
        ///
        /// # Errors
        /// Returns a human-readable error string if validation or IPC fails.
        fn hdr_window_set(
            &self,
            window_id: Option<u64>,
            sdr: Option<&SdrToHdrPatch>,
            hdr: Option<&HdrContentPatch>,
        ) -> Result<(), String>;

        /// Persists a window's effective HDR overrides as an `app` or `window` rule in `hdr.toml`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn hdr_window_save(
            &self,
            window_id: Option<u64>,
            scope: HdrSaveScope,
            label: Option<&str>,
            output_scoped: bool,
        ) -> Result<(), String>;

        /// Clears a window's live session override and optionally deletes its saved rule.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn hdr_window_reset(&self, window_id: Option<u64>, delete_saved: bool) -> Result<(), String>;

        /// Inserts or updates a persisted [`WindowHdrRule`] by `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation or IPC fails.
        fn hdr_rule_upsert(&self, rule: &WindowHdrRule) -> Result<(), String>;

        /// Deletes a persisted [`WindowHdrRule`] by `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn hdr_rule_delete(&self, id: &str) -> Result<(), String>;

        /// Applies a built-in HDR preset to defaults, an output, or a live window.
        ///
        /// # Errors
        /// Returns a human-readable error string if the preset is unknown or IPC fails.
        fn hdr_preset_apply(&self, target: &HdrPresetTarget, slug: &str) -> Result<(), String>;

        /// Requests an immediate reload of `hdr.toml` on the compositor.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn hdr_reload(&self) -> Result<(), String>;

        fn hdr_calibration_status(
            &self,
            output: Option<&str>,
        ) -> Result<Vec<OutputCalibrationStatusSnapshot>, String>;

        fn hdr_calibration_reload(&self, output: Option<&str>) -> Result<(), String>;

        fn hdr_calibration_patch_set(
            &self,
            request: &CalibrationPatchSetRequest,
        ) -> Result<(), String>;

        fn hdr_calibration_patch_clear(&self, output: &str, session_id: u64) -> Result<(), String>;

        fn hdr_calibration_preflight(
            &self,
            output: &str,
        ) -> Result<CalibrationPreflightReport, String>;
    }

    network {
        /// Loads live NetworkManager connectivity, devices, Wi-Fi APs, saved profiles, VPNs, DNS
        /// servers, and primary MAC address.
        fn load_network(&self) -> NetworkSettingsSnapshot;

        /// Enables or disables the Wi-Fi radio.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or NetworkManager fails.
        fn network_set_wifi(&self, enabled: bool) -> Result<(), String>;

        /// Requests a fresh Wi-Fi access point scan.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or NetworkManager fails.
        fn network_scan(&self) -> Result<(), String>;

        /// Connects to Wi-Fi network `ssid` with an optional WPA/WPA2/WPA3 `passphrase`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or NetworkManager fails.
        fn network_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<(), String>;

        /// Connects to Wi-Fi network `ssid` by saved NetworkManager profile `uuid`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or NetworkManager fails.
        fn network_connect_profile(
            &self,
            ssid: &str,
            uuid: &str,
            passphrase: Option<&str>,
        ) -> Result<(), String>;

        /// Disconnects the specified network interface `iface` (or the active primary interface when
        /// `None`).
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or NetworkManager fails.
        fn network_disconnect(&self, iface: Option<&str>) -> Result<(), String>;

        fn network_connect_device(&self, iface: &str) -> Result<(), String>;

        fn network_mutations_async(&self) -> bool;

        /// Forgets a saved network connection profile matching `uuid`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or NetworkManager fails.
        fn network_forget(&self, uuid: &str) -> Result<(), String>;

        /// Updates `connection.autoconnect` for the saved NetworkManager profile `uuid`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or NetworkManager fails.
        fn network_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String>;

        /// Connects (`active == true`) or disconnects (`active == false`) VPN profile `uuid`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or NetworkManager fails.
        fn network_vpn_toggle(&self, uuid: &str, active: bool) -> Result<(), String>;
    }

    bluetooth {
        /// Loads the live BlueZ adapter and device snapshot.
        fn load_bluetooth(&self) -> BluetoothSnapshot;

        /// Powers the default Bluetooth adapter on or off.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or BlueZ fails.
        fn bluetooth_set_powered(&self, powered: bool) -> Result<(), String>;

        /// Sets whether the default Bluetooth adapter is discoverable by nearby peers.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or BlueZ fails.
        fn bluetooth_set_discoverable(&self, discoverable: bool) -> Result<(), String>;

        /// Starts or stops active Bluetooth device discovery.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or BlueZ fails.
        fn bluetooth_set_discovery(&self, discovering: bool) -> Result<(), String>;

        /// Connects to a Bluetooth device by MAC `address`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
        fn bluetooth_connect(&self, address: &str) -> Result<(), String>;

        /// Disconnects a Bluetooth device by MAC `address`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
        fn bluetooth_disconnect(&self, address: &str) -> Result<(), String>;

        /// Pairs a Bluetooth device by MAC `address`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
        fn bluetooth_pair(&self, address: &str) -> Result<(), String>;

        /// Cancels an active Bluetooth pairing attempt for MAC `address` via BlueZ `CancelPairing`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
        fn bluetooth_cancel_pairing(&self, address: &str) -> Result<(), String>;

        /// Returns `true` when Bluetooth mutations should run on a background thread instead of
        /// inline on the Settings UI thread.
        fn bluetooth_mutations_async(&self) -> bool;

        /// Marks a Bluetooth device by MAC `address` as trusted or untrusted.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
        fn bluetooth_set_trusted(&self, address: &str, trusted: bool) -> Result<(), String>;

        /// Removes (forgets) a Bluetooth device by MAC `address`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation, IPC, or BlueZ fails.
        fn bluetooth_remove(&self, address: &str) -> Result<(), String>;
    }

    audio {
        /// Loads the live PipeWire sinks, sources, application streams, and microphone peak snapshot.
        fn load_audio(&self) -> PipeWireSnapshot;

        /// Sets the default audio output sink to PipeWire node `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or WirePlumber fails.
        fn audio_set_default_sink(&self, id: u32) -> Result<(), String>
            => set_default(DefaultDevice::Sink, id);

        /// Sets the default audio input source to PipeWire node `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or WirePlumber fails.
        fn audio_set_default_source(&self, id: u32) -> Result<(), String>
            => set_default(DefaultDevice::Source, id);

        /// Sets linear volume (`0.0..=1.5`) for audio sink or source `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `volume` is invalid or IPC fails.
        fn audio_set_volume(&self, id: u32, volume: f64) -> Result<(), String>
            => set_volume(AudioTarget::Device(id), volume);

        /// Sets mute state for audio sink or source `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn audio_set_muted(&self, id: u32, muted: bool) -> Result<(), String>
            => set_muted(AudioTarget::Device(id), muted);

        /// Sets linear volume (`0.0..=1.5`) for application playback/record stream `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `volume` is invalid or IPC fails.
        fn audio_set_stream_volume(&self, id: u32, volume: f64) -> Result<(), String>
            => set_volume(AudioTarget::Stream(id), volume);

        /// Sets mute state for application playback/record stream `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn audio_set_stream_muted(&self, id: u32, muted: bool) -> Result<(), String>
            => set_muted(AudioTarget::Stream(id), muted);

        /// Plays a brief test chime on the default audio output sink.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn audio_test_sound(&self) -> Result<(), String>;
    }

    power {
        /// Loads live battery telemetry, power profiles, charge-limit status, stay-awake state, and
        /// active application inhibitors.
        fn load_power_lock(&self) -> PowerLockSnapshot;

        /// Switches the active `power-profiles-daemon` profile (`"power-saver"`, `"balanced"`,
        /// `"performance"`).
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC or `power-profiles-daemon` fails.
        fn power_set_profile(&self, profile: &str) -> Result<(), String>;

        /// Enables or disables the sysfs battery charge-threshold limit (`pct` clamped to `50..=95`).
        ///
        /// # Errors
        /// Returns a human-readable error string if unsupported, permission denied, or IPC fails.
        fn power_set_charge_limit(&self, enabled: bool, pct: u8) -> Result<(), String>;

        /// Enables or disables persistent stay-awake idle inhibition.
        ///
        /// # Errors
        /// Returns a human-readable error string if IPC fails.
        fn power_set_stay_awake(&self, enabled: bool) -> Result<(), String>;
    }

    autostart {
        /// Lists all XDG autostart `.desktop` entries applicable to Kylver.
        fn list_autostart(&self) -> Vec<AutostartEntry>;

        /// Lists installed `.desktop` applications available for prefilling startup entries.
        fn list_installed_apps(&self) -> Vec<DesktopApp>;

        /// Enables or disables XDG autostart entry `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is invalid, missing, or writing fails.
        fn set_autostart_enabled(&self, id: &str, enabled: bool) -> Result<AutostartEntry, String>;

        /// Creates a new user-owned XDG autostart `.desktop` entry from `spec`.
        ///
        /// # Errors
        /// Returns a human-readable error string if validation or atomic persistence fails.
        fn create_autostart(&self, spec: &NewAutostartSpec) -> Result<AutostartEntry, String>;

        /// Deletes a user-owned XDG autostart `.desktop` entry by `id` (rejecting pure system
        /// entries).
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is invalid, system-only, or removal fails.
        fn remove_autostart(&self, id: &str) -> Result<(), String>;
    }

    shell {
        /// Clears all persisted `>` command runner history entries.
        ///
        /// # Errors
        /// Returns a human-readable error string if clearing fails.
        fn clear_command_history(&self) -> Result<(), String>;
    }

    sync {
        /// Returns the current global external sync status snapshot (`enabled`, `auto_sync_on_change`,
        /// `global_tone`, and per-target summaries).
        fn sync_status(&self) -> SyncStatusSnapshot;

        /// Returns rich [`SyncPluginDescriptor`] entries for all discovered external sync plugins.
        fn sync_plugin_descriptors(&self) -> Vec<SyncPluginDescriptor>;

        /// Updates the master `enabled` toggle for external app sync.
        ///
        /// # Errors
        /// Returns a human-readable error string if persisting `sync.toml` fails.
        fn sync_set_enabled(&self, enabled: bool) -> Result<(), String>;

        /// Updates the `auto_sync_on_change` toggle for external app sync.
        ///
        /// # Errors
        /// Returns a human-readable error string if persisting `sync.toml` fails.
        fn sync_set_auto(&self, auto_sync: bool) -> Result<(), String>;

        /// Updates the global Strata-style [`ThemeTone`] applied to external sync targets.
        ///
        /// # Errors
        /// Returns a human-readable error string if persisting `sync.toml` fails.
        fn sync_set_global_tone(&self, tone: ThemeTone) -> Result<(), String>;

        /// Updates a sync target's activation mode (`auto`, `enabled`, or `disabled`).
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is unknown or persistence fails.
        fn sync_set_target_mode(&self, id: &str, mode: SyncTargetMode) -> Result<(), String>;

        /// Updates or clears (`SyncToneOverride::Inherit`) a sync target's tone override.
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is unknown or persistence fails.
        fn sync_set_target_tone(&self, id: &str, tone: SyncToneOverride) -> Result<(), String>;

        /// Updates a single RuneShell-style setting key for sync target `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is unknown, validation fails, or persistence
        /// fails.
        fn sync_set_target_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;

        /// Resets all user setting overrides for sync target `id` back to manifest `[defaults]`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is unknown or persistence fails.
        fn sync_reset_target_settings(&self, id: &str) -> Result<(), String>;

        /// Executes sync immediately for all active targets (`target = None`) or a specific target
        /// (`target = Some(id)`), optionally force-overwriting conflicting Kylver-owned files.
        ///
        /// # Errors
        /// Returns a human-readable error string if `target` is unknown or execution fails.
        fn sync_run(&self, target: Option<&str>, force: bool) -> Result<SyncRunReport, String>;

        /// Evaluates dry-run unified diffs, GSettings mutations, and reload hooks without modifying
        /// disk.
        ///
        /// # Errors
        /// Returns a human-readable error string if `target` is unknown or evaluation fails.
        fn sync_preview(&self, target: Option<&str>) -> Result<SyncPreviewReport, String>;

        /// Cleanly reverts all Kylver-managed files and blocks for sync target `id`.
        ///
        /// # Errors
        /// Returns a human-readable error string if `id` is unknown or revert fails.
        fn sync_revert(&self, id: &str, mode: SyncRevertMode) -> Result<SyncTargetRunOutcome, String>;

        /// Re-discovers sync plugins and reloads `sync.toml` from disk.
        ///
        /// # Errors
        /// Returns a human-readable error string if reloading fails.
        fn sync_reload_plugins(&self) -> Result<(), String>;
    }

    config_guard {
        fn config_health(&self) -> ConfigHealth;
        fn backup_and_reset_config(&self, kind: ConfigFileKind) -> Result<String, String>;
    }

    rules {
        fn load_window_rules(&self) -> Vec<WindowRuleSummary>;
        fn upsert_window_transparency_rule(
            &self,
            spec: &TransparencyRuleUpsert,
        ) -> Result<RuleMutationOutcome, String>;
        fn clear_window_transparency_rule(
            &self,
            id: &str,
        ) -> Result<RuleMutationOutcome, String>;
        fn suppress_window_rule(
            &self,
            id: &str,
        ) -> Result<RuleMutationOutcome, String>;
    }
}

// Keep input validation identical across backends, before any IPC or state mutation.
pub(super) fn canonical_chord(chord: &str) -> Result<String, String> {
    let parsed = validate_chord(chord).map_err(|err| err.to_string())?;
    Ok(format_key_chord(&parsed))
}

pub(super) fn ssid(ssid: &str) -> Result<&str, String> {
    let trimmed = ssid.trim();
    if trimmed.is_empty() {
        return Err("Wi-Fi SSID must not be empty".to_owned());
    }
    Ok(trimmed)
}

pub(super) fn charge_limit(pct: u8) -> u8 {
    pct.clamp(MIN_CHARGE_LIMIT_PERCENT, MAX_CHARGE_LIMIT_PERCENT)
}

pub(super) fn bluetooth_address(address: &str) -> Result<String, String> {
    validate_bluetooth_address(address).map_err(|e| e.to_string())
}
