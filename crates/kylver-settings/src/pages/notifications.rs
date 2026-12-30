// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::NotificationAnchor;
use kylver_services::notifications::{
    MAX_NOTIFICATION_HISTORY_LIMIT, MAX_NOTIFICATION_TIMEOUT_MS, MIN_NOTIFICATION_HISTORY_LIMIT,
    MIN_NOTIFICATION_TIMEOUT_MS,
};
use rune::{Color, Cursor, El, col, row, text};

use crate::controls::{
    ChoiceOption, ChoiceSpec, Range, RowSpec, action_button, card_surface, choice_menu,
    focus_parent_if_collapsed, group_card, keyed_number_stepper, option_row, readable_accent_ink,
    readable_body_ink, row_desc_font, row_title_font, section_heading, small_medium_font,
    switch_row,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

mod extras;
mod feedback;
mod muted;
mod osd;
mod preview;
mod search;

use feedback::{FeedbackTone, current_feedback, parse_test_feedback};
use search::{
    ANCHOR_META, CARD_WIDTH_META, HISTORY_LIMIT_META, LOW_TIMEOUT_META, NORMAL_TIMEOUT_META,
    PERSIST_HISTORY_META, PREVIEW_META, RESET_META, SEND_TEST_META, SERVICE_STATUS_META,
};
pub use search::{SEARCH_KEYWORDS, matches_query, matches_search, search_hits};

struct PageBuilder<'a> {
    state: &'a SettingsState,
    look: &'a KylverLook,
    query: SearchQuery,
    compact: bool,
    out: Vec<El>,
    first: bool,
}

impl<'a> PageBuilder<'a> {
    fn new(state: &'a SettingsState, compact: bool) -> Self {
        Self {
            state,
            look: &state.look,
            query: SearchQuery::parse(&state.search_query.text),
            compact,
            out: Vec::new(),
            first: true,
        }
    }

    fn push_section(&mut self, title: &str, card: Option<El>) {
        if let Some(card) = card {
            self.out.push(section_heading(self.look, title, self.first));
            self.first = false;
            self.out.push(card);
        }
    }

    fn push_block(&mut self, block: Option<El>) {
        if let Some(block) = block {
            let pad = if self.first { 0.0 } else { 20.0 };
            self.first = false;
            self.out.push(block.pt(pad));
        }
    }

    fn build(mut self, menu_layer: &mut Vec<El>) -> Vec<El> {
        let delivery = delivery_section(self.state, self.look, &self.query);
        self.push_section("DELIVERY", delivery);

        let pair = self.position_and_preview_section(menu_layer);
        self.push_block(pair);

        let history = history_section(self.state, self.look, &self.query);
        self.push_section("HISTORY", history);

        let muted = muted::muted_apps_section(self.state, self.look, &self.query);
        self.push_section("MUTED APPS", muted);

        let behavior = extras::behavior_section(self.state, self.look, &self.query);
        self.push_section("BEHAVIOR", behavior);

        let layout = extras::layout_section(self.state, self.look, &self.query);
        self.push_section("TOAST LAYOUT", layout);

        let osd_card = osd::osd_section(self.state, self.look, &self.query);
        self.push_section("ON-SCREEN DISPLAY (HUD)", osd_card);

        if RESET_META.matches(&self.query) {
            self.out.push(reset_row(self.look));
        }
        self.out
    }

    fn position_and_preview_section(&self, menu_layer: &mut Vec<El>) -> Option<El> {
        let timing_card = position_timing_card(self.state, self.look, &self.query, menu_layer);
        let show_preview = matches_preview(&self.query);
        if timing_card.is_none() && !show_preview {
            return None;
        }
        let timing_col = timing_card.map(|card| {
            col()
                .key("notifications-position-timing-col")
                .w_full()
                .min_w(0.0)
                .child(section_heading(self.look, "POSITION & TIMING", true))
                .child(card)
        });
        let preview_col = show_preview.then(|| {
            col()
                .key("notifications-toast-preview-col")
                .w_full()
                .min_w(0.0)
                .child(section_heading(self.look, "TOAST PREVIEW", true))
                .child(preview::toast_preview_card(self.state, self.look))
        });

        match (timing_col, preview_col, self.compact) {
            (Some(left), Some(right), false) => Some(
                row()
                    .key("notifications-position-preview-grid")
                    .w_full()
                    .min_w(0.0)
                    .gap(16.0)
                    .items_stretch()
                    .child(left.grow(1.2).shrink())
                    .child(right.grow(1.0).shrink()),
            ),
            (Some(left), Some(right), true) => Some(
                col()
                    .key("notifications-position-preview-grid")
                    .w_full()
                    .min_w(0.0)
                    .gap(20.0)
                    .child(left)
                    .child(right),
            ),
            (Some(only), None, _) | (None, Some(only), _) => Some(only),
            (None, None, _) => None,
        }
    }
}

#[must_use]
pub fn owns_status_banner(state: &SettingsState) -> bool {
    state
        .visible_status_banner()
        .and_then(parse_test_feedback)
        .is_some()
}

#[must_use]
pub fn header_status_pill(state: &SettingsState, look: &KylverLook, compact: bool) -> El {
    let status = &state.diagnostics.notifications_status;
    let c = &look.kit.c;
    let (icon, label, preferred) = if status.dbus_owned {
        let text = if compact {
            "Daemon active".to_owned()
        } else {
            "Desktop notification daemon active".to_owned()
        };
        (IconName::Success, text, c.success.fg)
    } else {
        let text = match (compact, status.owner_name.as_deref().map(str::trim)) {
            (true, _) if state.is_shell_disabled() => "Shell disabled".to_owned(),
            (true, _) => "Standby".to_owned(),
            (false, Some(owner)) if !owner.is_empty() => format!("Standby (held by {owner})"),
            (false, _) if state.is_shell_disabled() => "Kylver Shell disabled".to_owned(),
            (false, _) => "Desktop notification daemon standby".to_owned(),
        };
        (IconName::Info, text, c.text_muted)
    };

    let bg = look.transparency.opaque(c.bg_base);
    let icon_color = readable_accent_ink(look, bg, Color::TRANSPARENT, preferred);
    let text_color = readable_body_ink(look, bg, Color::TRANSPARENT, preferred);

    row()
        .key("notifications-header-status")
        .role("status")
        .label(label.clone())
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .items_center()
        .child(look.icon_el(icon, 14.0, icon_color))
        .child(
            text(label)
                .font(small_medium_font(look))
                .color(text_color)
                .shrink()
                .min_w(0.0)
                .truncate()
                .a11y_hidden(),
        )
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    build_with_layout(state, menu_layer, state.nav.rail.compact)
}

#[must_use]
pub fn build_with_layout(
    state: &SettingsState,
    menu_layer: &mut Vec<El>,
    compact: bool,
) -> Vec<El> {
    PageBuilder::new(state, compact).build(menu_layer)
}

fn reset_row(look: &KylverLook) -> El {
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
        ))
}

fn delivery_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let status = &state.diagnostics.notifications_status;
    let owner_matches = !query.is_empty()
        && status
            .owner_name
            .as_deref()
            .is_some_and(|o| query.matches_text(o));

    if SERVICE_STATUS_META.matches(query) || owner_matches {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "notifications-dnd",
                "Do Not Disturb",
                "Silence normal and low urgency notifications.",
            ),
            status.dnd,
            |s, on, _| s.set_dnd(on),
        )));
    }

    if SEND_TEST_META.matches(query) || SERVICE_STATUS_META.matches(query) {
        rows.push(Some(test_feedback_row(state, look)));
    }

    group_card(look, rows)
}

fn test_feedback_row(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let feedback = current_feedback(state);
    let surface = card_surface(look);
    let preferred_icon = match feedback.tone {
        FeedbackTone::Warning => c.warning.fg,
        FeedbackTone::Success => c.success.fg,
        FeedbackTone::Accent => c.text_accent,
        FeedbackTone::Muted => c.text_muted,
    };
    let icon_color = readable_accent_ink(look, surface, Color::TRANSPARENT, preferred_icon);
    let title_color = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let desc_color = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_muted);

    let leading = row()
        .key("notifications-test-feedback")
        .role("status")
        .grow(1.0)
        .shrink()
        .min_w(220.0)
        .gap(12.0)
        .items_center()
        .child(look.icon_el(feedback.icon, 16.0, icon_color))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(180.0)
                .gap(2.0)
                .child(
                    text(feedback.title)
                        .key("notifications-test-feedback-title")
                        .font(row_title_font(look))
                        .color(title_color)
                        .wrap(),
                )
                .child(
                    text(feedback.detail)
                        .key("notifications-test-feedback-detail")
                        .font(row_desc_font(look))
                        .color(desc_color)
                        .wrap(),
                ),
        );

    row()
        .key("notifications-test-feedback-row")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(13.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .child(leading)
        .child(send_test_button(look))
}

fn send_test_button(look: &KylverLook) -> El {
    let c = &look.kit.c;
    let fill = c.bg_accent;
    let ink = readable_body_ink(look, card_surface(look), fill, c.text_inverse);

    row()
        .key("notifications-send-test-btn")
        .role("button")
        .label("Send Test Notification")
        .min_h(32.0)
        .px(14.0)
        .py(6.0)
        .gap(7.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .hover(look.kit.alpha(fill, 0.88))
        .press(look.kit.alpha(fill, 0.78))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState| s.send_test_notification())
        .child(look.icon_el(IconName::Play, 13.0, ink))
        .child(
            text("Send Test Notification")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn matches_preview(query: &SearchQuery) -> bool {
    PREVIEW_META.matches(query) || ANCHOR_META.matches(query) || CARD_WIDTH_META.matches(query)
}

struct TimeoutSpec {
    key: &'static str,
    label: &'static str,
    secs: f64,
    range: Range,
    assign: fn(&mut kylver_services::NotificationsConfig, u32),
}

fn position_timing_card(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let range = Range::new(
        f64::from(MIN_NOTIFICATION_TIMEOUT_MS / 1000),
        f64::from(MAX_NOTIFICATION_TIMEOUT_MS / 1000),
        1.0,
    );
    let mut rows = Vec::new();

    if ANCHOR_META.matches(query) {
        rows.push(Some(anchor_row(state, look, menu_layer)));
    }
    if NORMAL_TIMEOUT_META.matches(query) {
        let ctrl = timeout_stepper(
            state,
            look,
            TimeoutSpec {
                key: "notifications-normal-timeout",
                label: "Normal urgency timeout",
                secs: f64::from(cfg.default_timeout_ms) / 1000.0,
                range,
                assign: |c, ms| c.default_timeout_ms = ms,
            },
        );
        rows.push(Some(compact_setting_row(
            look,
            "notifications-normal-timeout",
            "Normal urgency timeout",
            ctrl,
        )));
    }
    if LOW_TIMEOUT_META.matches(query) {
        let ctrl = timeout_stepper(
            state,
            look,
            TimeoutSpec {
                key: "notifications-low-timeout",
                label: "Low urgency timeout",
                secs: f64::from(cfg.low_timeout_ms) / 1000.0,
                range,
                assign: |c, ms| c.low_timeout_ms = ms,
            },
        );
        rows.push(Some(compact_setting_row(
            look,
            "notifications-low-timeout",
            "Low urgency timeout",
            ctrl,
        )));
    }

    group_card(look, rows).map(|card| card.grow(1.0))
}

fn timeout_stepper(state: &SettingsState, look: &KylverLook, spec: TimeoutSpec) -> El {
    let assign = spec.assign;
    keyed_number_stepper(
        state,
        look,
        spec.key.to_owned(),
        spec.label.to_owned(),
        spec.secs.round(),
        spec.range,
        "s",
        false,
        move |s, v, _| {
            let mut next = s.shell_config.notifications.clone();
            let ms = ((v.round().max(1.0) as u32) * 1000)
                .clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS);
            assign(&mut next, ms);
            s.set_notifications_config(next);
        },
    )
}

fn compact_setting_row(look: &KylverLook, key: &str, title: &str, control: El) -> El {
    let surface = card_surface(look);
    let title_ink = readable_body_ink(look, surface, Color::TRANSPARENT, look.kit.c.text_base);

    row()
        .key(format!("settings-row-{key}"))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(13.0)
        .flex_wrap()
        .gaps(8.0, look.space.md)
        .items_center()
        .child(
            text(title.to_owned())
                .key(format!("settings-row-title-{key}"))
                .font(row_title_font(look))
                .color(title_ink)
                .grow(1.0)
                .shrink()
                .min_w(120.0)
                .wrap(),
        )
        .child(control)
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
    compact_setting_row(look, "notifications-anchor", "Anchor corner", ctrl)
}

fn history_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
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
    group_card(look, rows)
}

fn history_limit_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = keyed_number_stepper(
        state,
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
        false,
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
            "20\u{2013}500 records. Turning off persistence keeps this limit.",
        )
        .indented(),
        ctrl,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_parser_handles_dnd_queued_and_unrelated_banners() {
        let dnd = parse_test_feedback(
            "Test notification silenced by Do Not Disturb (ID 7); saved to history, no toast shown.",
        )
        .expect("dnd feedback");
        assert_eq!(dnd.title, "Test silenced by Do Not Disturb");
        assert_eq!(
            dnd.detail,
            "Normal urgency \u{00B7} ID 7 saved to history. No toast was shown."
        );

        let queued = parse_test_feedback(
            "Test notification queued for toast display (ID 3); on-screen visibility is not confirmed.",
        )
        .expect("queued feedback");
        assert_eq!(queued.title, "Test notification queued");
        assert!(queued.detail.contains("ID 3"));

        assert!(parse_test_feedback("Reloaded shell.toml").is_none());
    }
}
