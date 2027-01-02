// SPDX-License-Identifier: MIT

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
    AudioMoveOutcome, AudioMoveRequest, AutostartEntry, BacklightStatus, BluetoothSnapshot,
    DesktopApp, EditorTarget, MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT, NewAutostartSpec,
    PipeWireSnapshot, RememberRouteRequest, SavedAudioRoute, ShellConfig, SyncPluginDescriptor,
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
        fn theme_snapshot(&self) -> ThemeSnapshot;

        fn theme_catalog(&self) -> Vec<ThemeCatalogEntry>;

        fn set_theme_preset(&self, slug: &str) -> Result<(), String>;

        fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String>;

        fn save_window_styles(&self, styles: &kylver_tokens::WindowStylesOverride) -> Result<(), String>;

        fn save_bar_background_color(
            &self,
            color: Option<&kylver_tokens::StyleColorRef>,
        ) -> Result<(), String>;

        fn reset_theme_overrides(&self) -> Result<(), String>;

        fn reset_theme_to_stock(&self, slug: &str) -> Result<(), String>;

        fn clone_theme(&self, source_slug: &str, new_name: &str) -> Result<String, String>;

        fn set_wallpaper_fit(
            &self,
            mode: WallpaperMode,
            target_output: Option<&str>,
            fit: WallpaperFit,
        ) -> Result<(), String>;

        fn set_wallpaper_mode(&self, mode: WallpaperMode) -> Result<(), String>;

        fn clear_wallpaper(&self) -> Result<(), String>;

        fn clear_output_wallpaper(&self, output: &str) -> Result<(), String>;

        fn open_wallpaper_picker(&self) -> Result<(), String>;
    }

    shell {
        fn shell_config(&self) -> ShellConfig;

        fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String>;

        fn save_theme_variant(&self, slug: &str, tone: ThemeTone) -> Result<(), String>;

        fn pinned_items(&self) -> Vec<PinnedItemSummary>;

        fn launcher_provider_diagnostics(&self) -> kylver_services::LauncherProviderDiagnostics;

        fn unpin_item(&self, id: &str) -> Result<(), String>;

        fn move_pin(&self, id: &str, delta: isize) -> Result<(), String>;

        fn reorder_pin(&self, id: &str, target_id: &str, after: bool) -> Result<(), String>;

        fn reload_launcher(&self) -> Result<super::LauncherReloadStatus, String>;

        fn set_bar_visible(&self, visible: bool) -> Result<(), String>;
    }

    decorations {
        fn list_decorations(&self) -> Vec<DecorationPackSummary>;

        fn set_decoration(&self, id: &str) -> Result<(), String>;

        fn reload_decorations(&self) -> Result<(), String>;

        fn set_layout(&self, id: &str) -> Result<(), String>;
    }

    layouts {
        fn list_layouts(&self) -> Vec<LayoutPluginSummary>;

        fn reload_layouts(&self) -> Result<(), String>;

        fn set_layout_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;

        fn workspace_layouts(&self) -> WorkspaceLayoutConfig;

        fn set_workspace_layout_assignment(
            &self,
            workspace: u32,
            layout_id: Option<&str>,
        ) -> Result<(), String>;

        fn update_layout_default(&self, id: &str, key: &str, value: Value) -> Result<(), String>;
    }

    keybinds {
        fn keybinds(&self) -> Vec<KeybindEntry>;

        fn resize_step_px(&self) -> i32;

        fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy;

        fn universal_copy_paste_policy(&self) -> UniversalCopyPastePolicy;

        fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String>;

        fn reset_keybind(&self, id: &str) -> Result<(), String>;

        fn set_resize_step_px(&self, px: i32) -> Result<(), String>;

        fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String>;

        fn set_universal_copy_paste_policy(&self, policy: UniversalCopyPastePolicy) -> Result<(), String>;

        fn reset_all_keybinds(&self) -> Result<(), String>;

        fn reload_workflows(&self) -> Result<(), String>;

        fn app_shortcuts_config(&self) -> kylver_tokens::AppShortcutsConfig;

        fn save_app_shortcuts_config(&self, config: &kylver_tokens::AppShortcutsConfig) -> Result<(), String>;

        fn active_app_hotkeys(&self) -> Vec<kylver_protocol::ipc::AppHotkeySummary>;

        fn revoke_active_app_hotkey(&self, id: u64) -> Result<(), String>;
    }

    extensions {
        fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor>;

        fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;

        fn reload_extension(&self, id: &str) -> Result<(), String>;

        fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;
    }

    notifications {
        fn notifications_status(&self) -> NotificationsRuntimeStatus;

        fn set_dnd(&self, enabled: bool) -> Result<(), String>;

        fn send_test_notification(&self) -> Result<TestNotificationOutcome, String>;

        fn set_stay_awake(&self, enabled: bool) -> Result<(), String>;
    }

    maintenance {
        fn luau_configs(&self) -> Vec<LuauConfigEntry>;

        fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String>;

        fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String>;

        fn diagnostics(&self) -> SettingsDiagnostics;

        fn run_system_diagnostics(&self) -> kylver_protocol::ipc::DiagnosticReport;

        fn reload_all_report(&self) -> ReloadAllReport;

        fn reload_all(&self) -> Result<(), String>;

        fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String>;

        fn reset_selected_defaults(
            &self,
            selection: ResetSelection,
        ) -> Result<Option<PathBuf>, String>;

        fn focus_settings_window(&self) -> Result<(), String>;

        fn resolve_font_families(
            &self,
            sans: Option<&str>,
            mono: Option<&str>,
        ) -> Option<(String, String)>;
    }

    input {
        fn load_input_config(&self) -> InputConfigSnapshot;

        fn save_input_config(&self, config: &InputConfig) -> Result<(), String>;
    }

    displays {
        fn load_displays(&self) -> DisplaysSnapshot;

        fn apply_monitor_command(&self, command: MonitorCommand) -> Result<OutputSummary, String>;

        fn save_display_layout(&self, outputs: &[OutputSummary]) -> Result<(), String>;

        fn set_backlight_percent(&self, percent: u32) -> Result<BacklightStatus, String>;

        fn set_ddc_brightness(&self, connector: &str, percent: u32) -> Result<u32, String>;

        fn take_brightness_errors(&self) -> Vec<(Option<String>, String)>;

        fn is_brightness_held(&self, connector: Option<&str>) -> bool;

        fn set_night_light(&self, settings: &NightLightSettings) -> Result<NightLightSettings, String>;

        fn set_gpu_config(&self, config: kylver_tokens::GpuConfig) -> Result<kylver_tokens::GpuConfig, String>;

        fn confirm_monitor(&self, name: &str) -> Result<OutputSummary, String>;

        fn revert_monitor(&self, name: &str) -> Result<OutputSummary, String>;

        fn show_display_identify(
            &self,
            request: &super::DisplayIdentifyRequest,
        ) -> Result<(), String>;

        fn clear_display_identify(&self) -> Result<(), String>;
    }

    hdr {
        fn load_hdr_settings(&self) -> HdrSettingsSnapshot;

        fn hdr_output_get(&self, output: &str) -> Result<OutputHdrConfig, String>;

        fn hdr_output_set(&self, output: &str, patch: &OutputHdrPatch) -> Result<(), String>;

        fn hdr_defaults_set(
            &self,
            sdr: Option<&SdrToHdrPatch>,
            hdr: Option<&HdrContentPatch>,
        ) -> Result<(), String>;

        fn hdr_capture_get(&self) -> Result<CaptureHdrConfig, String>;

        fn hdr_capture_set(&self, patch: &CaptureHdrPatch) -> Result<(), String>;

        fn hdr_window_get(&self, window_id: Option<u64>) -> Result<ResolvedWindowHdr, String>;

        fn hdr_window_set(
            &self,
            window_id: Option<u64>,
            sdr: Option<&SdrToHdrPatch>,
            hdr: Option<&HdrContentPatch>,
        ) -> Result<(), String>;

        fn hdr_window_save(
            &self,
            window_id: Option<u64>,
            scope: HdrSaveScope,
            label: Option<&str>,
            output_scoped: bool,
        ) -> Result<(), String>;

        fn hdr_window_reset(&self, window_id: Option<u64>, delete_saved: bool) -> Result<(), String>;

        fn hdr_rule_upsert(&self, rule: &WindowHdrRule) -> Result<(), String>;

        fn hdr_rule_delete(&self, id: &str) -> Result<(), String>;

        fn hdr_preset_apply(&self, target: &HdrPresetTarget, slug: &str) -> Result<(), String>;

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

        fn color_profile_pick_open(&self) -> Result<Option<PathBuf>, String>;

        fn color_profile_pick_save(&self, default_name: &str) -> Result<Option<PathBuf>, String>;
    }

    network {
        fn load_network(&self) -> NetworkSettingsSnapshot;

        fn network_set_wifi(&self, enabled: bool) -> Result<(), String>;

        fn network_scan(&self) -> Result<(), String>;

        fn network_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<(), String>;

        fn network_connect_profile(
            &self,
            ssid: &str,
            uuid: &str,
            passphrase: Option<&str>,
        ) -> Result<(), String>;

        fn network_disconnect(&self, iface: Option<&str>) -> Result<(), String>;

        fn network_connect_device(&self, iface: &str) -> Result<(), String>;

        fn network_mutations_async(&self) -> bool;

        fn network_forget(&self, uuid: &str) -> Result<(), String>;

        fn network_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String>;

        fn network_vpn_toggle(&self, uuid: &str, active: bool) -> Result<(), String>;
    }

    bluetooth {
        fn load_bluetooth(&self) -> BluetoothSnapshot;

        fn bluetooth_set_powered(&self, powered: bool) -> Result<(), String>;

        fn bluetooth_set_discoverable(&self, discoverable: bool) -> Result<(), String>;

        fn bluetooth_set_discovery(&self, discovering: bool) -> Result<(), String>;

        fn bluetooth_connect(&self, address: &str) -> Result<(), String>;

        fn bluetooth_disconnect(&self, address: &str) -> Result<(), String>;

        fn bluetooth_pair(&self, address: &str) -> Result<(), String>;

        fn bluetooth_cancel_pairing(&self, address: &str) -> Result<(), String>;

        fn bluetooth_mutations_async(&self) -> bool;

        fn bluetooth_set_trusted(&self, address: &str, trusted: bool) -> Result<(), String>;

        fn bluetooth_remove(&self, address: &str) -> Result<(), String>;
    }

    audio {
        fn load_audio(&self) -> PipeWireSnapshot;

        fn audio_set_default_sink(&self, id: u32) -> Result<(), String>
            => set_default(DefaultDevice::Sink, id);

        fn audio_set_default_source(&self, id: u32) -> Result<(), String>
            => set_default(DefaultDevice::Source, id);

        fn audio_set_volume(&self, id: u32, volume: f64) -> Result<(), String>
            => set_volume(AudioTarget::Device(id), volume);

        fn audio_set_muted(&self, id: u32, muted: bool) -> Result<(), String>
            => set_muted(AudioTarget::Device(id), muted);

        fn audio_set_stream_volume(&self, id: u32, volume: f64) -> Result<(), String>
            => set_volume(AudioTarget::Stream(id), volume);

        fn audio_set_stream_muted(&self, id: u32, muted: bool) -> Result<(), String>
            => set_muted(AudioTarget::Stream(id), muted);

        fn take_audio_volume_errors(&self) -> Vec<(AudioTarget, String)>;

        fn is_audio_volume_held(&self, target: AudioTarget) -> bool;

        fn audio_test_sound(&self) -> Result<(), String>;

        fn audio_test_sound_device(&self, id: u32) -> Result<(), String>;

        fn audio_move_stream(&self, request: &AudioMoveRequest) -> Result<AudioMoveOutcome, String>;

        fn audio_set_remember_route(
            &self,
            request: &RememberRouteRequest,
        ) -> Result<Vec<SavedAudioRoute>, String>;

        fn audio_forget_device_routes(&self, device_key: &str) -> Result<Vec<SavedAudioRoute>, String>;

        fn audio_set_mic_monitor(&self, active: bool, source_id: Option<u32>) -> Result<(), String>;
    }

    power {
        fn load_power_lock(&self) -> PowerLockSnapshot;

        fn power_set_profile(&self, profile: &str) -> Result<(), String>;

        fn power_set_charge_limit(&self, enabled: bool, pct: u8) -> Result<(), String>;

        fn power_set_stay_awake(&self, enabled: bool) -> Result<(), String>;
    }

    autostart {
        fn list_autostart(&self) -> Vec<AutostartEntry>;

        fn list_installed_apps(&self) -> Vec<DesktopApp>;

        fn set_autostart_enabled(&self, id: &str, enabled: bool) -> Result<AutostartEntry, String>;

        fn create_autostart(&self, spec: &NewAutostartSpec) -> Result<AutostartEntry, String>;

        fn remove_autostart(&self, id: &str) -> Result<(), String>;
    }

    shell {
        fn clear_command_history(&self) -> Result<(), String>;
    }

    sync {
        fn sync_status(&self) -> SyncStatusSnapshot;

        fn sync_plugin_descriptors(&self) -> Vec<SyncPluginDescriptor>;

        fn sync_set_enabled(&self, enabled: bool) -> Result<(), String>;

        fn sync_set_auto(&self, auto_sync: bool) -> Result<(), String>;

        fn sync_set_target_mode(&self, id: &str, mode: SyncTargetMode) -> Result<(), String>;

        fn sync_set_target_tone(&self, id: &str, tone: SyncToneOverride) -> Result<(), String>;

        fn sync_set_target_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String>;

        fn sync_reset_target_settings(&self, id: &str) -> Result<(), String>;

        fn sync_run(&self, target: Option<&str>, force: bool) -> Result<SyncRunReport, String>;

        fn sync_preview(&self, target: Option<&str>) -> Result<SyncPreviewReport, String>;

        fn sync_revert(&self, id: &str, mode: SyncRevertMode) -> Result<SyncTargetRunOutcome, String>;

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

    updates {
        fn update_snapshot(&self) -> kylver_tokens::UpdateSnapshot;
        fn check_for_updates(&self, force: bool) -> kylver_tokens::UpdateSnapshot;
        fn skip_update_version(&self, tag: &str) -> kylver_tokens::UpdateSnapshot;
        fn clear_skipped_update(&self) -> kylver_tokens::UpdateSnapshot;
        fn launch_update_command(&self, command: &str) -> Result<String, String>;
        fn restart_shell_service(&self) -> Result<(), String>;
        fn open_release_url(&self, url: &str) -> Result<(), String>;
    }

    desktop_widgets {
        fn desktop_widgets_snapshot(&self) -> super::DesktopWidgetsSnapshot;
        fn desktop_widgets_open_editor(&self) -> Result<(), String>;
        fn desktop_widgets_set_pause_animations(&self, paused: bool) -> Result<(), String>;
        fn desktop_widgets_add(&self, plugin_id: &str) -> Result<(), String>;
        fn desktop_widgets_set_enabled(&self, placement_id: &str, enabled: bool) -> Result<(), String>;
        fn desktop_widgets_remove(&self, placement_id: &str) -> Result<(), String>;
        fn desktop_widgets_move_to_output(&self, placement_id: &str, output: Option<&str>) -> Result<(), String>;
        fn desktop_widgets_retry(&self, placement_id: &str) -> Result<(), String>;
        fn desktop_widgets_set_permission(
            &self,
            placement_id: &str,
            rule_id: &str,
            action: super::DesktopPermissionAction,
        ) -> Result<(), String>;
        fn desktop_widgets_export(&self, placement_id: &str) -> Result<String, String>;
        fn desktop_widgets_import(&self, payload_json: &str, confirm: bool) -> Result<String, String>;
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
