// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{NotificationAnchor, NotificationRule, NotificationsConfig};
use kylver_settings::TestNotificationOutcome;

fn card_rect(rt: &Panel) -> [f32; 4] {
    rt.runtime()
        .presented("notifications-toast-preview-card")
        .expect("preview card")
        .0
}

fn card_instance(rt: &Panel, rect: [f32; 4]) -> rune::render::Instance {
    rt.instances()
        .iter()
        .copied()
        .find(|inst| {
            inst.params[1] == rune::render::KIND_RECT
                && inst.fill[3] > 0.0
                && (inst.rect[0] - rect[0]).abs() < 1.0
                && (inst.rect[1] - rect[1]).abs() < 1.0
                && (inst.rect[2] - rect[2]).abs() < 1.0
                && (inst.rect[3] - rect[3]).abs() < 1.0
        })
        .expect("preview card instance")
}

fn step_settled(rt: &mut Panel, label: &str) {
    let _ = step_expect_frame(rt, label);
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    let _ = step_expect_frame(rt, label);
}

#[test]
fn send_test_reports_normal_suppressions_unknown_and_unavailable() {
    let (host, mut state) = page_state(SettingsPage::Notifications);

    state.send_test_notification();
    assert_banner(
        &state,
        &["queued for toast display", "visibility is not confirmed"],
    );

    state.set_dnd(true);
    state.send_test_notification();
    assert_banner(&state, &["Do Not Disturb", "no toast shown"]);

    state.set_dnd(false);
    host.set_notifications_fullscreen_quiet(true);
    state.refresh_from_host();
    state.send_test_notification();
    assert_banner(&state, &["fullscreen quiet", "no toast shown"]);

    host.set_notifications_fullscreen_quiet(false);
    let mut app_muted = state.shell_config.notifications.clone();
    app_muted.muted_apps.push("Kylver".to_owned());
    state.set_notifications_config(app_muted);
    state.send_test_notification();
    assert_banner(&state, &["muted apps", "no toast shown"]);

    let rule_muted = NotificationsConfig {
        rules: vec![NotificationRule {
            desktop_entry: Some("kylver".to_owned()),
            mute: true,
            ..NotificationRule::default()
        }],
        ..NotificationsConfig::default()
    };
    state.set_notifications_config(rule_muted);
    state.send_test_notification();
    assert_banner(&state, &["muted by a notification rule", "no toast shown"]);

    let rule_ignored = NotificationsConfig {
        rules: vec![NotificationRule {
            desktop_entry: Some("kylver".to_owned()),
            ignore: true,
            ..NotificationRule::default()
        }],
        ..NotificationsConfig::default()
    };
    state.set_notifications_config(rule_ignored);
    state.send_test_notification();
    assert_banner(
        &state,
        &["ignored by a notification rule", "no toast shown"],
    );

    host.set_test_notification_override(Some(Ok(
        TestNotificationOutcome::SubmittedUnknownVisibility { id: Some(42) },
    )));
    state.send_test_notification();
    assert_banner(
        &state,
        &["request submitted (ID 42)", "visibility is unknown"],
    );

    host.set_test_notification_override(Some(Err(
        "Notification service unavailable: connection refused".to_owned(),
    )));
    state.send_test_notification();
    assert!(state.visible_status_banner().is_none());
    assert_eq!(
        state.save_error.as_deref(),
        Some("Notification service unavailable: connection refused")
    );
}

fn assert_banner(state: &SettingsState, expected_fragments: &[&str]) {
    let banner = state.visible_status_banner().expect("status banner");
    for fragment in expected_fragments {
        assert!(banner.contains(fragment), "{banner} missing {fragment}");
    }
}

#[test]
fn inline_preview_reflects_anchor_positions_and_card_width() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Notifications, (SETTINGS_WIDTH, 1200.0));
    let _ = step_expect_frame(&mut rt, "notifications initial");

    let mut rects = Vec::new();
    for anchor in NotificationAnchor::ALL {
        let _ = rt.update_state(|s, _| {
            let mut cfg = s.shell_config.notifications.clone();
            cfg.anchor = anchor;
            s.set_notifications_config(cfg);
            true
        });
        step_settled(&mut rt, "preview anchor");
        rects.push((anchor, card_rect(&rt)));
    }

    let get = |a: NotificationAnchor| rects.iter().find(|(k, _)| *k == a).expect("rect").1;
    let (tl, tc, tr) = (
        get(NotificationAnchor::TopLeft),
        get(NotificationAnchor::TopCenter),
        get(NotificationAnchor::TopRight),
    );
    let (bl, bc, br) = (
        get(NotificationAnchor::BottomLeft),
        get(NotificationAnchor::BottomCenter),
        get(NotificationAnchor::BottomRight),
    );

    assert!(tl[0] < tc[0] && tc[0] < tr[0], "top horizontal order");
    assert!(bl[0] < bc[0] && bc[0] < br[0], "bottom horizontal order");
    assert!(
        tl[1] < bl[1] && tc[1] < bc[1] && tr[1] < br[1],
        "vertical order"
    );

    let _ = rt.update_state(|s, _| {
        let mut cfg = s.shell_config.notifications.clone();
        cfg.width = 300;
        s.set_notifications_config(cfg);
        true
    });
    step_settled(&mut rt, "preview narrow width");
    let narrow = card_rect(&rt);

    let _ = rt.update_state(|s, _| {
        let mut cfg = s.shell_config.notifications.clone();
        cfg.width = 440;
        s.set_notifications_config(cfg);
        true
    });
    step_settled(&mut rt, "preview wide width");
    let wide = card_rect(&rt);

    assert!(
        wide[2] > narrow[2] + 60.0,
        "expected wide card ({}) > narrow card ({})",
        wide[2],
        narrow[2]
    );
}

#[test]
fn inline_preview_reflects_theme_and_stays_visible_under_suppressions() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Notifications, (SETTINGS_WIDTH, 1200.0));
    let _ = rt.update_state(|s, _| {
        s.set_dnd(true);
        let mut cfg = s.shell_config.notifications.clone();
        cfg.muted_apps.push("Kylver".to_owned());
        cfg.rules.push(NotificationRule {
            desktop_entry: Some("kylver".to_owned()),
            ignore: true,
            ..NotificationRule::default()
        });
        s.set_notifications_config(cfg);
        true
    });
    host.set_notifications_fullscreen_quiet(true);
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        true
    });
    step_settled(&mut rt, "suppressed preview dark");

    assert_eq!(host.test_notifications_sent(), 0);
    assert!(rt.inspect_state(|s| s.diagnostics.notifications_status.dnd));
    assert!(rt.inspect_state(|s| s.diagnostics.notifications_status.fullscreen_quiet_active));

    let dark_rect = card_rect(&rt);
    let dark_inst = card_instance(&rt, dark_rect);
    assert!(dark_inst.radii.iter().all(|&r| r > 0.0));

    let _ = rt.update_state(|s, tx| {
        s.set_theme_preset("kylver-light", tx);
        s.patch_theme(ThemeOverride {
            roundness: Some(0.0),
            ..ThemeOverride::default()
        });
        true
    });
    step_settled(&mut rt, "suppressed preview light");

    let light_rect = card_rect(&rt);
    let light_inst = card_instance(&rt, light_rect);
    assert_ne!(
        dark_inst.fill, light_inst.fill,
        "inline preview card fill must reflect active theme changes"
    );
    assert_eq!(light_inst.radii, [0.0; 4]);
    assert_eq!(host.test_notifications_sent(), 0);
    assert!(rt.inspect_state(|s| s.diagnostics.notifications_status.dnd));
}

#[derive(Clone, Copy)]
struct Target(&'static str);

struct Probe<'a>(&'a Panel);

impl Probe<'_> {
    fn find_el(&self, target: Target) -> rune::ElementInfo {
        self.0
            .runtime()
            .elements()
            .into_iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(target.0))
            .unwrap_or_else(|| panic!("missing element `{}`", target.0))
    }

    fn has_key(&self, target: Target) -> bool {
        self.0
            .runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some(target.0))
    }

    fn rect(&self, target: Target) -> [f32; 4] {
        self.find_el(target).rect
    }

    fn text(&self, target: Target) -> String {
        self.find_el(target).text.unwrap_or_default()
    }

    fn has_text(&self, needle: &str) -> bool {
        self.0
            .runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
    }
}

fn click_key(rt: &mut Panel, target: Target) {
    let (x, y) = rt
        .runtime()
        .find(target.0)
        .unwrap_or_else(|| panic!("missing clickable element `{}`", target.0));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
    step_settled(rt, "after click");
}

#[test]
fn header_status_pill_reflects_active_and_standby_states() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Notifications, (1440.0, 900.0));
    step_settled(&mut rt, "notifications active header");
    let p = Probe(&rt);
    assert!(p.has_key(Target("notifications-header-status")));
    assert!(p.has_text("Desktop notification daemon active"));

    let mut standby = host.notifications_status();
    standby.dbus_owned = false;
    standby.owner_name = None;
    host.set_notifications_status(standby);
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        true
    });
    step_settled(&mut rt, "notifications standby header");
    assert!(Probe(&rt).has_text("Desktop notification daemon standby"));

    let mut held = host.notifications_status();
    held.owner_name = Some("mako".to_owned());
    host.set_notifications_status(held);
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        true
    });
    step_settled(&mut rt, "notifications held standby header");
    assert!(Probe(&rt).has_text("Standby (held by mako)"));
}

#[test]
fn delivery_feedback_row_distinguishes_dnd_and_queued_without_duplicate_banner() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Notifications, (1440.0, 900.0));
    step_settled(&mut rt, "delivery initial");

    click_key(&mut rt, Target("notifications-send-test-btn"));
    let p = Probe(&rt);
    assert!(!p.has_key(Target("settings-status-banner")));
    assert_eq!(
        p.text(Target("notifications-test-feedback-title")),
        "Test notification queued"
    );
    let queued_detail = p.text(Target("notifications-test-feedback-detail"));
    assert!(
        queued_detail.contains("Normal urgency") && queued_detail.contains("ID 1"),
        "unexpected queued detail: {queued_detail}"
    );

    click_key(&mut rt, Target("settings-switch-notifications-dnd"));
    click_key(&mut rt, Target("notifications-send-test-btn"));
    let p = Probe(&rt);
    assert!(!p.has_key(Target("settings-status-banner")));
    assert_eq!(
        p.text(Target("notifications-test-feedback-title")),
        "Test silenced by Do Not Disturb"
    );
    assert_eq!(
        p.text(Target("notifications-test-feedback-detail")),
        "Normal urgency \u{00B7} ID 2 saved to history. No toast was shown."
    );
    assert!(p.has_key(Target("notifications-toast-preview-card")));
}

#[test]
fn history_limit_preserved_across_persistence_toggle_and_timeouts_update() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Notifications, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        let mut cfg = s.shell_config.notifications.clone();
        cfg.persist_history = true;
        cfg.history_limit = 160;
        cfg.default_timeout_ms = 8_000;
        cfg.low_timeout_ms = 5_000;
        s.set_notifications_config(cfg);
        true
    });
    step_settled(&mut rt, "history and timeouts initial");

    click_key(&mut rt, Target("notifications-normal-timeout-inc"));
    click_key(&mut rt, Target("notifications-low-timeout-dec"));
    click_key(&mut rt, Target("notifications-history-limit-inc"));
    assert_eq!(
        rt.inspect_state(|s| {
            let c = &s.shell_config.notifications;
            (c.default_timeout_ms, c.low_timeout_ms, c.history_limit)
        }),
        (9_000, 4_000, 180)
    );

    click_key(
        &mut rt,
        Target("settings-switch-notifications-persist-history"),
    );
    assert!(!Probe(&rt).has_key(Target("settings-row-notifications-history-limit")));
    assert_eq!(
        rt.inspect_state(|s| s.shell_config.notifications.history_limit),
        180
    );

    click_key(
        &mut rt,
        Target("settings-switch-notifications-persist-history"),
    );
    assert!(Probe(&rt).has_key(Target("settings-row-notifications-history-limit")));
    assert_eq!(
        rt.inspect_state(|s| s.shell_config.notifications.history_limit),
        180
    );
}

#[test]
fn muted_apps_unmute_preserves_dnd_and_empty_state_navigates_to_notification_center() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Notifications, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.set_dnd(true);
        let mut cfg = s.shell_config.notifications.clone();
        cfg.muted_apps = vec!["Element".to_owned()];
        s.set_notifications_config(cfg);
        true
    });
    step_settled(&mut rt, "muted apps with Element");

    let p = Probe(&rt);
    assert!(p.has_text("Element"));
    assert!(p.has_text("App notifications are muted."));
    click_key(&mut rt, Target("notifications-unmute-element"));

    assert!(rt.inspect_state(|s| s.diagnostics.notifications_status.dnd));
    assert!(rt.inspect_state(|s| s.shell_config.notifications.muted_apps.is_empty()));
    let p = Probe(&rt);
    assert!(p.has_key(Target("notifications-muted-empty")));
    assert!(p.has_text("No muted apps"));
    assert!(p.has_text("Mute an app from its notification or in Notification Center."));

    click_key(&mut rt, Target("notifications-open-center"));
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    assert_eq!(
        rt.inspect_state(|s| s.selected_extension_id.clone()),
        Some("kylver.notifications".to_owned())
    );
}

#[test]
fn position_and_preview_side_by_side_at_1440_and_stacked_below_880_and_square_mode() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Notifications, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.set_dnd(true);
        let mut cfg = s.shell_config.notifications.clone();
        cfg.persist_history = true;
        cfg.muted_apps = vec!["Element".to_owned()];
        s.set_notifications_config(cfg);
        true
    });
    step_settled(&mut rt, "1440x900 side-by-side");

    let p = Probe(&rt);
    let timing = p.rect(Target("notifications-position-timing-col"));
    let preview = p.rect(Target("notifications-toast-preview-col"));
    assert!(
        preview[0] >= timing[0] + timing[2] - 0.5,
        "expected preview ({preview:?}) right of timing ({timing:?}) at 1440x900"
    );
    assert!(
        (timing[1] - preview[1]).abs() < 2.0,
        "expected aligned top edges: timing={timing:?}, preview={preview:?}"
    );
    let muted_row = p.rect(Target("notifications-muted-row-element"));
    assert!(
        muted_row[1] + muted_row[3] <= 900.0,
        "primary sections should fit within 1440x900 viewport, muted row ended at {}",
        muted_row[1] + muted_row[3]
    );

    let _ = rt.update_state(|s, _| {
        s.patch_theme(ThemeOverride {
            roundness: Some(0.0),
            ..ThemeOverride::default()
        });
        true
    });
    step_settled(&mut rt, "square mode roundness 0");
    let send_rect = Probe(&rt).rect(Target("notifications-send-test-btn"));
    assert_eq!(card_instance(&rt, send_rect).radii, [0.0; 4]);
    let preview_rect = card_rect(&rt);
    assert_eq!(card_instance(&rt, preview_rect).radii, [0.0; 4]);

    rt.runtime_mut().set_viewport((760.0, 900.0), 1.0);
    rt.mark_dirty();
    step_settled(&mut rt, "compact stacked below 880");
    let p = Probe(&rt);
    let timing_compact = p.rect(Target("notifications-position-timing-col"));
    let preview_compact = p.rect(Target("notifications-toast-preview-col"));
    assert!(
        preview_compact[1] >= timing_compact[1] + timing_compact[3] - 0.5,
        "expected preview ({preview_compact:?}) stacked below timing ({timing_compact:?}) below 880px"
    );
    assert!(
        preview_compact[0] + preview_compact[2] <= 760.0,
        "preview overflows compact viewport: {preview_compact:?}"
    );
}
