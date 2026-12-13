//! Displays & Color page — multi-monitor arrangement, mode/scale/rotation, backlight/DDC
//! brightness, and Night Light color temperature.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Displays & Color page.
pub const SEARCH_KEYWORDS: &str = "displays display monitors monitor arrangement position resolution refresh rate scale rotation transform mirror night light color temperature kelvin brightness backlight ddc";

/// Returns `true` if `needle` (already lowercased) matches any setting or connected display on
/// this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.displays.outputs.iter().any(|out| {
        out.name.to_ascii_lowercase().contains(needle)
            || out.make.to_ascii_lowercase().contains(needle)
            || out.model.to_ascii_lowercase().contains(needle)
    })
}

/// Builds visible Displays & Color page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let count = state.displays.outputs.len();
    let summary = if count == 1 {
        "1 connected display".to_owned()
    } else {
        format!("{count} connected displays")
    };
    let nl_label = if state.displays.night_light.enabled {
        format!("{} K", state.displays.night_light.target_night_kelvin)
    } else {
        "Off".to_owned()
    };

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "displays-summary",
                    "Connected Displays",
                    "Manage multi-monitor arrangement, resolution, scale, and rotation",
                ),
                badge_pill(look, summary, BadgeTone::Accent),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "displays-night-light-summary",
                    "Night Light",
                    "Warm display color temperature automatically after sunset",
                ),
                badge_pill(look, nl_label, BadgeTone::Muted),
            )),
        ],
    ) {
        out.push(section_heading(look, "DISPLAYS & COLOR", true));
        out.push(card);
    }
    out
}
