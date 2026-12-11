//! Page 6: Extensions & Scripts — placeholder module ready for Task T6 implementation.

use rune::{El, row, text};

use crate::controls::{group_card, row_desc_font, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Extensions & Scripts page.
pub const SEARCH_KEYWORDS: &str =
    "extensions scripts luau plugins layouts decorations master dwindle scroll floating reload";

/// Returns `true` if `needle` (already lowercased) matches any extension or script on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.extensions.iter().any(|ext| {
        ext.id.to_ascii_lowercase().contains(needle)
            || ext.name.to_ascii_lowercase().contains(needle)
    })
}

/// Builds the Extensions & Scripts page content.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }
    let mut out = vec![section_heading(look, "EXTENSIONS & SCRIPTS", true)];
    if let Some(card) = group_card(
        look,
        vec![Some(
            row().w_full().px(18.0).py(16.0).child(
                text("Installed Luau shell extensions, window layouts, and decoration scripts.")
                    .font(row_desc_font(look))
                    .color(look.kit.c.text_muted),
            ),
        )],
    ) {
        out.push(card);
    }
    out
}
