// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_services::{BatteryState, MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT};
use rune::{El, row, text};

use crate::controls::{
    BadgeTone, Range, RowSpec, badge_pill, battery_pill, card_surface, focus_parent_if_collapsed,
    group_card, keyed_slider_control, mono_font, option_row, readable_accent_ink,
    small_medium_font, switch_row,
};

use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState};

use super::{format_battery_state, format_duration_hm};

const BATTERY_STATUS_META: SearchMeta = SearchMeta::new(
    "power-battery-status",
    "Battery status",
    "Charging or discharging percentage, watts, and time remaining.",
    "power battery status charging discharging percentage watts time remaining",
);
const BATTERY_HEALTH_META: SearchMeta = SearchMeta::new(
    "power-battery-health",
    "Battery health",
    "Battery capacity, design capacity, wear, and energy in Wh.",
    "power battery health capacity design wear wh",
);
const CHARGE_LIMIT_META: SearchMeta = SearchMeta::new(
    "power-charge-limit",
    "Charge limit",
    "Limit maximum battery charge threshold for longevity.",
    "power battery charge limit threshold longevity cap percent",
);

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if !state.power_lock.power.battery.is_present {
        return false;
    }
    if BATTERY_STATUS_META.matches(query) || BATTERY_HEALTH_META.matches(query) {
        return true;
    }
    charge_limit_matches(state, query)
}

fn charge_limit_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    if !state.power_lock.charge_limit_supported {
        return false;
    }
    CHARGE_LIMIT_META.matches(query) || device_matches(state, query)
}

pub(super) fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if !state.power_lock.power.battery.is_present || !charge_limit_matches(state, query) {
        return Vec::new();
    }
    let pl = &state.power_lock;
    let (min_pct, max_pct) = resolve_charge_limit_bounds(
        pl.power.charge_limit.min_percent,
        pl.power.charge_limit.max_percent,
    );
    let clamped_pct = pl.charge_limit_pct.clamp(min_pct, max_pct);
    let enabled = pl.charge_limit_enabled;
    let current_value = if enabled {
        format!("{clamped_pct}%")
    } else {
        format!("{clamped_pct}% (Charge limit off)")
    };
    vec![
        SearchResult::from_spec(HitSpec {
            id: "power-charge-limit-pct".to_owned(),
            page: SettingsPage::PowerLock,
            destination: "Power & Lock \u{00B7} Battery & Health".into(),
            title: "Charge limit threshold".to_owned(),
            current_value,
            scroll_key: "settings-row-power-charge-limit-pct".to_owned(),
            focus_key: "power-charge-limit-pct-slider".to_owned(),
        })
        .with_parent(ParentDependency {
            label: "Charge limit",
            satisfied: enabled,
            state_label: on_off(enabled).into(),
            reason: "Turn on Charge limit to edit the threshold.".into(),
            scroll_key: "settings-row-power-charge-limit-enabled".to_owned(),
            focus_key: "settings-switch-power-charge-limit-enabled".to_owned(),
        }),
    ]
}

fn device_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .power_lock
        .power
        .charge_limit
        .device
        .as_deref()
        .is_some_and(|dev| query.matches_text(dev))
}

pub(super) fn section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !state.power_lock.power.battery.is_present {
        return None;
    }
    let mut rows = Vec::new();
    push_battery_basics(state, query, &mut rows);
    if charge_limit_matches(state, query) {
        charge_limit_rows(state, look, &mut rows);
    }
    group_card(look, rows)
}

fn push_battery_basics(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    if BATTERY_STATUS_META.matches(query) {
        rows.push(Some(status(state)));
    }
    if BATTERY_HEALTH_META.matches(query) {
        rows.push(Some(health(state)));
    }
}

fn status(state: &SettingsState) -> El {
    let look = &state.look;
    let pl = &state.power_lock;
    let bat = &pl.power.battery;
    let c = &look.kit.c;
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

    if let Some(time_text) = time_label(state, charging) {
        telemetry = telemetry.child(
            text(time_text)
                .key("power-battery-time")
                .font(small_medium_font(look))
                .color(c.text_muted),
        );
    }

    option_row(
        look,
        RowSpec::new(
            "power-battery-status",
            "Battery status",
            "Live charge percentage, power draw, and estimated runtime from UPower.",
        ),
        telemetry,
    )
}

fn time_label(state: &SettingsState, charging: bool) -> Option<String> {
    let bat = &state.power_lock.power.battery;
    if bat.state == BatteryState::Charging && bat.time_to_full > 0 {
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
    }
}

fn health(state: &SettingsState) -> El {
    let look = &state.look;
    let pl = &state.power_lock;
    let bat = &pl.power.battery;
    let c = &look.kit.c;
    let health_pct =
        compute_battery_health_pct(bat.capacity, bat.energy_full, bat.energy_full_design);
    let mut health_controls = row()
        .key("power-battery-health-controls")
        .gap(8.0)
        .items_center();

    if let Some(pct) = health_pct {
        health_controls = health_controls.child(health_pill(look, pct));
    } else {
        health_controls = health_controls.child(
            badge_pill(look, "Unknown", BadgeTone::Muted).key("power-battery-health-unknown"),
        );
    }

    if valid_energy(bat.energy_full) && valid_energy(bat.energy_full_design) {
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

    option_row(
        look,
        RowSpec::new(
            "power-battery-health",
            "Battery health",
            "Maximum full-charge capacity relative to original factory design capacity.",
        ),
        health_controls,
    )
}

fn health_pill(look: &KylverLook, pct: f64) -> El {
    let c = &look.kit.c;
    let (fill, border, preferred) = if pct >= 80.0 {
        (c.success.bg, c.success.border, c.success.fg)
    } else if pct >= 60.0 {
        (c.warning.bg, c.warning.border, c.warning.fg)
    } else {
        (c.danger.bg, c.danger.border, c.danger.fg)
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred);
    row()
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
        )
}

fn charge_limit_rows(state: &SettingsState, look: &KylverLook, rows: &mut Vec<Option<El>>) {
    let pl = &state.power_lock;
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
        |s, on, tx| {
            let pct = s.power_lock.charge_limit_pct;
            s.power_set_charge_limit(on, pct);
            if !on {
                let _ = focus_parent_if_collapsed(
                    tx,
                    "settings-switch-power-charge-limit-enabled",
                    &["power-charge-limit-pct"],
                );
            }
        },
    )));

    if !pl.charge_limit_enabled {
        return;
    }

    let slider_control = keyed_slider_control(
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
    let slider_desc =
        format!("Stop charging at {clamped_pct}% ({min_pct}%–{max_pct}% supported by hardware).");
    rows.push(Some(option_row(
        look,
        RowSpec::new(
            "power-charge-limit-pct",
            "Charge limit threshold",
            &slider_desc,
        )
        .indented(),
        slider_control,
    )));
}

fn valid_energy(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn compute_battery_health_pct(
    capacity: f64,
    energy_full: f64,
    energy_full_design: f64,
) -> Option<f64> {
    if capacity.is_finite() && capacity > 0.0 {
        return Some(capacity.clamp(0.0, 100.0));
    }
    if valid_energy(energy_full) && valid_energy(energy_full_design) {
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
