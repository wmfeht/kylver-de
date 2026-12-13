//! Power & Lock page — power profiles, battery telemetry & charge limit, lid/button actions,
//! 4-stage idle pipeline, and lock screen appearance.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{
    BatteryState, IdleConfig, LidCloseAction, MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT,
    PowerButtonAction, PowerTriggerAction,
};
use rune::{El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, DISABLED_OPACITY, OwnedSegmentChoice, PickHandler, Range,
    RowSpec, badge_pill, battery_pill, card_surface, choice_menu, control_border, group_card,
    keyed_slider_control, mono_font, option_row, panel_border, readable_accent_ink, row_desc_font,
    section_heading, segmented_toggles_owned, small_medium_font, switch_row,
};
use crate::state::SettingsState;

/// Always-available searchable keywords for Power & Lock settings present on both desktops and
/// laptops.
const ALWAYS_SEARCH_KEYWORDS: &str = "power lock lock screen profile balanced performance saver lid close clamshell ac power button idle pipeline dim screensaver dpms display off suspend sleep stay awake inhibitor lockscreen clock media blur";

/// Battery and health keywords active only when a battery is physically present.
const BATTERY_SEARCH_KEYWORDS: &str =
    "battery health capacity design wear wh watts charging discharging remaining";

/// Charge-limit keywords active only when a battery is present and charge limiting is supported.
const CHARGE_LIMIT_SEARCH_KEYWORDS: &str = "charge limit threshold longevity cap";

/// Searchable keywords for global settings search across the Power & Lock page.
pub const SEARCH_KEYWORDS: &str = "power lock lock screen profile balanced performance saver battery health charge limit threshold lid close clamshell ac power button idle pipeline dim screensaver dpms display off suspend sleep stay awake inhibitor lockscreen clock media blur";

/// Returns `true` if `needle` (already lowercased) matches any visible setting, power profile,
/// battery capability, or active idle inhibitor on the Power & Lock page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || ALWAYS_SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let pl = &state.power_lock;
    if pl.power.battery.is_present && BATTERY_SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    if pl.power.battery.is_present
        && pl.charge_limit_supported
        && (CHARGE_LIMIT_SEARCH_KEYWORDS.contains(needle)
            || pl
                .power
                .charge_limit
                .device
                .as_deref()
                .is_some_and(|dev| dev.to_ascii_lowercase().contains(needle)))
    {
        return true;
    }
    if pl.power.power_profiles.profiles.iter().any(|p| {
        p.to_ascii_lowercase().contains(needle)
            || format_power_profile_label(p)
                .to_ascii_lowercase()
                .contains(needle)
    }) {
        return true;
    }
    pl.active_inhibitors.iter().any(|inh| {
        inh.app.to_ascii_lowercase().contains(needle)
            || inh.reason.to_ascii_lowercase().contains(needle)
    })
}

/// Builds visible Power & Lock page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = power_profile_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "POWER PROFILE", first).key("power-profile-heading"));
        first = false;
        out.push(card.key("power-profile-card"));
    }

    if state.power_lock.power.battery.is_present
        && let Some(card) = battery_health_section(state, look, &needle, &matches)
    {
        out.push(section_heading(look, "BATTERY & HEALTH", first).key("power-battery-heading"));
        first = false;
        out.push(card.key("power-battery-card"));
    }

    if let Some(card) = button_lid_section(state, look, &matches, menu_layer) {
        out.push(
            section_heading(look, "POWER BUTTON & LID ACTIONS", first).key("power-actions-heading"),
        );
        first = false;
        out.push(card.key("power-actions-card"));
    }

    if let Some(card) = idle_pipeline_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "IDLE PIPELINE", first).key("power-idle-heading"));
        first = false;
        out.push(card.key("power-idle-card"));
    }

    if let Some(card) = lock_appearance_section(state, look, &matches) {
        out.push(section_heading(look, "LOCK SCREEN APPEARANCE", first).key("power-lock-heading"));
        out.push(card.key("power-lock-card"));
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
    if idle.screensaver_secs > 0 && idle.dpms_secs > 0 && idle.dpms_secs < idle.screensaver_secs {
        warnings.push(format!(
            "Display Power Off ({}) triggers before Dim Screen ({}).",
            format_idle_stage_duration(idle.dpms_secs),
            format_idle_stage_duration(idle.screensaver_secs)
        ));
    }
    if idle.screensaver_secs > 0 && idle.lock_secs > 0 && idle.lock_secs < idle.screensaver_secs {
        warnings.push(format!(
            "Lock Screen ({}) triggers before Dim Screen ({}).",
            format_idle_stage_duration(idle.lock_secs),
            format_idle_stage_duration(idle.screensaver_secs)
        ));
    }
    if idle.lock_secs > 0 && idle.suspend_secs > 0 && idle.suspend_secs < idle.lock_secs {
        warnings.push(format!(
            "Auto-Suspend ({}) triggers before Lock Screen ({}).",
            format_idle_stage_duration(idle.suspend_secs),
            format_idle_stage_duration(idle.lock_secs)
        ));
    }
    warnings
}

const fn lid_action_label(action: PowerTriggerAction) -> &'static str {
    match action {
        PowerTriggerAction::Suspend => "Suspend",
        PowerTriggerAction::Lock => "Lock",
        PowerTriggerAction::Nothing => "Do Nothing",
        PowerTriggerAction::Shutdown => "Shutdown",
        PowerTriggerAction::Hibernate => "Hibernate",
        PowerTriggerAction::Ask => "Ask",
    }
}

const fn power_button_label(action: PowerTriggerAction) -> &'static str {
    match action {
        PowerTriggerAction::Ask => "Ask",
        PowerTriggerAction::Lock => "Lock",
        PowerTriggerAction::Suspend => "Suspend",
        PowerTriggerAction::Shutdown => "Shutdown",
        PowerTriggerAction::Nothing => "Do Nothing",
        PowerTriggerAction::Hibernate => "Hibernate",
    }
}

const fn trigger_to_lid_close_action(action: PowerTriggerAction) -> LidCloseAction {
    match action {
        PowerTriggerAction::Lock => LidCloseAction::LockOnly,
        PowerTriggerAction::Nothing => LidCloseAction::Ignore,
        PowerTriggerAction::Suspend
        | PowerTriggerAction::Hibernate
        | PowerTriggerAction::Shutdown
        | PowerTriggerAction::Ask => LidCloseAction::LockAndSuspend,
    }
}

const fn trigger_to_power_button_action(action: PowerTriggerAction) -> PowerButtonAction {
    match action {
        PowerTriggerAction::Ask => PowerButtonAction::ShowPowerMenu,
        PowerTriggerAction::Lock => PowerButtonAction::Lock,
        PowerTriggerAction::Suspend | PowerTriggerAction::Hibernate => PowerButtonAction::Suspend,
        PowerTriggerAction::Shutdown => PowerButtonAction::Shutdown,
        PowerTriggerAction::Nothing => PowerButtonAction::Ignore,
    }
}

fn power_profile_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let profiles = &state.power_lock.power.power_profiles;
    let profile_dynamic_match = !needle.is_empty()
        && profiles.profiles.iter().any(|p| {
            p.to_ascii_lowercase().contains(needle)
                || format_power_profile_label(p)
                    .to_ascii_lowercase()
                    .contains(needle)
        });

    if !matches("power profile balanced performance saver efficiency") && !profile_dynamic_match {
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
        option_row(
            look,
            RowSpec::new(
                "power-profile",
                "Power profile",
                "Switch system performance and energy efficiency via power-profiles-daemon.",
            ),
            control,
        )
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

fn battery_health_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let pl = &state.power_lock;
    let bat = &pl.power.battery;
    let c = &look.kit.c;
    let mut rows = Vec::new();

    if matches("power battery status charging discharging percentage watts time remaining") {
        let pct_u8 = if bat.percentage.is_finite() {
            bat.percentage.round().clamp(0.0, 100.0) as u8
        } else {
            0
        };
        let charging = bat.state.is_charging_or_full();
        let state_tone = match bat.state {
            BatteryState::Charging | BatteryState::FullyCharged => BadgeTone::Accent,
            BatteryState::Empty => BadgeTone::Danger,
            _ => BadgeTone::Muted,
        };

        let mut telemetry = row()
            .key("power-battery-telemetry")
            .gap(8.0)
            .items_center()
            .child(battery_pill(look, pct_u8, charging).key("power-battery-pill"))
            .child(
                badge_pill(look, format_battery_state(bat.state), state_tone)
                    .key("power-battery-state-pill"),
            );

        if bat.energy_rate.is_finite() && bat.energy_rate > 0.05 {
            telemetry = telemetry.child(
                text(format!("{:.1} W", bat.energy_rate))
                    .key("power-battery-watts")
                    .font(mono_font(look))
                    .color(c.text_muted),
            );
        }

        let time_label = if bat.state == BatteryState::Charging && bat.time_to_full > 0 {
            Some(format!(
                "{} to full",
                format_duration_hm(bat.time_to_full as u64)
            ))
        } else if !charging && bat.time_to_empty > 0 {
            Some(format!(
                "{} left",
                format_duration_hm(bat.time_to_empty as u64)
            ))
        } else {
            None
        };
        if let Some(time_text) = time_label {
            telemetry = telemetry.child(
                text(time_text)
                    .key("power-battery-time")
                    .font(small_medium_font(look))
                    .color(c.text_muted),
            );
        }

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-battery-status",
                "Battery status",
                "Live charge percentage, power draw, and estimated runtime from UPower.",
            ),
            telemetry,
        )));
    }

    if matches("power battery health capacity design wear wh") {
        let health_pct =
            compute_battery_health_pct(bat.capacity, bat.energy_full, bat.energy_full_design);
        let mut health_controls = row()
            .key("power-battery-health-controls")
            .gap(8.0)
            .items_center();

        if let Some(pct) = health_pct {
            let (fill, border, preferred) = if pct >= 80.0 {
                (c.success.bg, c.success.border, c.success.fg)
            } else if pct >= 60.0 {
                (c.warning.bg, c.warning.border, c.warning.fg)
            } else {
                (c.danger.bg, c.danger.border, c.danger.fg)
            };
            let ink = readable_accent_ink(look, card_surface(look), fill, preferred);
            let pill = row()
                .key("power-battery-health-pill")
                .px(8.0)
                .py(2.0)
                .items_center()
                .radius(look.round(999.0).min(10.0))
                .fill(fill)
                .border(1.0, border)
                .child(
                    text(format!("{:.0}%", pct.round()))
                        .font(small_medium_font(look))
                        .color(ink),
                );
            health_controls = health_controls.child(pill);
        } else {
            health_controls = health_controls.child(
                badge_pill(look, "Unknown", BadgeTone::Muted).key("power-battery-health-unknown"),
            );
        }

        if bat.energy_full.is_finite()
            && bat.energy_full > 0.0
            && bat.energy_full_design.is_finite()
            && bat.energy_full_design > 0.0
        {
            health_controls = health_controls.child(
                text(format!(
                    "{:.1} / {:.1} Wh",
                    bat.energy_full, bat.energy_full_design
                ))
                .key("power-battery-energy-wh")
                .font(mono_font(look))
                .color(c.text_muted),
            );
        }

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-battery-health",
                "Battery health",
                "Maximum full-charge capacity relative to original factory design capacity.",
            ),
            health_controls,
        )));
    }

    let device_match = !needle.is_empty()
        && pl
            .power
            .charge_limit
            .device
            .as_deref()
            .is_some_and(|dev| dev.to_ascii_lowercase().contains(needle));
    if pl.charge_limit_supported
        && (matches("power battery charge limit threshold longevity cap percent") || device_match)
    {
        let (min_pct, max_pct) = resolve_charge_limit_bounds(
            pl.power.charge_limit.min_percent,
            pl.power.charge_limit.max_percent,
        );
        let clamped_pct = pl.charge_limit_pct.clamp(min_pct, max_pct);
        let desc = match pl.power.charge_limit.device.as_deref() {
            Some(dev) if !dev.is_empty() => format!(
                "Stop charging {dev} at the configured threshold to preserve long-term battery health."
            ),
            _ => "Stop charging at the configured threshold to preserve long-term battery health."
                .to_owned(),
        };

        rows.push(Some(switch_row(
            look,
            RowSpec::new("power-charge-limit-enabled", "Charge limit", &desc),
            pl.charge_limit_enabled,
            |s, on, _| {
                let pct = s.power_lock.charge_limit_pct;
                s.power_set_charge_limit(on, pct);
            },
        )));

        let mut slider_control = keyed_slider_control(
            state,
            look,
            "power-charge-limit-pct".to_owned(),
            "Charge limit threshold".to_owned(),
            f64::from(clamped_pct),
            Range::new(f64::from(min_pct), f64::from(max_pct), 5.0),
            "%",
            move |s, v, _| {
                let pct = v.round().clamp(f64::from(min_pct), f64::from(max_pct)) as u8;
                let enabled = s.power_lock.charge_limit_enabled;
                s.power_set_charge_limit(enabled, pct);
            },
        );
        if !pl.charge_limit_enabled {
            slider_control = slider_control.layer_opacity(DISABLED_OPACITY);
        }
        let slider_desc = format!(
            "Stop charging at {clamped_pct}% ({min_pct}%–{max_pct}% supported by hardware)."
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-charge-limit-pct",
                "Charge limit threshold",
                &slider_desc,
            )
            .indented()
            .disabled(!pl.charge_limit_enabled),
            slider_control,
        )));
    }

    group_card(look, rows)
}

fn compute_battery_health_pct(
    capacity: f64,
    energy_full: f64,
    energy_full_design: f64,
) -> Option<f64> {
    if capacity.is_finite() && capacity > 0.0 {
        return Some(capacity.clamp(0.0, 100.0));
    }
    if energy_full.is_finite()
        && energy_full > 0.0
        && energy_full_design.is_finite()
        && energy_full_design > 0.0
    {
        return Some((energy_full / energy_full_design * 100.0).clamp(0.0, 100.0));
    }
    None
}

fn resolve_charge_limit_bounds(raw_min: u8, raw_max: u8) -> (u8, u8) {
    let min = if (MIN_CHARGE_LIMIT_PERCENT..MAX_CHARGE_LIMIT_PERCENT).contains(&raw_min) {
        raw_min
    } else {
        MIN_CHARGE_LIMIT_PERCENT
    };
    let max = if raw_max > min && raw_max <= MAX_CHARGE_LIMIT_PERCENT {
        raw_max
    } else {
        MAX_CHARGE_LIMIT_PERCENT
    };
    (min, max)
}

fn button_lid_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let power_cfg = &state.shell_config.power;
    let mut rows = Vec::new();

    const LID_CHOICES: [PowerTriggerAction; 4] = [
        PowerTriggerAction::Suspend,
        PowerTriggerAction::Lock,
        PowerTriggerAction::Nothing,
        PowerTriggerAction::Shutdown,
    ];

    if matches("power lid close battery clamshell suspend lock shutdown nothing") {
        let current = power_cfg.lid_close_battery;
        let options: Vec<ChoiceOption> = LID_CHOICES
            .into_iter()
            .map(|action| {
                ChoiceOption::new(lid_action_label(action), current == action, move |s, _| {
                    s.update_shell_config(|cfg| {
                        cfg.power.lid_close_battery = action;
                        cfg.lock.lid_close_action = trigger_to_lid_close_action(action);
                    });
                })
            })
            .collect();
        let control = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("power-lid-close-battery"),
                title: Cow::Borrowed("Lid close on battery"),
                current: lid_action_label(current).to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-lid-close-battery",
                "Lid close on battery",
                "Action triggered when closing the laptop lid while running on battery.",
            ),
            control,
        )));
    }

    if matches("power lid close ac plugged clamshell suspend lock shutdown nothing") {
        let current = power_cfg.lid_close_ac;
        let options: Vec<ChoiceOption> = LID_CHOICES
            .into_iter()
            .map(|action| {
                ChoiceOption::new(lid_action_label(action), current == action, move |s, _| {
                    s.update_shell_config(|cfg| {
                        cfg.power.lid_close_ac = action;
                    });
                })
            })
            .collect();
        let control = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("power-lid-close-ac"),
                title: Cow::Borrowed("Lid close on AC"),
                current: lid_action_label(current).to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-lid-close-ac",
                "Lid close on AC",
                "Action triggered when closing the laptop lid while connected to AC power.",
            ),
            control,
        )));
    }

    if matches("power button key hardware ask menu lock suspend shutdown nothing") {
        const BUTTON_CHOICES: [PowerTriggerAction; 5] = [
            PowerTriggerAction::Ask,
            PowerTriggerAction::Lock,
            PowerTriggerAction::Suspend,
            PowerTriggerAction::Shutdown,
            PowerTriggerAction::Nothing,
        ];
        let current = power_cfg.power_button;
        let options: Vec<ChoiceOption> = BUTTON_CHOICES
            .into_iter()
            .map(|action| {
                ChoiceOption::new(
                    power_button_label(action),
                    current == action,
                    move |s, _| {
                        s.update_shell_config(|cfg| {
                            cfg.power.power_button = action;
                            cfg.lock.power_button_action = trigger_to_power_button_action(action);
                        });
                    },
                )
            })
            .collect();
        let control = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("power-button-action"),
                title: Cow::Borrowed("Power button"),
                current: power_button_label(current).to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-button-action",
                "Power button",
                "Action triggered when pressing the hardware power button.",
            ),
            control,
        )));
    }

    group_card(look, rows)
}

fn idle_pipeline_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let pl = &state.power_lock;
    let idle = &state.shell_config.idle;
    let c = &look.kit.c;
    let mut rows = Vec::new();

    let inhibitor_match = !needle.is_empty()
        && pl.active_inhibitors.iter().any(|inh| {
            inh.app.to_ascii_lowercase().contains(needle)
                || inh.reason.to_ascii_lowercase().contains(needle)
        });

    if matches("power idle stay awake inhibit inhibitor caffeine sleep") || inhibitor_match {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "power-stay-awake",
                "Stay awake",
                "Inhibit automatic screen dimming, display power-off, locking, and suspend.",
            ),
            pl.stay_awake,
            |s, on, _| s.power_set_stay_awake(on),
        )));

        if !pl.active_inhibitors.is_empty() {
            let count = pl.active_inhibitors.len();
            let count_label = if count == 1 {
                "1 active inhibitor".to_owned()
            } else {
                format!("{count} active inhibitors")
            };
            let fill = look.kit.alpha(c.bg_accent, 0.14);
            let border = look.kit.alpha(c.bg_accent, 0.40);
            let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);

            let mut badges = row().gap(6.0).items_center().child(
                row()
                    .key("power-inhibitor-count-pill")
                    .px(8.0)
                    .py(2.0)
                    .items_center()
                    .radius(look.round(999.0).min(10.0))
                    .fill(fill)
                    .border(1.0, border)
                    .child(text(count_label).font(small_medium_font(look)).color(ink)),
            );

            for (idx, inh) in pl.active_inhibitors.iter().take(4).enumerate() {
                let label = if inh.reason.trim().is_empty() {
                    inh.app.clone()
                } else {
                    format!("{} · {}", inh.app, inh.reason)
                };
                badges = badges.child(
                    row()
                        .key(format!("power-inhibitor-app-{idx}"))
                        .px(8.0)
                        .py(2.0)
                        .items_center()
                        .radius(look.round(999.0).min(10.0))
                        .fill(look.fill.muted)
                        .border(1.0, panel_border(look))
                        .child(
                            text(label)
                                .font(small_medium_font(look))
                                .color(c.text_muted),
                        ),
                );
            }

            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    "power-active-inhibitors",
                    "Active app inhibitors",
                    "Applications currently holding org.freedesktop.ScreenSaver inhibit leases.",
                )
                .indented(),
                badges,
            )));
        }
    }

    if matches("power idle pipeline dim screensaver dpms display off lock suspend sleep timeout") {
        rows.push(Some(idle_progression_row(look, idle)));
    }

    if matches("power idle pipeline dim screen screensaver timeout seconds") {
        let dim_desc = if idle.screensaver_secs == 0 {
            "Dim display brightness after inactivity (currently Disabled; 0 = Disabled).".to_owned()
        } else {
            format!(
                "Dim display brightness after {} of inactivity (0 = Disabled).",
                format_idle_stage_duration(idle.screensaver_secs)
            )
        };
        let slider = keyed_slider_control(
            state,
            look,
            "power-idle-dim-secs".to_owned(),
            "Dim screen".to_owned(),
            idle.screensaver_secs as f64,
            Range::new(0.0, 3600.0, 15.0),
            "s",
            |s, v, _| s.set_screensaver_timeout_secs(v.round().max(0.0) as u64),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new("power-idle-dim-secs", "Dim screen", &dim_desc),
            slider,
        )));
    }

    if matches("power idle pipeline dpms display power off blank timeout seconds") {
        let dpms_desc = if idle.dpms_secs == 0 {
            "Turn displays off via DPMS after inactivity (currently Disabled; 0 = Disabled)."
                .to_owned()
        } else {
            format!(
                "Turn displays off via DPMS after {} of inactivity (0 = Disabled).",
                format_idle_stage_duration(idle.dpms_secs)
            )
        };
        let slider = keyed_slider_control(
            state,
            look,
            "power-idle-dpms-secs".to_owned(),
            "Display power off (DPMS)".to_owned(),
            idle.dpms_secs as f64,
            Range::new(0.0, 3600.0, 15.0),
            "s",
            |s, v, _| s.set_dpms_timeout_secs(v.round().max(0.0) as u64),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "power-idle-dpms-secs",
                "Display power off (DPMS)",
                &dpms_desc,
            ),
            slider,
        )));
    }

    if matches("power idle pipeline lock screen timeout seconds") {
        let lock_desc = if idle.lock_secs == 0 {
            "Lock the session automatically after inactivity (currently Disabled; 0 = Disabled)."
                .to_owned()
        } else {
            format!(
                "Lock the session automatically after {} of inactivity (0 = Disabled).",
                format_idle_stage_duration(idle.lock_secs)
            )
        };
        let slider = keyed_slider_control(
            state,
            look,
            "power-idle-lock-secs".to_owned(),
            "Lock screen".to_owned(),
            idle.lock_secs as f64,
            Range::new(0.0, 7200.0, 30.0),
            "s",
            |s, v, _| s.set_lock_timeout_secs(v.round().max(0.0) as u64),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new("power-idle-lock-secs", "Lock screen", &lock_desc),
            slider,
        )));
    }

    if matches("power idle pipeline auto suspend sleep timeout seconds") {
        let suspend_desc = if idle.suspend_secs == 0 {
            "Suspend the system automatically after inactivity (currently Disabled; 0 = Disabled)."
                .to_owned()
        } else {
            format!(
                "Suspend the system automatically after {} of inactivity (0 = Disabled).",
                format_idle_stage_duration(idle.suspend_secs)
            )
        };
        let slider = keyed_slider_control(
            state,
            look,
            "power-idle-suspend-secs".to_owned(),
            "Auto-suspend".to_owned(),
            idle.suspend_secs as f64,
            Range::new(0.0, 14_400.0, 60.0),
            "s",
            |s, v, _| s.set_suspend_timeout_secs(v.round().max(0.0) as u64),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new("power-idle-suspend-secs", "Auto-suspend", &suspend_desc),
            slider,
        )));

        if pl.power.battery.is_present {
            rows.push(Some(switch_row(
                look,
                RowSpec::new(
                    "power-idle-suspend-battery-only",
                    "Auto-suspend only on battery",
                    "Skip automatic idle suspend while connected to AC power.",
                )
                .indented()
                .disabled(idle.suspend_secs == 0),
                idle.suspend_on_battery_only,
                |s, on, _| s.set_suspend_on_battery_only(on),
            )));
        }
    }

    group_card(look, rows)
}

fn idle_progression_row(look: &KylverLook, idle: &IdleConfig) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let stages = [
        ("Dim", idle.screensaver_secs),
        ("Display Off", idle.dpms_secs),
        ("Lock", idle.lock_secs),
        ("Suspend", idle.suspend_secs),
    ];

    let active_fill = kit.alpha(c.bg_accent, 0.16);
    let active_border = kit.alpha(c.bg_accent, 0.45);
    let active_ink = readable_accent_ink(look, card_surface(look), active_fill, c.text_accent);

    let mut strip = row()
        .key("power-idle-progression-strip")
        .gap(6.0)
        .items_center();

    for (idx, (stage_label, secs)) in stages.iter().enumerate() {
        if idx > 0 {
            strip = strip.child(
                text("\u{2192}")
                    .key(format!("power-idle-stage-arrow-{idx}"))
                    .font(small_medium_font(look))
                    .color(c.text_muted),
            );
        }
        let enabled = *secs > 0;
        let pill_text = if enabled {
            format!("{stage_label} {}", format_idle_stage_duration(*secs))
        } else {
            format!("{stage_label} Off")
        };
        let mut pill = row()
            .key(format!("power-idle-stage-{idx}"))
            .px(8.0)
            .py(3.0)
            .items_center()
            .radius(look.round(999.0).min(10.0))
            .fill(if enabled {
                active_fill
            } else {
                look.fill.muted
            })
            .border(
                1.0,
                if enabled {
                    active_border
                } else {
                    control_border(look)
                },
            )
            .child(
                text(pill_text)
                    .font(small_medium_font(look))
                    .color(if enabled { active_ink } else { c.text_muted }),
            );
        if !enabled {
            pill = pill.layer_opacity(DISABLED_OPACITY);
        }
        strip = strip.child(pill);
    }

    let mut container = col()
        .key("power-idle-progression-row")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .child(
            text("Idle progression")
                .key("power-idle-progression-label")
                .font(small_medium_font(look))
                .color(c.text_muted),
        )
        .child(strip);

    let warnings = idle_pipeline_ordering_warnings(idle);
    if !warnings.is_empty() {
        let warn_ink = readable_accent_ink(look, card_surface(look), c.warning.bg, c.warning.fg);
        container = container.child(
            row()
                .key("power-idle-order-warning")
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .items_center()
                .radius(look.round(8.0))
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .child(look.icon_el(IconName::Warning, 14.0, warn_ink))
                .child(
                    text(warnings.join(" "))
                        .font(row_desc_font(look))
                        .color(warn_ink)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    container
}

fn lock_appearance_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let lock = &state.shell_config.lock;
    let mut rows = Vec::new();

    if matches("power lock lock screen lockscreen appearance show clock time date") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "power-lock-show-clock",
                "Show clock",
                "Display the digital clock and date on the built-in lock screen.",
            ),
            lock.show_clock,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.show_clock = on),
        )));
    }

    if matches("power lock lock screen lockscreen appearance show media controls mpris player") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "power-lock-show-media",
                "Show media controls",
                "Display MPRIS now-playing metadata and playback controls while locked.",
            ),
            lock.show_media_widget,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.show_media_widget = on),
        )));
    }

    if matches("power lock lockscreen appearance blur wallpaper background") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "power-lock-blur-wallpaper",
                "Blur wallpaper",
                "Apply a soft blur over the desktop wallpaper behind the lock screen.",
            ),
            lock.blur_wallpaper,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.blur_wallpaper = on),
        )));
    }

    if matches("power lock lockscreen before suspend sleep prepare security") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "power-lock-before-suspend",
                "Lock before suspend",
                "Automatically lock and censor the session before entering system suspend.",
            ),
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

        // Laptop fixture has battery + charge limit -> renders all 5 sections (10 elements).
        assert!(state.power_lock.power.battery.is_present);
        assert!(state.power_lock.charge_limit_supported);
        let mut menu_layer = Vec::new();
        let laptop_els = build(&state, &mut menu_layer);
        assert_eq!(
            laptop_els.len(),
            10,
            "laptop Power & Lock page must render 5 heading+card sections"
        );

        // Desktop without battery omits BATTERY & HEALTH cleanly -> 4 sections (8 elements).
        state.power_lock.power.battery.is_present = false;
        let desktop_els = build(&state, &mut menu_layer);
        assert_eq!(
            desktop_els.len(),
            8,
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

        // 2. Laptop with battery but WITHOUT charge limit: battery/health match, charge-limit
        //    keywords and device do not, and matches_search agrees 100% with build().
        state.power_lock.charge_limit_supported = false;
        for query in ["battery", "health", "power button", "lock screen", "dpms"] {
            assert!(
                matches_search(&state, query),
                "laptop without charge limit must match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(!build(&state, &mut menu_layer).is_empty());
        }
        for query in ["charge", "limit", "threshold", "charge limit", "bat0"] {
            assert!(
                !matches_search(&state, query),
                "laptop without charge limit must NOT match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(build(&state, &mut menu_layer).is_empty());
        }
        for word in SEARCH_KEYWORDS.split_whitespace() {
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert_eq!(
                matches_search(&state, word),
                !build(&state, &mut menu_layer).is_empty(),
                "search consistency mismatch on laptop-without-limit for `{word}`"
            );
        }

        // 3. Desktop without battery: battery, health, and charge-limit queries all return false
        //    and build empty, while always-available queries match and render.
        state.power_lock.power.battery.is_present = false;
        state.power_lock.charge_limit_supported = true;
        for query in [
            "battery",
            "health",
            "charge",
            "limit",
            "threshold",
            "charge limit",
            "bat0",
        ] {
            assert!(
                !matches_search(&state, query),
                "desktop without battery must NOT match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(build(&state, &mut menu_layer).is_empty());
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
                matches_search(&state, query),
                "desktop without battery must match `{query}`"
            );
            state.search_query.replace_text(query.to_owned());
            let mut menu_layer = Vec::new();
            assert!(!build(&state, &mut menu_layer).is_empty());
        }
        for word in SEARCH_KEYWORDS.split_whitespace() {
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert_eq!(
                matches_search(&state, word),
                !build(&state, &mut menu_layer).is_empty(),
                "search consistency mismatch on desktop for `{word}`"
            );
        }

        // 4. Unrelated query returns false and empty build.
        assert!(!matches_search(&state, "zzzz-nonexistent-power-999"));
        state
            .search_query
            .replace_text("zzzz-nonexistent-power-999".to_owned());
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());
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
