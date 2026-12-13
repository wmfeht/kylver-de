//! Startup Apps page — manage XDG autostart `.desktop` applications launched at session login.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Startup Apps page.
pub const SEARCH_KEYWORDS: &str =
    "startup autostart applications apps xdg desktop login session launch";

/// Returns `true` if `needle` (already lowercased) matches any setting or autostart entry on this
/// page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.autostart_entries.iter().any(|entry| {
        entry.name.to_ascii_lowercase().contains(needle)
            || entry.exec.to_ascii_lowercase().contains(needle)
            || entry.comment.to_ascii_lowercase().contains(needle)
    })
}

/// Builds visible Startup Apps page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let total = state.autostart_entries.len();
    let enabled = state.autostart_entries.iter().filter(|e| e.enabled).count();

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "startup-summary",
                "Autostart Applications",
                "Applications configured to start automatically when you sign in",
            ),
            badge_pill(
                look,
                format!("{enabled}/{total} enabled"),
                BadgeTone::Accent,
            ),
        ))],
    ) {
        out.push(section_heading(look, "STARTUP APPS", true));
        out.push(card);
    }
    out
}
