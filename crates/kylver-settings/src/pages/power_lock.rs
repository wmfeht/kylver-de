//! Power & Lock page — power profiles, battery telemetry & charge limit, lid/button actions,
//! 4-stage idle pipeline, and lock screen appearance.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Power & Lock page.
pub const SEARCH_KEYWORDS: &str = "power lock profile balanced performance saver battery health charge limit lid close button idle pipeline dim dpms display off suspend sleep stay awake inhibitor lockscreen clock media blur";

/// Returns `true` if `needle` (already lowercased) matches any setting on the Power & Lock page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .power_lock
        .power
        .power_profiles
        .profiles
        .iter()
        .any(|p| p.to_ascii_lowercase().contains(needle))
        || state
            .power_lock
            .active_inhibitors
            .iter()
            .any(|inh| inh.app.to_ascii_lowercase().contains(needle))
}

/// Builds visible Power & Lock page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let active_profile = if state
        .power_lock
        .power
        .power_profiles
        .active_profile
        .is_empty()
    {
        "Balanced".to_owned()
    } else {
        state.power_lock.power.power_profiles.active_profile.clone()
    };
    let stay_awake = if state.power_lock.stay_awake {
        "Active"
    } else {
        "Off"
    };

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "power-profile-summary",
                    "Power Profile",
                    "Balance battery efficiency and system performance",
                ),
                badge_pill(look, active_profile, BadgeTone::Accent),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "power-stay-awake-summary",
                    "Stay Awake",
                    "Inhibit automatic screen dimming, locking, and suspend",
                ),
                badge_pill(look, stay_awake, BadgeTone::Muted),
            )),
        ],
    ) {
        out.push(section_heading(look, "POWER & LOCK", true));
        out.push(card);
    }
    out
}
