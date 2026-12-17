// SPDX-License-Identifier: MIT

//! Network & VPN page — active connection telemetry, wired Ethernet links, Wi-Fi radio &
//! access points with inline masked passphrase entry, saved NetworkManager profiles, and VPN /
//! WireGuard connection toggles.

use kylver_kit::{IconName, KylverLook};
use kylver_services::network::frequency_to_band;
use kylver_services::{NetworkDeviceInfo, WifiAccessPoint};
use rune::{El, col, el, row, text};

use crate::controls::{
    action_button, card_surface, mono_font, panel_border, readable_accent_ink, row_desc_font,
    row_title_font, section_heading,
};
use crate::state::SettingsState;

mod active;
mod profiles;
mod wifi;

use active::active_connection_section;
use profiles::{saved_networks_section, vpn_section};
use wifi::wifi_section;

/// Searchable keywords for global settings search across the Network page.
pub const SEARCH_KEYWORDS: &str = "network ethernet wired wifi wi-fi wireless ssid passphrase password signal saved profiles autoconnect auto-connect forget vpn wireguard openvpn dns ipv4 ip gateway mac scan throughput rx tx band frequency connectivity captive portal offline";

/// Returns `true` if `needle` (already lowercased) matches any setting, interface, Wi-Fi SSID,
/// saved profile, VPN connection, or link detail on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    let net = &state.network;
    let snap = &net.snapshot;
    snap.access_points
        .iter()
        .any(|ap| access_point_matches(ap, needle))
        || snap.devices.iter().any(|dev| device_matches(dev, needle))
        || matches_profiles(state, needle)
        || matches_addresses(state, needle)
}

fn matches_profiles(state: &SettingsState, needle: &str) -> bool {
    let net = &state.network;
    let snap = &net.snapshot;
    let contains = |s: &str| s.to_ascii_lowercase().contains(needle);
    snap.vpns
        .iter()
        .any(|v| contains(&v.name) || contains(&v.vpn_type))
        || net
            .saved_profiles
            .iter()
            .any(|p| contains(&p.name) || contains(&p.kind))
}

fn access_point_matches(ap: &WifiAccessPoint, needle: &str) -> bool {
    let contains = |s: &str| s.to_ascii_lowercase().contains(needle);
    contains(&ap.ssid)
        || contains(&ap.band)
        || format_band_label(ap.frequency_mhz, &ap.band).is_some_and(contains)
}

fn device_matches(dev: &NetworkDeviceInfo, needle: &str) -> bool {
    let contains = |s: &str| s.to_ascii_lowercase().contains(needle);
    let opt_contains = |opt: &Option<String>| opt.as_deref().is_some_and(contains);
    contains(&dev.iface) || opt_contains(&dev.ipv4_address) || opt_contains(&dev.gateway)
}

fn matches_addresses(state: &SettingsState, needle: &str) -> bool {
    let net = &state.network;
    let snap = &net.snapshot;
    if net
        .dns_servers
        .iter()
        .any(|dns| dns.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    [
        &snap.active_iface,
        &snap.active_ssid,
        &snap.active_vpn,
        &snap.ipv4_address,
        &snap.gateway,
        &net.mac_address,
    ]
    .into_iter()
    .flatten()
    .any(|s| s.to_ascii_lowercase().contains(needle))
}

/// Builds all visible Network & VPN page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    if !matches_search(state, &needle) {
        return Vec::new();
    }

    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    if !state.network.snapshot.available {
        return unavailable_view(look);
    }

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = active_connection_section(state, look, &needle, &matches) {
        out.push(
            section_heading(look, "ACTIVE CONNECTION & LINK DETAILS", first)
                .key("network-heading-active"),
        );
        first = false;
        out.push(card);
    }

    if let Some(card) = wifi_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "WI-FI", first).key("network-heading-wifi"));
        first = false;
        out.push(card);
    }

    if let Some(card) = saved_networks_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "SAVED NETWORKS", first).key("network-heading-saved"));
        first = false;
        out.push(card);
    }

    if let Some(card) = vpn_section(state, look, &needle, &matches) {
        out.push(section_heading(look, "VPN CONNECTIONS", first).key("network-heading-vpn"));
        out.push(card);
    }

    out
}

fn unavailable_view(look: &KylverLook) -> Vec<El> {
    let mut out = Vec::new();
    if let Some(card) = unavailable_card(look) {
        out.push(section_heading(look, "NETWORK", true).key("network-heading-unavailable"));
        out.push(card);
    }
    out
}

fn keyed_group_card(look: &KylverLook, card_key: &str, rows: Vec<(String, El)>) -> Option<El> {
    if rows.is_empty() {
        return None;
    }
    let border = panel_border(look);
    let mut card = col()
        .key(card_key.to_owned())
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border);
    for (idx, (row_key, item)) in rows.into_iter().enumerate() {
        let mut slot = col()
            .key(format!("{card_key}-slot-{row_key}"))
            .w_full()
            .min_w(0.0);
        if idx > 0 {
            slot = slot.border_sides([1.0, 0.0, 0.0, 0.0], border);
        }
        card = card.child(slot.child(item));
    }
    Some(card)
}

fn unavailable_card(look: &KylverLook) -> Option<El> {
    let c = &look.kit.c;
    let icon_tile = el()
        .key("network-unavailable-icon")
        .size(40.0, 40.0)
        .center()
        .radius(look.round(10.0))
        .fill(c.warning.bg)
        .border(1.0, c.warning.border)
        .child(look.icon_el(
            IconName::WifiOff,
            18.0,
            readable_accent_ink(look, card_surface(look), c.warning.bg, c.warning.fg),
        ));

    let body = row()
        .key("network-unavailable-card")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .gap(14.0)
        .items_center()
        .child(icon_tile)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(
                    text("NetworkManager service is unavailable")
                        .font(row_title_font(look))
                        .color(c.text_base),
                )
                .child(
                    text("Unable to reach org.freedesktop.NetworkManager on the system bus. Start NetworkManager and retry.")
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(action_button(
            look,
            "network-unavailable-retry".to_owned(),
            "Retry",
            Some(IconName::Refresh),
            false,
            false,
            |s, _| s.refresh_network(),
        ));

    keyed_group_card(
        look,
        "network-card-unavailable",
        vec![("unavailable".to_owned(), body)],
    )
}

fn mono_pill(look: &KylverLook, key: String, value: impl Into<String>, accent: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink) = if accent {
        let f = kit.alpha(c.bg_accent, 0.14);
        (
            f,
            kit.alpha(c.bg_accent, 0.42),
            readable_accent_ink(look, card_surface(look), f, c.text_accent),
        )
    } else {
        (look.fill.muted, panel_border(look), c.text_base)
    };
    row()
        .key(key)
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .child(text(value.into()).font(mono_font(look)).color(ink))
}

fn format_band_label(frequency_mhz: u32, band_hint: &str) -> Option<&'static str> {
    if frequency_mhz > 0 {
        match frequency_to_band(frequency_mhz) {
            "2.4ghz" => return Some("2.4 GHz"),
            "5ghz" => return Some("5 GHz"),
            "6ghz" => return Some("6 GHz"),
            _ => {}
        }
    }
    match band_hint.trim().to_ascii_lowercase().as_str() {
        "2.4ghz" | "2.4 ghz" => Some("2.4 GHz"),
        "5ghz" | "5 ghz" => Some("5 GHz"),
        "6ghz" | "6 ghz" => Some("6 GHz"),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
