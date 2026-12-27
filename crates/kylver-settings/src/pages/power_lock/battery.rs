// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{
    BatterySnapshot, BatteryState, ChargeLimitSnapshot, MAX_CHARGE_LIMIT_PERCENT,
    MIN_CHARGE_LIMIT_PERCENT,
};
use rune::{Color, El, col, row, text};

use crate::controls::{
    BadgeTone, Range, RowSpec, badge_pill, card_surface, focus_parent_if_collapsed, group_card,
    keyed_slider_control, mono_font, option_row, readable_accent_ink, readable_body_ink,
    row_desc_font, row_title_font, small_medium_font, switch_control, switch_row,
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
    let (min_pct, max_pct) = resolve_charge_limit_bounds(&pl.power.charge_limit);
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
            destination: "Power \u{00B7} Battery & Health".into(),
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

pub(super) fn summary_row(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    stack_control: bool,
) -> Option<El> {
    if !state.power_lock.power.battery.is_present {
        return None;
    }
    let show_row = BATTERY_STATUS_META.matches(query)
        || (query.is_empty() || charge_limit_matches(state, query));
    if !show_row {
        return None;
    }
    Some(battery_summary(state, look, stack_control))
}

pub(super) fn detail_rows(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Vec<El> {
    if !state.power_lock.power.battery.is_present {
        return Vec::new();
    }
    let mut rows = Vec::new();
    if BATTERY_HEALTH_META.matches(query) {
        rows.push(health(state));
    }
    if charge_limit_matches(state, query) && state.power_lock.charge_limit_enabled {
        rows.push(charge_limit_threshold_row(state, look));
    }
    rows
}

fn battery_summary(state: &SettingsState, look: &KylverLook, stack_control: bool) -> El {
    let pl = &state.power_lock;
    let bat = &pl.power.battery;
    let c = &look.kit.c;
    let pct_u8 = battery_percentage(bat);
    let charging = bat.state.is_charging_or_full();
    let muted_ink = readable_body_ink(look, card_surface(look), Color::TRANSPARENT, c.text_muted);

    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(if stack_control { 0.0 } else { 180.0 })
        .gap(2.0)
        .child(
            text(format!("Battery \u{00B7} {pct_u8}%"))
                .key("settings-row-title-power-battery-status")
                .font(row_title_font(look))
                .color(c.text_base)
                .truncate(),
        )
        .child(
            text(battery_subtitle(bat))
                .key("power-battery-subtitle")
                .font(row_desc_font(look))
                .color(muted_ink)
                .wrap(),
        );

    let leading = row()
        .gap(14.0)
        .items_center()
        .child(row().w(20.0).center().child(look.icon_el(
            battery_icon(bat, charging),
            16.0,
            muted_ink,
        )))
        .child(copy);

    if stack_control {
        return col()
            .key("settings-row-power-battery-status")
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(14.0)
            .gap(10.0)
            .child(leading.w_full().min_w(0.0))
            .children(pl.charge_limit_supported.then(|| {
                row()
                    .w_full()
                    .min_w(0.0)
                    .justify_end()
                    .child(charge_limit_toggle_control(state, look, muted_ink))
            }));
    }

    let mut container = row()
        .key("settings-row-power-battery-status")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .flex_wrap()
        .gaps(10.0, 20.0)
        .items_center()
        .child(leading.grow(1.0).shrink().min_w(200.0));

    if pl.charge_limit_supported {
        container = container.child(charge_limit_toggle_control(state, look, muted_ink));
    }

    container
}

fn charge_limit_toggle_control(state: &SettingsState, look: &KylverLook, muted_ink: Color) -> El {
    let pl = &state.power_lock;
    let (min_pct, max_pct) = resolve_charge_limit_bounds(&pl.power.charge_limit);
    let clamped_pct = pl.charge_limit_pct.clamp(min_pct, max_pct);
    let toggle_label = format!("Limit charge to {clamped_pct}%");
    let label_ink = if pl.charge_limit_enabled {
        look.kit.c.text_base
    } else {
        muted_ink
    };
    row()
        .key("settings-row-power-charge-limit-enabled")
        .gap(12.0)
        .items_center()
        .child(
            text(toggle_label.clone())
                .font(row_desc_font(look))
                .color(label_ink)
                .a11y_hidden(),
        )
        .child(switch_control(
            look,
            "settings-switch-power-charge-limit-enabled".to_owned(),
            &toggle_label,
            pl.charge_limit_enabled,
            false,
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
        ))
}

fn battery_percentage(bat: &BatterySnapshot) -> u8 {
    if bat.percentage.is_finite() {
        bat.percentage.round().clamp(0.0, 100.0) as u8
    } else {
        0
    }
}

fn battery_icon(bat: &BatterySnapshot, charging: bool) -> IconName {
    if charging {
        IconName::BatteryCharging
    } else if battery_percentage(bat) <= 30 {
        IconName::BatteryLow
    } else {
        IconName::Battery
    }
}

fn battery_subtitle(bat: &BatterySnapshot) -> String {
    let charging = bat.state.is_charging_or_full();
    let state_label = format_battery_state(bat.state);
    let mut parts = Vec::with_capacity(2);
    if bat.energy_rate.is_finite() && bat.energy_rate > 0.05 {
        parts.push(format!("{state_label} at {:.1} W", bat.energy_rate));
    } else {
        parts.push(state_label.to_owned());
    }
    if let Some(time_text) = time_label(bat, charging) {
        parts.push(time_text);
    }
    parts.join(" \u{00B7} ")
}

fn time_label(bat: &BatterySnapshot, charging: bool) -> Option<String> {
    if bat.state == BatteryState::Charging && bat.time_to_full > 0 {
        Some(format!(
            "{} to full",
            format_duration_hm(bat.time_to_full as u64)
        ))
    } else if !charging && bat.time_to_empty > 0 {
        Some(format!(
            "{} remaining",
            format_duration_hm(bat.time_to_empty as u64)
        ))
    } else {
        None
    }
}

fn health(state: &SettingsState) -> El {
    let look = &state.look;
    let bat = &state.power_lock.power.battery;
    let c = &look.kit.c;
    let mut health_controls = row()
        .key("power-battery-health-controls")
        .gap(8.0)
        .items_center();

    if let Some(pct) = compute_battery_health_pct(bat) {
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
            .color(readable_body_ink(
                look,
                card_surface(look),
                Color::TRANSPARENT,
                c.text_muted,
            )),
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

fn charge_limit_threshold_row(state: &SettingsState, look: &KylverLook) -> El {
    let pl = &state.power_lock;
    let (min_pct, max_pct) = resolve_charge_limit_bounds(&pl.power.charge_limit);
    let clamped_pct = pl.charge_limit_pct.clamp(min_pct, max_pct);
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
    let device_suffix = match pl.power.charge_limit.device.as_deref() {
        Some(dev) if !dev.is_empty() => format!(" for {dev}"),
        _ => String::new(),
    };
    let slider_desc = format!(
        "Stop charging at {clamped_pct}%{device_suffix} ({min_pct}%–{max_pct}% supported by hardware)."
    );
    option_row(
        look,
        RowSpec::new(
            "power-charge-limit-pct",
            "Charge limit threshold",
            &slider_desc,
        )
        .indented(),
        slider_control,
    )
}

pub(super) fn charge_limit_search_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    if !state.power_lock.power.battery.is_present || !charge_limit_matches(state, query) {
        return None;
    }
    let pl = &state.power_lock;
    let desc = match pl.power.charge_limit.device.as_deref() {
        Some(dev) if !dev.is_empty() => format!(
            "Stop charging {dev} at the configured threshold to preserve long-term battery health."
        ),
        _ => "Stop charging at the configured threshold to preserve long-term battery health."
            .to_owned(),
    };
    let mut rows = vec![Some(switch_row(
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
    ))];
    if pl.charge_limit_enabled {
        rows.push(Some(charge_limit_threshold_row(state, look)));
    }
    group_card(look, rows)
}

fn valid_energy(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn compute_battery_health_pct(bat: &BatterySnapshot) -> Option<f64> {
    if bat.capacity.is_finite() && bat.capacity > 0.0 {
        return Some(bat.capacity.clamp(0.0, 100.0));
    }
    if valid_energy(bat.energy_full) && valid_energy(bat.energy_full_design) {
        return Some((bat.energy_full / bat.energy_full_design * 100.0).clamp(0.0, 100.0));
    }
    None
}

fn resolve_charge_limit_bounds(limit: &ChargeLimitSnapshot) -> (u8, u8) {
    let min = if (MIN_CHARGE_LIMIT_PERCENT..MAX_CHARGE_LIMIT_PERCENT).contains(&limit.min_percent) {
        limit.min_percent
    } else {
        MIN_CHARGE_LIMIT_PERCENT
    };
    let max = if limit.max_percent > min && limit.max_percent <= MAX_CHARGE_LIMIT_PERCENT {
        limit.max_percent
    } else {
        MAX_CHARGE_LIMIT_PERCENT
    };
    (min, max)
}
