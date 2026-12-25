// SPDX-License-Identifier: MIT

//! Power & Lock page — power profiles, battery telemetry & charge limit, lid/button actions,
//! 4-stage idle pipeline, and lock screen appearance.

use std::rc::Rc;

use kylver_kit::KylverLook;
use kylver_services::{BatteryState, IdleConfig};
use rune::{El, Tx, col};

use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, RowSpec, badge_pill, group_card, option_row,
    section_heading, segmented_toggles_owned, switch_row,
};

use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::SearchResult;
use crate::state::SettingsState;

mod actions;
mod battery;
mod idle;
mod lock_keys;

/// Searchable keywords for global settings search across the Power & Lock page.
pub const SEARCH_KEYWORDS: &str = "power lock lock screen profile balanced performance saver battery health charge limit threshold lid close clamshell ac power button idle pipeline dim screensaver dpms display off suspend sleep stay awake inhibitor lockscreen clock media blur volume mute playback brightness keybinds";

const POWER_PROFILE_META: SearchMeta = SearchMeta::new(
    "power-profile",
    "Power profile",
    "Switch system performance and energy efficiency via power-profiles-daemon.",
    "power profile balanced performance saver efficiency",
);
const SHOW_CLOCK_META: SearchMeta = SearchMeta::new(
    "power-lock-show-clock",
    "Show clock",
    "Display the digital clock and date on the built-in lock screen.",
    "power lock lock screen lockscreen appearance show clock time date",
);
const SHOW_MEDIA_META: SearchMeta = SearchMeta::new(
    "power-lock-show-media",
    "Show media controls",
    "Display MPRIS now-playing metadata and playback controls while locked.",
    "power lock lock screen lockscreen appearance show media controls mpris player",
);
const BLUR_WALLPAPER_META: SearchMeta = SearchMeta::new(
    "power-lock-blur-wallpaper",
    "Blur wallpaper",
    "Apply a soft blur over the desktop wallpaper behind the lock screen.",
    "power lock lockscreen appearance blur wallpaper background",
);
const LOCK_BEFORE_SUSPEND_META: SearchMeta = SearchMeta::new(
    "power-lock-before-suspend",
    "Lock before suspend",
    "Automatically lock and censor the session before entering system suspend.",
    "power lock lockscreen before suspend sleep prepare security",
);

const LOCK_METAS: &[SearchMeta] = &[
    SHOW_CLOCK_META,
    SHOW_MEDIA_META,
    BLUR_WALLPAPER_META,
    LOCK_BEFORE_SUSPEND_META,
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
    let mut hits = battery::search_hits(state, query);
    hits.extend(idle::search_hits(state, query));
    hits
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || POWER_PROFILE_META.matches(query)
        || profile_matches(state, query)
        || battery::matches_query(state, query)
        || actions::matches_query(query)
        || idle::matches_query(state, query)
        || LOCK_METAS.iter().any(|meta| meta.matches(query))
        || lock_keys::matches_query(query)
}

fn profile_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .power_lock
        .power
        .power_profiles
        .profiles
        .iter()
        .any(|p| {
            let label = format_power_profile_label(p);
            query.matches_fields(&[p.as_str(), label.as_str()])
        })
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    if !matches_query(state, &query) {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut section = |title: &str, heading: &'static str, key: &'static str, card: Option<El>| {
        if let Some(card) = card {
            out.push(section_heading(look, title, out.is_empty()).key(heading));
            out.push(card.key(key));
        }
    };
    section(
        "POWER PROFILE",
        "power-profile-heading",
        "power-profile-card",
        power_profile_section(state, look, &query),
    );
    section(
        "BATTERY & HEALTH",
        "power-battery-heading",
        "power-battery-card",
        battery::section(state, look, &query),
    );
    section(
        "POWER BUTTON & LID ACTIONS",
        "power-actions-heading",
        "power-actions-card",
        actions::section(state, look, &query, menu_layer),
    );
    section(
        "IDLE PIPELINE",
        "power-idle-heading",
        "power-idle-card",
        idle::section(state, look, &query),
    );
    section(
        "LOCK SCREEN APPEARANCE",
        "power-lock-heading",
        "power-lock-card",
        lock_appearance_section(state, look, &query),
    );
    if let Some(card) = lock_keys::section(state, look, &query) {
        out.push(
            col()
                .key("power-lock-keys-section")
                .w_full()
                .min_w(0.0)
                .child(
                    section_heading(look, "LOCK SCREEN KEY PERMISSIONS", out.is_empty())
                        .key("power-lock-keys-heading"),
                )
                .child(card.key("power-lock-keys-card")),
        );
    }
    out
}

/// Formats a `power-profiles-daemon` profile slug (`"power-saver"`, `"balanced"`, `"performance"`)
/// into a human-friendly UI label.
#[must_use]
pub fn format_power_profile_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "power-saver" | "power_saver" | "powersaver" => "Power Saver".to_owned(),
        "balanced" => "Balanced".to_owned(),
        "performance" => "Performance".to_owned(),
        other => other
            .split(['-', '_'])
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        let mut word = first.to_uppercase().to_string();
                        word.push_str(chars.as_str());
                        word
                    }
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Formats a battery charge/discharge state into a short human-readable label.
#[must_use]
pub const fn format_battery_state(state: BatteryState) -> &'static str {
    match state {
        BatteryState::Charging => "Charging",
        BatteryState::Discharging => "Discharging",
        BatteryState::Empty => "Empty",
        BatteryState::FullyCharged => "Fully Charged",
        BatteryState::PendingCharge => "Pending Charge",
        BatteryState::PendingDischarge => "Pending Discharge",
        BatteryState::Unknown => "Unknown",
    }
}

/// Formats a positive duration in seconds into a compact hours/minutes string (e.g. `"3h 20m"`).
#[must_use]
pub fn format_duration_hm(secs: u64) -> String {
    if secs < 60 {
        return "<1m".to_owned();
    }
    let total_mins = (secs + 30) / 60;
    let hours = total_mins / 60;
    let mins = total_mins % 60;
    match (hours, mins) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// Formats an idle pipeline stage timeout in seconds (`0` -> `"Disabled"`, `150` -> `"2m 30s"`).
#[must_use]
pub fn format_idle_stage_duration(secs: u64) -> String {
    if secs == 0 {
        return "Disabled".to_owned();
    }
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem_secs = secs % 60;
    let mut parts = Vec::with_capacity(3);
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if rem_secs > 0 {
        parts.push(format!("{rem_secs}s"));
    }
    parts.join(" ")
}

/// Inspects an [`IdleConfig`] and returns gentle, non-blocking warning messages when a later
/// non-zero stage is scheduled earlier than an upstream non-zero stage.
#[must_use]
pub fn idle_pipeline_ordering_warnings(idle: &IdleConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    if triggers_early(idle.screensaver_secs, idle.dpms_secs) {
        warnings.push(format!(
            "Display Power Off ({}) triggers before Dim Screen ({}).",
            format_idle_stage_duration(idle.dpms_secs),
            format_idle_stage_duration(idle.screensaver_secs)
        ));
    }
    if triggers_early(idle.screensaver_secs, idle.lock_secs) {
        warnings.push(format!(
            "Lock Screen ({}) triggers before Dim Screen ({}).",
            format_idle_stage_duration(idle.lock_secs),
            format_idle_stage_duration(idle.screensaver_secs)
        ));
    }
    if triggers_early(idle.lock_secs, idle.suspend_secs) {
        warnings.push(format!(
            "Auto-Suspend ({}) triggers before Lock Screen ({}).",
            format_idle_stage_duration(idle.suspend_secs),
            format_idle_stage_duration(idle.lock_secs)
        ));
    }
    warnings
}

fn triggers_early(first: u64, next: u64) -> bool {
    first > 0 && next > 0 && next < first
}

fn power_profile_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let profiles = &state.power_lock.power.power_profiles;
    let profile_dynamic_match = !query.is_empty() && profile_matches(state, query);

    if !POWER_PROFILE_META.matches(query) && !profile_dynamic_match {
        return None;
    }

    let row_el = if profiles.available && !profiles.profiles.is_empty() {
        let choices: Vec<OwnedSegmentChoice> = profiles
            .profiles
            .iter()
            .map(|slug| {
                let slug_owned = slug.clone();
                let label = format_power_profile_label(slug);
                let active = profiles.active_profile.eq_ignore_ascii_case(slug);
                let handler: PickHandler = Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    s.power_set_profile(&slug_owned);
                });
                (label, active, handler)
            })
            .collect();
        let control = segmented_toggles_owned(look, "power-profile-toggle", choices);
        option_row(look, POWER_PROFILE_META.row_spec(), control)
    } else {
        option_row(
            look,
            RowSpec::new(
                "power-profile",
                "Power profile",
                "power-profiles-daemon is unavailable on this system.",
            )
            .disabled(true),
            badge_pill(look, "Unavailable", BadgeTone::Muted),
        )
    };

    group_card(look, vec![Some(row_el)])
}

fn lock_appearance_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let lock = &state.shell_config.lock;
    let mut rows = Vec::new();

    if SHOW_CLOCK_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SHOW_CLOCK_META.row_spec(),
            lock.show_clock,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.show_clock = on),
        )));
    }

    if SHOW_MEDIA_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SHOW_MEDIA_META.row_spec(),
            lock.show_media_widget,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.show_media_widget = on),
        )));
    }

    if BLUR_WALLPAPER_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            BLUR_WALLPAPER_META.row_spec(),
            lock.blur_wallpaper,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.blur_wallpaper = on),
        )));
    }

    if LOCK_BEFORE_SUSPEND_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            LOCK_BEFORE_SUSPEND_META.row_spec(),
            lock.lock_on_sleep,
            |s, on, _| s.set_lock_on_sleep(on),
        )));
    }

    group_card(look, rows)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{BatteryState, IdleConfig, PowerTriggerAction};
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn formatting_and_idle_ordering_warning_helpers() {
        assert_eq!(format_power_profile_label("power-saver"), "Power Saver");
        assert_eq!(format_power_profile_label("balanced"), "Balanced");
        assert_eq!(format_power_profile_label("performance"), "Performance");
        assert_eq!(format_power_profile_label("custom-mode"), "Custom Mode");

        assert_eq!(format_battery_state(BatteryState::Charging), "Charging");
        assert_eq!(
            format_battery_state(BatteryState::Discharging),
            "Discharging"
        );
        assert_eq!(
            format_battery_state(BatteryState::FullyCharged),
            "Fully Charged"
        );

        assert_eq!(format_duration_hm(45), "<1m");
        assert_eq!(format_duration_hm(1800), "30m");
        assert_eq!(format_duration_hm(3600), "1h");
        assert_eq!(format_duration_hm(12_000), "3h 20m");

        assert_eq!(format_idle_stage_duration(0), "Disabled");
        assert_eq!(format_idle_stage_duration(150), "2m 30s");
        assert_eq!(format_idle_stage_duration(240), "4m");
        assert_eq!(format_idle_stage_duration(3600), "1h");
        assert_eq!(format_idle_stage_duration(5430), "1h 30m 30s");

        // Monotonic pipeline produces zero warnings.
        let ordered = IdleConfig {
            screensaver_secs: 150,
            dpms_secs: 240,
            lock_secs: 300,
            suspend_secs: 900,
            ..IdleConfig::default()
        };
        assert!(idle_pipeline_ordering_warnings(&ordered).is_empty());

        // Disabled (0) stages do not trigger ordering warnings.
        let with_disabled = IdleConfig {
            screensaver_secs: 150,
            dpms_secs: 0,
            lock_secs: 300,
            suspend_secs: 0,
            ..IdleConfig::default()
        };
        assert!(idle_pipeline_ordering_warnings(&with_disabled).is_empty());

        // Misordered DPMS, Lock, and Suspend trigger distinct non-blocking warnings.
        let misordered = IdleConfig {
            screensaver_secs: 300,
            dpms_secs: 120,
            lock_secs: 180,
            suspend_secs: 90,
            ..IdleConfig::default()
        };
        let warnings = idle_pipeline_ordering_warnings(&misordered);
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].contains("Display Power Off"));
        assert!(warnings[1].contains("Lock Screen"));
        assert!(warnings[2].contains("Auto-Suspend"));
    }

    #[test]
    fn laptop_vs_desktop_battery_section_and_mutations() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::PowerLock);

        // Laptop fixture has battery + charge limit -> renders all 6 sections
        // (5 heading+card pairs + 1 grouped lock-keys section).
        assert!(state.power_lock.power.battery.is_present);
        assert!(state.power_lock.charge_limit_supported);
        let mut menu_layer = Vec::new();
        let laptop_els = build(&state, &mut menu_layer);
        assert_eq!(
            laptop_els.len(),
            11,
            "laptop Power & Lock page must render all 6 sections"
        );

        // Desktop without battery omits BATTERY & HEALTH cleanly -> 5 sections.
        state.power_lock.power.battery.is_present = false;
        let desktop_els = build(&state, &mut menu_layer);
        assert_eq!(
            desktop_els.len(),
            9,
            "desktop without battery must omit BATTERY & HEALTH cleanly"
        );

        // Restore laptop state and exercise profile, charge limit, lid/button, idle, lock mutations.
        state.refresh_power_lock();
        state.power_set_profile("performance");
        assert_eq!(
            state.power_lock.power.power_profiles.active_profile,
            "performance"
        );

        state.power_set_charge_limit(true, 85);
        assert!(state.power_lock.charge_limit_enabled);
        assert_eq!(state.power_lock.charge_limit_pct, 85);

        state.power_set_stay_awake(true);
        assert!(state.power_lock.stay_awake);

        state.update_shell_config(|cfg| {
            cfg.power.lid_close_battery = PowerTriggerAction::Lock;
            cfg.power.lid_close_ac = PowerTriggerAction::Nothing;
            cfg.power.power_button = PowerTriggerAction::Suspend;
            cfg.lock.show_clock = false;
            cfg.lock.show_media_widget = false;
            cfg.lock.blur_wallpaper = false;
            cfg.lock.lock_on_sleep = false;
        });
        state.set_screensaver_timeout_secs(120);
        state.set_dpms_timeout_secs(180);
        state.set_lock_timeout_secs(240);
        state.set_suspend_timeout_secs(600);

        assert_eq!(
            state.shell_config.power.lid_close_battery,
            PowerTriggerAction::Lock
        );
        assert_eq!(
            state.shell_config.power.lid_close_ac,
            PowerTriggerAction::Nothing
        );
        assert_eq!(
            state.shell_config.power.power_button,
            PowerTriggerAction::Suspend
        );
        assert_eq!(state.shell_config.idle.screensaver_secs, 120);
        assert_eq!(state.shell_config.idle.dpms_secs, 180);
        assert_eq!(state.shell_config.idle.lock_secs, 240);
        assert_eq!(state.shell_config.idle.suspend_secs, 600);
        assert!(!state.shell_config.lock.show_clock);
        assert!(!state.shell_config.lock.show_media_widget);
        assert!(!state.shell_config.lock.blur_wallpaper);
        assert!(!state.shell_config.lock.lock_on_sleep);
    }

    #[test]
    fn search_keywords_all_render_matching_sections() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::PowerLock);

        // 1. Laptop with battery and charge limit: every keyword and multi-word phrase matches and
        //    renders matching controls.
        for query in SEARCH_KEYWORDS.split_whitespace().chain([
            "power button",
            "lock screen",
            "charge limit",
            "bat0",
            "firefox",
        ]) {
            assert!(
                matches_search(&state, query),
                "Power & Lock (laptop + charge limit) must match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            let els = build(&state, &mut menu_layer);
            assert!(
                !els.is_empty(),
                "Power & Lock build() must render matching controls for `{query}`"
            );
        }

        assert_without_charge_limit(&mut state);
        assert_desktop_search(&mut state);

        // 4. Unrelated query returns false and empty build.
        assert!(!matches_search(&state, "zzzz-nonexistent-power-999"));
        state
            .search_query
            .replace_text("zzzz-nonexistent-power-999".to_owned());
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());
    }

    fn assert_without_charge_limit(state: &mut SettingsState) {
        // 2. Laptop with battery but WITHOUT charge limit: battery/health match, charge-limit
        //    keywords and device do not, and matches_search agrees 100% with build().
        state.power_lock.charge_limit_supported = false;
        for query in ["battery", "health", "power button", "lock screen", "dpms"] {
            assert!(
                matches_search(state, query),
                "laptop without charge limit must match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(!build(state, &mut menu_layer).is_empty());
        }
        for query in ["charge", "limit", "threshold", "charge limit", "bat0"] {
            assert!(
                !matches_search(state, query),
                "laptop without charge limit must NOT match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(build(state, &mut menu_layer).is_empty());
        }
        for word in SEARCH_KEYWORDS.split_whitespace() {
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert_eq!(
                matches_search(state, word),
                !build(state, &mut menu_layer).is_empty(),
                "search consistency mismatch on laptop-without-limit for `{word}`"
            );
        }
    }

    fn assert_desktop_search(state: &mut SettingsState) {
        // 3. Desktop without battery: battery-health and charge-limit queries return false
        //    and build empty, while "battery" still matches the visible lid-close-on-battery row.
        state.power_lock.power.battery.is_present = false;
        state.power_lock.charge_limit_supported = true;
        assert!(matches_search(state, "battery"));
        state.search_query.replace_text("battery".to_owned());
        let mut menu_layer = Vec::new();
        assert!(!build(state, &mut menu_layer).is_empty());
        for query in [
            "battery health",
            "health",
            "charge",
            "limit",
            "threshold",
            "charge limit",
            "bat0",
        ] {
            assert!(
                !matches_search(state, query),
                "desktop without battery must NOT match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(build(state, &mut menu_layer).is_empty());
        }
        for query in [
            "power button",
            "lock screen",
            "dpms",
            "suspend",
            "stay awake",
            "blur",
        ] {
            assert!(
                matches_search(state, query),
                "desktop without battery must match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(!build(state, &mut menu_layer).is_empty());
        }
        for word in SEARCH_KEYWORDS.split_whitespace() {
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert_eq!(
                matches_search(state, word),
                !build(state, &mut menu_layer).is_empty(),
                "search consistency mismatch on desktop for `{word}`"
            );
        }
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_power_lock_page() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::PowerLock);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for PowerLock");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        // 1. Laptop with battery, charge limit enabled, and ordered idle pipeline.
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step initial PowerLock frame")
            .expect("PowerLock frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        // 2. Toggle ordering warning ON + disable charge limit + charging with stale time_to_empty.
        let _ = rt.update_state(|s, _| {
            s.power_lock.charge_limit_enabled = false;
            s.power_lock.power.battery.state = BatteryState::Charging;
            s.power_lock.power.battery.time_to_full = 0;
            s.power_lock.power.battery.time_to_empty = 7200;
            s.shell_config.idle.screensaver_secs = 300;
            s.shell_config.idle.dpms_secs = 120;
            true
        });
        let commit_warn = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step warning PowerLock frame")
            .expect("warning PowerLock frame commit");
        assert!(commit_warn.instance_count > 10);
        rt.on_frame_done(commit_warn.slot_idx, commit_warn.frame_seq);

        // 3. Desktop-without-battery + unavailable profiles + clear ordering warning + open menu.
        let _ = rt.update_state(|s, _| {
            s.power_lock.power.battery.is_present = false;
            s.power_lock.power.power_profiles.available = false;
            s.shell_config.idle.screensaver_secs = 150;
            s.shell_config.idle.dpms_secs = 300;
            s.open_choice = Some("power-button-action".to_owned());
            true
        });
        let commit2 = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step desktop PowerLock frame")
            .expect("desktop PowerLock frame commit");
        assert!(commit2.instance_count > 10);
        rt.on_frame_done(commit2.slot_idx, commit2.frame_seq);
    }
}
