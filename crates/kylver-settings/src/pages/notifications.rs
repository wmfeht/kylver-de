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
    choice_menu, focus_parent_if_collapsed, group_card, keyed_number_stepper, option_row,
    row_desc_font, section_heading, segmented_toggles, small_medium_font, switch_control,
    switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off, stepper_focus_key};
use crate::state::{SettingsPage, SettingsState};

mod preview;

/// Searchable keywords for global settings search across the Notifications page.
pub const SEARCH_KEYWORDS: &str = "notifications toasts dbus org.freedesktop.notifications test preview inline anchor corner top-right top-center top-left bottom-right bottom-center bottom-left stack layout decks per-app flat max visible card width timeout normal low urgency hover pause fullscreen quiet critical dnd do not disturb sound chime audio history persist limit muted apps reset";

const SERVICE_STATUS_META: SearchMeta = SearchMeta::new(
    "notifications-service-status",
    "Notification Service (org.freedesktop.Notifications)",
    "Live D-Bus ownership, active/standby daemon status, and Do Not Disturb.",
    "notifications toasts dbus org.freedesktop.notifications ownership service daemon active standby dnd do not disturb status",
);
const SEND_TEST_META: SearchMeta = SearchMeta::new(
    "notifications-send-test",
    "Test notification delivery",
    "Submit a normal-urgency test request through the notification service and report whether a toast was queued or silenced.",
    "send test notification delivery request toast",
);
const PREVIEW_META: SearchMeta = SearchMeta::new(
    "notifications-toast-preview",
    "Toast preview",
    "Inline appearance preview reflecting position, width, and active theme even when delivery is silenced.",
    "preview inline sample toast appearance position size width theme anchor",
);
const ANCHOR_META: SearchMeta = SearchMeta::new(
    "notifications-anchor",
    "Toast anchor",
    "Screen corner or edge where notification toasts appear.",
    "anchor corner position top-right top-center top-left bottom-right bottom-center bottom-left",
);
const STACK_LAYOUT_META: SearchMeta = SearchMeta::new(
    "notifications-stack-layout",
    "Stack layout",
    "Grouping mode for active notification toasts: collapsible per-app decks or flat chronological list.",
    "stack layout grouping per-app collapsible decks flat chronological",
);
const MAX_VISIBLE_META: SearchMeta = SearchMeta::new(
    "notifications-max-visible",
    "Max visible toasts",
    "Maximum toast cards displayed simultaneously.",
    "max visible toasts stack limit count",
);
const CARD_WIDTH_META: SearchMeta = SearchMeta::new(
    "notifications-card-width",
    "Card width",
    "Notification toast card width in logical pixels.",
    "card width pixels size toast",
);
const NORMAL_TIMEOUT_META: SearchMeta = SearchMeta::new(
    "notifications-normal-timeout",
    "Normal urgency timeout",
    "Default auto-dismiss duration for standard notifications (1\u{2013}30 s).",
    "normal urgency default timeout expiry duration seconds",
);
const LOW_TIMEOUT_META: SearchMeta = SearchMeta::new(
    "notifications-low-timeout",
    "Low urgency timeout",
    "Expiry duration in seconds for low-urgency notifications.",
    "low urgency timeout expiry duration seconds",
);
const PAUSE_HOVER_META: SearchMeta = SearchMeta::new(
    "notifications-pause-on-hover",
    "Pause timers on hover",
    "Freeze expiry countdowns while the pointer hovers over any toast card.",
    "pause timers on hover countdown freeze",
);
const QUIET_FULLSCREEN_META: SearchMeta = SearchMeta::new(
    "notifications-quiet-on-fullscreen",
    "Silence during fullscreen",
    "Suppress non-critical toast popups while the focused monitor has a fullscreen window.",
    "silence during fullscreen quiet games video",
);
const CRITICAL_DND_META: SearchMeta = SearchMeta::new(
    "notifications-critical-bypasses-dnd",
    "Critical alerts bypass DND",
    "Allow critical-urgency notifications to surface even while Do Not Disturb is active.",
    "critical alerts bypass dnd do not disturb urgent",
);
const SOUND_ENABLED_META: SearchMeta = SearchMeta::new(
    "notifications-sound-enabled",
    "Notification chime sound",
    "Play a subtle system alert chime when audible notifications arrive.",
    "notification chime sound alert audio playback",
);
const PERSIST_HISTORY_META: SearchMeta = SearchMeta::new(
    "notifications-persist-history",
    "Persist notification history",
    "Save non-transient Notification Center history to disk across shell restarts.",
    "persist notification history save disk center",
);
const HISTORY_LIMIT_META: SearchMeta = SearchMeta::new(
    "notifications-history-limit",
    "History limit",
    "Maximum retained records stored in Notification Center history (20\u{2013}500).",
    "notification history limit count capacity",
);
const MUTED_APPS_META: SearchMeta = SearchMeta::new(
    "notifications-muted-apps",
    "Muted apps",
    "Silence or block notifications per app and unmute muted apps.",
    "muted apps silence block per-app unmute",
);
const RESET_META: SearchMeta = SearchMeta::new(
    "notifications-reset-defaults",
    "Reset Notifications defaults",
    "Restore notification settings to factory defaults.",
    "reset notifications defaults factory restore",
);

const STATIC_METAS: &[SearchMeta] = &[
    SERVICE_STATUS_META,
    SEND_TEST_META,
    PREVIEW_META,
    ANCHOR_META,
    STACK_LAYOUT_META,
    MAX_VISIBLE_META,
    CARD_WIDTH_META,
    NORMAL_TIMEOUT_META,
    LOW_TIMEOUT_META,
    PAUSE_HOVER_META,
    QUIET_FULLSCREEN_META,
    CRITICAL_DND_META,
    SOUND_ENABLED_META,
    PERSIST_HISTORY_META,
    HISTORY_LIMIT_META,
    MUTED_APPS_META,
    RESET_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let cfg = &state.shell_config.notifications;
    let mut hits = Vec::new();
    if SOUND_ENABLED_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: SOUND_ENABLED_META.id.to_owned(),
            page: SettingsPage::Notifications,
            destination: "Notifications \u{00B7} Behavior".into(),
            title: SOUND_ENABLED_META.label.to_owned(),
            current_value: on_off(cfg.sound_enabled).to_owned(),
            scroll_key: "settings-row-notifications-sound-enabled".to_owned(),
            focus_key: "settings-switch-notifications-sound-enabled".to_owned(),
        }));
    }
    if PERSIST_HISTORY_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: PERSIST_HISTORY_META.id.to_owned(),
            page: SettingsPage::Notifications,
            destination: "Notifications \u{00B7} History".into(),
            title: PERSIST_HISTORY_META.label.to_owned(),
            current_value: on_off(cfg.persist_history).to_owned(),
            scroll_key: "settings-row-notifications-persist-history".to_owned(),
            focus_key: "settings-switch-notifications-persist-history".to_owned(),
        }));
    }
    if HISTORY_LIMIT_META.matches(query) {
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: HISTORY_LIMIT_META.id.to_owned(),
                page: SettingsPage::Notifications,
                destination: "Notifications \u{00B7} History".into(),
                title: HISTORY_LIMIT_META.label.to_owned(),
                current_value: cfg.history_limit.to_string(),
                scroll_key: "settings-row-notifications-history-limit".to_owned(),
                focus_key: stepper_focus_key(
                    "notifications-history-limit",
                    cfg.history_limit as f64,
                    MAX_NOTIFICATION_HISTORY_LIMIT as f64,
                ),
            })
            .with_parent(ParentDependency {
                label: PERSIST_HISTORY_META.label,
                satisfied: cfg.persist_history,
                state_label: on_off(cfg.persist_history).into(),
                reason: "Turn on notification history persistence to edit the limit.".into(),
                scroll_key: "settings-row-notifications-persist-history".to_owned(),
                focus_key: "settings-switch-notifications-persist-history".to_owned(),
            }),
        );
    }
    hits
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || STATIC_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    state
        .shell_config
        .notifications
        .muted_apps
        .iter()
        .any(|app| query.matches_text(app))
        || state
            .diagnostics
            .notifications_status
            .owner_name
            .as_deref()
            .is_some_and(|owner| query.matches_text(owner))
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

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = service_section(state, look, &query) {
        out.push(section_heading(
            look,
            "NOTIFICATION SERVICE (org.freedesktop.Notifications)",
            first,
        ));
        first = false;
        out.push(card);
    }

    if let Some(card) = layout_section(state, look, &query, menu_layer) {
        out.push(section_heading(look, "POSITION & LAYOUT", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = timeouts_section(state, look, &query) {
        out.push(section_heading(look, "AUTO-EXPIRY TIMEOUTS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = behavior_section(state, look, &query) {
        out.push(section_heading(look, "BEHAVIOR & PERSISTENCE", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = muted_apps_section(state, look, &query) {
        out.push(section_heading(look, "MUTED APPS", first));
        out.push(card);
    }

    if RESET_META.matches(&query) {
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

fn service_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let status = &state.diagnostics.notifications_status;

    let owner_matches = !query.is_empty()
        && status
            .owner_name
            .as_deref()
            .is_some_and(|o| query.matches_text(o));

    if SERVICE_STATUS_META.matches(query) || owner_matches {
        rows.push(Some(service_status_row(state, look)));
    }

    if SEND_TEST_META.matches(query) {
        rows.push(Some(option_row(
            look,
            SEND_TEST_META.row_spec(),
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

fn matches_preview(query: &SearchQuery) -> bool {
    PREVIEW_META.matches(query) || ANCHOR_META.matches(query) || CARD_WIDTH_META.matches(query)
}

fn layout_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches_preview(query) {
        rows.push(Some(preview::toast_preview_row(state, look)));
    }
    if ANCHOR_META.matches(query) {
        rows.push(Some(anchor_row(state, look, menu_layer)));
    }
    if STACK_LAYOUT_META.matches(query) {
        rows.push(Some(stack_layout_row(state, look)));
    }
    if MAX_VISIBLE_META.matches(query) {
        rows.push(Some(max_visible_row(state, look)));
    }
    if CARD_WIDTH_META.matches(query) {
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

fn timeouts_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let min_secs = f64::from(MIN_NOTIFICATION_TIMEOUT_MS / 1000);
    let max_secs = f64::from(MAX_NOTIFICATION_TIMEOUT_MS / 1000);
    let mut rows = Vec::new();

    if NORMAL_TIMEOUT_META.matches(query) {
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

    if LOW_TIMEOUT_META.matches(query) {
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

fn behavior_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let mut rows = Vec::new();

    if PAUSE_HOVER_META.matches(query) {
        rows.push(Some(behavior_switch(
            look,
            PAUSE_HOVER_META.row_spec(),
            cfg.pause_on_hover,
            |next, on| next.pause_on_hover = on,
        )));
    }

    if QUIET_FULLSCREEN_META.matches(query) {
        rows.push(Some(behavior_switch(
            look,
            QUIET_FULLSCREEN_META.row_spec(),
            cfg.quiet_on_fullscreen,
            |next, on| next.quiet_on_fullscreen = on,
        )));
    }

    if CRITICAL_DND_META.matches(query) {
        rows.push(Some(behavior_switch(
            look,
            CRITICAL_DND_META.row_spec(),
            cfg.critical_bypasses_dnd,
            |next, on| next.critical_bypasses_dnd = on,
        )));
    }

    if SOUND_ENABLED_META.matches(query) {
        rows.push(Some(behavior_switch(
            look,
            SOUND_ENABLED_META.row_spec(),
            cfg.sound_enabled,
            |next, on| next.sound_enabled = on,
        )));
    }
    rows.extend(history_rows(state, look, query));
    group_card(look, rows)
}

fn history_rows(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Vec<Option<El>> {
    let cfg = &state.shell_config.notifications;
    let mut rows = Vec::new();
    if PERSIST_HISTORY_META.matches(query) || HISTORY_LIMIT_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            PERSIST_HISTORY_META.row_spec(),
            cfg.persist_history,
            |s, on, tx| {
                let mut next = s.shell_config.notifications.clone();
                next.persist_history = on;
                s.set_notifications_config(next);
                if !on {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-notifications-persist-history",
                        &["notifications-history-limit"],
                    );
                }
            },
        )));
    }
    if cfg.persist_history && HISTORY_LIMIT_META.matches(query) {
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

fn muted_apps_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let static_match = MUTED_APPS_META.matches(query);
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
        .filter(|app| static_match || query.matches_text(app))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::InMemorySettingsHost;
    use std::sync::Arc;

    #[test]
    fn history_limit_hit_targets_dec_button_at_max_value() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Notifications);
        state.shell_config.notifications.persist_history = true;
        state.shell_config.notifications.history_limit = MAX_NOTIFICATION_HISTORY_LIMIT - 20;

        let below = search_hits(&state, &SearchQuery::parse("history limit"))
            .into_iter()
            .find(|r| r.id == HISTORY_LIMIT_META.id)
            .expect("missing history limit hit");
        assert_eq!(below.focus_key, "notifications-history-limit-inc");

        state.shell_config.notifications.history_limit = MAX_NOTIFICATION_HISTORY_LIMIT;
        let at_max = search_hits(&state, &SearchQuery::parse("history limit"))
            .into_iter()
            .find(|r| r.id == HISTORY_LIMIT_META.id)
            .expect("missing max history limit hit");
        assert_eq!(at_max.focus_key, "notifications-history-limit-dec");
    }
}
