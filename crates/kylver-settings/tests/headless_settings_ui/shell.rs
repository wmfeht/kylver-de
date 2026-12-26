// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{NotificationAnchor, NotificationsConfig};

#[test]
fn launcher_layout_pinned_unpinning_and_inset_toggles() {
    let (host, mut state) = page_state(SettingsPage::Launcher);

    state.update_shell_config(|cfg| {
        cfg.launcher.show_open_windows = false;
        cfg.launcher.max_recent = 20;
        cfg.launcher.top_inset_auto = false;
        cfg.launcher.top_inset_px = 48.0;
    });

    let launcher = &state.shell_config.launcher;
    assert_launcher_window_list(launcher);
    assert_manual_inset(launcher);
    unpin_terminal(&mut state);
    state.reload_launcher();
    assert_eq!(host.launcher_reloads(), 1);
}

#[test]
fn launcher_pinned_move_and_drag_reorder_update_badges_focus_and_status() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Launcher, (SETTINGS_WIDTH, 2000.0));
    let _ = step_expect_frame(&mut rt, "launcher initial");
    let items: Vec<kylver_settings::PinnedItemSummary> = (1..=10)
        .map(|n| kylver_settings::PinnedItemSummary {
            id: format!("apps.app-{n}"),
            label: format!("App {n}"),
            original_label: None,
            icon_override: None,
            color_override: None,
            folder_id: None,
            folder_name: None,
            available: true,
        })
        .collect();
    host.set_pinned_items(items);
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        true
    });
    let _ = step_expect_frame(&mut rt, "launcher ten pins");

    assert_slot_9_to_10_and_back(&mut rt);
    assert_drag_reorder(&mut rt);
}

fn click_key(rt: &mut Panel, key: &str, label: &str) {
    rt.runtime_mut().settle_all();
    let _ = step_expect_frame(rt, label);
    let (x, y) = rt.runtime().find(key).unwrap_or_else(|| panic!("{key}"));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, rune::PointerButton::Primary, true);
    rt.pointer_button(x, y, rune::PointerButton::Primary, false);
    let _ = step_expect_frame(rt, label);
}

fn assert_row_ctrl9(rt: &Panel, key: &str, expected: bool) {
    let rect = rt.runtime().presented(key).expect("pin row").0;
    let has_ctrl9 = rt.runtime().elements().into_iter().any(|el| {
        let [x, y, w, h] = el.rect;
        let (cx, cy) = (x + w * 0.5, y + h * 0.5);
        cx >= rect[0]
            && cx <= rect[0] + rect[2]
            && cy >= rect[1]
            && cy <= rect[1] + rect[3]
            && el.text.as_deref() == Some("Ctrl+9")
    });
    assert_eq!(has_ctrl9, expected, "{key} Ctrl+9 badge");
}

fn assert_slot_9_to_10_and_back(rt: &mut Panel) {
    let down_9 = kylver_settings::pages::launcher::pin_move_down_key("apps.app-9");
    let up_9 = kylver_settings::pages::launcher::pin_move_up_key("apps.app-9");
    click_key(rt, &down_9, "move 9 to 10");

    assert_eq!(
        rt.inspect_state(|s| s.pinned_items[9].id.clone()),
        "apps.app-9"
    );
    assert_eq!(
        rt.inspect_state(|s| s.pinned_items[8].id.clone()),
        "apps.app-10"
    );
    assert_eq!(
        rt.inspect_state(|s| s.status_banner.clone()),
        Some("Moved App 9 to slot 10 of 10 (Ctrl+0)".to_owned())
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("settings-status-banner") && e.role == "status")
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.focused && e.key.as_deref() == Some(up_9.as_str()))
    );
    assert_row_ctrl9(rt, "launcher-pin-apps.app-9", false);
    assert_row_ctrl9(rt, "launcher-pin-apps.app-10", true);

    click_key(rt, &up_9, "move 10 to 9");
    assert_eq!(
        rt.inspect_state(|s| s.pinned_items[8].id.clone()),
        "apps.app-9"
    );
    assert_eq!(
        rt.inspect_state(|s| s.status_banner.clone()),
        Some("Moved App 9 to slot 9 of 10 (Ctrl+9)".to_owned())
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|e| e.focused && e.key.as_deref() == Some(up_9.as_str()))
    );
}

fn assert_drag_reorder(rt: &mut Panel) {
    let (sx, sy) = rt
        .runtime()
        .find("launcher-pin-drag-apps.app-1")
        .expect("app-1 drag handle");
    let target_rect = rt
        .runtime()
        .presented("launcher-pin-apps.app-3")
        .expect("app-3 row")
        .0;
    let ty = target_rect[1] + target_rect[3] * 0.8;
    rt.pointer_move(sx, sy);
    rt.pointer_button(sx, sy, rune::PointerButton::Primary, true);
    rt.pointer_move(sx, sy + 10.0);
    let _ = step_expect_frame(rt, "drag start");
    rt.pointer_move(sx, ty);
    let _ = step_expect_frame(rt, "drag hover");
    rt.pointer_button(sx, ty, rune::PointerButton::Primary, false);
    let _ = step_expect_frame(rt, "drag drop");

    assert_eq!(
        rt.inspect_state(|s| s.pinned_items[2].id.clone()),
        "apps.app-1"
    );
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
    assert!(
        state
            .visible_status_banner()
            .is_some_and(|msg| msg.contains("Do Not Disturb") && msg.contains("no toast shown"))
    );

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

#[test]
fn launcher_reload_distinguishes_requested_empty_completed_and_failed() {
    use kylver_settings::host::LauncherReloadStatus;

    let (host, mut state) = page_state(SettingsPage::Launcher);

    state.reload_launcher();
    assert_eq!(state.status_banner.as_deref(), Some("Reload requested"));
    assert!(state.save_error.is_none());

    host.set_launcher_reload_result(Ok(LauncherReloadStatus::Completed {
        apps: 0,
        windows: 0,
        recent: 0,
        recent_empty: true,
        recent_disabled: false,
    }));
    state.reload_launcher();
    assert_eq!(
        state.status_banner.as_deref(),
        Some("Reloaded launcher providers (empty)")
    );
    assert!(state.save_error.is_none());

    host.set_launcher_reload_result(Ok(LauncherReloadStatus::Completed {
        apps: 5,
        windows: 1,
        recent: 0,
        recent_empty: false,
        recent_disabled: true,
    }));
    state.reload_launcher();
    assert_eq!(
        state.status_banner.as_deref(),
        Some("Reloaded launcher providers (5 apps, 1 windows, recent files disabled)")
    );
    assert!(state.save_error.is_none());

    host.set_launcher_reload_result(Ok(LauncherReloadStatus::Completed {
        apps: 12,
        windows: 2,
        recent: 4,
        recent_empty: false,
        recent_disabled: false,
    }));
    state.reload_launcher();
    assert_eq!(
        state.status_banner.as_deref(),
        Some("Reloaded launcher providers (12 apps, 2 windows, 4 recent)")
    );
    assert!(state.save_error.is_none());

    host.set_launcher_reload_result(Err(
        "Launcher rescan failed: could not read recently-used.xbel".to_owned(),
    ));
    state.reload_launcher();
    assert!(state.status_banner.is_none());
    assert_eq!(
        state.save_error.as_deref(),
        Some("Launcher rescan failed: could not read recently-used.xbel")
    );
    assert_eq!(host.launcher_reloads(), 5);
}
