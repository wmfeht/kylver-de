//! Network & VPN page — active connection telemetry, Ethernet, Wi-Fi networks, saved profiles,
//! and VPN connections.

use rune::El;

use crate::controls::{BadgeTone, RowSpec, badge_pill, group_card, option_row, section_heading};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Network page.
pub const SEARCH_KEYWORDS: &str = "network ethernet wired wifi wi-fi wireless ssid passphrase signal saved profiles autoconnect forget vpn wireguard openvpn dns ipv4 gateway mac";

/// Returns `true` if `needle` (already lowercased) matches any setting, Wi-Fi SSID, saved profile,
/// or VPN connection on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let net = &state.network;
    net.snapshot
        .access_points
        .iter()
        .any(|ap| ap.ssid.to_ascii_lowercase().contains(needle))
        || net
            .snapshot
            .devices
            .iter()
            .any(|d| d.iface.to_ascii_lowercase().contains(needle))
        || net
            .snapshot
            .vpns
            .iter()
            .any(|v| v.name.to_ascii_lowercase().contains(needle))
        || net
            .saved_profiles
            .iter()
            .any(|p| p.name.to_ascii_lowercase().contains(needle))
}

/// Builds visible Network page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let status = if state.network.snapshot.available {
        "Available"
    } else {
        "Unavailable"
    };
    let wifi_count = state.network.snapshot.access_points.len();

    let mut out = Vec::new();
    if let Some(card) = group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "network-status-summary",
                    "NetworkManager",
                    "Manage Ethernet links, Wi-Fi networks, saved profiles, and VPNs",
                ),
                badge_pill(look, status, BadgeTone::Accent),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "network-wifi-summary",
                    "Wi-Fi Networks",
                    "Available wireless access points in range",
                ),
                badge_pill(look, format!("{wifi_count} visible"), BadgeTone::Muted),
            )),
        ],
    ) {
        out.push(section_heading(look, "NETWORK", true));
        out.push(card);
    }
    out
}
