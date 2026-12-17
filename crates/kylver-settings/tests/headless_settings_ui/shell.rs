// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{LauncherLayout, NotificationAnchor, NotificationsConfig, PinnedLayout};

#[test]
fn launcher_layout_pinned_unpinning_and_inset_toggles() {
    let (host, mut state) = page_state(SettingsPage::Launcher);

    state.set_launcher_layout(LauncherLayout::Omacast);
    state.set_pinned_layout(PinnedLayout::List);
    state.update_shell_config(|cfg| {
        cfg.launcher.show_open_windows = false;
        cfg.launcher.max_recent = 20;
        cfg.launcher.top_inset_auto = false;
        cfg.launcher.top_inset_px = 48.0;
    });

    let launcher = &state.shell_config.launcher;
    assert_eq!(launcher.layout, LauncherLayout::Omacast);
    assert_eq!(launcher.pinned_layout, PinnedLayout::List);
    assert_launcher_window_list(launcher);
    assert_manual_inset(launcher);
    unpin_terminal(&mut state);
    state.reload_launcher();
    assert_eq!(host.launcher_reloads(), 1);
}

fn assert_launcher_window_list(launcher: &kylver_services::LauncherConfig) {
    assert!(!launcher.show_open_windows);
    assert_eq!(launcher.max_recent, 20);
}

fn assert_manual_inset(launcher: &kylver_services::LauncherConfig) {
    assert!(!launcher.top_inset_auto);
    assert!((launcher.top_inset_px - 48.0).abs() < 1e-4);
}

fn unpin_terminal(state: &mut SettingsState) {
    assert_eq!(state.pinned_items.len(), 2);
    state.unpin_launcher_item("apps.foot");
    assert_eq!(state.pinned_items.len(), 1);
    assert_eq!(state.pinned_items[0].id, "apps.firefox");
}

#[test]
fn notifications_anchor_timeout_clamping_dnd_and_muted_app_removal() {
    let (host, mut state) = page_state(SettingsPage::Notifications);

    // Out-of-bounds timeouts, width, max_visible, history_limit clamp cleanly.
    let mut next = NotificationsConfig {
        anchor: NotificationAnchor::BottomLeft,
        group_by_app: false,
        max_visible: 99,
        width: 900,
        default_timeout_ms: 999_000,
        low_timeout_ms: 100,
        history_limit: 5,
        muted_apps: vec!["Discord".to_owned(), "Slack".to_owned()],
        ..NotificationsConfig::default()
    };
    state.set_notifications_config(next.clone());

    let cfg = &state.shell_config.notifications;
    assert_eq!(cfg.anchor, NotificationAnchor::BottomLeft);
    assert!(!cfg.group_by_app);
    assert_notification_limits(cfg);

    // DND toggle and test notification.
    assert!(!state.diagnostics.notifications_status.dnd);
    state.set_dnd(true);
    assert!(state.diagnostics.notifications_status.dnd);
    state.send_test_notification();
    assert_eq!(host.test_notifications_sent(), 1);

    // Remove muted app pill (case-insensitive).
    state.remove_muted_notification_app("discord");
    assert_eq!(state.shell_config.notifications.muted_apps, vec!["Slack"]);

    // Verify reset restores notification defaults.
    next.muted_apps.clear();
    state.reset_defaults(Some("notifications"));
    assert_eq!(
        state.shell_config.notifications.anchor,
        NotificationAnchor::TopRight
    );
    assert!(state.shell_config.notifications.muted_apps.is_empty());
}

fn assert_notification_limits(cfg: &NotificationsConfig) {
    assert_eq!(cfg.max_visible, 8);
    assert_eq!(cfg.width, 440);
    assert_notification_timeouts(cfg);
    assert_eq!(cfg.history_limit, 20);
}

fn assert_notification_timeouts(cfg: &NotificationsConfig) {
    assert_eq!(cfg.default_timeout_ms, 30_000);
    assert_eq!(cfg.low_timeout_ms, 1_000);
}

#[test]
fn launcher_page_enhanced_providers_safety_and_clear_command_history() {
    let (host, mut rt) = open_page(SettingsPage::Launcher);
    let _ = step_expect_frame(&mut rt, "launcher initial");

    let _ = rt.update_state(|state, _| {
        state.update_shell_config(|cfg| {
            cfg.launcher.enable_calculator = false;
            cfg.launcher.enable_command_runner = false;
            cfg.launcher.confirm_power_actions = false;
        });
        state.clear_command_history();
        true
    });

    assert_providers_disabled(&host.shell_config().launcher);
    assert_eq!(host.command_history_clears(), 1);
    let _ = step_expect_frame(&mut rt, "launcher after enhanced provider updates");
}

fn assert_providers_disabled(cfg: &kylver_services::LauncherConfig) {
    assert!(!cfg.enable_calculator);
    assert!(!cfg.enable_command_runner);
    assert!(!cfg.confirm_power_actions);
}
