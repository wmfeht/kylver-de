// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::{NotificationAnchor, NotificationRule, NotificationsConfig};
use kylver_settings::{SettingsObservation, TestNotificationOutcome};

fn card_rect(rt: &Panel) -> [f32; 4] {
    rt.runtime()
        .presented("notifications-toast-preview-card")
        .expect("preview card")
        .0
}

fn stage_rect(rt: &Panel) -> [f32; 4] {
    rt.runtime()
        .presented("notifications-toast-preview-stage")
        .expect("preview stage")
        .0
}

fn assert_card_within_stage(rt: &Panel, label: &str) {
    let stage = stage_rect(rt);
    let card = card_rect(rt);
    assert!(
        card[0] >= stage[0] - 0.5
            && card[1] >= stage[1] - 0.5
            && card[0] + card[2] <= stage[0] + stage[2] + 0.5
            && card[1] + card[3] <= stage[1] + stage[3] + 0.5,
        "{label}: preview card {card:?} exceeds stage {stage:?}"
    );
}

fn rect_contains(outer: [f64; 4], inner: [f32; 4]) -> bool {
    let [x, y, w, h] = inner.map(f64::from);
    x >= outer[0] - 0.5
        && y >= outer[1] - 0.5
        && x + w <= outer[0] + outer[2] + 0.5
        && y + h <= outer[1] + outer[3] + 0.5
}

fn measure_preview_widths(rt: &mut Panel, label: &str) -> ([f32; 4], [f32; 4]) {
    let measure = |rt: &mut Panel, width: u32, tag: &str| {
        let _ = rt.update_state(|s, _| {
            let mut cfg = s.shell_config.notifications.clone();
            cfg.width = width;
            s.set_notifications_config(cfg);
            true
        });
        step_settled(rt, tag);
        assert_card_within_stage(rt, tag);
        card_rect(rt)
    };
    let narrow = measure(rt, 300, &format!("{label} narrow"));
    let wide = measure(rt, 440, &format!("{label} wide"));
    (narrow, wide)
}

fn assert_send_test_outside_status(rt: &mut Panel) {
    let title_rect = Probe(rt).rect(Target("notifications-test-feedback-title"));
    let send_rect = Probe(rt).rect(Target("notifications-send-test-btn"));

    let mut obs = SettingsObservation::new();
    obs.request(rt, 21);
    let commit = obs
        .step_frame(rt, 0.016)
        .expect("step observed frame")
        .expect("committed frame");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    let tree = obs
        .panel_tree(rt, 21, commit.frame_seq)
        .expect("panel tree");
    tree.validate_tree().expect("valid panel tree");

    let mut stack: Vec<(u8, String)> = Vec::new();
    let mut saw_send_btn = false;
    let mut saw_status_for_title = false;
    for node in &tree.nodes {
        while stack.last().is_some_and(|(d, _)| *d >= node.depth) {
            stack.pop();
        }
        let in_status = stack.iter().any(|(_, role)| role == "status");
        if node.role == "button" && node.name.as_deref() == Some("Send Test Notification") {
            saw_send_btn = true;
            assert!(
                !in_status,
                "Send Test Notification button must not be nested inside role=\"status\""
            );
        }
        if node.role == "status" && rect_contains(node.bounds_logical, title_rect) {
            saw_status_for_title = true;
            assert!(
                !rect_contains(node.bounds_logical, send_rect),
                "role=\"status\" bounds {:?} must not wrap send button {send_rect:?}",
                node.bounds_logical
            );
        }
        stack.push((node.depth, node.role.clone()));
    }
    assert!(
        saw_send_btn,
        "missing Send Test Notification button in tree"
    );
    assert!(
        saw_status_for_title,
        "missing role=\"status\" node containing feedback title {title_rect:?}"
    );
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

    let (narrow_960, wide_960) = measure_preview_widths(&mut rt, "960");
    assert!(
        wide_960[2] > narrow_960[2],
        "expected wide card ({}) > narrow card ({}) at 960px",
        wide_960[2],
        narrow_960[2]
    );

    rt.runtime_mut().set_viewport((1440.0, 900.0), 1.0);
    rt.mark_dirty();
    let (narrow_1440, wide_1440) = measure_preview_widths(&mut rt, "1440");
    assert!(
        wide_1440[2] > narrow_1440[2] + 60.0,
        "expected wide card ({}) > narrow card ({}) + 60 at 1440px",
        wide_1440[2],
        narrow_1440[2]
    );
}

#[test]
fn inline_preview_reflects_theme_and_stays_visible_under_suppressions() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Notifications, (SETTINGS_WIDTH, 1200.0));
    let _ = rt.update_state(|s, tx| {
        s.set_theme_preset("tokyo-night", tx);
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
    assert_eq!(
        p.find_el(Target("notifications-test-feedback")).role,
        "status"
    );
    assert_ne!(
        p.find_el(Target("notifications-test-feedback-row")).role,
        "status"
    );
    assert!(p.has_key(Target("notifications-toast-preview-card")));

    assert_send_test_outside_status(&mut rt);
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
    let _ = rt.update_state(|s, tx| {
        s.set_theme_preset("tokyo-night", tx);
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
    let _ = rt.update_state(|s, tx| {
        s.set_theme_preset("tokyo-night", tx);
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

#[test]
fn notifications_osd_section_controls_persist_search_and_reset() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Notifications, (1440.0, 2600.0));
    step_settled(&mut rt, "notifications osd initial");

    let p = Probe(&rt);
    assert!(p.has_text("ON-SCREEN DISPLAY (HUD)"));
    assert!(p.has_key(Target("notifications-osd-timeout-inc")));
    assert!(p.has_key(Target("notifications-osd-bottom-margin-inc")));
    for key in [
        "settings-switch-notifications-osd-show-volume",
        "settings-switch-notifications-osd-show-mic",
        "settings-switch-notifications-osd-show-brightness",
        "settings-switch-notifications-osd-show-kbd-brightness",
        "settings-switch-notifications-osd-show-kbd-layout",
        "settings-switch-notifications-osd-show-lock-keys",
        "settings-switch-notifications-osd-show-power-profile",
        "settings-switch-notifications-osd-show-night-light",
    ] {
        assert!(p.has_key(Target(key)), "missing OSD switch `{key}`");
    }

    click_key(&mut rt, Target("notifications-osd-timeout-inc"));
    click_key(&mut rt, Target("notifications-osd-bottom-margin-inc"));
    click_key(
        &mut rt,
        Target("settings-switch-notifications-osd-show-mic"),
    );
    click_key(
        &mut rt,
        Target("settings-switch-notifications-osd-show-night-light"),
    );

    let saved = host.shell_config().osd;
    assert_eq!(saved.timeout_ms, 1600);
    assert_eq!(saved.bottom_margin, 68);
    assert!(!saved.show_mic);
    assert!(!saved.show_night_light);
    assert!(saved.show_volume);

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("night light");
        true
    });
    let hits = rt.inspect_state(|s| {
        let q = kylver_settings::search::SearchQuery::parse("night light");
        pages::notifications::search_hits(s, &q)
    });
    assert!(
        hits.iter()
            .any(|h| h.id == "notifications-osd-show-night-light"),
        "expected night light hit in notifications search: {hits:?}"
    );
    assert!(rt.inspect_state(|s| s.page_matches_search(SettingsPage::Notifications)));

    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        s.reset_defaults(Some("notifications"));
        true
    });
    assert_eq!(
        host.shell_config().osd,
        kylver_services::OsdConfig::default()
    );
}
