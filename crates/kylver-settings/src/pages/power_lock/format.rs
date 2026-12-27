// SPDX-License-Identifier: MIT

use kylver_services::{BatteryState, IdleConfig};

#[must_use]
pub fn format_power_profile_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "power-saver" | "power_saver" | "powersaver" => "Power Saver".to_owned(),
        "balanced" => "Balanced".to_owned(),
        "performance" => "Performance".to_owned(),
        other => other
            .split(['-', '_'])
            .filter(|part| !part.is_empty())
            .map(title_case_word)
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn title_case_word(part: &str) -> String {
    let mut chars = part.chars();
    match chars.next() {
        Some(first) => {
            let mut word = first.to_uppercase().to_string();
            word.push_str(chars.as_str());
            word
        }
        None => String::new(),
    }
}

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

#[must_use]
pub fn idle_pipeline_ordering_warnings(idle: &IdleConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    if triggers_early(idle.screensaver_secs, idle.dpms_secs) {
        warnings.push(format!(
            "Turn off display ({}) triggers before Dim screen ({}).",
            format_idle_stage_duration(idle.dpms_secs),
            format_idle_stage_duration(idle.screensaver_secs)
        ));
    }
    if triggers_early(idle.screensaver_secs, idle.lock_secs) {
        warnings.push(format!(
            "Lock screen ({}) triggers before Dim screen ({}).",
            format_idle_stage_duration(idle.lock_secs),
            format_idle_stage_duration(idle.screensaver_secs)
        ));
    }
    if triggers_early(idle.lock_secs, idle.suspend_secs) {
        warnings.push(format!(
            "Auto-suspend ({}) triggers before Lock screen ({}).",
            format_idle_stage_duration(idle.suspend_secs),
            format_idle_stage_duration(idle.lock_secs)
        ));
    }
    warnings
}

const fn triggers_early(first: u64, next: u64) -> bool {
    first > 0 && next > 0 && next < first
}
