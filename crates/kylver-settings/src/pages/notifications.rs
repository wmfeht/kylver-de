// SPDX-License-Identifier: MIT

//! Page 4: Notifications — live `org.freedesktop.Notifications` D-Bus status badge & DND toggle,
//! test notification trigger, toast anchor/decks/limits/width, expiry timeouts, behavior toggles,
//! history limit, and clickable muted-app unmute pills.

use std::borrow::Cow;
use std::collections::HashSet;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::NotificationAnchor;
use kylver_services::notifications::{
    MAX_NOTIFICATION_HISTORY_LIMIT, MAX_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_TIMEOUT_MS,
    MAX_NOTIFICATION_WIDTH, MIN_NOTIFICATION_HISTORY_LIMIT, MIN_NOTIFICATION_MAX_VISIBLE,
    MIN_NOTIFICATION_TIMEOUT_MS, MIN_NOTIFICATION_WIDTH, NotificationsConfig,
};
use rune::{Cursor, El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, action_button, badge_pill,
    choice_menu, group_card, keyed_number_stepper, option_row, row_desc_font, section_heading,
    segmented_toggles, small_medium_font, switch_control, switch_row,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Notifications page.
pub const SEARCH_KEYWORDS: &str = "notifications toasts dbus org.freedesktop.notifications test anchor corner top-right top-center top-left bottom-right bottom-center bottom-left stack layout decks per-app flat max visible card width timeout normal low urgency hover pause fullscreen quiet critical dnd do not disturb sound chime audio history persist limit muted apps reset";

/// Returns `true` if `needle` (already lowercased) matches any setting, muted app, or D-Bus
/// owner on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .shell_config
        .notifications
        .muted_apps
        .iter()
        .any(|app| app.to_ascii_lowercase().contains(needle))
        || state
            .diagnostics
            .notifications_status
            .owner_name
            .as_deref()
            .is_some_and(|owner| owner.to_ascii_lowercase().contains(needle))
}

const fn anchor_label(anchor: NotificationAnchor) -> &'static str {
    match anchor {
        NotificationAnchor::TopRight => "Top Right",
        NotificationAnchor::TopCenter => "Top Center",
        NotificationAnchor::TopLeft => "Top Left",
        NotificationAnchor::BottomRight => "Bottom Right",
        NotificationAnchor::BottomCenter => "Bottom Center",
        NotificationAnchor::BottomLeft => "Bottom Left",
    }
}

/// Builds all visible Notifications page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = service_section(state, look, &needle, &matches) {
        out.push(section_heading(
            look,
            "NOTIFICATION SERVICE (org.freedesktop.Notifications)",
            first,
        ));
        first = false;
        out.push(card);
    }

    if let Some(card) = layout_section(state, look, &matches, menu_layer) {
        out.push(section_heading(look, "POSITION & LAYOUT", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = timeouts_section(state, look, &matches) {
        out.push(section_heading(look, "AUTO-EXPIRY TIMEOUTS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = behavior_section(state, look, &matches) {
        out.push(section_heading(look, "BEHAVIOR & PERSISTENCE", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = muted_apps_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "MUTED APPS", first));
        out.push(card);
    }

    if matches("reset notifications defaults factory restore") {
        out.push(
            row()
                .w_full()
                .pt(look.space.md)
                .justify_end()
                .child(action_button(
                    look,
                    "notifications-reset-defaults".to_owned(),
                    "Reset Notifications defaults",
                    Some(IconName::Refresh),
                    false,
                    false,
                    |s, _| s.reset_defaults(Some("notifications")),
                )),
        );
    }

    out
}

fn service_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let status = &state.diagnostics.notifications_status;

    let owner_matches = !needle.is_empty()
        && status
            .owner_name
            .as_deref()
            .is_some_and(|o| o.to_ascii_lowercase().contains(needle));

    if matches("dbus ownership service daemon active standby dnd do not disturb status")
        || owner_matches
    {
        rows.push(Some(service_status_row(state, look)));
    }

    if matches("send test notification preview toast card") {
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "notifications-send-test",
                "Test notification toast",
                "Emit a sample Kylver notification toast to preview position, width, and theme.",
            ),
            action_button(
                look,
                "notifications-send-test-btn".to_owned(),
                "Send Test Notification",
                Some(IconName::Play),
                false,
                false,
                |s, _| s.send_test_notification(),
            ),
        )));
    }

    group_card(look, rows)
}

fn service_status_row(state: &SettingsState, look: &KylverLook) -> El {
    let status = &state.diagnostics.notifications_status;
    let (badge_label, tone) = if status.dbus_owned {
        if status.dnd {
            ("Active (DND)".to_owned(), BadgeTone::Accent)
        } else {
            ("Active".to_owned(), BadgeTone::Accent)
        }
    } else if let Some(owner) = status.owner_name.as_deref()
        && !owner.trim().is_empty()
    {
        (format!("Standby (held by {owner})"), BadgeTone::Muted)
    } else {
        ("Standby".to_owned(), BadgeTone::Muted)
    };

    let controls = row()
        .gap(12.0)
        .items_center()
        .child(badge_pill(look, badge_label, tone))
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    text("DND")
                        .font(small_medium_font(look))
                        .color(look.kit.c.text_muted),
                )
                .child(switch_control(
                    look,
                    "settings-switch-notifications-dnd".to_owned(),
                    "Do Not Disturb",
                    status.dnd,
                    false,
                    |s, on, _| s.set_dnd(on),
                )),
        );

    option_row(
        look,
        RowSpec::new(
            "notifications-dbus-status",
            "Desktop notification daemon",
            "Live org.freedesktop.Notifications D-Bus ownership and Do Not Disturb mode.",
        ),
        controls,
    )
}

fn layout_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches(
        "anchor corner position top-right top-center top-left bottom-right bottom-center bottom-left",
    ) {
        rows.push(Some(anchor_row(state, look, menu_layer)));
    }
    if matches("stack layout grouping per-app collapsible decks flat chronological") {
        rows.push(Some(stack_layout_row(state, look)));
    }
    if matches("max visible toasts stack limit count") {
        rows.push(Some(max_visible_row(state, look)));
    }
    if matches("card width pixels size toast") {
        rows.push(Some(card_width_row(state, look)));
    }
    group_card(look, rows)
}

fn anchor_row(state: &SettingsState, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    let cfg = &state.shell_config.notifications;
    let options = NotificationAnchor::ALL
        .into_iter()
        .map(|anchor| {
            ChoiceOption::new(anchor_label(anchor), cfg.anchor == anchor, move |s, _| {
                let mut next = s.shell_config.notifications.clone();
                next.anchor = anchor;
                s.set_notifications_config(next);
            })
        })
        .collect();
    let ctrl = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("notifications-anchor"),
            title: Cow::Borrowed("Anchor corner"),
            current: anchor_label(cfg.anchor).to_owned(),
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-anchor",
            "Anchor corner",
            "Screen corner or edge where notification toasts appear and stack.",
        ),
        ctrl,
    )
}

fn stack_layout_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = segmented_toggles(
        look,
        "settings-notifications-stack-layout",
        vec![
            (
                "Per-app decks",
                cfg.group_by_app,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    let mut next = s.shell_config.notifications.clone();
                    next.group_by_app = true;
                    s.set_notifications_config(next);
                }) as PickHandler,
            ),
            (
                "Flat stack",
                !cfg.group_by_app,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    let mut next = s.shell_config.notifications.clone();
                    next.group_by_app = false;
                    s.set_notifications_config(next);
                }),
            ),
        ],
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-group-by-app",
            "Stack layout",
            "Group multiple toasts from the same app into collapsible decks or show a flat stack.",
        ),
        ctrl,
    )
}

fn max_visible_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = keyed_number_stepper(
        look,
        "notifications-max-visible".to_owned(),
        "Max visible toasts".to_owned(),
        cfg.max_visible as f64,
        Range::new(
            MIN_NOTIFICATION_MAX_VISIBLE as f64,
            MAX_NOTIFICATION_MAX_VISIBLE as f64,
            1.0,
        ),
        "",
        false,
        |s, v, _| {
            let mut next = s.shell_config.notifications.clone();
            next.max_visible = (v.round().max(1.0) as usize)
                .clamp(MIN_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_MAX_VISIBLE);
            s.set_notifications_config(next);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-max-visible",
            "Max visible toasts",
            "Maximum cards or app decks shown simultaneously before folding extras (1–8).",
        ),
        ctrl,
    )
}

fn card_width_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = keyed_number_stepper(
        look,
        "notifications-card-width".to_owned(),
        "Card width".to_owned(),
        f64::from(cfg.width),
        Range::new(
            f64::from(MIN_NOTIFICATION_WIDTH),
            f64::from(MAX_NOTIFICATION_WIDTH),
            8.0,
        ),
        "px",
        false,
        |s, v, _| {
            let mut next = s.shell_config.notifications.clone();
            next.width =
                (v.round().max(0.0) as u32).clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
            s.set_notifications_config(next);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-card-width",
            "Card width",
            "Horizontal width of notification toast cards in logical pixels (300–440 px).",
        ),
        ctrl,
    )
}

fn timeouts_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let min_secs = f64::from(MIN_NOTIFICATION_TIMEOUT_MS / 1000);
    let max_secs = f64::from(MAX_NOTIFICATION_TIMEOUT_MS / 1000);
    let mut rows = Vec::new();

    if matches("normal urgency default timeout expiry duration seconds") {
        let secs = f64::from(cfg.default_timeout_ms) / 1000.0;
        let ctrl = keyed_number_stepper(
            look,
            "notifications-normal-timeout".to_owned(),
            "Normal urgency timeout".to_owned(),
            secs.round(),
            Range::new(min_secs, max_secs, 1.0),
            "s",
            false,
            |s, v, _| {
                let mut next = s.shell_config.notifications.clone();
                next.default_timeout_ms = ((v.round().max(1.0) as u32) * 1000)
                    .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
                s.set_notifications_config(next);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "notifications-normal-timeout",
                "Normal urgency timeout",
                "Default auto-dismiss duration for standard notifications (1–30 s).",
            ),
            ctrl,
        )));
    }

    if matches("low urgency timeout expiry duration seconds") {
        let secs = f64::from(cfg.low_timeout_ms) / 1000.0;
        let ctrl = keyed_number_stepper(
            look,
            "notifications-low-timeout".to_owned(),
            "Low urgency timeout".to_owned(),
            secs.round(),
            Range::new(min_secs, max_secs, 1.0),
            "s",
            false,
            |s, v, _| {
                let mut next = s.shell_config.notifications.clone();
                next.low_timeout_ms = ((v.round().max(1.0) as u32) * 1000)
                    .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
                s.set_notifications_config(next);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "notifications-low-timeout",
                "Low urgency timeout",
                "Default auto-dismiss duration for low-priority notifications (1–30 s).",
            ),
            ctrl,
        )));
    }

    group_card(look, rows)
}

fn behavior_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let mut rows = Vec::new();

    if matches("pause timers on hover countdown freeze") {
        rows.push(Some(behavior_switch(
            look,
            RowSpec::new(
                "notifications-pause-on-hover",
                "Pause timers on hover",
                "Freeze expiry countdowns while the pointer hovers over any toast card.",
            ),
            cfg.pause_on_hover,
            |next, on| next.pause_on_hover = on,
        )));
    }

    if matches("silence during fullscreen quiet games video") {
        rows.push(Some(behavior_switch(
            look,
            RowSpec::new(
                "notifications-quiet-on-fullscreen",
                "Silence during fullscreen",
                "Suppress non-critical toast popups while the focused monitor has a fullscreen window.",
            ),
            cfg.quiet_on_fullscreen,
            |next, on| next.quiet_on_fullscreen = on,
        )));
    }

    if matches("critical alerts bypass dnd do not disturb urgent") {
        rows.push(Some(behavior_switch(
            look,
            RowSpec::new(
                "notifications-critical-bypasses-dnd",
                "Critical alerts bypass DND",
                "Allow critical-urgency notifications to surface even while Do Not Disturb is active.",
            ),
            cfg.critical_bypasses_dnd,
            |next, on| next.critical_bypasses_dnd = on,
        )));
    }

    if matches("notification chime sound alert audio playback") {
        rows.push(Some(behavior_switch(
            look,
            RowSpec::new(
                "notifications-sound-enabled",
                "Notification chime sound",
                "Play a subtle system alert chime when audible notifications arrive.",
            ),
            cfg.sound_enabled,
            |next, on| next.sound_enabled = on,
        )));
    }
    rows.extend(history_rows(state, look, matches));
    group_card(look, rows)
}

fn history_rows(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Vec<Option<El>> {
    let cfg = &state.shell_config.notifications;
    let mut rows = Vec::new();
    if matches("persist notification history save disk center") {
        rows.push(Some(behavior_switch(
            look,
            RowSpec::new(
                "notifications-persist-history",
                "Persist notification history",
                "Save non-transient Notification Center history to disk across shell restarts.",
            ),
            cfg.persist_history,
            |next, on| next.persist_history = on,
        )));
    }
    if matches("notification history limit count capacity") {
        rows.push(Some(history_limit_row(state, look)));
    }
    rows
}

fn behavior_switch(
    look: &KylverLook,
    spec: RowSpec<'_>,
    enabled: bool,
    update: fn(&mut NotificationsConfig, bool),
) -> El {
    switch_row(look, spec, enabled, move |s, on, _| {
        let mut next = s.shell_config.notifications.clone();
        update(&mut next, on);
        s.set_notifications_config(next);
    })
}

fn history_limit_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let disabled = !cfg.persist_history;
    let ctrl = keyed_number_stepper(
        look,
        "notifications-history-limit".to_owned(),
        "History limit".to_owned(),
        cfg.history_limit as f64,
        Range::new(
            MIN_NOTIFICATION_HISTORY_LIMIT as f64,
            MAX_NOTIFICATION_HISTORY_LIMIT as f64,
            20.0,
        ),
        "",
        disabled,
        |s, v, _| {
            let mut next = s.shell_config.notifications.clone();
            next.history_limit = (v.round().max(20.0) as usize).clamp(
                MIN_NOTIFICATION_HISTORY_LIMIT,
                MAX_NOTIFICATION_HISTORY_LIMIT,
            );
            s.set_notifications_config(next);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-history-limit",
            "History limit",
            "Maximum retained records stored in Notification Center history (20–500).",
        )
        .indented()
        .disabled(disabled),
        ctrl,
    )
}

fn muted_apps_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let static_match = matches("muted apps silence block per-app unmute");
    let mut seen_lower = HashSet::new();
    let deduped_apps: Vec<String> = cfg
        .muted_apps
        .iter()
        .map(|app| app.trim())
        .filter(|app| !app.is_empty())
        .filter(|app| seen_lower.insert(app.to_ascii_lowercase()))
        .map(str::to_owned)
        .collect();
    let matching_apps: Vec<&String> = deduped_apps
        .iter()
        .filter(|app| static_match || app.to_ascii_lowercase().contains(needle))
        .collect();

    if !static_match && matching_apps.is_empty() {
        return None;
    }

    let c = &look.kit.c;

    if deduped_apps.is_empty() {
        return group_card(
            look,
            vec![Some(
                row()
                    .key("notifications-muted-empty")
                    .w_full()
                    .px(18.0)
                    .py(14.0)
                    .child(
                        text("No muted apps. Use the mute button in Notification Center or a toast card to silence an application.")
                            .font(row_desc_font(look))
                            .color(c.text_muted),
                    ),
            )],
        );
    }

    let mut pills = row()
        .key("notifications-muted-pills")
        .w_full()
        .flex_wrap()
        .gap(8.0);

    for app in matching_apps {
        pills = pills.child(unmute_pill(look, app));
    }

    group_card(
        look,
        vec![Some(
            col()
                .key("notifications-muted-container")
                .w_full()
                .px(18.0)
                .py(14.0)
                .gap(8.0)
                .child(
                    text("Click a muted app pill to unmute its toast notifications.")
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                )
                .child(pills),
        )],
    )
}

fn unmute_pill(look: &KylverLook, app: &str) -> El {
    let c = &look.kit.c;
    let app_name = app.to_owned();
    let remove_key = format!("notifications-unmute-{}", app.to_ascii_lowercase());
    row()
        .key(remove_key)
        .role("button")
        .label(format!("Unmute {app_name}"))
        .px(10.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(999.0))
        .fill(look.fill.muted)
        .hover(c.hover)
        .press(c.pressed)
        .border(1.0, c.border_muted)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.remove_muted_notification_app(&app_name);
        })
        .child(
            text(app.to_owned())
                .font(small_medium_font(look))
                .color(c.text_base),
        )
        .child(look.icon_el(IconName::Close, 12.0, c.text_muted))
}
