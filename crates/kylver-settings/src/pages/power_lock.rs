// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::KylverLook;
use rune::{El, Tx, col, row};

use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, RowSpec, badge_pill, group_card, option_row,
    section_heading, segmented_toggles_owned, shell_disabled_banner, switch_row,
};

use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::SearchResult;
use crate::state::SettingsState;

mod actions;
mod battery;
mod delay_picker;
mod format;
mod idle;
mod idle_model;
mod inhibitors;
mod lock_appearance;
mod lock_keys;

pub use format::{
    format_battery_state, format_duration_hm, format_idle_stage_duration,
    format_power_profile_label, idle_pipeline_ordering_warnings,
};
pub use idle_model::{IdleStage, SavedIdleDelays};

const TWO_COL_LOCK_BREAKPOINT: f32 = 720.0;
const STACK_SUMMARY_CONTROL_BREAKPOINT: f32 = 460.0;
const DEFAULT_DESKTOP_CONTENT_WIDTH: f32 = 1126.0;

pub const SEARCH_KEYWORDS: &str = "power lock lock screen profile balanced performance saver battery health charge limit threshold lid close clamshell ac power button idle actions pipeline dim screensaver dpms display off suspend sleep stay awake inhibitor lockscreen clock media blur volume mute playback brightness keybinds";

const POWER_PROFILE_META: SearchMeta = SearchMeta::new(
    "power-profile",
    "Power profile",
    "Switch system performance and energy efficiency via power-profiles-daemon.",
    "power profile balanced performance saver efficiency",
);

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

fn matches_lock_appearance(query: &SearchQuery) -> bool {
    lock_appearance::matches_appearance(query) || lock_appearance::matches_before_suspend(query)
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || POWER_PROFILE_META.matches(query)
        || profile_matches(state, query)
        || battery::matches_query(state, query)
        || actions::matches_query(query)
        || idle::matches_query(state, query)
        || matches_lock_appearance(query)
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

struct PowerPageCtx<'a> {
    state: &'a SettingsState,
    look: &'a KylverLook,
    query: &'a SearchQuery,
    content_width: f32,
    compact: bool,
}

impl<'a> PowerPageCtx<'a> {
    fn side_by_side_lock(&self) -> bool {
        !self.compact && self.content_width >= TWO_COL_LOCK_BREAKPOINT
    }

    fn show_inhibitors_in_more_options(&self) -> bool {
        self.query.is_empty() && !self.state.power_lock.active_inhibitors.is_empty()
    }
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    build_with_layout(state, DEFAULT_DESKTOP_CONTENT_WIDTH, false, menu_layer)
}

#[must_use]
pub fn build_with_layout(
    state: &SettingsState,
    content_width: f32,
    compact: bool,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let query = SearchQuery::parse(&state.search_query.text);
    if !matches_query(state, &query) {
        return Vec::new();
    }
    let ctx = PowerPageCtx {
        state,
        look: &state.look,
        query: &query,
        content_width,
        compact,
    };

    let mut out = Vec::new();
    let mut shell_banner_shown = false;
    append_battery_and_lid_section(&ctx, menu_layer, &mut shell_banner_shown, &mut out);
    append_idle_section(&ctx, menu_layer, &mut shell_banner_shown, &mut out);
    append_lock_groups(&ctx, &mut out);
    append_more_options_section(&ctx, menu_layer, &mut shell_banner_shown, &mut out);
    out
}

fn push_power_shell_banner(ctx: &PowerPageCtx<'_>, shown: &mut bool, out: &mut Vec<El>) {
    if !*shown && let Some(msg) = ctx.state.shell_disabled_message() {
        out.push(shell_disabled_banner(
            ctx.look,
            "power-shell-disabled-banner",
            msg,
        ));
        *shown = true;
    }
}

fn append_battery_and_lid_section(
    ctx: &PowerPageCtx<'_>,
    menu_layer: &mut Vec<El>,
    shell_banner_shown: &mut bool,
    out: &mut Vec<El>,
) {
    let stack_control = ctx.content_width < STACK_SUMMARY_CONTROL_BREAKPOINT;
    let mut rows: Vec<Option<El>> = Vec::new();
    let has_battery_row = battery::summary_row(ctx.state, ctx.look, ctx.query, stack_control)
        .map(|bat_row| rows.push(Some(bat_row)))
        .is_some();
    for lid_row in actions::lid_rows(ctx.state, ctx.query, stack_control, menu_layer) {
        rows.push(Some(lid_row));
    }
    if let Some(card) = group_card(ctx.look, rows) {
        let heading_title = if ctx.state.power_lock.power.battery.is_present {
            "BATTERY & LID"
        } else {
            "LID & POWER"
        };
        out.push(
            section_heading(ctx.look, heading_title, out.is_empty()).key("power-battery-heading"),
        );
        if has_battery_row {
            push_power_shell_banner(ctx, shell_banner_shown, out);
        }
        out.push(card.key("power-battery-card"));
    }
}

fn append_idle_section(
    ctx: &PowerPageCtx<'_>,
    menu_layer: &mut Vec<El>,
    shell_banner_shown: &mut bool,
    out: &mut Vec<El>,
) {
    let mut idle_ctx =
        idle::IdleLayoutCtx::new(ctx.state, ctx.query, ctx.content_width, ctx.compact);
    idle_ctx.first = out.is_empty();
    let card = idle::section(&idle_ctx, menu_layer);
    let has_stay_awake = idle::stay_awake_matches(ctx.query);
    let has_inhibitors = ctx.query.is_empty() && !ctx.state.power_lock.active_inhibitors.is_empty();
    if card.is_some() || has_stay_awake {
        out.push(idle::heading_row(&idle_ctx));
        if has_stay_awake || has_inhibitors {
            push_power_shell_banner(ctx, shell_banner_shown, out);
        }
    }
    if let Some(card) = card {
        out.push(card.key("power-idle-card"));
    }
}

fn append_lock_groups(ctx: &PowerPageCtx<'_>, out: &mut Vec<El>) {
    let appearance_card = lock_appearance::section(ctx.state, ctx.look, ctx.query);
    let keys_card = lock_keys::section(ctx.state, ctx.look, ctx.query);
    let (appearance_card, keys_card) = match (ctx.side_by_side_lock(), appearance_card, keys_card) {
        (true, Some(appearance), Some(keys)) => {
            out.push(lock_groups_row(ctx.look, out.is_empty(), appearance, keys));
            return;
        }
        (_, appearance, keys) => (appearance, keys),
    };

    if let Some(card) = appearance_card {
        out.push(
            section_heading(ctx.look, "LOCK SCREEN APPEARANCE", out.is_empty())
                .key("power-lock-heading"),
        );
        out.push(card.key("power-lock-card"));
    }
    if let Some(card) = keys_card {
        out.push(lock_keys_column(ctx.look, out.is_empty(), card));
    }
}

fn lock_groups_row(look: &KylverLook, first: bool, appearance: El, keys: El) -> El {
    let left = col()
        .key("power-lock-appearance-section")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(section_heading(look, "LOCK SCREEN APPEARANCE", first).key("power-lock-heading"))
        .child(appearance.key("power-lock-card"));
    let right = lock_keys_column(look, first, keys).grow(1.0).shrink();
    row()
        .key("power-lock-groups-row")
        .w_full()
        .min_w(0.0)
        .gap(20.0)
        .items_start()
        .child(left)
        .child(right)
}

fn lock_keys_column(look: &KylverLook, first: bool, card: El) -> El {
    col()
        .key("power-lock-keys-section")
        .w_full()
        .min_w(0.0)
        .child(
            section_heading(look, "KEYS ALLOWED WHILE LOCKED", first)
                .key("power-lock-keys-heading"),
        )
        .child(card.key("power-lock-keys-card"))
}

fn more_options_rows(ctx: &PowerPageCtx<'_>, menu_layer: &mut Vec<El>) -> (Vec<Option<El>>, bool) {
    let mut rows: Vec<Option<El>> = Vec::new();
    let mut has_live = false;
    if let Some(profile_row) = power_profile_row(ctx.state, ctx.look, ctx.query) {
        rows.push(Some(profile_row));
        has_live = true;
    }
    let detail_rows = battery::detail_rows(ctx.state, ctx.look, ctx.query);
    if !detail_rows.is_empty() {
        has_live = true;
    }
    rows.extend(detail_rows.into_iter().map(Some));
    if let Some(btn_row) = actions::power_button_row(ctx.state, ctx.query, menu_layer) {
        rows.push(Some(btn_row));
    }
    if lock_appearance::matches_before_suspend(ctx.query) {
        rows.push(Some(switch_row(
            ctx.look,
            lock_appearance::before_suspend_meta().row_spec(),
            ctx.state.shell_config.lock.lock_on_sleep,
            |s, on, _| s.set_lock_on_sleep(on),
        )));
    }
    if ctx.show_inhibitors_in_more_options() {
        rows.push(Some(inhibitors::section_row(
            ctx.state, ctx.look, ctx.query,
        )));
        has_live = true;
    }
    (rows, has_live)
}

fn append_more_options_section(
    ctx: &PowerPageCtx<'_>,
    menu_layer: &mut Vec<El>,
    shell_banner_shown: &mut bool,
    out: &mut Vec<El>,
) {
    let (rows, has_live) = more_options_rows(ctx, menu_layer);
    if let Some(card) = group_card(ctx.look, rows) {
        out.push(
            section_heading(ctx.look, "MORE POWER & LOCK OPTIONS", out.is_empty())
                .key("power-more-options-heading"),
        );
        if has_live {
            push_power_shell_banner(ctx, shell_banner_shown, out);
        }
        out.push(card.key("power-more-options-card"));
        return;
    }
    if let Some(card) = battery::charge_limit_search_section(ctx.state, ctx.look, ctx.query) {
        out.push(
            section_heading(ctx.look, "BATTERY & HEALTH", out.is_empty())
                .key("power-battery-health-heading"),
        );
        push_power_shell_banner(ctx, shell_banner_shown, out);
        out.push(card.key("power-battery-health-card"));
    }
}

fn power_profile_row(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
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
        let (desc, badge) = if state.is_shell_disabled() {
            (
                "Power profiles require Kylver Shell live service controls.",
                "Shell disabled",
            )
        } else {
            (
                "power-profiles-daemon is unavailable on this system.",
                "Unavailable",
            )
        };
        option_row(
            look,
            RowSpec::new("power-profile", "Power profile", desc).disabled(true),
            badge_pill(look, badge, BadgeTone::Muted),
        )
    };

    Some(row_el)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{BatteryState, IdleConfig, PowerTriggerAction};
    use kylver_shell_core::CpuPanelRuntime;
    use kylver_tokens::bundled_presets;
    use rune::{Color, FontSmoothing};

    use super::*;
    use crate::controls::{
        MIN_BODY_CONTRAST, card_surface, composite_srgb_over, linear_contrast_ratio,
        readable_body_ink,
    };
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn page_title_and_sidebar_label_are_power() {
        assert_eq!(SettingsPage::PowerLock.title(), "Power");
        let entry = crate::state::NAV_ENTRIES
            .iter()
            .find(|e| e.page == SettingsPage::PowerLock)
            .expect("Power nav entry");
        assert_eq!(entry.label, "Power");
    }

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

        let ordered = IdleConfig {
            screensaver_secs: 150,
            dpms_secs: 240,
            lock_secs: 300,
            suspend_secs: 900,
            ..IdleConfig::default()
        };
        assert!(idle_pipeline_ordering_warnings(&ordered).is_empty());

        let with_disabled = IdleConfig {
            screensaver_secs: 150,
            dpms_secs: 0,
            lock_secs: 300,
            suspend_secs: 0,
            ..IdleConfig::default()
        };
        assert!(idle_pipeline_ordering_warnings(&with_disabled).is_empty());

        let misordered = IdleConfig {
            screensaver_secs: 300,
            dpms_secs: 120,
            lock_secs: 180,
            suspend_secs: 90,
            ..IdleConfig::default()
        };
        let warnings = idle_pipeline_ordering_warnings(&misordered);
        assert_eq!(warnings.len(), 3);
        assert!(warnings[0].contains("Turn off display"));
        assert!(warnings[1].contains("Lock screen"));
        assert!(warnings[2].contains("Auto-suspend"));
    }

    #[test]
    fn laptop_vs_desktop_battery_section_and_mutations() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::PowerLock);

        assert!(state.power_lock.power.battery.is_present);
        assert!(state.power_lock.charge_limit_supported);
        let mut menu_layer = Vec::new();
        let laptop_els = build(&state, &mut menu_layer);
        assert_eq!(
            laptop_els.len(),
            7,
            "desktop-wide Power page renders heading+card pairs plus side-by-side lock row"
        );

        state.power_lock.power.battery.is_present = false;
        let desktop_els = build(&state, &mut menu_layer);
        assert_eq!(
            desktop_els.len(),
            7,
            "desktop without battery keeps lid close row and omits battery health"
        );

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

        state.set_idle_stage_enabled(IdleStage::Lock, false);
        assert_eq!(state.shell_config.idle.lock_secs, 0);
        assert_eq!(state.hardware_ops.saved_idle_delays.lock_secs, 300);
        state.set_idle_stage_enabled(IdleStage::Lock, true);
        assert_eq!(state.shell_config.idle.lock_secs, 300);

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

        for query in SEARCH_KEYWORDS.split_whitespace().chain([
            "power button",
            "lock screen",
            "charge limit",
            "bat0",
            "firefox",
        ]) {
            assert!(
                matches_search(&state, query),
                "Power (laptop + charge limit) must match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            let els = build(&state, &mut menu_layer);
            assert!(
                !els.is_empty(),
                "Power build() must render matching controls for `{query}`"
            );
        }

        assert_without_charge_limit(&mut state);
        assert_desktop_search(&mut state);

        assert!(!matches_search(&state, "zzzz-nonexistent-power-999"));
        state
            .search_query
            .replace_text("zzzz-nonexistent-power-999".to_owned());
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());
    }

    fn assert_without_charge_limit(state: &mut SettingsState) {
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
    fn power_page_text_contrast_passes_wcag_aa_across_bundled_presets() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let base_bg = look.transparency.opaque(look.kit.c.bg_base);
            let card_bg = composite_srgb_over(card_surface(&look), base_bg);
            let enabled_fill =
                composite_srgb_over(look.transparency.opaque(look.kit.c.bg_base), card_bg);

            let card_muted = readable_body_ink(
                &look,
                card_surface(&look),
                Color::TRANSPARENT,
                look.kit.c.text_muted,
            );
            assert!(
                linear_contrast_ratio(composite_srgb_over(card_muted, card_bg), card_bg)
                    >= MIN_BODY_CONTRAST
            );

            let enabled_picker_ink = readable_body_ink(
                &look,
                card_surface(&look),
                look.transparency.opaque(look.kit.c.bg_base),
                look.kit.c.text_base,
            );
            assert!(
                linear_contrast_ratio(
                    composite_srgb_over(enabled_picker_ink, enabled_fill),
                    enabled_fill
                ) >= MIN_BODY_CONTRAST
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

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step initial PowerLock frame")
            .expect("PowerLock frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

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
