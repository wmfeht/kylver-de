//! Bluetooth page — adapter power & discoverability, device discovery scan, paired devices, and
//! nearby pairing.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Bluetooth page.
pub const SEARCH_KEYWORDS: &str = "bluetooth bt adapter powered discoverable scan discovery paired nearby devices connect disconnect pair trust remove headset headphones speaker";

/// Returns `true` if `needle` (already lowercased) matches any setting or Bluetooth device on this
/// page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    state.bluetooth.devices.iter().any(|dev| {
        dev.display_name().to_ascii_lowercase().contains(needle)
            || dev.address.to_ascii_lowercase().contains(needle)
    })
}

/// Builds visible Bluetooth page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let powered = state.bluetooth.default_adapter().is_some_and(|a| a.powered);
    let device_count = state.bluetooth.devices.len();

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "bluetooth-adapter-summary",
                    "Bluetooth Adapter",
                    "Control Bluetooth radio power, discoverability, and device scanning",
                ),
                badge_pill(
                    look,
                    if powered { "On" } else { "Off" },
                    if powered {
                        BadgeTone::Accent
                    } else {
                        BadgeTone::Muted
                    },
                ),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "bluetooth-devices-summary",
                    "Known Devices",
                    "Paired and nearby Bluetooth peripherals",
                ),
                badge_pill(look, format!("{device_count} devices"), BadgeTone::Muted),
            )),
        ],
    ) {
        out.push(section_heading(look, "BLUETOOTH", true));
        out.push(card);
    }
    out
}
