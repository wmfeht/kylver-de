//! Audio Mixer page — output & input devices, live microphone level meter, per-application
//! PipeWire mixer, and system/notification sounds.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Audio page.
pub const SEARCH_KEYWORDS: &str = "audio sound volume output sink speaker headphones input source microphone mic gain meter pipewire wireplumber mixer streams playback recording mute chime system bell";

/// Returns `true` if `needle` (already lowercased) matches any setting, audio device, or stream on
/// this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state
        .audio
        .sinks
        .iter()
        .chain(state.audio.sources.iter())
        .any(|d| {
            d.description.to_ascii_lowercase().contains(needle)
                || d.name.to_ascii_lowercase().contains(needle)
        })
        || state.audio.streams.iter().any(|s| {
            s.app_name
                .as_deref()
                .is_some_and(|a| a.to_ascii_lowercase().contains(needle))
                || s.description.to_ascii_lowercase().contains(needle)
        })
}

/// Builds visible Audio page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let sinks = state.audio.sinks.len();
    let sources = state.audio.sources.len();

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "audio-output-summary",
                    "Audio Output",
                    "Select default output device and master volume",
                ),
                badge_pill(look, format!("{sinks} sinks"), BadgeTone::Accent),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "audio-input-summary",
                    "Audio Input",
                    "Select default microphone and monitor live input levels",
                ),
                badge_pill(look, format!("{sources} sources"), BadgeTone::Muted),
            )),
        ],
    ) {
        out.push(section_heading(look, "AUDIO", true));
        out.push(card);
    }
    out
}
