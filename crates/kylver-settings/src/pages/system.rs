//! Page 7: System & Integrations — placeholder module ready for Task T6 implementation.

use rune::{El, row, text};

use crate::controls::{group_card, row_desc_font, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the System & Integrations page.
pub const SEARCH_KEYWORDS: &str = "system integrations idle power stay awake screensaver lock timeout editor visual ipc socket portal";

/// Returns `true` if `needle` (already lowercased) matches any setting on this page.
#[must_use]
pub fn matches_search(_state: &SettingsState, needle: &str) -> bool {
    needle.is_empty() || SEARCH_KEYWORDS.contains(needle)
}

/// Builds the System & Integrations page content.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }
    let mut out = vec![section_heading(look, "SYSTEM & INTEGRATIONS", true)];
    if let Some(card) =
        group_card(
            look,
            vec![Some(row().w_full().px(18.0).py(16.0).child(
            text("Idle timeouts, stay-awake inhibition, preferred text editor, and IPC status.")
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted),
        ))],
        )
    {
        out.push(card);
    }
    out
}
