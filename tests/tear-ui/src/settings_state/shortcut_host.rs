// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kylver_luau::{LockscreenKeybindPolicy, UniversalCopyPastePolicy, WorkspaceLayoutConfig};
use kylver_protocol::ipc::{
    AppHotkeySummary, DiagnosticReport, HdrPresetTarget, HdrSaveScope, MonitorCommand,
    OutputSummary, SyncPreviewReport, SyncRevertMode, SyncRunReport, SyncStatusSnapshot,
    SyncTargetMode, SyncTargetRunOutcome, SyncToneOverride, WindowRuleSummary,
};
use kylver_services::{
    AudioMoveOutcome, AudioMoveRequest, AutostartEntry, BacklightStatus, BluetoothSnapshot,
    DesktopApp, EditorTarget, LauncherProviderDiagnostics, NewAutostartSpec, PipeWireSnapshot,
    RememberRouteRequest, SavedAudioRoute, ShellConfig, SyncPluginDescriptor,
};
use kylver_settings::host::{
    AudioTarget, CalibrationPatchSetRequest, CalibrationPreflightReport, ConfigFileKind,
    ConfigHealth, DecorationPackSummary, DisplayIdentifyRequest, DisplaysSnapshot,
    ExtensionSettingsDescriptor, HdrSettingsSnapshot, InMemorySettingsHost, InputConfigSnapshot,
    KeybindEntry, KylverSettingsHost, LauncherReloadStatus, LayoutPluginSummary, LuauConfigEntry,
    NetworkSettingsSnapshot, NightLightSettings, NotificationsRuntimeStatus,
    OutputCalibrationStatusSnapshot, PinnedItemSummary, PowerLockSnapshot, ReloadAllReport,
    ResetSelection, SettingsDiagnostics, TestNotificationOutcome, ThemeCatalogEntry,
};
use kylver_tokens::hdr::{
    CaptureHdrConfig, CaptureHdrPatch, HdrContentPatch, OutputHdrConfig, OutputHdrPatch,
    ResolvedWindowHdr, SdrToHdrPatch, WindowHdrRule,
};
use kylver_tokens::{
    AppShortcutsConfig, GpuConfig, InputConfig, RuleMutationOutcome, ThemeOverride, ThemeSnapshot,
    ThemeTone, TransparencyRuleUpsert, UpdateSnapshot, WallpaperFit, WallpaperMode,
    WindowStylesOverride,
};
use serde_json::Value;

pub struct ShortcutTestHost {
    inner: Arc<InMemorySettingsHost>,
    fail_app_shortcut_save: AtomicBool,
}

impl ShortcutTestHost {
    pub fn new(inner: Arc<InMemorySettingsHost>) -> Self {
        Self {
            inner,
            fail_app_shortcut_save: AtomicBool::new(false),
        }
    }

    pub fn set_fail_app_shortcut_save(&self, fail: bool) {
        self.fail_app_shortcut_save.store(fail, Ordering::Release);
    }
}

impl KylverSettingsHost for ShortcutTestHost {
    fn theme_snapshot(&self) -> ThemeSnapshot {
        self.inner.theme_snapshot()
    }
    fn theme_catalog(&self) -> Vec<ThemeCatalogEntry> {
        self.inner.theme_catalog()
    }
    fn set_theme_preset(&self, slug: &str) -> Result<(), String> {
        self.inner.set_theme_preset(slug)
    }
    fn patch_theme(&self, patch: &ThemeOverride) -> Result<(), String> {
        self.inner.patch_theme(patch)
    }
    fn save_window_styles(&self, styles: &WindowStylesOverride) -> Result<(), String> {
        self.inner.save_window_styles(styles)
    }
    fn save_bar_background_color(
        &self,
        color: Option<&kylver_tokens::StyleColorRef>,
    ) -> Result<(), String> {
        self.inner.save_bar_background_color(color)
    }
    fn reset_theme_overrides(&self) -> Result<(), String> {
        self.inner.reset_theme_overrides()
    }
    fn reset_theme_to_stock(&self, slug: &str) -> Result<(), String> {
        self.inner.reset_theme_to_stock(slug)
    }
    fn clone_theme(&self, source_slug: &str, new_name: &str) -> Result<String, String> {
        self.inner.clone_theme(source_slug, new_name)
    }
    fn set_wallpaper_fit(
        &self,
        mode: WallpaperMode,
        target_output: Option<&str>,
        fit: WallpaperFit,
    ) -> Result<(), String> {
        self.inner.set_wallpaper_fit(mode, target_output, fit)
    }
    fn set_wallpaper_mode(&self, mode: WallpaperMode) -> Result<(), String> {
        self.inner.set_wallpaper_mode(mode)
    }
    fn clear_wallpaper(&self) -> Result<(), String> {
        self.inner.clear_wallpaper()
    }
    fn clear_output_wallpaper(&self, output: &str) -> Result<(), String> {
        self.inner.clear_output_wallpaper(output)
    }
    fn open_wallpaper_picker(&self) -> Result<(), String> {
        self.inner.open_wallpaper_picker()
    }
    fn shell_config(&self) -> ShellConfig {
        self.inner.shell_config()
    }
    fn save_shell_config(&self, cfg: &ShellConfig) -> Result<(), String> {
        self.inner.save_shell_config(cfg)
    }
    fn save_theme_variant(&self, slug: &str, tone: ThemeTone) -> Result<(), String> {
        self.inner.save_theme_variant(slug, tone)
    }
    fn pinned_items(&self) -> Vec<PinnedItemSummary> {
        self.inner.pinned_items()
    }
    fn launcher_provider_diagnostics(&self) -> LauncherProviderDiagnostics {
        self.inner.launcher_provider_diagnostics()
    }
    fn unpin_item(&self, id: &str) -> Result<(), String> {
        self.inner.unpin_item(id)
    }
    fn move_pin(&self, id: &str, delta: isize) -> Result<(), String> {
        self.inner.move_pin(id, delta)
    }
    fn reorder_pin(&self, id: &str, target_id: &str, after: bool) -> Result<(), String> {
        self.inner.reorder_pin(id, target_id, after)
    }
    fn reload_launcher(&self) -> Result<LauncherReloadStatus, String> {
        self.inner.reload_launcher()
    }
    fn set_bar_visible(&self, visible: bool) -> Result<(), String> {
        self.inner.set_bar_visible(visible)
    }
    fn list_decorations(&self) -> Vec<DecorationPackSummary> {
        self.inner.list_decorations()
    }
    fn set_decoration(&self, id: &str) -> Result<(), String> {
        self.inner.set_decoration(id)
    }
    fn reload_decorations(&self) -> Result<(), String> {
        self.inner.reload_decorations()
    }
    fn set_layout(&self, id: &str) -> Result<(), String> {
        self.inner.set_layout(id)
    }
    fn list_layouts(&self) -> Vec<LayoutPluginSummary> {
        self.inner.list_layouts()
    }
    fn reload_layouts(&self) -> Result<(), String> {
        self.inner.reload_layouts()
    }
    fn set_layout_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        self.inner.set_layout_enabled(id, enabled)
    }
    fn workspace_layouts(&self) -> WorkspaceLayoutConfig {
        self.inner.workspace_layouts()
    }
    fn set_workspace_layout_assignment(
        &self,
        workspace: u32,
        layout_id: Option<&str>,
    ) -> Result<(), String> {
        self.inner
            .set_workspace_layout_assignment(workspace, layout_id)
    }
    fn update_layout_default(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        self.inner.update_layout_default(id, key, value)
    }
    fn keybinds(&self) -> Vec<KeybindEntry> {
        self.inner.keybinds()
    }
    fn resize_step_px(&self) -> i32 {
        self.inner.resize_step_px()
    }
    fn lockscreen_keybind_policy(&self) -> LockscreenKeybindPolicy {
        self.inner.lockscreen_keybind_policy()
    }
    fn universal_copy_paste_policy(&self) -> UniversalCopyPastePolicy {
        self.inner.universal_copy_paste_policy()
    }
    fn set_keybind(&self, id: &str, chord: &str) -> Result<(), String> {
        self.inner.set_keybind(id, chord)
    }
    fn reset_keybind(&self, id: &str) -> Result<(), String> {
        self.inner.reset_keybind(id)
    }
    fn set_resize_step_px(&self, px: i32) -> Result<(), String> {
        self.inner.set_resize_step_px(px)
    }
    fn set_lockscreen_keybind_policy(&self, policy: LockscreenKeybindPolicy) -> Result<(), String> {
        self.inner.set_lockscreen_keybind_policy(policy)
    }
    fn set_universal_copy_paste_policy(
        &self,
        policy: UniversalCopyPastePolicy,
    ) -> Result<(), String> {
        self.inner.set_universal_copy_paste_policy(policy)
    }
    fn reset_all_keybinds(&self) -> Result<(), String> {
        self.inner.reset_all_keybinds()
    }
    fn reload_workflows(&self) -> Result<(), String> {
        self.inner.reload_workflows()
    }
    fn app_shortcuts_config(&self) -> AppShortcutsConfig {
        self.inner.app_shortcuts_config()
    }
    fn save_app_shortcuts_config(&self, config: &AppShortcutsConfig) -> Result<(), String> {
        if self.fail_app_shortcut_save.load(Ordering::Acquire) {
            return Err("simulated app shortcuts persist failure".to_owned());
        }
        self.inner.save_app_shortcuts_config(config)
    }
    fn active_app_hotkeys(&self) -> Vec<AppHotkeySummary> {
        self.inner.active_app_hotkeys()
    }
    fn revoke_active_app_hotkey(&self, id: u64) -> Result<(), String> {
        self.inner.revoke_active_app_hotkey(id)
    }
    fn list_extensions(&self) -> Vec<ExtensionSettingsDescriptor> {
        self.inner.list_extensions()
    }
    fn set_extension_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        self.inner.set_extension_enabled(id, enabled)
    }
    fn reload_extension(&self, id: &str) -> Result<(), String> {
        self.inner.reload_extension(id)
    }
    fn update_extension_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        self.inner.update_extension_setting(id, key, value)
    }
    fn notifications_status(&self) -> NotificationsRuntimeStatus {
        self.inner.notifications_status()
    }
    fn set_dnd(&self, enabled: bool) -> Result<(), String> {
        self.inner.set_dnd(enabled)
    }
    fn send_test_notification(&self) -> Result<TestNotificationOutcome, String> {
        self.inner.send_test_notification()
    }
    fn set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        self.inner.set_stay_awake(enabled)
    }
    fn luau_configs(&self) -> Vec<LuauConfigEntry> {
        self.inner.luau_configs()
    }
    fn open_in_editor(&self, target: &EditorTarget) -> Result<String, String> {
        self.inner.open_in_editor(target)
    }
    fn open_theme_in_editor(&self, source_path: &Path) -> Result<String, String> {
        self.inner.open_theme_in_editor(source_path)
    }
    fn diagnostics(&self) -> SettingsDiagnostics {
        self.inner.diagnostics()
    }
    fn run_system_diagnostics(&self) -> DiagnosticReport {
        self.inner.run_system_diagnostics()
    }
    fn reload_all_report(&self) -> ReloadAllReport {
        self.inner.reload_all_report()
    }
    fn reload_all(&self) -> Result<(), String> {
        self.inner.reload_all()
    }
    fn reset_defaults(&self, scope: Option<&str>) -> Result<(), String> {
        self.inner.reset_defaults(scope)
    }
    fn reset_selected_defaults(
        &self,
        selection: ResetSelection,
    ) -> Result<Option<PathBuf>, String> {
        self.inner.reset_selected_defaults(selection)
    }
    fn focus_settings_window(&self) -> Result<(), String> {
        self.inner.focus_settings_window()
    }
    fn resolve_font_families(
        &self,
        sans: Option<&str>,
        mono: Option<&str>,
    ) -> Option<(String, String)> {
        self.inner.resolve_font_families(sans, mono)
    }
    fn load_input_config(&self) -> InputConfigSnapshot {
        self.inner.load_input_config()
    }
    fn save_input_config(&self, config: &InputConfig) -> Result<(), String> {
        self.inner.save_input_config(config)
    }
    fn load_displays(&self) -> DisplaysSnapshot {
        self.inner.load_displays()
    }
    fn apply_monitor_command(&self, command: MonitorCommand) -> Result<OutputSummary, String> {
        self.inner.apply_monitor_command(command)
    }
    fn save_display_layout(&self, outputs: &[OutputSummary]) -> Result<(), String> {
        self.inner.save_display_layout(outputs)
    }
    fn set_backlight_percent(&self, percent: u32) -> Result<BacklightStatus, String> {
        self.inner.set_backlight_percent(percent)
    }
    fn set_ddc_brightness(&self, connector: &str, percent: u32) -> Result<u32, String> {
        self.inner.set_ddc_brightness(connector, percent)
    }
    fn take_brightness_errors(&self) -> Vec<(Option<String>, String)> {
        self.inner.take_brightness_errors()
    }
    fn is_brightness_held(&self, connector: Option<&str>) -> bool {
        self.inner.is_brightness_held(connector)
    }
    fn set_night_light(&self, settings: &NightLightSettings) -> Result<NightLightSettings, String> {
        self.inner.set_night_light(settings)
    }
    fn set_gpu_config(&self, config: GpuConfig) -> Result<GpuConfig, String> {
        self.inner.set_gpu_config(config)
    }
    fn confirm_monitor(&self, name: &str) -> Result<OutputSummary, String> {
        self.inner.confirm_monitor(name)
    }
    fn revert_monitor(&self, name: &str) -> Result<OutputSummary, String> {
        self.inner.revert_monitor(name)
    }
    fn show_display_identify(&self, request: &DisplayIdentifyRequest) -> Result<(), String> {
        self.inner.show_display_identify(request)
    }
    fn clear_display_identify(&self) -> Result<(), String> {
        self.inner.clear_display_identify()
    }
    fn load_hdr_settings(&self) -> HdrSettingsSnapshot {
        self.inner.load_hdr_settings()
    }
    fn hdr_output_get(&self, output: &str) -> Result<OutputHdrConfig, String> {
        self.inner.hdr_output_get(output)
    }
    fn hdr_output_set(&self, output: &str, patch: &OutputHdrPatch) -> Result<(), String> {
        self.inner.hdr_output_set(output, patch)
    }
    fn hdr_defaults_set(
        &self,
        sdr: Option<&SdrToHdrPatch>,
        hdr: Option<&HdrContentPatch>,
    ) -> Result<(), String> {
        self.inner.hdr_defaults_set(sdr, hdr)
    }
    fn hdr_capture_get(&self) -> Result<CaptureHdrConfig, String> {
        self.inner.hdr_capture_get()
    }
    fn hdr_capture_set(&self, patch: &CaptureHdrPatch) -> Result<(), String> {
        self.inner.hdr_capture_set(patch)
    }
    fn hdr_window_get(&self, window_id: Option<u64>) -> Result<ResolvedWindowHdr, String> {
        self.inner.hdr_window_get(window_id)
    }
    fn hdr_window_set(
        &self,
        window_id: Option<u64>,
        sdr: Option<&SdrToHdrPatch>,
        hdr: Option<&HdrContentPatch>,
    ) -> Result<(), String> {
        self.inner.hdr_window_set(window_id, sdr, hdr)
    }
    fn hdr_window_save(
        &self,
        window_id: Option<u64>,
        scope: HdrSaveScope,
        label: Option<&str>,
        output_scoped: bool,
    ) -> Result<(), String> {
        self.inner
            .hdr_window_save(window_id, scope, label, output_scoped)
    }
    fn hdr_window_reset(&self, window_id: Option<u64>, delete_saved: bool) -> Result<(), String> {
        self.inner.hdr_window_reset(window_id, delete_saved)
    }
    fn hdr_rule_upsert(&self, rule: &WindowHdrRule) -> Result<(), String> {
        self.inner.hdr_rule_upsert(rule)
    }
    fn hdr_rule_delete(&self, id: &str) -> Result<(), String> {
        self.inner.hdr_rule_delete(id)
    }
    fn hdr_preset_apply(&self, target: &HdrPresetTarget, slug: &str) -> Result<(), String> {
        self.inner.hdr_preset_apply(target, slug)
    }
    fn hdr_reload(&self) -> Result<(), String> {
        self.inner.hdr_reload()
    }
    fn hdr_calibration_status(
        &self,
        output: Option<&str>,
    ) -> Result<Vec<OutputCalibrationStatusSnapshot>, String> {
        self.inner.hdr_calibration_status(output)
    }
    fn hdr_calibration_reload(&self, output: Option<&str>) -> Result<(), String> {
        self.inner.hdr_calibration_reload(output)
    }
    fn hdr_calibration_patch_set(
        &self,
        request: &CalibrationPatchSetRequest,
    ) -> Result<(), String> {
        self.inner.hdr_calibration_patch_set(request)
    }
    fn hdr_calibration_patch_clear(&self, output: &str, session_id: u64) -> Result<(), String> {
        self.inner.hdr_calibration_patch_clear(output, session_id)
    }
    fn hdr_calibration_preflight(
        &self,
        output: &str,
    ) -> Result<CalibrationPreflightReport, String> {
        self.inner.hdr_calibration_preflight(output)
    }
    fn color_profile_pick_open(&self) -> Result<Option<PathBuf>, String> {
        self.inner.color_profile_pick_open()
    }
    fn color_profile_pick_save(&self, default_name: &str) -> Result<Option<PathBuf>, String> {
        self.inner.color_profile_pick_save(default_name)
    }
    fn load_network(&self) -> NetworkSettingsSnapshot {
        self.inner.load_network()
    }
    fn network_set_wifi(&self, enabled: bool) -> Result<(), String> {
        self.inner.network_set_wifi(enabled)
    }
    fn network_scan(&self) -> Result<(), String> {
        self.inner.network_scan()
    }
    fn network_connect(&self, ssid: &str, passphrase: Option<&str>) -> Result<(), String> {
        self.inner.network_connect(ssid, passphrase)
    }
    fn network_connect_profile(
        &self,
        ssid: &str,
        uuid: &str,
        passphrase: Option<&str>,
    ) -> Result<(), String> {
        self.inner.network_connect_profile(ssid, uuid, passphrase)
    }
    fn network_disconnect(&self, iface: Option<&str>) -> Result<(), String> {
        self.inner.network_disconnect(iface)
    }
    fn network_connect_device(&self, iface: &str) -> Result<(), String> {
        self.inner.network_connect_device(iface)
    }
    fn network_mutations_async(&self) -> bool {
        self.inner.network_mutations_async()
    }
    fn network_forget(&self, uuid: &str) -> Result<(), String> {
        self.inner.network_forget(uuid)
    }
    fn network_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String> {
        self.inner.network_set_autoconnect(uuid, autoconnect)
    }
    fn network_vpn_toggle(&self, uuid: &str, active: bool) -> Result<(), String> {
        self.inner.network_vpn_toggle(uuid, active)
    }
    fn load_bluetooth(&self) -> BluetoothSnapshot {
        self.inner.load_bluetooth()
    }
    fn bluetooth_set_powered(&self, powered: bool) -> Result<(), String> {
        self.inner.bluetooth_set_powered(powered)
    }
    fn bluetooth_set_discoverable(&self, discoverable: bool) -> Result<(), String> {
        self.inner.bluetooth_set_discoverable(discoverable)
    }
    fn bluetooth_set_discovery(&self, discovering: bool) -> Result<(), String> {
        self.inner.bluetooth_set_discovery(discovering)
    }
    fn bluetooth_connect(&self, address: &str) -> Result<(), String> {
        self.inner.bluetooth_connect(address)
    }
    fn bluetooth_disconnect(&self, address: &str) -> Result<(), String> {
        self.inner.bluetooth_disconnect(address)
    }
    fn bluetooth_pair(&self, address: &str) -> Result<(), String> {
        self.inner.bluetooth_pair(address)
    }
    fn bluetooth_cancel_pairing(&self, address: &str) -> Result<(), String> {
        self.inner.bluetooth_cancel_pairing(address)
    }
    fn bluetooth_mutations_async(&self) -> bool {
        self.inner.bluetooth_mutations_async()
    }
    fn bluetooth_set_trusted(&self, address: &str, trusted: bool) -> Result<(), String> {
        self.inner.bluetooth_set_trusted(address, trusted)
    }
    fn bluetooth_remove(&self, address: &str) -> Result<(), String> {
        self.inner.bluetooth_remove(address)
    }
    fn load_audio(&self) -> PipeWireSnapshot {
        self.inner.load_audio()
    }
    fn audio_set_default_sink(&self, id: u32) -> Result<(), String> {
        self.inner.audio_set_default_sink(id)
    }
    fn audio_set_default_source(&self, id: u32) -> Result<(), String> {
        self.inner.audio_set_default_source(id)
    }
    fn audio_set_volume(&self, id: u32, volume: f64) -> Result<(), String> {
        self.inner.audio_set_volume(id, volume)
    }
    fn audio_set_muted(&self, id: u32, muted: bool) -> Result<(), String> {
        self.inner.audio_set_muted(id, muted)
    }
    fn audio_set_stream_volume(&self, id: u32, volume: f64) -> Result<(), String> {
        self.inner.audio_set_stream_volume(id, volume)
    }
    fn audio_set_stream_muted(&self, id: u32, muted: bool) -> Result<(), String> {
        self.inner.audio_set_stream_muted(id, muted)
    }
    fn take_audio_volume_errors(&self) -> Vec<(AudioTarget, String)> {
        self.inner.take_audio_volume_errors()
    }
    fn is_audio_volume_held(&self, target: AudioTarget) -> bool {
        self.inner.is_audio_volume_held(target)
    }
    fn audio_test_sound(&self) -> Result<(), String> {
        self.inner.audio_test_sound()
    }
    fn audio_test_sound_device(&self, id: u32) -> Result<(), String> {
        self.inner.audio_test_sound_device(id)
    }
    fn audio_move_stream(&self, request: &AudioMoveRequest) -> Result<AudioMoveOutcome, String> {
        self.inner.audio_move_stream(request)
    }
    fn audio_set_remember_route(
        &self,
        request: &RememberRouteRequest,
    ) -> Result<Vec<SavedAudioRoute>, String> {
        self.inner.audio_set_remember_route(request)
    }
    fn audio_forget_device_routes(&self, device_key: &str) -> Result<Vec<SavedAudioRoute>, String> {
        self.inner.audio_forget_device_routes(device_key)
    }
    fn audio_set_mic_monitor(&self, active: bool, source_id: Option<u32>) -> Result<(), String> {
        self.inner.audio_set_mic_monitor(active, source_id)
    }
    fn load_power_lock(&self) -> PowerLockSnapshot {
        self.inner.load_power_lock()
    }
    fn power_set_profile(&self, profile: &str) -> Result<(), String> {
        self.inner.power_set_profile(profile)
    }
    fn power_set_charge_limit(&self, enabled: bool, pct: u8) -> Result<(), String> {
        self.inner.power_set_charge_limit(enabled, pct)
    }
    fn power_set_stay_awake(&self, enabled: bool) -> Result<(), String> {
        self.inner.power_set_stay_awake(enabled)
    }
    fn list_autostart(&self) -> Vec<AutostartEntry> {
        self.inner.list_autostart()
    }
    fn list_installed_apps(&self) -> Vec<DesktopApp> {
        self.inner.list_installed_apps()
    }
    fn set_autostart_enabled(&self, id: &str, enabled: bool) -> Result<AutostartEntry, String> {
        self.inner.set_autostart_enabled(id, enabled)
    }
    fn create_autostart(&self, spec: &NewAutostartSpec) -> Result<AutostartEntry, String> {
        self.inner.create_autostart(spec)
    }
    fn remove_autostart(&self, id: &str) -> Result<(), String> {
        self.inner.remove_autostart(id)
    }
    fn clear_command_history(&self) -> Result<(), String> {
        self.inner.clear_command_history()
    }
    fn sync_status(&self) -> SyncStatusSnapshot {
        self.inner.sync_status()
    }
    fn sync_plugin_descriptors(&self) -> Vec<SyncPluginDescriptor> {
        self.inner.sync_plugin_descriptors()
    }
    fn sync_set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.inner.sync_set_enabled(enabled)
    }
    fn sync_set_auto(&self, auto_sync: bool) -> Result<(), String> {
        self.inner.sync_set_auto(auto_sync)
    }
    fn sync_set_target_mode(&self, id: &str, mode: SyncTargetMode) -> Result<(), String> {
        self.inner.sync_set_target_mode(id, mode)
    }
    fn sync_set_target_tone(&self, id: &str, tone: SyncToneOverride) -> Result<(), String> {
        self.inner.sync_set_target_tone(id, tone)
    }
    fn sync_set_target_setting(&self, id: &str, key: &str, value: Value) -> Result<(), String> {
        self.inner.sync_set_target_setting(id, key, value)
    }
    fn sync_reset_target_settings(&self, id: &str) -> Result<(), String> {
        self.inner.sync_reset_target_settings(id)
    }
    fn sync_run(&self, target: Option<&str>, force: bool) -> Result<SyncRunReport, String> {
        self.inner.sync_run(target, force)
    }
    fn sync_preview(&self, target: Option<&str>) -> Result<SyncPreviewReport, String> {
        self.inner.sync_preview(target)
    }
    fn sync_revert(&self, id: &str, mode: SyncRevertMode) -> Result<SyncTargetRunOutcome, String> {
        self.inner.sync_revert(id, mode)
    }
    fn sync_reload_plugins(&self) -> Result<(), String> {
        self.inner.sync_reload_plugins()
    }
    fn config_health(&self) -> ConfigHealth {
        self.inner.config_health()
    }
    fn backup_and_reset_config(&self, kind: ConfigFileKind) -> Result<String, String> {
        self.inner.backup_and_reset_config(kind)
    }
    fn load_window_rules(&self) -> Vec<WindowRuleSummary> {
        self.inner.load_window_rules()
    }
    fn upsert_window_transparency_rule(
        &self,
        spec: &TransparencyRuleUpsert,
    ) -> Result<RuleMutationOutcome, String> {
        self.inner.upsert_window_transparency_rule(spec)
    }
    fn clear_window_transparency_rule(&self, id: &str) -> Result<RuleMutationOutcome, String> {
        self.inner.clear_window_transparency_rule(id)
    }
    fn suppress_window_rule(&self, id: &str) -> Result<RuleMutationOutcome, String> {
        self.inner.suppress_window_rule(id)
    }
    fn update_snapshot(&self) -> UpdateSnapshot {
        self.inner.update_snapshot()
    }
    fn check_for_updates(&self, force: bool) -> UpdateSnapshot {
        self.inner.check_for_updates(force)
    }
    fn skip_update_version(&self, tag: &str) -> UpdateSnapshot {
        self.inner.skip_update_version(tag)
    }
    fn clear_skipped_update(&self) -> UpdateSnapshot {
        self.inner.clear_skipped_update()
    }
    fn launch_update_command(&self, command: &str) -> Result<String, String> {
        self.inner.launch_update_command(command)
    }
    fn restart_shell_service(&self) -> Result<(), String> {
        self.inner.restart_shell_service()
    }
    fn open_release_url(&self, url: &str) -> Result<(), String> {
        self.inner.open_release_url(url)
    }
    fn desktop_widgets_snapshot(&self) -> kylver_settings::host::DesktopWidgetsSnapshot {
        self.inner.desktop_widgets_snapshot()
    }
    fn desktop_widgets_open_editor(&self) -> Result<(), String> {
        self.inner.desktop_widgets_open_editor()
    }
    fn desktop_widgets_set_pause_animations(&self, paused: bool) -> Result<(), String> {
        self.inner.desktop_widgets_set_pause_animations(paused)
    }
    fn desktop_widgets_add(&self, plugin_id: &str) -> Result<(), String> {
        self.inner.desktop_widgets_add(plugin_id)
    }
    fn desktop_widgets_set_enabled(&self, placement_id: &str, enabled: bool) -> Result<(), String> {
        self.inner
            .desktop_widgets_set_enabled(placement_id, enabled)
    }
    fn desktop_widgets_remove(&self, placement_id: &str) -> Result<(), String> {
        self.inner.desktop_widgets_remove(placement_id)
    }
    fn desktop_widgets_move_to_output(
        &self,
        placement_id: &str,
        output: Option<&str>,
    ) -> Result<(), String> {
        self.inner
            .desktop_widgets_move_to_output(placement_id, output)
    }
    fn desktop_widgets_retry(&self, placement_id: &str) -> Result<(), String> {
        self.inner.desktop_widgets_retry(placement_id)
    }
    fn desktop_widgets_set_permission(
        &self,
        placement_id: &str,
        rule_id: &str,
        action: kylver_settings::host::DesktopPermissionAction,
    ) -> Result<(), String> {
        self.inner
            .desktop_widgets_set_permission(placement_id, rule_id, action)
    }
    fn desktop_widgets_export(&self, placement_id: &str) -> Result<String, String> {
        self.inner.desktop_widgets_export(placement_id)
    }
    fn desktop_widgets_import(&self, payload_json: &str, confirm: bool) -> Result<String, String> {
        self.inner.desktop_widgets_import(payload_json, confirm)
    }
}
