// SPDX-License-Identifier: MIT

use kylver_services::notifications::MAX_NOTIFICATION_HISTORY_LIMIT;
use kylver_services::{MAX_OSD_BOTTOM_MARGIN, MAX_OSD_TIMEOUT_MS};

use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off, stepper_focus_key};
use crate::state::{SettingsPage, SettingsState};

pub const SEARCH_KEYWORDS: &str = "notifications toasts dbus org.freedesktop.notifications test preview inline anchor corner top-right top-center top-left bottom-right bottom-center bottom-left stack layout decks per-app flat max visible card width timeout normal low urgency hover pause fullscreen quiet critical dnd do not disturb sound chime audio history persist limit muted apps osd hud on-screen display bottom margin speaker volume microphone mic display brightness keyboard backlight layout caps lock num lock power profile night light reset";

pub(super) const SERVICE_STATUS_META: SearchMeta = SearchMeta::new(
    "notifications-service-status",
    "Do Not Disturb",
    "Silence normal and low urgency notifications.",
    "notifications toasts dbus org.freedesktop.notifications ownership service daemon active standby dnd do not disturb status",
);
pub(super) const SEND_TEST_META: SearchMeta = SearchMeta::new(
    "notifications-send-test",
    "Test notification delivery",
    "Submit a normal-urgency test request through the notification service and report whether a toast was queued or silenced.",
    "send test notification delivery request toast",
);
pub(super) const PREVIEW_META: SearchMeta = SearchMeta::new(
    "notifications-toast-preview",
    "Toast preview",
    "Inline appearance preview reflecting position, width, and active theme even when delivery is silenced.",
    "preview inline sample toast appearance position size width theme anchor",
);
pub(super) const ANCHOR_META: SearchMeta = SearchMeta::new(
    "notifications-anchor",
    "Anchor corner",
    "Screen corner or edge where notification toasts appear.",
    "anchor corner position top-right top-center top-left bottom-right bottom-center bottom-left",
);
pub(super) const STACK_LAYOUT_META: SearchMeta = SearchMeta::new(
    "notifications-stack-layout",
    "Stack layout",
    "Grouping mode for active notification toasts: collapsible per-app decks or flat chronological list.",
    "stack layout grouping per-app collapsible decks flat chronological",
);
pub(super) const MAX_VISIBLE_META: SearchMeta = SearchMeta::new(
    "notifications-max-visible",
    "Max visible toasts",
    "Maximum toast cards displayed simultaneously.",
    "max visible toasts stack limit count",
);
pub(super) const CARD_WIDTH_META: SearchMeta = SearchMeta::new(
    "notifications-card-width",
    "Card width",
    "Notification toast card width in logical pixels.",
    "card width pixels size toast",
);
pub(super) const NORMAL_TIMEOUT_META: SearchMeta = SearchMeta::new(
    "notifications-normal-timeout",
    "Normal urgency timeout",
    "Default auto-dismiss duration for standard notifications (1\u{2013}30 s).",
    "normal urgency default timeout expiry duration seconds",
);
pub(super) const LOW_TIMEOUT_META: SearchMeta = SearchMeta::new(
    "notifications-low-timeout",
    "Low urgency timeout",
    "Expiry duration in seconds for low-urgency notifications.",
    "low urgency timeout expiry duration seconds",
);
pub(super) const PAUSE_HOVER_META: SearchMeta = SearchMeta::new(
    "notifications-pause-on-hover",
    "Pause timers on hover",
    "Freeze expiry countdowns while the pointer hovers over any toast card.",
    "pause timers on hover countdown freeze",
);
pub(super) const QUIET_FULLSCREEN_META: SearchMeta = SearchMeta::new(
    "notifications-quiet-on-fullscreen",
    "Silence during fullscreen",
    "Suppress non-critical toast popups while the focused monitor has a fullscreen window.",
    "silence during fullscreen quiet games video",
);
pub(super) const CRITICAL_DND_META: SearchMeta = SearchMeta::new(
    "notifications-critical-bypasses-dnd",
    "Critical alerts bypass DND",
    "Allow critical-urgency notifications to surface even while Do Not Disturb is active.",
    "critical alerts bypass dnd do not disturb urgent",
);
pub(super) const SOUND_ENABLED_META: SearchMeta = SearchMeta::new(
    "notifications-sound-enabled",
    "Notification chime sound",
    "Play a subtle system alert chime when audible notifications arrive.",
    "notification chime sound alert audio playback",
);
pub(super) const PERSIST_HISTORY_META: SearchMeta = SearchMeta::new(
    "notifications-persist-history",
    "Persist notification history",
    "Keep notifications across shell restarts.",
    "persist notification history save disk center",
);
pub(super) const HISTORY_LIMIT_META: SearchMeta = SearchMeta::new(
    "notifications-history-limit",
    "History limit",
    "20\u{2013}500 records. Turning off persistence keeps this limit.",
    "notification history limit count capacity",
);
pub(super) const MUTED_APPS_META: SearchMeta = SearchMeta::new(
    "notifications-muted-apps",
    "Muted apps",
    "Silence or block notifications per app and unmute muted apps.",
    "muted apps silence block per-app unmute notification center",
);
pub(super) const RESET_META: SearchMeta = SearchMeta::new(
    "notifications-reset-defaults",
    "Reset Notifications defaults",
    "Restore notification settings to factory defaults.",
    "reset notifications defaults factory restore",
);

pub(super) const OSD_TIMEOUT_META: SearchMeta = SearchMeta::new(
    "notifications-osd-timeout",
    "Auto-dismiss timeout",
    "How long the OSD pill stays visible after the last update (200\u{2013}10000 ms).",
    "osd hud on-screen display timeout auto-dismiss duration ms",
);
pub(super) const OSD_BOTTOM_MARGIN_META: SearchMeta = SearchMeta::new(
    "notifications-osd-bottom-margin",
    "Bottom margin",
    "Distance from the bottom edge of the monitor (12\u{2013}300 px).",
    "osd hud on-screen display bottom margin offset position px",
);
pub(super) const OSD_SHOW_VOLUME_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-volume",
    "Speaker volume",
    "Show OSD feedback when default output volume or mute state changes.",
    "osd hud on-screen display speaker volume output mute",
);
pub(super) const OSD_SHOW_MIC_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-mic",
    "Microphone volume",
    "Show OSD feedback when default microphone volume or mute state changes.",
    "osd hud on-screen display microphone mic input mute",
);
pub(super) const OSD_SHOW_BRIGHTNESS_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-brightness",
    "Display brightness",
    "Show OSD feedback when display backlight brightness changes.",
    "osd hud on-screen display brightness backlight monitor",
);
pub(super) const OSD_SHOW_KBD_BRIGHTNESS_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-kbd-brightness",
    "Keyboard brightness",
    "Show OSD feedback when keyboard backlight brightness changes.",
    "osd hud on-screen display keyboard brightness backlight",
);
pub(super) const OSD_SHOW_KBD_LAYOUT_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-kbd-layout",
    "Keyboard layout",
    "Show OSD feedback when the active XKB keyboard layout changes.",
    "osd hud on-screen display keyboard layout xkb language",
);
pub(super) const OSD_SHOW_LOCK_KEYS_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-lock-keys",
    "Caps Lock & Num Lock",
    "Show OSD feedback when Caps Lock or Num Lock toggles.",
    "osd hud on-screen display caps lock num lock keys",
);
pub(super) const OSD_SHOW_POWER_PROFILE_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-power-profile",
    "Power profile",
    "Show OSD feedback when the active power profile changes.",
    "osd hud on-screen display power profile performance balanced saver",
);
pub(super) const OSD_SHOW_NIGHT_LIGHT_META: SearchMeta = SearchMeta::new(
    "notifications-osd-show-night-light",
    "Night Light",
    "Show OSD feedback when Night Light state or warmth changes.",
    "osd hud on-screen display night light warmth kelvin color temperature",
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
    OSD_TIMEOUT_META,
    OSD_BOTTOM_MARGIN_META,
    OSD_SHOW_VOLUME_META,
    OSD_SHOW_MIC_META,
    OSD_SHOW_BRIGHTNESS_META,
    OSD_SHOW_KBD_BRIGHTNESS_META,
    OSD_SHOW_KBD_LAYOUT_META,
    OSD_SHOW_LOCK_KEYS_META,
    OSD_SHOW_POWER_PROFILE_META,
    OSD_SHOW_NIGHT_LIGHT_META,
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
    push_osd_hits(state, query, &mut hits);
    hits
}

fn push_osd_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let osd = &state.shell_config.osd;
    if OSD_TIMEOUT_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: OSD_TIMEOUT_META.id.to_owned(),
            page: SettingsPage::Notifications,
            destination: "Notifications \u{00B7} On-Screen Display (HUD)".into(),
            title: OSD_TIMEOUT_META.label.to_owned(),
            current_value: format!("{} ms", osd.timeout_ms),
            scroll_key: "settings-row-notifications-osd-timeout".to_owned(),
            focus_key: stepper_focus_key(
                "notifications-osd-timeout",
                f64::from(osd.timeout_ms),
                f64::from(MAX_OSD_TIMEOUT_MS),
            ),
        }));
    }
    if OSD_BOTTOM_MARGIN_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: OSD_BOTTOM_MARGIN_META.id.to_owned(),
            page: SettingsPage::Notifications,
            destination: "Notifications \u{00B7} On-Screen Display (HUD)".into(),
            title: OSD_BOTTOM_MARGIN_META.label.to_owned(),
            current_value: format!("{} px", osd.bottom_margin),
            scroll_key: "settings-row-notifications-osd-bottom-margin".to_owned(),
            focus_key: stepper_focus_key(
                "notifications-osd-bottom-margin",
                f64::from(osd.bottom_margin),
                f64::from(MAX_OSD_BOTTOM_MARGIN),
            ),
        }));
    }
    let switches = [
        (OSD_SHOW_VOLUME_META, osd.show_volume),
        (OSD_SHOW_MIC_META, osd.show_mic),
        (OSD_SHOW_BRIGHTNESS_META, osd.show_brightness),
        (OSD_SHOW_KBD_BRIGHTNESS_META, osd.show_kbd_brightness),
        (OSD_SHOW_KBD_LAYOUT_META, osd.show_kbd_layout),
        (OSD_SHOW_LOCK_KEYS_META, osd.show_lock_keys),
        (OSD_SHOW_POWER_PROFILE_META, osd.show_power_profile),
        (OSD_SHOW_NIGHT_LIGHT_META, osd.show_night_light),
    ];
    for (meta, enabled) in switches {
        if meta.matches(query) {
            hits.push(SearchResult::from_spec(HitSpec {
                id: meta.id.to_owned(),
                page: SettingsPage::Notifications,
                destination: "Notifications \u{00B7} On-Screen Display (HUD)".into(),
                title: meta.label.to_owned(),
                current_value: on_off(enabled).to_owned(),
                scroll_key: format!("settings-row-{}", meta.id),
                focus_key: format!("settings-switch-{}", meta.id),
            }));
        }
    }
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
