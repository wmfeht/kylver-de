//! Page 8: About & Diagnostics — placeholder module ready for Task T6 implementation.

use rune::{El, row, text};

use crate::controls::{group_card, row_desc_font, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the About & Diagnostics page.
pub const SEARCH_KEYWORDS: &str =
    "about diagnostics version paths theme.toml shell.toml keybinds.toml pins.toml reload reset";

/// Returns `true` if `needle` (already lowercased) matches any entry on this page.
#[must_use]
pub fn matches_search(_state: &SettingsState, needle: &str) -> bool {
    needle.is_empty() || SEARCH_KEYWORDS.contains(needle)
}

/// Builds the About & Diagnostics page content.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }
    let mut out = vec![section_heading(look, "ABOUT & DIAGNOSTICS", true)];
    if let Some(card) = group_card(
        look,
        vec![Some(
            row().w_full().px(18.0).py(16.0).child(
                text("Kylver Desktop Settings versions, live paths, and maintenance controls.")
                    .font(row_desc_font(look))
                    .color(look.kit.c.text_muted),
            ),
        )],
    ) {
        out.push(card);
    }
    out
}
