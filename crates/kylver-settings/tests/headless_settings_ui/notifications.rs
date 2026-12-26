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
