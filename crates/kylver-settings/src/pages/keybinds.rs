//! Page 5: Keybinds — placeholder module ready for Task T6 implementation.

use rune::{El, row, text};

use crate::controls::{group_card, row_desc_font, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Keybinds page.
pub const SEARCH_KEYWORDS: &str =
    "keybinds shortcuts hotkeys chords rebind resize step keybinds.toml keybinds.luau workflow";

/// Returns `true` if `needle` (already lowercased) matches any keybind on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.keybinds.iter().any(|kb| {
        kb.label.to_ascii_lowercase().contains(needle)
            || kb.id.to_ascii_lowercase().contains(needle)
            || kb.current_chord.to_ascii_lowercase().contains(needle)
    })
}

/// Builds the Keybinds page content.
#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }
    let mut out = vec![section_heading(look, "KEYBINDS", true)];
    if let Some(card) = group_card(
        look,
        vec![Some(
            row().w_full().px(18.0).py(16.0).child(
                text("Declarative keybind chord rebinding and keybinds.luau editor handoff.")
                    .font(row_desc_font(look))
                    .color(look.kit.c.text_muted),
            ),
        )],
    ) {
        out.push(card);
    }
    out
}
