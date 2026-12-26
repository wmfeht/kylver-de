// SPDX-License-Identifier: MIT

//! Deterministic settings state and observation of recorded host calls.

use kylver_luau::{KeybindOverrides, WorkspaceLayoutConfig};
use kylver_protocol::ipc::{
    HdrCommand, MonitorCommand, OutputSummary, WindowRuleSummary, WindowSummary,
};
use kylver_services::{
    AutostartEntry, BluetoothSnapshot, DesktopApp, EditorTarget, PipeWireSnapshot, ShellConfig,
    SyncPluginDescriptor,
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

#[derive(Clone, Debug)]
struct InMemoryInner {
    theme_snapshot: ThemeSnapshot,
    catalog: Vec<ThemeCatalogEntry>,
    shell_config: ShellConfig,
    pinned_items: Vec<PinnedItemSummary>,
    launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics,
    keybinds: KeybindOverrides,
    extensions: Vec<ExtensionSettingsDescriptor>,
    decorations: Vec<DecorationPackSummary>,
    layouts: Vec<LayoutPluginSummary>,
    workspace_layouts: WorkspaceLayoutConfig,
    active_layout: String,
    bar_hidden: bool,
    stay_awake: bool,
    notifications_status: NotificationsRuntimeStatus,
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
    audio_test_sounds: u32,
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
}

/// Deterministic in-memory [`super::KylverSettingsHost`] pre-populated with realistic fixtures for
/// isolated headless UI tests (never touches disk, Wayland, D-Bus, or host `$HOME`).
pub struct InMemorySettingsHost {
    inner: Mutex<InMemoryInner>,
}

impl Default for InMemorySettingsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemorySettingsHost {
    /// Creates a pre-populated [`InMemorySettingsHost`] with all 7 bundled presets, a sample
    /// custom theme, realistic bar widgets, pinned items, muted apps, and keybinds.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(fixtures::initial_state()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InMemoryInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    pub fn set_test_notification_override(
        &self,
        result: Option<Result<TestNotificationOutcome, String>>,
    ) {
        self.lock().test_notification_override = result;
    }

    /// Returns how many times `open_wallpaper_picker` was called in tests.
    #[must_use]
    pub fn wallpaper_picker_opened(&self) -> u32 {
        self.lock().wallpaper_picker_opened
    }

    /// Returns how many times `reload_launcher` was called in tests.
    #[must_use]
    pub fn launcher_reloads(&self) -> u32 {
        self.lock().launcher_mock.reloads
    }

    pub fn set_launcher_reload_result(&self, result: Result<LauncherReloadStatus, String>) {
        self.lock().launcher_mock.reload_result = result;
    }

    /// Returns how many times `reload_workflows` was called in tests.
    #[must_use]
    pub fn workflow_reloads(&self) -> u32 {
        self.lock().workflow_reloads
    }

    /// Returns how many times `reload_decorations` was called in tests.
    #[must_use]
    pub fn decoration_reloads(&self) -> u32 {
        self.lock().decoration_reloads
    }

    pub fn layout_reloads(&self) -> u32 {
        self.lock().layout_reloads
    }

    /// Returns how many times `reload_all` was called in tests.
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

    /// Returns how many times `network_scan` was called in tests.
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

    /// Returns how many times `audio_test_sound` was called in tests.
    #[must_use]
    pub fn audio_test_sounds(&self) -> u32 {
        self.lock().audio_test_sounds
    }

    /// Returns how many times `clear_command_history` was called in tests.
    #[must_use]
    pub fn command_history_clears(&self) -> u32 {
        self.lock().command_history_clears
    }

    /// Returns extension IDs passed to `reload_extension` in tests.
    #[must_use]
    pub fn reloaded_extensions(&self) -> Vec<String> {
        self.lock().extension_reloads.clone()
    }

    /// Returns reset scopes passed to `reset_defaults` in tests.
    #[must_use]
    pub fn reset_defaults_calls(&self) -> Vec<Option<String>> {
        self.lock().reset_defaults_calls.clone()
    }

    #[must_use]
    pub fn reset_selected_calls(&self) -> Vec<ResetSelection> {
        self.lock().reset_selected_calls.clone()
    }

    /// Returns recorded [`EditorTarget`]s opened via `open_in_editor`.
    #[must_use]
    pub fn recorded_editor_opens(&self) -> Vec<EditorTarget> {
        self.lock().editor_opens.clone()
    }

    /// Returns recorded `(target, force)` calls passed to `sync_run` in tests.
    #[must_use]
    pub fn sync_run_calls(&self) -> Vec<(Option<String>, bool)> {
        self.lock().sync_run_calls.clone()
    }

    /// Returns recorded target IDs passed to `sync_revert` in tests.
    #[must_use]
    pub fn sync_revert_calls(&self) -> Vec<String> {
        self.lock().sync_revert_calls.clone()
    }

    #[must_use]
    pub fn sync_revert_modes(&self) -> Vec<(String, kylver_protocol::ipc::SyncRevertMode)> {
        self.lock().sync_revert_modes.clone()
    }

    /// Returns recorded target filters passed to `sync_preview` in tests.
    #[must_use]
    pub fn sync_preview_calls(&self) -> Vec<Option<String>> {
        self.lock().sync_preview_calls.clone()
    }

    /// Returns how many times `sync_reload_plugins` was called in tests.
    #[must_use]
    pub fn sync_reload_calls(&self) -> u32 {
        self.lock().sync_reload_calls
    }

    /// Returns how many times `hdr_reload` was called in tests.
    #[must_use]
    pub fn hdr_reload_calls(&self) -> u32 {
        self.lock().hdr_reload_calls
    }

    /// Returns all [`MonitorCommand`]s dispatched through this host in order.
    #[must_use]
    pub fn recorded_monitor_commands(&self) -> Vec<MonitorCommand> {
        self.lock().monitor_commands.clone()
    }

    /// Clears recorded [`MonitorCommand`] history.
    pub fn clear_recorded_monitor_commands(&self) {
        self.lock().monitor_commands.clear();
    }

    /// Returns all [`HdrCommand`]s dispatched through this host in order.
    #[must_use]
    pub fn recorded_hdr_commands(&self) -> Vec<HdrCommand> {
        self.lock().hdr_commands.clone()
    }

    /// Mutates the in-memory [`DisplaysSnapshot`] directly to simulate external compositor events.
    pub fn mutate_displays(&self, mutate: impl FnOnce(&mut DisplaysSnapshot)) {
        mutate(&mut self.lock().displays);
    }

    pub fn mutate_sync_target(&self, id: &str, mutate: impl FnOnce(&mut SyncPluginDescriptor)) {
        let mut g = self.lock();
        if let Some(target) = g.sync_targets.iter_mut().find(|t| t.id == id) {
            mutate(target);
        }
    }

    /// Replaces open windows exposed via [`HdrSettingsSnapshot::open_windows`].
    pub fn set_hdr_open_windows(&self, windows: Vec<WindowSummary>) {
        self.lock().hdr.open_windows = windows;
    }

    /// Replaces the in-memory wallpaper selection and syncs default token fields.
    pub fn set_wallpaper_config(&self, config: kylver_tokens::ThemeWallpaperSelection) {
        let mut g = self.lock();
        g.theme_snapshot.tokens.wallpaper = config.default_image().map(|(p, _)| p.to_owned());
        g.theme_snapshot.tokens.wallpaper_fit = config.fit;
        g.theme_snapshot.wallpaper_config = config;
        g.advance_theme_revision();
    }

    /// Replaces an output entry in the in-memory displays fixture (or appends it if absent).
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

    /// Injects an error when `MonitorCommand::Set` targets `name`.
    pub fn set_monitor_set_error(&self, name: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.fail_monitor_set_for.insert(name.to_owned(), msg);
        } else {
            g.fail_monitor_set_for.remove(name);
        }
    }

    /// Injects an error when `confirm_monitor` targets `name`.
    pub fn set_confirm_monitor_error(&self, name: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.fail_confirm_monitors.insert(name.to_owned(), msg);
        } else {
            g.fail_confirm_monitors.remove(name);
        }
    }

    /// Injects an error when `revert_monitor` targets `name`.
    pub fn set_revert_monitor_error(&self, name: &str, message: Option<String>) {
        let mut g = self.lock();
        if let Some(msg) = message {
            g.fail_revert_monitors.insert(name.to_owned(), msg);
        } else {
            g.fail_revert_monitors.remove(name);
        }
    }

    /// Injects an error for `set_ddc_brightness` calls.
    pub fn set_ddc_brightness_error(&self, message: Option<String>) {
        self.lock().fail_ddc_set = message;
    }

    /// Queues an asynchronous brightness write error to be returned by the next
    /// `take_brightness_errors()` call (`None` for backlight, `Some(connector)` for DDC/CI).
    pub fn push_async_brightness_error(&self, target: Option<String>, message: String) {
        self.lock().async_brightness_errors.push((target, message));
    }

    /// Replaces the in-memory `rules/*.toml` fixture list for headless tests.
    pub fn set_window_rules(&self, rules: Vec<WindowRuleSummary>) {
        self.lock().window_rules = rules;
    }

    pub fn set_installed_apps(&self, apps: Vec<DesktopApp>) {
        self.lock().installed_apps = apps;
    }

    /// Overrides whether the host reports an active optimistic brightness hold for `target`
    /// (`None` for backlight, `Some(connector)` for DDC/CI).
    pub fn set_brightness_held(&self, target: Option<String>, held: bool) {
        let mut g = self.lock();
        if held {
            g.held_brightness_targets.insert(target);
        } else {
            g.held_brightness_targets.remove(&target);
        }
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
}

impl InMemoryInner {
    pub(super) fn guard_config_write(&self, kind: ConfigFileKind) -> super::HostResult {
        if let Some(err) = self.config_health.write_guard_error(kind) {
            return Err(err);
        }
        Ok(())
    }
}
