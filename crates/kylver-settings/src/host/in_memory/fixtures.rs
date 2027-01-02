// SPDX-License-Identifier: MIT

use kylver_luau::{KeybindOverrides, WorkspaceLayoutConfig};
use kylver_services::ShellConfig;
use kylver_tokens::{SemanticTokens, ThemeSnapshot, ThemeTone, ThemeWallpaperSelection};
use std::collections::{BTreeMap, BTreeSet};

use crate::host::{
    ConfigHealth, HdrSettingsSnapshot, NotificationsRuntimeStatus, default_bar_layout,
};

pub(super) mod audio;
mod desktop;
mod hardware;
mod network;
mod sync;

use super::InMemoryInner;

fn default_shell_config() -> ShellConfig {
    let mut shell_config = ShellConfig::default();
    shell_config.bar.layout = Some(default_bar_layout());
    shell_config.notifications.muted_apps = vec!["Discord".to_owned(), "Slack".to_owned()];
    shell_config
}

fn default_theme_snapshot() -> ThemeSnapshot {
    ThemeSnapshot {
        tokens: SemanticTokens::default(),
        revision: 1,
        active_preset: kylver_services::DEFAULT_PRESET_NAME.to_owned(),
        wallpaper_config: ThemeWallpaperSelection::default(),
    }
}

fn default_notifications_status() -> NotificationsRuntimeStatus {
    NotificationsRuntimeStatus {
        dbus_owned: true,
        owner_name: None,
        dnd: false,
        fullscreen_quiet_active: false,
        active_count: 0,
        history_count: 3,
    }
}

fn default_hdr_snapshot() -> HdrSettingsSnapshot {
    HdrSettingsSnapshot {
        loaded: true,
        ..HdrSettingsSnapshot::default()
    }
}

fn stock_tokens_from_desktop() -> BTreeMap<String, SemanticTokens> {
    desktop::catalog()
        .into_iter()
        .map(|e| (e.slug, e.tokens))
        .collect()
}

pub(super) fn initial_state() -> InMemoryInner {
    InMemoryInner {
        theme_snapshot: default_theme_snapshot(),
        catalog: desktop::catalog(),
        stock_tokens: stock_tokens_from_desktop(),
        shell_config: default_shell_config(),
        pinned_items: desktop::pinned_items(),
        launcher_provider_diagnostics: kylver_services::LauncherProviderDiagnostics::default(),
        keybinds: KeybindOverrides::default(),
        app_shortcuts: kylver_tokens::AppShortcutsConfig::default(),
        active_app_hotkeys: Vec::new(),
        extensions: desktop::extensions(),
        decorations: desktop::decorations(),
        layouts: desktop::layouts(),
        workspace_layouts: WorkspaceLayoutConfig::default(),
        active_layout: "kylver.master".to_owned(),
        bar_hidden: false,
        stay_awake: false,
        notifications_status: default_notifications_status(),
        shell_ownership_mode: None,
        shell_disable_reason: None,
        input_config: hardware::input_config(),
        displays: hardware::displays(),
        hdr: default_hdr_snapshot(),
        hdr_session_overrides: BTreeMap::new(),
        network: network::network(),
        bluetooth: network::bluetooth(),
        audio: audio::audio(),
        power_lock: hardware::power_lock(),
        autostart: hardware::autostart(),
        installed_apps: Vec::new(),
        sync_enabled: true,
        sync_auto: true,
        sync_global_tone: ThemeTone::Default,
        sync_targets: sync::targets(),
        test_notifications_sent: 0,
        test_notification_override: None,
        wallpaper_picker_opened: 0,
        launcher_mock: super::LauncherMockState::default(),
        workflow_reloads: 0,
        decoration_reloads: 0,
        layout_reloads: 0,
        reload_all_calls: 0,
        reload_all_report_override: None,
        network_mock: super::NetworkMockState::default(),
        audio_mock: super::AudioMockState::default(),
        command_history_clears: 0,
        sync_reload_calls: 0,
        hdr_reload_calls: 0,
        extension_reloads: Vec::new(),
        reset_defaults_calls: Vec::new(),
        reset_selected_calls: Vec::new(),
        editor_opens: Vec::new(),
        sync_run_calls: Vec::new(),
        sync_revert_calls: Vec::new(),
        sync_revert_modes: Vec::new(),
        sync_preview_calls: Vec::new(),
        monitor_commands: Vec::new(),
        hdr_commands: Vec::new(),
        window_rules: Vec::new(),
        fail_monitor_set_for: BTreeMap::new(),
        fail_confirm_monitors: BTreeMap::new(),
        fail_revert_monitors: BTreeMap::new(),
        fail_ddc_set: None,
        fail_pin_write: None,
        async_brightness_errors: Vec::new(),
        held_brightness_targets: BTreeSet::new(),
        bluetooth_cancel_pairing_calls: Vec::new(),
        fail_bluetooth_discovery: None,
        config_health: ConfigHealth::default(),
        backup_reset_calls: Vec::new(),
        updates_mock: super::updates::UpdatesMockState::default(),
        desktop_widgets_mock: super::desktop_widgets::DesktopWidgetsMockState::default(),
    }
}
