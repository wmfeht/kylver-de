// SPDX-License-Identifier: MIT

use kylver_luau::{KeybindOverrides, WorkspaceLayoutConfig};
use kylver_protocol::ipc::{
    HdrCommand, MonitorCommand, OutputSummary, WindowRuleSummary, WindowSummary,
};
use kylver_services::{
    AudioMoveErrorCode, AudioMoveOutcome, AudioMoveRequest, AutostartEntry, BluetoothSnapshot,
    DesktopApp, EditorTarget, PipeWireSnapshot, ShellConfig, SyncPluginDescriptor,
};
use kylver_tokens::hdr::{HdrContentPatch, SdrToHdrPatch};
use kylver_tokens::{ThemeSnapshot, ThemeTone};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::host::{
    ConfigFileKind, ConfigFileStatus, ConfigHealth, DecorationPackSummary, DisplaysSnapshot,
    ExtensionSettingsDescriptor, HdrSettingsSnapshot, InputConfigSnapshot, LauncherReloadStatus,
    LayoutPluginSummary, NetworkSettingsSnapshot, NotificationsRuntimeStatus, PinnedItemSummary,
    PowerLockSnapshot, ReloadAllReport, ResetSelection, TestNotificationOutcome, ThemeCatalogEntry,
};

pub(super) mod audio;
pub(super) mod autostart;
pub(super) mod bluetooth;
pub(super) mod config_guard;
pub(super) mod decorations;
pub(super) mod desktop_widgets;
pub(super) mod displays;
pub(super) mod extensions;
mod fixtures;
pub(super) mod hdr;
pub(super) mod input;
pub(super) mod keybinds;
pub(super) mod layouts;
pub(super) mod maintenance;
pub(super) mod network;
pub(super) mod notifications;
pub(super) mod power;
pub(super) mod rules;
pub(super) mod shell;
pub(super) mod sync;
pub(super) mod themes;
pub(super) mod updates;

#[derive(Clone, Debug, Default)]
pub(super) struct DiagnosticsMockState {
    run_calls: u32,
    report_override: Option<kylver_protocol::ipc::DiagnosticReport>,
}

#[derive(Clone, Debug, Default)]
struct NetworkMockState {
    scans: u32,
    connect_calls: Vec<(String, Option<String>, bool)>,
    device_connect_calls: Vec<String>,
    device_disconnect_calls: Vec<Option<String>>,
    forget_calls: Vec<String>,
    fail_wifi_connect_for: BTreeMap<String, String>,
    fail_device_connect_for: BTreeMap<String, String>,
    fail_device_disconnect_for: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
struct LauncherMockState {
    reloads: u32,
    reload_result: Result<LauncherReloadStatus, String>,
}

impl Default for LauncherMockState {
    fn default() -> Self {
        Self {
            reloads: 0,
            reload_result: Ok(LauncherReloadStatus::Requested),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct AudioMockState {
    pub(super) move_requests: Vec<AudioMoveRequest>,
    pub(super) test_sound_targets: Vec<Option<u32>>,
    pub(super) defer_move_confirmation: bool,
    pub(super) fail_next_move: Option<(AudioMoveErrorCode, String)>,
    pub(super) fail_next_remember: Option<String>,
    pub(super) seen_moves: BTreeMap<String, AudioMoveOutcome>,
    pub(super) async_audio_volume_errors: Vec<(crate::host::AudioTarget, String)>,
    pub(super) held_audio_volume_targets: BTreeSet<crate::host::AudioTarget>,
    pub(super) fail_audio_volume_set: Option<String>,
    pub(super) audio_volume_set_calls: Vec<(crate::host::AudioTarget, f64)>,
    pub(super) mic_monitor_calls: Vec<(bool, Option<u32>)>,
    pub(super) fail_next_mic_monitor: Option<String>,
}

use crate::host::DisplayIdentifyRequest;

#[derive(Clone, Debug, Default)]
pub(super) struct DisplayIdentifyMockState {
    pub(super) calls: Vec<Option<DisplayIdentifyRequest>>,
    pub(super) active: Option<DisplayIdentifyRequest>,
    pub(super) fail_next: Option<String>,
}

#[derive(Clone, Debug)]
struct InMemoryInner {
    theme_snapshot: ThemeSnapshot,
    catalog: Vec<ThemeCatalogEntry>,
    stock_tokens: BTreeMap<String, kylver_tokens::SemanticTokens>,
    shell_config: ShellConfig,
    pinned_items: Vec<PinnedItemSummary>,
    launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics,
    keybinds: KeybindOverrides,
    app_shortcuts: kylver_tokens::AppShortcutsConfig,
    active_app_hotkeys: Vec<kylver_protocol::ipc::AppHotkeySummary>,
    extensions: Vec<ExtensionSettingsDescriptor>,
    decorations: Vec<DecorationPackSummary>,
    layouts: Vec<LayoutPluginSummary>,
    workspace_layouts: WorkspaceLayoutConfig,
    active_layout: String,
    bar_hidden: bool,
    stay_awake: bool,
    notifications_status: NotificationsRuntimeStatus,
    shell_ownership_mode: Option<String>,
    shell_disable_reason: Option<String>,
    input_config: InputConfigSnapshot,
    displays: DisplaysSnapshot,
    hdr: HdrSettingsSnapshot,
    hdr_session_overrides: BTreeMap<u64, (SdrToHdrPatch, HdrContentPatch)>,
    network: NetworkSettingsSnapshot,
    bluetooth: BluetoothSnapshot,
    audio: PipeWireSnapshot,
    power_lock: PowerLockSnapshot,
    autostart: Vec<AutostartEntry>,
    installed_apps: Vec<DesktopApp>,
    sync_enabled: bool,
    sync_auto: bool,
    sync_global_tone: ThemeTone,
    sync_targets: Vec<SyncPluginDescriptor>,
    test_notifications_sent: u32,
    test_notification_override: Option<Result<TestNotificationOutcome, String>>,
    wallpaper_picker_opened: u32,
    launcher_mock: LauncherMockState,
    workflow_reloads: u32,
    decoration_reloads: u32,
    layout_reloads: u32,
    reload_all_calls: u32,
    reload_all_report_override: Option<ReloadAllReport>,
    network_mock: NetworkMockState,
    audio_mock: AudioMockState,
    command_history_clears: u32,
    sync_reload_calls: u32,
    hdr_reload_calls: u32,
    extension_reloads: Vec<String>,
    reset_defaults_calls: Vec<Option<String>>,
    reset_selected_calls: Vec<ResetSelection>,
    editor_opens: Vec<EditorTarget>,
    sync_run_calls: Vec<(Option<String>, bool)>,
    sync_revert_calls: Vec<String>,
    sync_revert_modes: Vec<(String, kylver_protocol::ipc::SyncRevertMode)>,
    sync_preview_calls: Vec<Option<String>>,
    monitor_commands: Vec<MonitorCommand>,
    hdr_commands: Vec<HdrCommand>,
    window_rules: Vec<WindowRuleSummary>,
    fail_monitor_set_for: BTreeMap<String, String>,
    fail_confirm_monitors: BTreeMap<String, String>,
    fail_revert_monitors: BTreeMap<String, String>,
    fail_ddc_set: Option<String>,
    fail_pin_write: Option<String>,
    async_brightness_errors: Vec<(Option<String>, String)>,
    held_brightness_targets: BTreeSet<Option<String>>,
    bluetooth_cancel_pairing_calls: Vec<String>,
    fail_bluetooth_discovery: Option<String>,
    config_health: ConfigHealth,
    backup_reset_calls: Vec<ConfigFileKind>,
    updates_mock: updates::UpdatesMockState,
}

pub struct InMemorySettingsHost {
    inner: Mutex<InMemoryInner>,
    diagnostics_mock: Mutex<DiagnosticsMockState>,
    display_identify: Mutex<DisplayIdentifyMockState>,
    desktop_widgets_mock: Mutex<desktop_widgets::DesktopWidgetsMockState>,
}

impl Default for InMemorySettingsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySettingsHost {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(fixtures::initial_state()),
            diagnostics_mock: Mutex::new(DiagnosticsMockState::default()),
            display_identify: Mutex::new(DisplayIdentifyMockState::default()),
            desktop_widgets_mock: Mutex::new(desktop_widgets::DesktopWidgetsMockState::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InMemoryInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_desktop_widgets(
        &self,
    ) -> std::sync::MutexGuard<'_, desktop_widgets::DesktopWidgetsMockState> {
        self.desktop_widgets_mock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_update_snapshot(&self, snapshot: kylver_tokens::UpdateSnapshot) {
        self.lock().updates_mock.snapshot = snapshot;
    }

    pub fn set_desktop_widgets_snapshot(&self, snapshot: crate::host::DesktopWidgetsSnapshot) {
        self.lock_desktop_widgets().snapshot = snapshot;
    }

    #[must_use]
    pub fn desktop_widget_commands(&self) -> Vec<(String, Vec<String>)> {
        self.lock_desktop_widgets().commands.clone()
    }

    pub fn set_update_check_override(&self, snapshot: Option<kylver_tokens::UpdateSnapshot>) {
        self.lock().updates_mock.check_override = snapshot;
    }

    #[must_use]
    pub fn update_check_calls(&self) -> Vec<bool> {
        self.lock().updates_mock.check_calls.clone()
    }

    #[must_use]
    pub fn launched_update_commands(&self) -> Vec<String> {
        self.lock().updates_mock.launched_commands.clone()
    }

    #[must_use]
    pub fn opened_release_urls(&self) -> Vec<String> {
        self.lock().updates_mock.opened_urls.clone()
    }

    #[must_use]
    pub fn shell_restarts(&self) -> u32 {
        self.lock().updates_mock.shell_restarts
    }

    #[must_use]
    pub fn test_notifications_sent(&self) -> u32 {
        self.lock().test_notifications_sent
    }

    pub fn set_notifications_fullscreen_quiet(&self, active: bool) {
        self.lock().notifications_status.fullscreen_quiet_active = active;
    }

    pub fn set_notifications_status(&self, status: NotificationsRuntimeStatus) {
        self.lock().notifications_status = status;
    }

    pub fn set_shell_ownership(&self, mode: Option<String>, reason: Option<String>) {
        let mut g = self.lock();
        g.shell_ownership_mode = mode;
        g.shell_disable_reason = reason;
    }

    pub fn set_test_notification_override(
        &self,
        result: Option<Result<TestNotificationOutcome, String>>,
    ) {
        self.lock().test_notification_override = result;
    }

    #[must_use]
    pub fn wallpaper_picker_opened(&self) -> u32 {
        self.lock().wallpaper_picker_opened
    }

    pub fn set_app_shortcuts_config(&self, config: kylver_tokens::AppShortcutsConfig) {
        self.lock().app_shortcuts = config;
    }

    pub fn set_active_app_hotkeys(&self, hotkeys: Vec<kylver_protocol::ipc::AppHotkeySummary>) {
        self.lock().active_app_hotkeys = hotkeys;
    }

    #[must_use]
    pub fn display_identify_calls(&self) -> Vec<Option<DisplayIdentifyRequest>> {
        self.display_identify
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .calls
            .clone()
    }

    #[must_use]
    pub fn active_display_identify(&self) -> Option<DisplayIdentifyRequest> {
        self.display_identify
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .clone()
    }

    pub fn set_fail_next_display_identify(&self, err: Option<String>) {
        self.display_identify
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .fail_next = err;
    }

    #[must_use]
    pub fn launcher_reloads(&self) -> u32 {
        self.lock().launcher_mock.reloads
    }

    pub fn set_launcher_reload_result(&self, result: Result<LauncherReloadStatus, String>) {
        self.lock().launcher_mock.reload_result = result;
    }

    #[must_use]
    pub fn workflow_reloads(&self) -> u32 {
        self.lock().workflow_reloads
    }

    #[must_use]
    pub fn decoration_reloads(&self) -> u32 {
        self.lock().decoration_reloads
    }

    pub fn layout_reloads(&self) -> u32 {
        self.lock().layout_reloads
    }

    #[must_use]
    pub fn reload_all_calls(&self) -> u32 {
        self.lock().reload_all_calls
    }

    pub fn set_reload_all_report(&self, report: Option<ReloadAllReport>) {
        self.lock().reload_all_report_override = report;
    }

    pub fn set_pinned_items(&self, items: Vec<PinnedItemSummary>) {
        self.lock().pinned_items = items;
    }

    pub fn set_launcher_provider_diagnostics(
        &self,
        diagnostics: kylver_services::LauncherProviderDiagnostics,
    ) {
        self.lock().launcher_provider_diagnostics = diagnostics;
    }

    pub fn set_pin_write_error(&self, message: Option<String>) {
        self.lock().fail_pin_write = message;
    }

    #[must_use]
    pub fn network_scans(&self) -> u32 {
        self.lock().network_mock.scans
    }

    #[must_use]
    pub fn recorded_network_connects(&self) -> Vec<(String, Option<String>, bool)> {
        self.lock().network_mock.connect_calls.clone()
    }

    #[must_use]
    pub fn recorded_device_connects(&self) -> Vec<String> {
        self.lock().network_mock.device_connect_calls.clone()
    }

    #[must_use]
    pub fn recorded_device_disconnects(&self) -> Vec<Option<String>> {
        self.lock().network_mock.device_disconnect_calls.clone()
    }

    #[must_use]
    pub fn recorded_network_forgets(&self) -> Vec<String> {
        self.lock().network_mock.forget_calls.clone()
    }

    pub fn set_saved_network_profiles(&self, profiles: Vec<super::SavedNetworkProfile>) {
        self.lock().network.saved_profiles = profiles;
    }

    pub fn set_wifi_connect_error(&self, uuid: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.network_mock
                .fail_wifi_connect_for
                .insert(uuid.to_owned(), msg);
        } else {
            g.network_mock.fail_wifi_connect_for.remove(uuid);
        }
    }

    pub fn set_device_connect_error(&self, iface: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.network_mock
                .fail_device_connect_for
                .insert(iface.to_owned(), msg);
        } else {
            g.network_mock.fail_device_connect_for.remove(iface);
        }
    }

    pub fn set_device_disconnect_error(&self, iface: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.network_mock
                .fail_device_disconnect_for
                .insert(iface.to_owned(), msg);
        } else {
            g.network_mock.fail_device_disconnect_for.remove(iface);
        }
    }

    #[must_use]
    pub fn audio_test_sounds(&self) -> u32 {
        self.lock().audio_mock.test_sound_targets.len() as u32
    }

    #[must_use]
    pub fn command_history_clears(&self) -> u32 {
        self.lock().command_history_clears
    }

    #[must_use]
    pub fn reloaded_extensions(&self) -> Vec<String> {
        self.lock().extension_reloads.clone()
    }

    pub fn set_extension_core(&self, id: &str, core: bool) {
        if let Some(ext) = self.lock().extensions.iter_mut().find(|e| e.id == id) {
            ext.core = core;
        }
    }

    #[must_use]
    pub fn reset_defaults_calls(&self) -> Vec<Option<String>> {
        self.lock().reset_defaults_calls.clone()
    }

    #[must_use]
    pub fn reset_selected_calls(&self) -> Vec<ResetSelection> {
        self.lock().reset_selected_calls.clone()
    }

    #[must_use]
    pub fn recorded_editor_opens(&self) -> Vec<EditorTarget> {
        self.lock().editor_opens.clone()
    }

    #[must_use]
    pub fn sync_run_calls(&self) -> Vec<(Option<String>, bool)> {
        self.lock().sync_run_calls.clone()
    }

    #[must_use]
    pub fn sync_revert_calls(&self) -> Vec<String> {
        self.lock().sync_revert_calls.clone()
    }

    #[must_use]
    pub fn sync_revert_modes(&self) -> Vec<(String, kylver_protocol::ipc::SyncRevertMode)> {
        self.lock().sync_revert_modes.clone()
    }

    #[must_use]
    pub fn sync_preview_calls(&self) -> Vec<Option<String>> {
        self.lock().sync_preview_calls.clone()
    }

    #[must_use]
    pub fn sync_reload_calls(&self) -> u32 {
        self.lock().sync_reload_calls
    }

    #[must_use]
    pub fn hdr_reload_calls(&self) -> u32 {
        self.lock().hdr_reload_calls
    }

    #[must_use]
    pub fn recorded_monitor_commands(&self) -> Vec<MonitorCommand> {
        self.lock().monitor_commands.clone()
    }

    pub fn clear_recorded_monitor_commands(&self) {
        self.lock().monitor_commands.clear();
    }

    #[must_use]
    pub fn recorded_hdr_commands(&self) -> Vec<HdrCommand> {
        self.lock().hdr_commands.clone()
    }

    pub fn mutate_displays(&self, mutate: impl FnOnce(&mut DisplaysSnapshot)) {
        mutate(&mut self.lock().displays);
    }

    pub fn mutate_sync_target(&self, id: &str, mutate: impl FnOnce(&mut SyncPluginDescriptor)) {
        let mut g = self.lock();
        if let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) {
            mutate(target);
        }
    }

    pub fn set_hdr_open_windows(&self, windows: Vec<WindowSummary>) {
        self.lock().hdr.open_windows = windows;
    }

    pub fn set_wallpaper_config(&self, config: kylver_tokens::ThemeWallpaperSelection) {
        let mut g = self.lock();
        g.theme_snapshot.tokens.wallpaper = config.default_image().map(|(p, _)| p.to_owned());
        g.theme_snapshot.tokens.wallpaper_fit = config.fit;
        g.theme_snapshot.wallpaper_config = config;
        g.advance_theme_revision();
    }

    pub fn upsert_display_output(&self, output: OutputSummary) {
        let mut g = self.lock();
        if let Some(existing) = g
            .displays
            .outputs
            .iter_mut()
            .find(|o| o.name == output.name)
        {
            *existing = output;
        } else {
            g.displays.outputs.push(output);
        }
    }

    pub fn set_monitor_set_error(&self, name: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.fail_monitor_set_for.insert(name.to_owned(), msg);
        } else {
            g.fail_monitor_set_for.remove(name);
        }
    }

    pub fn set_confirm_monitor_error(&self, name: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.fail_confirm_monitors.insert(name.to_owned(), msg);
        } else {
            g.fail_confirm_monitors.remove(name);
        }
    }

    pub fn set_revert_monitor_error(&self, name: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.fail_revert_monitors.insert(name.to_owned(), msg);
        } else {
            g.fail_revert_monitors.remove(name);
        }
    }

    pub fn set_ddc_brightness_error(&self, message: Option<String>) {
        self.lock().fail_ddc_set = message;
    }

    pub fn push_async_brightness_error(&self, target: Option<String>, message: String) {
        self.lock().async_brightness_errors.push((target, message));
    }

    pub fn set_window_rules(&self, rules: Vec<WindowRuleSummary>) {
        self.lock().window_rules = rules;
    }

    pub fn set_installed_apps(&self, apps: Vec<DesktopApp>) {
        self.lock().installed_apps = apps;
    }

    pub fn set_brightness_held(&self, target: Option<String>, held: bool) {
        let mut g = self.lock();
        if held {
            g.held_brightness_targets.insert(target);
        } else {
            g.held_brightness_targets.remove(&target);
        }
    }

    pub fn push_async_audio_volume_error(&self, target: crate::host::AudioTarget, message: String) {
        self.lock()
            .audio_mock
            .async_audio_volume_errors
            .push((target, message));
    }

    pub fn set_audio_volume_held(&self, target: crate::host::AudioTarget, held: bool) {
        let mut g = self.lock();
        if held {
            g.audio_mock.held_audio_volume_targets.insert(target);
        } else {
            g.audio_mock.held_audio_volume_targets.remove(&target);
        }
    }

    pub fn set_audio_volume_error(&self, error: Option<String>) {
        self.lock().audio_mock.fail_audio_volume_set = error;
    }

    #[must_use]
    pub fn audio_volume_set_calls(&self) -> Vec<(crate::host::AudioTarget, f64)> {
        self.lock().audio_mock.audio_volume_set_calls.clone()
    }

    pub fn set_config_file_status(&self, kind: ConfigFileKind, status: ConfigFileStatus) {
        self.lock().config_health.set(kind, status);
    }

    #[must_use]
    pub fn backup_reset_calls(&self) -> Vec<ConfigFileKind> {
        self.lock().backup_reset_calls.clone()
    }

    #[must_use]
    pub fn bluetooth_cancel_pairing_calls(&self) -> Vec<String> {
        self.lock().bluetooth_cancel_pairing_calls.clone()
    }

    pub fn set_bluetooth_discovery_error(&self, message: Option<String>) {
        self.lock().fail_bluetooth_discovery = message;
    }

    pub fn set_bluetooth_devices(&self, devices: Vec<kylver_services::BluetoothDevice>) {
        self.lock().bluetooth.devices = devices;
    }

    pub fn set_audio_snapshot(&self, audio: PipeWireSnapshot) {
        self.lock().audio = audio;
    }

    pub fn mutate_audio_snapshot(&self, mutate: impl FnOnce(&mut PipeWireSnapshot)) {
        mutate(&mut self.lock().audio);
    }

    pub fn set_audio_defer_move_confirmation(&self, defer: bool) {
        self.lock().audio_mock.defer_move_confirmation = defer;
    }

    pub fn set_audio_fail_next_move(&self, err: Option<(AudioMoveErrorCode, String)>) {
        self.lock().audio_mock.fail_next_move = err;
    }

    pub fn set_audio_fail_next_remember(&self, err: Option<String>) {
        self.lock().audio_mock.fail_next_remember = err;
    }

    #[must_use]
    pub fn audio_move_requests(&self) -> Vec<AudioMoveRequest> {
        self.lock().audio_mock.move_requests.clone()
    }

    #[must_use]
    pub fn audio_test_sound_targets(&self) -> Vec<Option<u32>> {
        self.lock().audio_mock.test_sound_targets.clone()
    }

    #[must_use]
    pub fn audio_mic_monitor_calls(&self) -> Vec<(bool, Option<u32>)> {
        self.lock().audio_mock.mic_monitor_calls.clone()
    }

    pub fn set_audio_fail_next_mic_monitor(&self, err: Option<String>) {
        self.lock().audio_mock.fail_next_mic_monitor = err;
    }

    #[must_use]
    pub fn routing_graph_fixture() -> PipeWireSnapshot {
        fixtures::audio::routing_graph_fixture()
    }

    #[must_use]
    pub fn routing_list_fixture() -> PipeWireSnapshot {
        fixtures::audio::routing_list_fixture()
    }

    #[must_use]
    pub fn routing_devices_muted_fixture() -> PipeWireSnapshot {
        fixtures::audio::routing_devices_muted_fixture()
    }

    pub(super) fn lock_diagnostics(&self) -> std::sync::MutexGuard<'_, DiagnosticsMockState> {
        self.diagnostics_mock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_diagnostics_report_override(
        &self,
        report: Option<kylver_protocol::ipc::DiagnosticReport>,
    ) {
        self.lock_diagnostics().report_override = report;
    }

    #[must_use]
    pub fn diagnostics_run_calls(&self) -> u32 {
        self.lock_diagnostics().run_calls
    }
}

impl InMemoryInner {
    pub(super) fn guard_config_write(&self, kind: ConfigFileKind) -> super::HostResult {
        if let Some(err) = self.config_health.write_guard_error(kind) {
            return Err(err);
        }
        Ok(())
    }
}
