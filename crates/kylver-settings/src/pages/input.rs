//! Input page — keyboard XKB layouts & repeat, mouse pointer profile, touchpad gestures, and
//! XCursor theme/size.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Input page.
pub const SEARCH_KEYWORDS: &str = "input keyboard layouts xkb variant caps lock compose repeat delay rate mouse pointer acceleration flat adaptive natural scrolling left handed middle click touchpad tap drag clickfinger scroll two-finger edge dwt disable while typing cursor theme size";

/// Returns `true` if `needle` (already lowercased) matches any setting or input device on this
/// page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let cfg = &state.input_config.config;
    cfg.keyboard.layout.to_ascii_lowercase().contains(needle)
        || cfg
            .cursor
            .theme
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains(needle))
        || state
            .input_config
            .connected_devices
            .iter()
            .any(|d| d.name.to_ascii_lowercase().contains(needle))
}

/// Builds visible Input page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let layout_label = if state.input_config.config.keyboard.layout.trim().is_empty() {
        "us".to_owned()
    } else {
        state.input_config.config.keyboard.layout.clone()
    };
    let cursor_theme = state
        .input_config
        .config
        .cursor
        .theme
        .as_deref()
        .unwrap_or("Default");
    let cursor_size = state.input_config.config.cursor.size.unwrap_or(24);
    let cursor_summary = format!("{cursor_theme} ({cursor_size} px)");

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "input-keyboard-summary",
                    "Keyboard Layouts",
                    "Configure XKB layouts, modifier options, and key repeat",
                ),
                badge_pill(look, layout_label, BadgeTone::Accent),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "input-cursor-summary",
                    "Cursor Theme",
                    "Select XCursor theme and pointer size",
                ),
                badge_pill(look, cursor_summary, BadgeTone::Muted),
            )),
        ],
    ) {
        out.push(section_heading(look, "INPUT", true));
        out.push(card);
    }
    out
}
