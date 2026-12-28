// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_services::notifications::{IncomingNotification, NotificationAnchor};
use kylver_shell_core::BarEdge;
use rune::rune_a11y::{Role, Toggled};

use crate::{BarMode, HarnessConfig, HeadlessHarness};

fn shell(config: HarnessConfig) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        ..config
    })
    .expect("offline notifications")
}

fn panel() -> HeadlessHarness {
    shell(HarnessConfig {
        viewport_size: (640.0, 360.0),
        open_panel: Some("kylver.notifications".into()),
        ..HarnessConfig::default()
    })
}

fn element(shell: &HeadlessHarness, key: &str) -> rune::ElementInfo {
    shell
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing {key}"))
}

fn control(shell: &HeadlessHarness, key: &str) -> rune::ElementInfo {
    element(shell, &format!("luau:kylver.notifications:notif_{key}"))
}

fn assert_footer(shell: &HeadlessHarness) {
    let [x, y, w, h] = element(shell, "luau-panel-card:kylver.notifications").rect;
    let footer = control(shell, "settings_btn");
    let [fx, fy, fw, fh] = footer.rect;
    assert_eq!(footer.visible, footer.rect);
    assert_eq!(fx - x, x + w - fx - fw);
    assert!(fy + fh < y + h && y + h <= 360.0);
}

#[test]
fn large_type_standby_and_muted_apps_leave_history_scrollable() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (640.0, 360.0),
        ..HarnessConfig::default()
    });
    shell
        .hub()
        .apply_theme_toml("[typography]\nbase_size = 24.0\n")
        .expect("large type");
    assert!(shell.hub().notifications().set_app_muted("Mail", true));
    shell.settle();
    if !shell.click_extension("kylver.notifications") {
        assert!(shell.click_key("bar-overflow-btn"));
        shell.settle();
        let [sx, sy, sw, sh] = element(&shell, "luau-panel-scroll:kylver.bar-overflow").rect;
        for _ in 0..20 {
            let item = element(&shell, "bar-overflow-item:kylver.notifications").rect;
            let mid_y = item[1] + item[3] * 0.5;
            if mid_y >= sy && mid_y <= sy + sh {
                break;
            }
            let dy = if mid_y > sy + sh { -80.0 } else { 80.0 };
            shell.scroll_point(sx + sw / 2.0, sy + sh / 2.0, 0.0, dy);
            shell.settle();
        }
        assert!(shell.click_key("bar-overflow-item:kylver.notifications"));
        shell.settle();
    }
    let [x, y, w, h] = control(&shell, "panel_scroll").rect;
    assert_eq!(element(&shell, "harness-bar-layer").rect[3], 60.0);
    assert!(h >= 60.0, "history height: {h}");
    assert_footer(&shell);
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_unmute_app:mail")
            .is_none()
    );
    let banner = control(&shell, "standby_banner");
    assert!(banner.rect[1] >= y);
    shell.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, -5000.0);
    let action = control(&shell, "action:1:reply");
    assert_eq!(action.rect, action.visible);
    assert_footer(&shell);
}

#[test]
fn short_history_scrolls_to_actions_with_fixed_settings_and_hides_muted_group() {
    let mut shell = panel();
    assert_footer(&shell);
    let [x, y, w, h] = control(&shell, "panel_scroll").rect;
    assert!(h > 0.0 && y + h <= control(&shell, "settings_btn").rect[1]);
    let group = control(&shell, "group_dismiss:kylver capture");
    let remove = control(&shell, "remove:5");
    assert_eq!(
        group.rect[0] + group.rect[2],
        remove.rect[0] + remove.rect[2]
    );
    let [left, _, width, _] = control(&shell, "card_meta:5").rect;
    assert_eq!(left - x, x + w - left - width);
    shell.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, -1000.0);
    let action = control(&shell, "action:1:reply");
    assert_eq!(action.visible, action.rect);
    assert_footer(&shell);
    shell.scroll_point(x + w / 2.0, y + h / 2.0, 0.0, 1000.0);
    let initial_unread = shell.hub().notifications().snapshot().unread_count;
    assert!(shell.click_key("luau:kylver.notifications:notif_group_mute:kylver capture"));
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_group:kylver capture")
            .is_none()
    );
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_unmute_app:kylver capture")
            .is_none()
    );
    assert_eq!(
        shell.hub().notifications().snapshot().unread_count,
        initial_unread - 2
    );
    let focused = shell.runtime.presented_focus_key();
    assert!(
        focused.is_some_and(|k| k.starts_with("luau:kylver.notifications:notif_group_header:")),
        "expected focus on next visible group header, got {focused:?}"
    );
    assert!(
        shell
            .hub()
            .notifications()
            .set_app_muted("Kylver Capture", false)
    );
    shell.settle();
    assert_eq!(
        shell.hub().notifications().snapshot().unread_count,
        initial_unread
    );
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_group:kylver capture")
            .is_some()
    );
}

#[test]
fn compact_320px_panel_keeps_header_clear_and_dnd_unclipped_and_dnd_preserves_mutes() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (320.0, 540.0),
        open_panel: Some("kylver.notifications".into()),
        ..HarnessConfig::default()
    });
    let title = control(&shell, "hero_title");
    let dnd = control(&shell, "dnd_toggle");
    let clear = control(&shell, "clear_btn");
    let scroll = control(&shell, "panel_scroll");
    let standby = control(&shell, "standby_banner");
    let settings = control(&shell, "settings_btn");

    assert_eq!(title.visible, title.rect);
    assert!(title.rect[2] >= 100.0, "title too narrow: {:?}", title.rect);
    assert_eq!(dnd.visible, dnd.rect);
    assert_eq!(clear.visible, clear.rect);
    assert!(clear.rect[1] >= title.rect[1] + title.rect[3]);
    assert!(clear.rect[1] + clear.rect[3] <= scroll.rect[1]);
    assert!(standby.rect[1] >= scroll.rect[1] + scroll.rect[3]);
    assert!(settings.rect[1] >= standby.rect[1] + standby.rect[3]);
    assert_eq!(settings.visible, settings.rect);

    assert!(shell.click_key("luau:kylver.notifications:notif_group_mute:kylver capture"));
    assert!(shell.click_key("luau:kylver.notifications:notif_dnd_toggle"));
    assert!(shell.click_key("luau:kylver.notifications:notif_dnd_toggle"));
    assert!(!shell.hub().notifications().is_dnd());
    assert!(
        shell
            .hub()
            .notifications()
            .snapshot()
            .muted_apps
            .iter()
            .any(|app| app.eq_ignore_ascii_case("Kylver Capture"))
    );
}

fn assert_choices(shell: &HeadlessHarness, selected: &str, dnd: Toggled) {
    let tree = shell.runtime.accessibility_tree();
    let state = |role, name| {
        tree.nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(name))
            .and_then(|(_, node)| node.toggled())
            .unwrap_or_else(|| panic!("missing state for {name}"))
    };
    for name in ["All", "Unread", "Grouped"] {
        assert_eq!(
            state(Role::RadioButton, name) == Toggled::True,
            name == selected
        );
    }
    assert_eq!(state(Role::Switch, "Do Not Disturb"), dnd);
}

#[test]
fn history_names_sender_actions_and_tracks_filter_and_dnd_changes() {
    let mut shell = panel();
    assert_choices(&shell, "Grouped", Toggled::False);
    let bar = element(&shell, "luau-bar:kylver.notifications:notif_bar_btn");
    assert_eq!(
        bar.accessible_name.as_deref(),
        Some("Notifications · 5 unread")
    );
    for (key, name) in [
        (
            "group_header:kylver capture",
            "Collapse 2 notifications from Kylver Capture",
        ),
        (
            "group_dismiss:kylver capture",
            "Dismiss Kylver Capture notifications",
        ),
        ("group_mute:kylver capture", "Mute Kylver Capture"),
        (
            "remove:5",
            "Remove notification from Kylver Capture: Recording Saved",
        ),
        ("action:1:reply", "Mark Read"),
    ] {
        assert_eq!(control(&shell, key).accessible_name.as_deref(), Some(name));
    }
    assert!(shell.click_key("luau:kylver.notifications:notif_view_filter-unread"));
    assert!(shell.click_key("luau:kylver.notifications:notif_dnd_toggle"));
    assert_choices(&shell, "Unread", Toggled::True);
    assert!(shell.hub().notifications().is_dnd());
}

#[test]
fn scaled_bar_and_group_caption_leave_room_for_whole_toasts_only() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (768.0, 432.0),
        bar_height_scale: Some(2.0),
        show_toasts: true,
        ..HarnessConfig::default()
    });
    let [_, top, _, height] = element(&shell, "notifications-toast-stack").rect;
    assert!(top > 60.0 && top + height < 432.0);
    let caption = element(&shell, "toast-caption-5");
    assert_eq!(caption.visible, caption.rect);
    assert!(shell.element_rect("toast-card-1").is_none());
    assert!(shell.element_rect("toast-act-1-reply").is_none());
    let service = shell.hub().notifications().clone();
    assert!(service.dismiss(5) && service.dismiss(4) && service.dismiss(3));
    shell.settle();
    let action = element(&shell, "toast-act-1-reply");
    assert_eq!(action.visible, action.rect);
    assert!(action.rect[1] + action.rect[3] < 432.0);
    assert!(shell.click_key("toast-act-1-reply"));
    assert!(!service.snapshot().active_toasts.iter().any(|t| t.id() == 1));
}

#[test]
fn floating_side_and_bottom_bars_bound_the_measured_stack() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (640.0, 360.0),
        edge: Some(BarEdge::Right),
        floating: Some(true),
        show_toasts: true,
        ..HarnessConfig::default()
    });
    let mut config = shell.hub().snapshot().config;
    config.bar.floating_margin_x = 24.0;
    config.bar.floating_margin_y = 12.0;
    shell.hub().set_config(config.clone());
    shell.settle();
    let [x, _, w, _] = element(&shell, "notifications-toast-stack").rect;
    assert!(x + w < 640.0 - 32.0 - 24.0);
    let service = shell.hub().notifications();
    let mut notifications = service.snapshot().config;
    notifications.anchor = NotificationAnchor::BottomLeft;
    service.update_config(notifications);
    config.bar.position = BarEdge::Bottom;
    shell.hub().set_config(config);
    shell.settle();
    let [x, y, _, h] = element(&shell, "notifications-toast-stack").rect;
    assert_eq!(x, 14.0);
    assert_eq!(y + h, 360.0 - 30.0 - 12.0 - 14.0);
}

#[test]
fn narrow_toast_contains_long_markup_actions_and_caption() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (256.0, 320.0),
        edge: Some(BarEdge::Left),
        show_toasts: true,
        ..HarnessConfig::default()
    });
    let service = shell.hub().notifications();
    service.dismiss_all();
    let incoming = IncomingNotification {
        app_name: "Long application name ".repeat(5),
        summary: "A long summary ".repeat(12),
        body: "<b>Rich text</b> and <i>more text</i> ".repeat(15),
        actions: ["one", "two", "three"]
            .into_iter()
            .flat_map(|key| [key.to_owned(), "Open this in another window".to_owned()])
            .collect(),
        value: Some(80),
        ..IncomingNotification::default()
    };
    service.ingest(IncomingNotification {
        summary: "Previous message".into(),
        app_name: incoming.app_name.clone(),
        ..IncomingNotification::default()
    });
    let id = service.ingest(incoming).id;
    shell.settle();
    let [x, y, w, h] = element(&shell, &format!("toast-card-{id}")).rect;
    assert!(x > 32.0 && x + w < 256.0);
    for key in ["one", "two", "three"] {
        let action = element(&shell, &format!("toast-act-{id}-{key}"));
        let [ax, ay, aw, ah] = action.rect;
        assert!(
            ax >= x && ax + aw <= x + w && ay + ah < y + h,
            "{key}: {:?}",
            action.rect
        );
        assert_eq!(
            action.accessible_name.as_deref(),
            Some("Open this in another window")
        );
    }
    let caption = element(&shell, &format!("toast-caption-{id}"));
    assert!(
        caption.rect[0] >= x
            && caption.rect[0] + caption.rect[2] <= x + w
            && caption.rect[1] >= y
            && caption.rect[1] + caption.rect[3] <= y + h,
        "caption must sit inline inside the toast card header: caption={:?}, card={:?}",
        caption.rect,
        [x, y, w, h]
    );
    assert_eq!(caption.visible, caption.rect);
}

#[test]
fn oversized_group_does_not_block_or_pause_a_smaller_group() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (216.0, 360.0),
        edge: Some(BarEdge::Left),
        show_toasts: true,
        ..HarnessConfig::default()
    });
    let service = shell.hub().notifications().clone();
    service.dismiss_all();
    let mut config = service.snapshot().config;
    config.max_visible = 1;
    service.update_config(config);
    let deliver = |app: &str, summary: &str, actions: Vec<String>| {
        service
            .ingest(IncomingNotification {
                app_name: app.into(),
                summary: summary.into(),
                actions,
                expire_timeout: 5000,
                ..IncomingNotification::default()
            })
            .id
    };
    deliver("Calendar", "Later", vec![]);
    let visible = deliver("Mail", "New message", vec![]);
    deliver("Chat", "Older", vec![]);
    let actions = ["a", "One", "b", "Two", "c", "Three"].map(String::from);
    let skipped = deliver("Chat", "Newest", actions.into());
    shell.settle();
    assert!(
        shell
            .element_rect(&format!("toast-card-{skipped}"))
            .is_none()
    );
    let card = element(&shell, &format!("toast-card-{visible}"));
    assert_eq!(card.visible, card.rect);
    let later = Instant::now() + Duration::from_secs(30);
    assert_eq!(service.expire_due_at(later), vec![visible]);
    assert_eq!(service.snapshot().active_toasts.len(), 3);
}

#[test]
fn queued_countdown_survives_expiry_and_hover_until_promoted() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (768.0, 260.0),
        show_toasts: true,
        ..HarnessConfig::default()
    });
    let service = shell.hub().notifications().clone();
    service.dismiss_all();
    let now = Instant::now();
    let deliver = |app: &str| {
        service
            .ingest_at(
                IncomingNotification {
                    app_name: app.into(),
                    summary: "Build finished".into(),
                    body: "All tests passed".into(),
                    expire_timeout: 5000,
                    ..IncomingNotification::default()
                },
                now,
            )
            .id
    };
    let older = deliver("Mail");
    let newer = deliver("Chat");
    // Pause before each layout transition so every deadline uses the same virtual clock.
    service.pause_timers_at(now + Duration::from_secs(1));
    shell.settle();
    assert!(shell.element_rect(&format!("toast-card-{older}")).is_none());
    service.resume_timers_at(now + Duration::from_secs(2));
    let later = now + Duration::from_secs(30);
    assert_eq!(service.expire_due_at(later), vec![newer]);
    service.pause_timers_at(later);
    shell.settle();
    assert!(shell.element_rect(&format!("toast-card-{older}")).is_some());
    let promoted = later + Duration::from_secs(1);
    service.resume_timers_at(promoted);
    let deadline = promoted + Duration::from_secs(4);
    assert_eq!(service.next_expiry_deadline(), Some(deadline));
    let before = deadline - Duration::from_millis(1);
    assert!(service.expire_due_at(before).is_empty());
    assert_eq!(service.expire_due_at(deadline), vec![older]);
}

#[test]
fn opening_from_bar_preserves_unread_for_filter_and_explicit_mark_all_read() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (640.0, 480.0),
        ..HarnessConfig::default()
    });
    assert_eq!(shell.hub().notifications().snapshot().unread_count, 5);
    assert!(shell.click_extension("kylver.notifications"));
    assert_eq!(shell.hub().notifications().snapshot().unread_count, 5);

    let bar = element(&shell, "luau-bar:kylver.notifications:notif_bar_btn");
    assert_eq!(
        bar.accessible_name.as_deref(),
        Some("Notifications · 5 unread")
    );

    assert!(shell.click_key("luau:kylver.notifications:notif_view_filter-unread"));
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_card:5")
            .is_some()
    );
    let mark_all_rect = shell
        .element_rect("luau:kylver.notifications:notif_mark_all_read_btn")
        .expect("mark all read button rect");
    let scroll_rect = shell
        .element_rect("luau:kylver.notifications:notif_panel_scroll")
        .expect("scroll rect");
    assert!(
        mark_all_rect[1] + mark_all_rect[3] <= scroll_rect[1],
        "Mark all read button ({mark_all_rect:?}) must stay pinned above scroll region ({scroll_rect:?})"
    );

    assert!(shell.click_key("luau:kylver.notifications:notif_mark_all_read_btn"));
    assert_eq!(shell.hub().notifications().snapshot().unread_count, 0);
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_unread_empty")
            .is_some()
    );
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_mark_all_read_btn")
            .is_none()
    );
    let bar_after = element(&shell, "luau-bar:kylver.notifications:notif_bar_btn");
    assert_eq!(
        bar_after.accessible_name.as_deref(),
        Some("Notifications · All caught up")
    );
}

#[test]
fn closing_opened_panel_from_bar_marks_viewed_notifications_read() {
    let mut shell = shell(HarnessConfig {
        viewport_size: (640.0, 480.0),
        ..HarnessConfig::default()
    });
    assert_eq!(shell.hub().notifications().snapshot().unread_count, 5);
    assert!(shell.click_extension("kylver.notifications"));
    assert_eq!(shell.hub().notifications().snapshot().unread_count, 5);

    assert!(shell.click_extension("kylver.notifications"));
    assert_eq!(shell.hub().notifications().snapshot().unread_count, 0);
    let bar = element(&shell, "luau-bar:kylver.notifications:notif_bar_btn");
    assert_eq!(
        bar.accessible_name.as_deref(),
        Some("Notifications · All caught up")
    );
}

#[test]
fn muting_last_unread_app_in_unread_view_focuses_clear_when_read_history_remains() {
    let mut shell = panel();
    shell.hub().notifications().mark_all_read();
    let unread_id = shell
        .hub()
        .notifications()
        .ingest(IncomingNotification {
            app_name: "AlertApp".into(),
            summary: "Unread alert".into(),
            body: "Still waiting".into(),
            ..IncomingNotification::default()
        })
        .id;
    shell.settle();

    assert!(shell.click_key("luau:kylver.notifications:notif_view_filter-unread"));
    assert!(
        shell
            .element_rect(&format!("luau:kylver.notifications:notif_card:{unread_id}"))
            .is_some()
    );

    assert!(shell.click_key(&format!(
        "luau:kylver.notifications:notif_mute_app:{unread_id}"
    )));
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_unread_empty")
            .is_some()
    );
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_send_test_btn")
            .is_none()
    );
    assert!(
        shell
            .element_rect("luau:kylver.notifications:notif_clear_btn")
            .is_some()
    );
    assert_eq!(
        shell.runtime.presented_focus_key(),
        Some("luau:kylver.notifications:notif_clear_btn")
    );
}

fn find_header_focus_ring_radii(shell: &HeadlessHarness, header_key: &str) -> [f32; 4] {
    let info = element(shell, header_key);
    let rect = info.rect;
    shell
        .runtime
        .instances
        .iter()
        .find(|inst| {
            inst.fill[3] == 0.0
                && inst.border[3] > 0.0
                && (inst.params[0] - 2.0).abs() < 0.5
                && (inst.rect[0] - rect[0]).abs() < 1.0
                && (inst.rect[1] - rect[1]).abs() < 1.0
                && (inst.rect[2] - rect[2]).abs() < 1.0
                && (inst.rect[3] - rect[3]).abs() < 1.0
        })
        .map(|inst| inst.radii)
        .unwrap_or_else(|| {
            panic!(
                "missing focus ring instance for {header_key} (focused={}, focus_visible={}, rect={rect:?})",
                info.focused, info.focus_visible
            )
        })
}

fn focus_with_keyboard_ring(shell: &mut HeadlessHarness) {
    shell.press_key(rune::Key::Tab);
    let shift_tab = rune::KeyEvent {
        key: rune::Key::Tab,
        mods: rune::Mods {
            shift: true,
            ..rune::Mods::default()
        },
    };
    shell.runtime.key(shift_tab.clone());
    shell.step(0.016);
    let _ = shell.runtime.key_up(shift_tab);
    shell.settle();
}

#[test]
fn group_header_focus_ring_matches_card_corners_in_rounded_and_square_modes() {
    let mut shell = panel();
    shell
        .hub()
        .apply_theme_toml("roundness = 1.0\n")
        .expect("rounded mode");
    shell.settle();
    assert!(shell.click_key("luau:kylver.notifications:notif_group_mute:kylver capture"));
    let header_key = shell
        .runtime
        .presented_focus_key()
        .expect("focused group header")
        .to_owned();
    assert!(header_key.starts_with("luau:kylver.notifications:notif_group_header:"));

    focus_with_keyboard_ring(&mut shell);
    let expanded_rounded = find_header_focus_ring_radii(&shell, &header_key);
    assert!(
        element(&shell, &header_key)
            .label
            .as_deref()
            .is_some_and(|l| l.starts_with("Collapse "))
    );
    assert!(expanded_rounded[0] > 0.0);
    assert_eq!(expanded_rounded[0], expanded_rounded[1]);
    assert_eq!(expanded_rounded[2], 0.0);
    assert_eq!(expanded_rounded[3], 0.0);

    assert!(shell.click_key(&header_key));
    focus_with_keyboard_ring(&mut shell);
    let collapsed_rounded = find_header_focus_ring_radii(&shell, &header_key);
    assert!(
        element(&shell, &header_key)
            .label
            .as_deref()
            .is_some_and(|l| l.starts_with("Expand "))
    );
    assert!(collapsed_rounded.iter().all(|&r| r > 0.0));
    assert_eq!(collapsed_rounded[0], expanded_rounded[0]);
    assert_eq!(collapsed_rounded[1], expanded_rounded[1]);
    assert_eq!(collapsed_rounded[2], collapsed_rounded[3]);

    shell
        .hub()
        .apply_theme_toml("roundness = 0.0\n")
        .expect("square mode");
    shell.settle();
    let collapsed_square = find_header_focus_ring_radii(&shell, &header_key);
    assert_eq!(collapsed_square, [0.0; 4]);
    assert!(shell.click_key(&header_key));
    focus_with_keyboard_ring(&mut shell);
    let expanded_square = find_header_focus_ring_radii(&shell, &header_key);
    assert_eq!(expanded_square, [0.0; 4]);
}
