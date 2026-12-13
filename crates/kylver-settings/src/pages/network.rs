//! Network & VPN page — active connection telemetry, wired Ethernet links, Wi-Fi radio &
//! access points with inline masked passphrase entry, saved NetworkManager profiles, and VPN /
//! WireGuard connection toggles.

use std::collections::HashMap;

use kylver_kit::{IconName, KylverLook};
use kylver_services::network::{
    NM_ACTIVE_CONNECTION_STATE_ACTIVATING, NM_ACTIVE_CONNECTION_STATE_DEACTIVATING, VpnConnection,
    frequency_to_band,
};
use kylver_services::{
    ConnectivityState, NetworkDeviceInfo, NetworkKind, NetworkSnapshot, WifiAccessPoint,
};
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text, text_input};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, card_surface, compact_font, control_border,
    icon_button, mono_font, option_row, panel_border, readable_accent_ink, row_desc_font,
    row_title_font, section_heading, signal_badge, small_medium_font, switch_control, switch_row,
};
use crate::host::SavedNetworkProfile;
use crate::state::SettingsState;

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
    let contains = |s: &str| s.to_ascii_lowercase().contains(needle);
    let opt_contains = |opt: &Option<String>| opt.as_deref().is_some_and(contains);

    snap.access_points.iter().any(|ap| {
        contains(&ap.ssid)
            || contains(&ap.band)
            || format_band_label(ap.frequency_mhz, &ap.band).is_some_and(contains)
    }) || snap
        .devices
        .iter()
        .any(|d| contains(&d.iface) || opt_contains(&d.ipv4_address) || opt_contains(&d.gateway))
        || snap
            .vpns
            .iter()
            .any(|v| contains(&v.name) || contains(&v.vpn_type))
        || net
            .saved_profiles
            .iter()
            .any(|p| contains(&p.name) || contains(&p.kind))
        || net.dns_servers.iter().any(|dns| contains(dns))
        || opt_contains(&snap.active_iface)
        || opt_contains(&snap.active_ssid)
        || opt_contains(&snap.active_vpn)
        || opt_contains(&snap.ipv4_address)
        || opt_contains(&snap.gateway)
        || opt_contains(&net.mac_address)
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
        let mut out = Vec::new();
        if let Some(card) = unavailable_card(look) {
            out.push(section_heading(look, "NETWORK", true).key("network-heading-unavailable"));
            out.push(card);
        }
        return out;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectivityTone {
    Success,
    Accent,
    Warning,
    Muted,
}

fn connectivity_badge_spec(
    connectivity: ConnectivityState,
    active_kind: NetworkKind,
) -> (&'static str, ConnectivityTone) {
    match connectivity {
        ConnectivityState::Full => ("Connected", ConnectivityTone::Success),
        ConnectivityState::Limited => ("Limited", ConnectivityTone::Warning),
        ConnectivityState::Portal => ("Captive Portal", ConnectivityTone::Warning),
        ConnectivityState::None => ("Offline", ConnectivityTone::Muted),
        ConnectivityState::Unknown => {
            if active_kind == NetworkKind::Disconnected {
                ("Offline", ConnectivityTone::Muted)
            } else {
                ("Connected", ConnectivityTone::Accent)
            }
        }
    }
}

fn connectivity_badge(
    look: &KylverLook,
    connectivity: ConnectivityState,
    active_kind: NetworkKind,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (label, tone) = connectivity_badge_spec(connectivity, active_kind);
    let (fill, border, preferred_ink) = match tone {
        ConnectivityTone::Success => (c.success.bg, c.success.border, c.success.fg),
        ConnectivityTone::Accent => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        ),
        ConnectivityTone::Warning => (c.warning.bg, c.warning.border, c.warning.fg),
        ConnectivityTone::Muted => (look.fill.muted, panel_border(look), c.text_muted),
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);

    row()
        .key("network-connectivity-badge")
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(text(label).font(small_medium_font(look)).color(ink))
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

fn format_throughput_rate(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.0 {
        return "0 B/s".to_owned();
    }
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes_per_sec < KB {
        format!("{} B/s", bytes_per_sec.round() as u64)
    } else if bytes_per_sec < MB {
        format!("{:.1} KB/s", bytes_per_sec / KB)
    } else if bytes_per_sec < GB {
        format!("{:.1} MB/s", bytes_per_sec / MB)
    } else {
        format!("{:.2} GB/s", bytes_per_sec / GB)
    }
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

fn sort_and_dedup_access_points(
    aps: &[WifiAccessPoint],
    active_ssid: Option<&str>,
) -> Vec<WifiAccessPoint> {
    let mut by_ssid: HashMap<String, WifiAccessPoint> = HashMap::new();
    for ap in aps {
        let trimmed = ap.ssid.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut candidate = ap.clone();
        candidate.ssid = trimmed.to_owned();

        let replace = match by_ssid.get(trimmed) {
            None => true,
            Some(existing) => {
                (
                    candidate.active,
                    candidate.strength,
                    candidate.frequency_mhz,
                    existing.bssid.as_str(),
                ) > (
                    existing.active,
                    existing.strength,
                    existing.frequency_mhz,
                    candidate.bssid.as_str(),
                )
            }
        };
        if replace {
            by_ssid.insert(trimmed.to_owned(), candidate);
        }
    }

    if let Some(active_name) = active_ssid.map(str::trim).filter(|s| !s.is_empty())
        && let Some(entry) = by_ssid.get_mut(active_name)
        && !entry.active
    {
        entry.active = true;
    }

    let mut sorted: Vec<WifiAccessPoint> = by_ssid.into_values().collect();
    sorted.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.strength.cmp(&a.strength))
            .then_with(|| {
                a.ssid
                    .to_ascii_lowercase()
                    .cmp(&b.ssid.to_ascii_lowercase())
            })
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    sorted
}

fn is_wifi_profile_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "802-11-wireless" | "wifi" | "wi-fi" | "wireless"
    )
}

fn is_saved_ssid(saved_profiles: &[SavedNetworkProfile], ssid: &str) -> bool {
    let target = ssid.trim();
    if target.is_empty() {
        return false;
    }
    saved_profiles
        .iter()
        .any(|p| p.name.trim() == target && is_wifi_profile_kind(&p.kind))
}

fn format_profile_kind(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "802-11-wireless" | "wifi" | "wi-fi" | "wireless" => "Wi-Fi",
        "802-3-ethernet" | "ethernet" | "wired" => "Ethernet",
        "wireguard" | "wg" => "WireGuard",
        "vpn" | "openvpn" => "VPN",
        "bridge" => "Bridge",
        "bond" => "Bond",
        "vlan" => "VLAN",
        "bluetooth" => "Bluetooth",
        "gsm" | "cdma" | "cellular" => "Cellular",
        "loopback" => "Loopback",
        _ => "Network",
    }
}

fn format_vpn_protocol(vpn_type: &str) -> String {
    let trimmed = vpn_type.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "wireguard" | "wg" => "WireGuard".to_owned(),
        "openvpn" => "OpenVPN".to_owned(),
        "vpn" | "" => "VPN".to_owned(),
        "ipsec" | "ikev2" | "strongswan" => "IPsec".to_owned(),
        "l2tp" => "L2TP".to_owned(),
        "pptp" => "PPTP".to_owned(),
        "tailscale" => "Tailscale".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "VPN".to_owned(),
            }
        }
    }
}

fn resolve_vpn_active_ip(vpn: &VpnConnection, devices: &[NetworkDeviceInfo]) -> Option<String> {
    if !vpn.active {
        return None;
    }
    let name_lower = vpn.name.trim().to_ascii_lowercase();
    let has_ip = |d: &&NetworkDeviceInfo| d.connected && d.ipv4_address.is_some();

    if let Some(ip) = devices
        .iter()
        .filter(has_ip)
        .find(|d| d.iface.eq_ignore_ascii_case(&name_lower))
        .and_then(|d| d.ipv4_address.clone())
    {
        return Some(ip);
    }

    let is_wg = matches!(
        vpn.vpn_type.trim().to_ascii_lowercase().as_str(),
        "wireguard" | "wg"
    );
    devices
        .iter()
        .filter(has_ip)
        .find(|d| {
            let iface = d.iface.to_ascii_lowercase();
            if is_wg {
                iface.starts_with("wg")
            } else {
                iface.starts_with("tun") || iface.starts_with("tap")
            }
        })
        .and_then(|d| d.ipv4_address.clone())
}

fn resolve_active_link_detail(snap: &NetworkSnapshot) -> Option<String> {
    match snap.active_kind {
        NetworkKind::Ethernet => {
            let speed = snap.ethernet_speed_mbps.or_else(|| {
                snap.devices
                    .iter()
                    .find(|d| {
                        d.kind == NetworkKind::Ethernet
                            && (snap.active_iface.as_deref() == Some(d.iface.as_str())
                                || d.connected)
                    })
                    .and_then(|d| d.speed_mbps)
            });
            speed
                .filter(|&mbps| mbps > 0)
                .map(|mbps| format!("{mbps} Mbps"))
        }
        NetworkKind::Wifi => {
            let active_ap = snap.access_points.iter().find(|ap| ap.active).or_else(|| {
                snap.active_ssid
                    .as_deref()
                    .and_then(|ssid| snap.access_points.iter().find(|ap| ap.ssid == ssid))
            });
            active_ap.and_then(|ap| {
                let band = format_band_label(ap.frequency_mhz, &ap.band);
                match (band, ap.frequency_mhz) {
                    (Some(b), freq) if freq > 0 => Some(format!("{b} ({freq} MHz)")),
                    (Some(b), _) => Some(b.to_owned()),
                    (None, freq) if freq > 0 => Some(format!("{freq} MHz")),
                    _ => None,
                }
            })
        }
        NetworkKind::Disconnected => None,
    }
}

fn wifi_device_iface(snap: &NetworkSnapshot) -> Option<String> {
    snap.devices
        .iter()
        .find(|d| d.kind == NetworkKind::Wifi && d.connected)
        .or_else(|| snap.devices.iter().find(|d| d.kind == NetworkKind::Wifi))
        .map(|d| d.iface.clone())
}

fn wifi_passphrase_draft_key(ssid: &str) -> String {
    format!("wifi-passphrase-{ssid}")
}

fn extract_wifi_passphrase(state: &SettingsState, ssid: &str) -> String {
    let key = wifi_passphrase_draft_key(ssid);
    if let Some(edit) = state.draft_edits.get(&key) {
        edit.text.clone()
    } else {
        state.wifi_passphrase_draft.clone()
    }
}

fn submit_wifi_passphrase(state: &mut SettingsState, ssid: &str) {
    let secret = extract_wifi_passphrase(state, ssid);
    if secret.is_empty() {
        state.save_error = Some(format!(
            "Enter a Wi-Fi passphrase for `{ssid}` before connecting."
        ));
        return;
    }
    state.network_connect(ssid, Some(&secret));
}

fn connect_wifi_network(state: &mut SettingsState, ssid: &str) {
    let saved = is_saved_ssid(&state.network.saved_profiles, ssid);
    let secured = state
        .network
        .snapshot
        .access_points
        .iter()
        .filter(|ap| ap.ssid.trim() == ssid)
        .any(|ap| ap.secured);
    if secured && !saved {
        if state.wifi_passphrase_target_ssid.as_deref() != Some(ssid) {
            state.open_wifi_passphrase(ssid);
        }
    } else {
        state.network_connect(ssid, None);
    }
}

fn disconnect_wifi_network(state: &mut SettingsState) {
    if let Some(iface) = wifi_device_iface(&state.network.snapshot) {
        state.network_disconnect(Some(&iface));
    } else if state.network.snapshot.active_kind == NetworkKind::Wifi {
        state.network_disconnect(None);
    }
}

fn detail_cell(look: &KylverLook, key: &str, label: &str, value: String) -> El {
    let c = &look.kit.c;
    col()
        .key(format!("network-detail-{key}"))
        .min_w(108.0)
        .gap(2.0)
        .child(
            text(label.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted),
        )
        .child(text(value).font(mono_font(look)).color(c.text_base))
}

fn active_connection_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let net = &state.network;
    let snap = &net.snapshot;
    let kit = &look.kit;
    let c = &kit.c;

    let mut rows: Vec<(String, El)> = Vec::new();

    let hero_dynamic_match = !needle.is_empty()
        && (snap
            .active_iface
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
            || snap
                .active_ssid
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
            || snap
                .ipv4_address
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
            || snap
                .gateway
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
            || net
                .mac_address
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
            || net
                .dns_servers
                .iter()
                .any(|d| d.to_ascii_lowercase().contains(needle)));

    if matches(
        "active connection link details network connectivity connected limited captive portal offline throughput rx tx ipv4 ip gateway dns mac speed band",
    ) || hero_dynamic_match
    {
        let (transport_icon, connected) = match snap.active_kind {
            NetworkKind::Wifi => (IconName::Wifi, true),
            NetworkKind::Ethernet => (IconName::Ethernet, true),
            NetworkKind::Disconnected => (IconName::Network, false),
        };

        let (hero_title, hero_subtitle) = match snap.active_kind {
            NetworkKind::Ethernet => {
                let iface = snap.active_iface.as_deref().unwrap_or("Ethernet");
                (
                    iface.to_owned(),
                    "Active wired Ethernet connection".to_owned(),
                )
            }
            NetworkKind::Wifi => {
                let ssid = snap.active_ssid.as_deref().unwrap_or("Wi-Fi");
                let sub = match snap.active_iface.as_deref() {
                    Some(iface) => format!("Active Wi-Fi connection \u{00B7} {iface}"),
                    None => "Active Wi-Fi connection".to_owned(),
                };
                (ssid.to_owned(), sub)
            }
            NetworkKind::Disconnected => (
                "Not connected".to_owned(),
                "No active Ethernet or Wi-Fi link".to_owned(),
            ),
        };

        let (tile_fill, tile_border, tile_ink) = if connected {
            let f = kit.alpha(c.bg_accent, 0.16);
            (
                f,
                kit.alpha(c.bg_accent, 0.45),
                readable_accent_ink(look, card_surface(look), f, c.icon_accent),
            )
        } else {
            (look.fill.muted, panel_border(look), c.text_muted)
        };

        let icon_tile = el()
            .key("network-hero-transport-icon")
            .size(40.0, 40.0)
            .center()
            .radius(look.round(10.0))
            .fill(tile_fill)
            .border(1.0, tile_border)
            .child(look.icon_el(transport_icon, 18.0, tile_ink));

        let mut right_cluster = row().gap(8.0).items_center();

        if let Some(vpn_name) = snap.active_vpn.as_deref().filter(|s| !s.trim().is_empty()) {
            let vpn_fill = kit.alpha(c.bg_accent, 0.14);
            let vpn_ink = readable_accent_ink(look, card_surface(look), vpn_fill, c.text_accent);
            right_cluster = right_cluster.child(
                row()
                    .key("network-hero-vpn-pill")
                    .px(8.0)
                    .py(2.0)
                    .gap(5.0)
                    .items_center()
                    .radius(look.round(999.0).min(10.0))
                    .fill(vpn_fill)
                    .border(1.0, kit.alpha(c.bg_accent, 0.42))
                    .child(look.icon_el(IconName::Shield, 11.0, vpn_ink))
                    .child(
                        text(vpn_name.to_owned())
                            .font(small_medium_font(look))
                            .color(vpn_ink),
                    ),
            );
        }

        if let Some(stats) = &snap.stats {
            let rx = format_throughput_rate(stats.rx_bytes_per_sec);
            let tx = format_throughput_rate(stats.tx_bytes_per_sec);
            right_cluster = right_cluster.child(mono_pill(
                look,
                "network-hero-throughput".to_owned(),
                format!("\u{2193} {rx}  \u{2191} {tx}"),
                false,
            ));
        } else if connected {
            right_cluster = right_cluster.child(mono_pill(
                look,
                "network-hero-throughput".to_owned(),
                "\u{2193} 0 B/s  \u{2191} 0 B/s",
                false,
            ));
        }

        right_cluster = right_cluster.child(connectivity_badge(
            look,
            snap.connectivity,
            snap.active_kind,
        ));

        let hero_row = row()
            .key("network-active-hero")
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(15.0)
            .gap(14.0)
            .items_center()
            .child(icon_tile)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(hero_title)
                            .font(row_title_font(look))
                            .color(c.text_base)
                            .truncate(),
                    )
                    .child(
                        text(hero_subtitle)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .truncate(),
                    ),
            )
            .child(right_cluster);

        rows.push(("hero".to_owned(), hero_row));

        let active_dev = snap
            .active_iface
            .as_deref()
            .and_then(|iface| snap.devices.iter().find(|d| d.iface == iface))
            .or_else(|| snap.devices.iter().find(|d| d.connected));

        let ipv4 = snap
            .ipv4_address
            .clone()
            .or_else(|| active_dev.and_then(|d| d.ipv4_address.clone()))
            .unwrap_or_else(|| "\u{2014}".to_owned());
        let gateway = snap
            .gateway
            .clone()
            .or_else(|| active_dev.and_then(|d| d.gateway.clone()))
            .unwrap_or_else(|| "\u{2014}".to_owned());
        let dns = if net.dns_servers.is_empty() {
            "\u{2014}".to_owned()
        } else {
            net.dns_servers.join(", ")
        };
        let mac = net
            .mac_address
            .clone()
            .unwrap_or_else(|| "\u{2014}".to_owned());
        let link = resolve_active_link_detail(snap).unwrap_or_else(|| "\u{2014}".to_owned());

        let details_row = row()
            .key("network-link-details-row")
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(12.0)
            .flex_wrap()
            .gap(18.0)
            .child(detail_cell(look, "ipv4", "IPv4", ipv4))
            .child(detail_cell(look, "gateway", "Gateway", gateway))
            .child(detail_cell(look, "dns", "DNS", dns))
            .child(detail_cell(look, "mac", "MAC", mac))
            .child(detail_cell(look, "link", "Link", link));

        rows.push(("details".to_owned(), details_row));
    }

    let eth_section_match =
        matches("ethernet wired cable lan interface link speed connect disconnect");
    for (idx, dev) in snap
        .devices
        .iter()
        .filter(|d| d.kind == NetworkKind::Ethernet)
        .enumerate()
    {
        let dev_matches = eth_section_match
            || dev.iface.to_ascii_lowercase().contains(needle)
            || dev
                .ipv4_address
                .as_deref()
                .is_some_and(|ip| ip.to_ascii_lowercase().contains(needle));
        if !dev_matches {
            continue;
        }

        let mut controls = row()
            .key(format!("network-eth-controls-{idx}-{}", dev.iface))
            .gap(8.0)
            .items_center();

        if let Some(mbps) = dev.speed_mbps.filter(|&speed| speed > 0) {
            controls = controls.child(
                badge_pill(look, format!("{mbps} Mbps"), BadgeTone::Muted)
                    .key(format!("network-eth-speed-{idx}-{}", dev.iface)),
            );
        }

        if let Some(ip) = dev.ipv4_address.as_deref().filter(|s| !s.trim().is_empty()) {
            controls = controls.child(mono_pill(
                look,
                format!("network-eth-ip-{idx}-{}", dev.iface),
                ip,
                false,
            ));
        }

        if dev.connected {
            let iface = dev.iface.clone();
            controls = controls
                .child(
                    badge_pill(look, "Connected", BadgeTone::Accent)
                        .key(format!("network-eth-status-{idx}-{}", dev.iface)),
                )
                .child(action_button(
                    look,
                    format!("network-eth-disconnect-{idx}-{}", dev.iface),
                    "Disconnect",
                    None,
                    false,
                    false,
                    move |s, _| s.network_disconnect(Some(&iface)),
                ));
        } else {
            controls = controls
                .child(
                    badge_pill(look, "Disconnected", BadgeTone::Muted)
                        .key(format!("network-eth-status-{idx}-{}", dev.iface)),
                )
                .child(action_button(
                    look,
                    format!("network-eth-connect-{idx}-{}", dev.iface),
                    "Connect",
                    None,
                    false,
                    true,
                    |_, _| {},
                ));
        }

        let desc = if dev.connected {
            "Wired Ethernet interface (active)"
        } else {
            "Wired Ethernet interface (disconnected)"
        };

        let eth_row = row()
            .key(format!("network-eth-row-{idx}-{}", dev.iface))
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(12.0)
            .gap(12.0)
            .items_center()
            .child(look.icon_el(
                IconName::Ethernet,
                16.0,
                if dev.connected {
                    c.icon_accent
                } else {
                    c.text_muted
                },
            ))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(dev.iface.clone())
                            .font(row_title_font(look))
                            .color(c.text_base)
                            .truncate(),
                    )
                    .child(
                        text(desc)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .truncate(),
                    ),
            )
            .child(controls);

        rows.push((format!("eth-{idx}-{}", dev.iface), eth_row));
    }

    keyed_group_card(look, "network-card-active", rows)
}

fn wifi_passphrase_field(state: &SettingsState, look: &KylverLook, ssid: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let draft_key = wifi_passphrase_draft_key(ssid);
    let fallback = TextEdit::new("").secure();
    let edit = state.draft_edits.get(&draft_key).unwrap_or(&fallback);
    let focused = edit.focused;

    let key_edit = draft_key.clone();
    let ssid_submit = ssid.to_owned();
    let input = text_input(edit, compact_font(look))
        .single_line()
        .secure()
        .key(format!("settings-text-{draft_key}"))
        .label(format!("Wi-Fi passphrase for {ssid}"))
        .placeholder("Enter Wi-Fi passphrase", c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            s.draft_edits
                .entry(key_edit.clone())
                .or_insert_with(|| TextEdit::new("").secure())
        })
        .on_input_key(
            move |s: &mut SettingsState, ev: &KeyEvent, _tx: &mut Tx| match ev.key {
                Key::Enter => {
                    submit_wifi_passphrase(s, &ssid_submit);
                    true
                }
                Key::Escape => {
                    s.cancel_wifi_passphrase();
                    true
                }
                _ => false,
            },
        );

    row()
        .key(format!("network-wifi-passphrase-box-{ssid}"))
        .grow(1.0)
        .shrink()
        .min_w(160.0)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

fn wifi_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let net = &state.network;
    let snap = &net.snapshot;
    let c = &look.kit.c;

    let sorted_aps = sort_and_dedup_access_points(&snap.access_points, snap.active_ssid.as_deref());
    let static_wifi_match = matches("wifi wi-fi wireless radio scan ssid passphrase signal band");
    let matching_aps: Vec<&WifiAccessPoint> = sorted_aps
        .iter()
        .filter(|ap| {
            static_wifi_match
                || ap.ssid.to_ascii_lowercase().contains(needle)
                || ap.band.to_ascii_lowercase().contains(needle)
                || format_band_label(ap.frequency_mhz, &ap.band)
                    .is_some_and(|b| b.to_ascii_lowercase().contains(needle))
        })
        .collect();

    if !static_wifi_match && matching_aps.is_empty() {
        return None;
    }

    let mut rows: Vec<(String, El)> = Vec::new();

    if static_wifi_match {
        rows.push((
            "radio".to_owned(),
            switch_row(
                look,
                RowSpec::new(
                    "network-wifi-radio",
                    "Wi-Fi",
                    "Turn the wireless radio on or off.",
                ),
                snap.wireless_enabled,
                |s, enabled, _| {
                    if !enabled {
                        s.cancel_wifi_passphrase();
                    }
                    s.network_set_wifi(enabled);
                },
            ),
        ));

        let count_desc = if !snap.wireless_enabled {
            "Radio is turned off".to_owned()
        } else if sorted_aps.is_empty() {
            "No nearby access points discovered".to_owned()
        } else if sorted_aps.len() == 1 {
            "1 network in range".to_owned()
        } else {
            format!("{} networks in range", sorted_aps.len())
        };

        rows.push((
            "scan".to_owned(),
            option_row(
                look,
                RowSpec::new("network-wifi-scan-row", "Available networks", &count_desc),
                row()
                    .gap(8.0)
                    .items_center()
                    .child(text("Scan").font(small_medium_font(look)).color(
                        if snap.wireless_enabled {
                            c.text_muted
                        } else {
                            c.text_weak
                        },
                    ))
                    .child(icon_button(
                        look,
                        "network-wifi-scan-btn".to_owned(),
                        "Scan for Wi-Fi networks",
                        IconName::Refresh,
                        !snap.wireless_enabled,
                        |s, _| s.network_scan(),
                    )),
            ),
        ));
    }

    if !snap.wireless_enabled {
        rows.push((
            "radio-off".to_owned(),
            row()
                .key("network-wifi-radio-off")
                .w_full()
                .px(18.0)
                .py(14.0)
                .gap(10.0)
                .items_center()
                .child(look.icon_el(IconName::WifiOff, 15.0, c.text_muted))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("Wi-Fi radio is turned off")
                                .font(row_title_font(look))
                                .color(c.text_muted),
                        )
                        .child(
                            text(
                                "Enable Wi-Fi above to scan for and connect to wireless networks.",
                            )
                            .font(row_desc_font(look))
                            .color(c.text_weak)
                            .wrap(),
                        ),
                ),
        ));
        return keyed_group_card(look, "network-card-wifi", rows);
    }

    if matching_aps.is_empty() {
        rows.push((
            "empty".to_owned(),
            row()
                .key("network-wifi-empty")
                .w_full()
                .px(18.0)
                .py(14.0)
                .gap(10.0)
                .items_center()
                .child(look.icon_el(IconName::Wifi, 15.0, c.text_muted))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("No Wi-Fi networks found")
                                .font(row_title_font(look))
                                .color(c.text_muted),
                        )
                        .child(
                            text("Click Scan to search for nearby wireless access points.")
                                .font(row_desc_font(look))
                                .color(c.text_weak)
                                .wrap(),
                        ),
                ),
        ));
        return keyed_group_card(look, "network-card-wifi", rows);
    }

    for ap in matching_aps {
        let saved = is_saved_ssid(&net.saved_profiles, &ap.ssid);
        let band = format_band_label(ap.frequency_mhz, &ap.band);
        let passphrase_open =
            state.wifi_passphrase_target_ssid.as_deref() == Some(ap.ssid.as_str());

        let mut title_line = row()
            .key(format!("network-wifi-title-{}", ap.ssid))
            .gap(8.0)
            .items_center()
            .min_w(0.0)
            .child(
                text(ap.ssid.clone())
                    .key(format!("network-wifi-ssid-{}", ap.ssid))
                    .font(row_title_font(look))
                    .color(c.text_base)
                    .truncate(),
            );
        if let Some(band_label) = band {
            title_line = title_line.child(
                badge_pill(look, band_label, BadgeTone::Muted)
                    .key(format!("network-wifi-band-{}", ap.ssid)),
            );
        }
        if saved && !ap.active {
            title_line = title_line.child(
                badge_pill(look, "Saved", BadgeTone::Muted)
                    .key(format!("network-wifi-saved-{}", ap.ssid)),
            );
        }

        let subtitle = if ap.active {
            "Connected wireless network"
        } else if !ap.secured {
            "Open network"
        } else if saved {
            "Secured network (saved credentials)"
        } else {
            "Secured network"
        };

        let mut controls = row()
            .key(format!("network-wifi-controls-{}", ap.ssid))
            .gap(8.0)
            .items_center()
            .child(
                signal_badge(look, ap.strength, ap.secured)
                    .key(format!("network-wifi-signal-{}", ap.ssid)),
            );

        if ap.active {
            controls = controls
                .child(
                    badge_pill(look, "Connected", BadgeTone::Accent)
                        .key(format!("network-wifi-connected-{}", ap.ssid)),
                )
                .child(action_button(
                    look,
                    format!("network-wifi-disconnect-{}", ap.ssid),
                    "Disconnect",
                    None,
                    false,
                    false,
                    |s, _| disconnect_wifi_network(s),
                ));
        } else {
            let ssid_connect = ap.ssid.clone();
            controls = controls.child(action_button(
                look,
                format!("network-wifi-connect-{}", ap.ssid),
                "Connect",
                None,
                passphrase_open,
                false,
                move |s, _| connect_wifi_network(s, &ssid_connect),
            ));
        }

        let ap_row = row()
            .key(format!("network-wifi-ap-{}", ap.ssid))
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(12.0)
            .gap(12.0)
            .items_center()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(title_line)
                    .child(
                        text(subtitle)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .truncate(),
                    ),
            )
            .child(controls);

        rows.push((format!("ap-{}", ap.ssid), ap_row));

        if passphrase_open {
            let ssid_submit = ap.ssid.clone();
            let passphrase_empty = extract_wifi_passphrase(state, &ap.ssid).is_empty();
            let pass_row = row()
                .key(format!("network-wifi-passphrase-row-{}", ap.ssid))
                .w_full()
                .min_w(0.0)
                .pl(28.0)
                .pr(18.0)
                .py(10.0)
                .gap(10.0)
                .items_center()
                .child(look.icon_el(
                    IconName::CornerDownRight,
                    12.0,
                    look.kit.alpha(c.icon_accent, 0.65),
                ))
                .child(look.icon_el(IconName::Lock, 14.0, c.text_muted))
                .child(wifi_passphrase_field(state, look, &ap.ssid))
                .child(action_button(
                    look,
                    format!("network-wifi-passphrase-connect-{}", ap.ssid),
                    "Connect",
                    None,
                    true,
                    passphrase_empty,
                    move |s, _| submit_wifi_passphrase(s, &ssid_submit),
                ))
                .child(action_button(
                    look,
                    format!("network-wifi-passphrase-cancel-{}", ap.ssid),
                    "Cancel",
                    None,
                    false,
                    false,
                    |s, _| s.cancel_wifi_passphrase(),
                ));

            rows.push((format!("passphrase-{}", ap.ssid), pass_row));
        }
    }

    keyed_group_card(look, "network-card-wifi", rows)
}

fn saved_networks_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let profiles = &state.network.saved_profiles;
    let c = &look.kit.c;

    let static_match =
        matches("saved networks profiles autoconnect auto-connect forget wifi ethernet");
    let matching_profiles: Vec<(usize, &SavedNetworkProfile)> = profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            static_match
                || p.name.to_ascii_lowercase().contains(needle)
                || p.kind.to_ascii_lowercase().contains(needle)
                || format_profile_kind(&p.kind)
                    .to_ascii_lowercase()
                    .contains(needle)
        })
        .collect();

    if !static_match && matching_profiles.is_empty() {
        return None;
    }

    if profiles.is_empty() {
        return keyed_group_card(
            look,
            "network-card-saved",
            vec![(
                "empty".to_owned(),
                row()
                    .key("network-saved-empty")
                    .w_full()
                    .px(18.0)
                    .py(14.0)
                    .child(
                        text("No saved network profiles. Joined Wi-Fi and Ethernet profiles stored by NetworkManager appear here.")
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .wrap(),
                    ),
            )],
        );
    }

    let mut rows: Vec<(String, El)> = Vec::new();
    for (idx, profile) in matching_profiles {
        let uuid_toggle = profile.uuid.clone();
        let name_forget = profile.name.clone();
        let kind_label = format_profile_kind(&profile.kind);
        let subtitle = if profile.autoconnect {
            "Automatically connects when available"
        } else {
            "Manual connection only"
        };

        let title_line = row()
            .gap(8.0)
            .items_center()
            .min_w(0.0)
            .child(
                text(profile.name.clone())
                    .font(row_title_font(look))
                    .color(c.text_base)
                    .truncate(),
            )
            .child(badge_pill(look, kind_label, BadgeTone::Muted));

        let controls = row()
            .gap(10.0)
            .items_center()
            .child(
                row()
                    .gap(8.0)
                    .items_center()
                    .child(
                        text("Auto-connect")
                            .font(small_medium_font(look))
                            .color(c.text_muted),
                    )
                    .child(switch_control(
                        look,
                        format!("network-saved-autoconnect-{idx}-{}", profile.uuid),
                        &format!("Auto-connect {}", profile.name),
                        profile.autoconnect,
                        false,
                        move |s, enabled, _| s.network_set_autoconnect(&uuid_toggle, enabled),
                    )),
            )
            .child(icon_button(
                look,
                format!("network-saved-forget-{idx}-{}", profile.uuid),
                format!("Forget {}", profile.name),
                IconName::Trash,
                false,
                move |s, _| s.network_forget(&name_forget),
            ));

        let profile_row = row()
            .key(format!("network-saved-row-{idx}-{}", profile.uuid))
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(12.0)
            .gap(12.0)
            .items_center()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(title_line)
                    .child(
                        text(subtitle)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .truncate(),
                    ),
            )
            .child(controls);

        rows.push((format!("saved-{idx}-{}", profile.uuid), profile_row));
    }

    keyed_group_card(look, "network-card-saved", rows)
}

fn vpn_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let snap = &state.network.snapshot;
    let vpns = &snap.vpns;
    let c = &look.kit.c;

    let static_match = matches("vpn connections wireguard openvpn tunnel shield security");
    let matching_vpns: Vec<(usize, &VpnConnection)> = vpns
        .iter()
        .enumerate()
        .filter(|(_, vpn)| {
            static_match
                || vpn.name.to_ascii_lowercase().contains(needle)
                || vpn.vpn_type.to_ascii_lowercase().contains(needle)
                || format_vpn_protocol(&vpn.vpn_type)
                    .to_ascii_lowercase()
                    .contains(needle)
        })
        .collect();

    if !static_match && matching_vpns.is_empty() {
        return None;
    }

    if vpns.is_empty() {
        return keyed_group_card(
            look,
            "network-card-vpn",
            vec![(
                "empty".to_owned(),
                row()
                    .key("network-vpn-empty")
                    .w_full()
                    .px(18.0)
                    .py(14.0)
                    .gap(10.0)
                    .items_center()
                    .child(look.icon_el(IconName::Shield, 15.0, c.text_muted))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text("No VPN profiles configured")
                                    .font(row_title_font(look))
                                    .color(c.text_muted),
                            )
                            .child(
                                text("Import a WireGuard or OpenVPN profile in NetworkManager to connect from Settings.")
                                    .font(row_desc_font(look))
                                    .color(c.text_weak)
                                    .wrap(),
                            ),
                    ),
            )],
        );
    }

    let mut rows: Vec<(String, El)> = Vec::new();
    for (idx, vpn) in matching_vpns {
        let uuid_toggle = vpn.uuid.clone();
        let protocol = format_vpn_protocol(&vpn.vpn_type);
        let checked = vpn.active || vpn.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATING;
        let active_ip = resolve_vpn_active_ip(vpn, &snap.devices);

        let subtitle = if vpn.active {
            "Tunnel active"
        } else if vpn.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATING {
            "Connecting\u{2026}"
        } else if vpn.state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATING {
            "Disconnecting\u{2026}"
        } else {
            "Disconnected"
        };

        let title_line = row()
            .gap(8.0)
            .items_center()
            .min_w(0.0)
            .child(
                text(vpn.name.clone())
                    .font(row_title_font(look))
                    .color(c.text_base)
                    .truncate(),
            )
            .child(badge_pill(look, protocol, BadgeTone::Muted));

        let mut controls = row()
            .key(format!("network-vpn-controls-{idx}-{}", vpn.uuid))
            .gap(8.0)
            .items_center();

        if vpn.active {
            if let Some(ip) = active_ip {
                controls = controls.child(mono_pill(
                    look,
                    format!("network-vpn-ip-{idx}-{}", vpn.uuid),
                    ip,
                    true,
                ));
            }
            controls = controls.child(
                badge_pill(look, "Connected", BadgeTone::Accent)
                    .key(format!("network-vpn-status-{idx}-{}", vpn.uuid)),
            );
        } else if vpn.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATING {
            controls = controls.child(
                badge_pill(look, "Connecting\u{2026}", BadgeTone::Accent)
                    .key(format!("network-vpn-status-{idx}-{}", vpn.uuid)),
            );
        } else if vpn.state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATING {
            controls = controls.child(
                badge_pill(look, "Disconnecting\u{2026}", BadgeTone::Muted)
                    .key(format!("network-vpn-status-{idx}-{}", vpn.uuid)),
            );
        }

        controls = controls.child(switch_control(
            look,
            format!("network-vpn-toggle-{idx}-{}", vpn.uuid),
            &format!("Toggle VPN {}", vpn.name),
            checked,
            false,
            move |s, enabled, _| s.network_vpn_toggle(&uuid_toggle, enabled),
        ));

        let vpn_row = row()
            .key(format!("network-vpn-row-{idx}-{}", vpn.uuid))
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(12.0)
            .gap(12.0)
            .items_center()
            .child(look.icon_el(
                IconName::Shield,
                16.0,
                if vpn.active {
                    c.icon_accent
                } else {
                    c.text_muted
                },
            ))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(title_line)
                    .child(
                        text(subtitle)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .truncate(),
                    ),
            )
            .child(controls);

        rows.push((format!("vpn-{idx}-{}", vpn.uuid), vpn_row));
    }

    keyed_group_card(look, "network-card-vpn", rows)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::network::{
        NM_ACTIVE_CONNECTION_STATE_ACTIVATED, NM_ACTIVE_CONNECTION_STATE_ACTIVATING, NetworkStats,
        VpnConnection,
    };
    use kylver_services::{ConnectivityState, NetworkDeviceInfo, NetworkKind, WifiAccessPoint};
    use kylver_shell_core::CpuPanelRuntime;
    use rune::{FontSmoothing, TextEdit};

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost, SavedNetworkProfile};
    use crate::state::{SettingsPage, SettingsState};
    use crate::view::view;
    use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH};

    fn make_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let state = SettingsState::new(trait_host, SettingsPage::Network);
        (host, state)
    }

    fn make_runtime(state: SettingsState) -> CpuPanelRuntime<SettingsState> {
        CpuPanelRuntime::new(
            "org.kylver.Settings.network.test",
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create headless CpuPanelRuntime for Network page")
    }

    #[test]
    fn throughput_formatting_scales_cleanly_and_handles_edge_cases() {
        assert_eq!(format_throughput_rate(0.0), "0 B/s");
        assert_eq!(format_throughput_rate(-42.0), "0 B/s");
        assert_eq!(format_throughput_rate(f64::NAN), "0 B/s");
        assert_eq!(format_throughput_rate(f64::INFINITY), "0 B/s");
        assert_eq!(format_throughput_rate(512.4), "512 B/s");
        assert_eq!(format_throughput_rate(1536.0), "1.5 KB/s");
        assert_eq!(format_throughput_rate(2.5 * 1024.0 * 1024.0), "2.5 MB/s");
        assert_eq!(
            format_throughput_rate(1.25 * 1024.0 * 1024.0 * 1024.0),
            "1.25 GB/s"
        );
    }

    #[test]
    fn frequency_to_band_label_maps_24_5_and_6_ghz_with_fallback() {
        assert_eq!(format_band_label(2437, ""), Some("2.4 GHz"));
        assert_eq!(format_band_label(5180, ""), Some("5 GHz"));
        assert_eq!(format_band_label(6115, ""), Some("6 GHz"));
        assert_eq!(format_band_label(0, "5ghz"), Some("5 GHz"));
        assert_eq!(format_band_label(0, "6 GHz"), Some("6 GHz"));
        assert_eq!(format_band_label(0, "2.4ghz"), Some("2.4 GHz"));
        assert_eq!(format_band_label(0, "unknown"), None);
    }

    #[test]
    fn access_points_sort_active_first_then_strength_desc_and_dedup_by_ssid() {
        let aps = vec![
            WifiAccessPoint {
                ssid: "   ".to_owned(),
                bssid: "00:00:00:00:00:00".to_owned(),
                strength: 99,
                frequency_mhz: 5180,
                band: "5ghz".to_owned(),
                secured: false,
                active: false,
            },
            WifiAccessPoint {
                ssid: "Office".to_owned(),
                bssid: "AA:AA:AA:00:00:01".to_owned(),
                strength: 62,
                frequency_mhz: 2437,
                band: "2.4ghz".to_owned(),
                secured: true,
                active: false,
            },
            WifiAccessPoint {
                ssid: "Office".to_owned(),
                bssid: "AA:AA:AA:00:00:02".to_owned(),
                strength: 88,
                frequency_mhz: 5200,
                band: "5ghz".to_owned(),
                secured: true,
                active: false,
            },
            WifiAccessPoint {
                ssid: "HomeMesh".to_owned(),
                bssid: "BB:BB:BB:00:00:01".to_owned(),
                strength: 54,
                frequency_mhz: 6115,
                band: "6ghz".to_owned(),
                secured: true,
                active: true,
            },
            WifiAccessPoint {
                ssid: "Cafe".to_owned(),
                bssid: "CC:CC:CC:00:00:01".to_owned(),
                strength: 71,
                frequency_mhz: 2412,
                band: "2.4ghz".to_owned(),
                secured: false,
                active: false,
            },
        ];

        let sorted = sort_and_dedup_access_points(&aps, Some("HomeMesh"));
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0].ssid, "HomeMesh");
        assert!(sorted[0].active);
        assert_eq!(sorted[1].ssid, "Office");
        assert_eq!(sorted[1].strength, 88);
        assert_eq!(sorted[1].frequency_mhz, 5200);
        assert_eq!(sorted[2].ssid, "Cafe");
    }

    #[test]
    fn saved_ssid_detection_matches_only_wifi_profiles() {
        let profiles = vec![
            SavedNetworkProfile {
                uuid: "wifi-1".to_owned(),
                name: "Kylver-5G".to_owned(),
                kind: "802-11-wireless".to_owned(),
                autoconnect: true,
            },
            SavedNetworkProfile {
                uuid: "eth-1".to_owned(),
                name: "Wired-Office".to_owned(),
                kind: "802-3-ethernet".to_owned(),
                autoconnect: true,
            },
        ];

        assert!(is_saved_ssid(&profiles, "Kylver-5G"));
        assert!(!is_saved_ssid(&profiles, "Studio-Guest"));
        assert!(!is_saved_ssid(&profiles, "Wired-Office"));
        assert!(!is_saved_ssid(&profiles, ""));
    }

    #[test]
    fn profile_kind_vpn_protocol_and_active_vpn_ip_helpers() {
        assert_eq!(format_profile_kind("802-11-wireless"), "Wi-Fi");
        assert_eq!(format_profile_kind("802-3-ethernet"), "Ethernet");
        assert_eq!(format_profile_kind("wireguard"), "WireGuard");
        assert_eq!(format_profile_kind("vpn"), "VPN");

        assert_eq!(format_vpn_protocol("wireguard"), "WireGuard");
        assert_eq!(format_vpn_protocol("openvpn"), "OpenVPN");
        assert_eq!(format_vpn_protocol("vpn"), "VPN");
        assert_eq!(format_vpn_protocol("tailscale"), "Tailscale");

        let wg_vpn = VpnConnection {
            uuid: "wg-1".to_owned(),
            name: "Work WG".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: true,
            state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            settings_path: None,
            active_path: Some("/active/1".to_owned()),
        };
        let devices = vec![NetworkDeviceInfo {
            object_path: "/dev/wg0".to_owned(),
            iface: "wg0".to_owned(),
            kind: NetworkKind::Disconnected,
            state: 100,
            connected: true,
            ipv4_address: Some("10.200.0.2".to_owned()),
            gateway: None,
            speed_mbps: None,
        }];
        assert_eq!(
            resolve_vpn_active_ip(&wg_vpn, &devices).as_deref(),
            Some("10.200.0.2")
        );
    }

    #[test]
    fn network_mutations_work_through_in_memory_settings_host() {
        let (host, mut state) = make_state();

        // Scan triggers host counter.
        assert_eq!(host.network_scans(), 0);
        state.network_scan();
        assert_eq!(host.network_scans(), 1);

        // Open network connects directly without passphrase prompt.
        state.network_connect("Cafe-Open", None);
        assert_eq!(
            state.network.snapshot.active_ssid.as_deref(),
            Some("Cafe-Open")
        );
        assert!(is_saved_ssid(&state.network.saved_profiles, "Cafe-Open"));

        // Secured unsaved network: open passphrase -> cancel clears draft -> reopen -> connect.
        state.open_wifi_passphrase("Studio-Guest");
        assert_eq!(
            state.wifi_passphrase_target_ssid.as_deref(),
            Some("Studio-Guest")
        );
        state.draft_edits.insert(
            wifi_passphrase_draft_key("Studio-Guest"),
            TextEdit::new("secret-pass").secure(),
        );
        assert_eq!(
            extract_wifi_passphrase(&state, "Studio-Guest"),
            "secret-pass"
        );

        state.cancel_wifi_passphrase();
        assert!(state.wifi_passphrase_target_ssid.is_none());
        assert!(
            !state
                .draft_edits
                .contains_key(&wifi_passphrase_draft_key("Studio-Guest"))
        );

        state.open_wifi_passphrase("Studio-Guest");
        state.draft_edits.insert(
            wifi_passphrase_draft_key("Studio-Guest"),
            TextEdit::new("top-secret").secure(),
        );
        let secret = extract_wifi_passphrase(&state, "Studio-Guest");
        state.network_connect("Studio-Guest", Some(&secret));
        assert!(state.wifi_passphrase_target_ssid.is_none());
        assert_eq!(
            state.network.snapshot.active_ssid.as_deref(),
            Some("Studio-Guest")
        );

        // Saved profile autoconnect toggle and forget.
        state.network_set_autoconnect("wifi-kylver-0001", false);
        assert!(
            state
                .network
                .saved_profiles
                .iter()
                .find(|p| p.uuid == "wifi-kylver-0001")
                .is_some_and(|p| !p.autoconnect)
        );
        state.network_forget("Studio-Guest");
        assert!(
            !state
                .network
                .saved_profiles
                .iter()
                .any(|p| p.name == "Studio-Guest")
        );

        // VPN toggle on and off.
        state.network_vpn_toggle("wg-work-0001", true);
        assert_eq!(
            state.network.snapshot.active_vpn.as_deref(),
            Some("Work WireGuard")
        );
        state.network_vpn_toggle("wg-work-0001", false);
        assert!(state.network.snapshot.active_vpn.is_none());

        // Wi-Fi radio toggle off and back on.
        state.network_set_wifi(false);
        assert!(!state.network.snapshot.wireless_enabled);
        state.network_set_wifi(true);
        assert!(state.network.snapshot.wireless_enabled);
    }

    #[test]
    fn search_matches_static_keywords_and_dynamic_network_entities() {
        let (_host, mut state) = make_state();

        for query in [
            "network",
            "wifi",
            "wi-fi",
            "ethernet",
            "wired",
            "vpn",
            "wireguard",
            "openvpn",
            "saved",
            "forget",
            "dns",
            "mac",
            "ip",
            "scan",
            "kylver-5g",
            "studio-guest",
            "5 ghz",
            "2.4 ghz",
            "enp4s0",
            "wlan0",
            "wired connection 1",
            "work wireguard",
            "1.1.1.1",
            "dc:a6:32",
        ] {
            assert!(
                matches_search(&state, query),
                "expected Network page search to match `{query}`"
            );
        }

        assert!(!matches_search(&state, "nonexistent-xyzzy-token"));

        state.search_query.replace_text("nonexistent-xyzzy-token");
        let mut menu_layer = Vec::new();
        assert!(build(&state, &mut menu_layer).is_empty());
    }

    #[test]
    fn active_bssid_beats_stronger_inactive_duplicate_in_dedup_and_link_detail() {
        let aps = vec![
            WifiAccessPoint {
                ssid: "DualBand".to_owned(),
                bssid: "AA:BB:CC:00:00:05".to_owned(),
                strength: 88,
                frequency_mhz: 5180,
                band: "5ghz".to_owned(),
                secured: true,
                active: false,
            },
            WifiAccessPoint {
                ssid: "DualBand".to_owned(),
                bssid: "AA:BB:CC:00:00:02".to_owned(),
                strength: 54,
                frequency_mhz: 2437,
                band: "2.4ghz".to_owned(),
                secured: true,
                active: true,
            },
        ];

        let deduped = sort_and_dedup_access_points(&aps, Some("DualBand"));
        assert_eq!(deduped.len(), 1);
        assert!(deduped[0].active);
        assert_eq!(deduped[0].bssid, "AA:BB:CC:00:00:02");
        assert_eq!(deduped[0].strength, 54);
        assert_eq!(deduped[0].frequency_mhz, 2437);

        let snap = NetworkSnapshot {
            available: true,
            wireless_enabled: true,
            active_kind: NetworkKind::Wifi,
            active_ssid: Some("DualBand".to_owned()),
            access_points: aps,
            ..NetworkSnapshot::default()
        };
        assert_eq!(
            resolve_active_link_detail(&snap).as_deref(),
            Some("2.4 GHz (2437 MHz)")
        );
    }

    #[test]
    fn passphrase_guards_and_live_wifi_callbacks_behave_safely() {
        let (_host, mut state) = make_state();

        // Authoritative empty draft_edits entry must not fall back to stale wifi_passphrase_draft.
        state.open_wifi_passphrase("Studio-Guest");
        state.wifi_passphrase_draft = "stale-secret".to_owned();
        state.draft_edits.insert(
            wifi_passphrase_draft_key("Studio-Guest"),
            TextEdit::new("").secure(),
        );
        assert_eq!(extract_wifi_passphrase(&state, "Studio-Guest"), "");

        // Empty passphrase submission must record validation error and NOT connect.
        let prev_ssid = state.network.snapshot.active_ssid.clone();
        submit_wifi_passphrase(&mut state, "Studio-Guest");
        assert!(state.save_error.is_some());
        assert_eq!(state.network.snapshot.active_ssid, prev_ssid);
        assert_eq!(
            state.wifi_passphrase_target_ssid.as_deref(),
            Some("Studio-Guest")
        );

        // Typing a passphrase and clicking Connect on the AP row again must NOT wipe it.
        state.save_error = None;
        state.draft_edits.insert(
            wifi_passphrase_draft_key("Studio-Guest"),
            TextEdit::new("my-typed-pass").secure(),
        );
        connect_wifi_network(&mut state, "Studio-Guest");
        assert_eq!(
            extract_wifi_passphrase(&state, "Studio-Guest"),
            "my-typed-pass"
        );

        // Submitting non-empty passphrase connects cleanly and clears prompt.
        submit_wifi_passphrase(&mut state, "Studio-Guest");
        assert!(state.save_error.is_none());
        assert!(state.wifi_passphrase_target_ssid.is_none());
        assert_eq!(
            state.network.snapshot.active_ssid.as_deref(),
            Some("Studio-Guest")
        );

        // Disconnecting Wi-Fi when no Wi-Fi device is present must NOT disconnect active Ethernet.
        state
            .network
            .snapshot
            .devices
            .retain(|d| d.kind != NetworkKind::Wifi);
        assert_eq!(state.network.snapshot.active_kind, NetworkKind::Ethernet);
        assert_eq!(
            state.network.snapshot.active_iface.as_deref(),
            Some("enp4s0")
        );
        disconnect_wifi_network(&mut state);
        assert_eq!(state.network.snapshot.active_kind, NetworkKind::Ethernet);
        assert_eq!(
            state.network.snapshot.active_iface.as_deref(),
            Some("enp4s0")
        );
    }

    #[test]
    fn vpn_active_ip_prefers_exact_iface_and_separates_wireguard_from_tun_tap() {
        let devices = vec![
            NetworkDeviceInfo {
                object_path: "/dev/tun0".to_owned(),
                iface: "tun0".to_owned(),
                kind: NetworkKind::Disconnected,
                state: 100,
                connected: true,
                ipv4_address: Some("10.9.0.5".to_owned()),
                gateway: None,
                speed_mbps: None,
            },
            NetworkDeviceInfo {
                object_path: "/dev/wg0".to_owned(),
                iface: "wg0".to_owned(),
                kind: NetworkKind::Disconnected,
                state: 100,
                connected: true,
                ipv4_address: Some("10.200.0.2".to_owned()),
                gateway: None,
                speed_mbps: None,
            },
            NetworkDeviceInfo {
                object_path: "/dev/corp".to_owned(),
                iface: "corp-wg".to_owned(),
                kind: NetworkKind::Disconnected,
                state: 100,
                connected: true,
                ipv4_address: Some("10.201.0.9".to_owned()),
                gateway: None,
                speed_mbps: None,
            },
        ];

        let exact_vpn = VpnConnection {
            uuid: "wg-exact".to_owned(),
            name: "corp-wg".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: true,
            state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            settings_path: None,
            active_path: None,
        };
        assert_eq!(
            resolve_vpn_active_ip(&exact_vpn, &devices).as_deref(),
            Some("10.201.0.9")
        );

        let generic_wg = VpnConnection {
            uuid: "wg-generic".to_owned(),
            name: "Home WireGuard".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: true,
            state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            settings_path: None,
            active_path: None,
        };
        assert_eq!(
            resolve_vpn_active_ip(&generic_wg, &devices).as_deref(),
            Some("10.200.0.2")
        );

        let ovpn = VpnConnection {
            uuid: "ovpn-1".to_owned(),
            name: "Office OpenVPN".to_owned(),
            vpn_type: "openvpn".to_owned(),
            active: true,
            state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            settings_path: None,
            active_path: None,
        };
        assert_eq!(
            resolve_vpn_active_ip(&ovpn, &devices).as_deref(),
            Some("10.9.0.5")
        );
    }

    #[test]
    fn headless_rune_renders_connected_passphrase_and_unavailable_states() {
        let (_host, mut state) = make_state();
        state.network.snapshot.stats = Some(NetworkStats {
            iface: "enp4s0".to_owned(),
            rx_bytes: 12_345_678,
            tx_bytes: 2_345_678,
            rx_bytes_per_sec: 1_572_864.0,
            tx_bytes_per_sec: 262_144.0,
        });
        state.network.snapshot.devices.push(NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/3".to_owned(),
            iface: "enp5s0".to_owned(),
            kind: NetworkKind::Ethernet,
            state: 30,
            connected: false,
            ipv4_address: None,
            gateway: None,
            speed_mbps: None,
        });
        state.network.snapshot.vpns.push(VpnConnection {
            uuid: "ovpn-lab-0002".to_owned(),
            name: "Lab OpenVPN".to_owned(),
            vpn_type: "openvpn".to_owned(),
            active: false,
            state: NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
            settings_path: None,
            active_path: None,
        });
        state.network.snapshot.devices.push(NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/9".to_owned(),
            iface: "wg0".to_owned(),
            kind: NetworkKind::Disconnected,
            state: 100,
            connected: true,
            ipv4_address: Some("10.8.0.2".to_owned()),
            gateway: None,
            speed_mbps: None,
        });
        state.network_vpn_toggle("wg-work-0001", true);

        let mut rt = make_runtime(state);
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        // 1. Rich connected state.
        let glass = rt.inspect_state(|s| s.glass_spec());
        let commit = rt
            .step_frame(0.016, glass)
            .expect("connected step_frame")
            .expect("connected frame commit");
        assert!(
            commit.instance_count > 20,
            "connected Network page must render >20 Rune instances, got {}",
            commit.instance_count
        );
        assert!(rt.max_seen_atlas_row() > 0);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        // 2. Passphrase-expanded state with focused secure input.
        let _ = rt.update_state(|s, _| {
            s.open_wifi_passphrase("Studio-Guest");
            let mut edit = TextEdit::new("hunter2").secure();
            edit.focused = true;
            s.draft_edits
                .insert(wifi_passphrase_draft_key("Studio-Guest"), edit);
            true
        });
        rt.set_keyboard_focus(true);
        let commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("passphrase step_frame")
            .expect("passphrase frame commit");
        assert!(
            commit.instance_count > 20,
            "passphrase-expanded Network page must render >20 Rune instances, got {}",
            commit.instance_count
        );
        let ime = rt.ime_state();
        assert!(
            ime.enabled && ime.secure,
            "focused Wi-Fi passphrase input must publish enabled + secure IME state; got {ime:?}"
        );
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        // 3. Wi-Fi radio off + empty saved profiles + empty VPNs.
        let _ = rt.update_state(|s, _| {
            s.cancel_wifi_passphrase();
            s.network.snapshot.wireless_enabled = false;
            s.network.snapshot.connectivity = ConnectivityState::Limited;
            s.network.snapshot.vpns.clear();
            s.network.saved_profiles.clear();
            true
        });
        let commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("radio-off step_frame")
            .expect("radio-off frame commit");
        assert!(commit.instance_count > 20);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        // 4. NetworkManager unavailable state.
        let _ = rt.update_state(|s, _| {
            s.network.snapshot.available = false;
            true
        });
        let commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("unavailable step_frame")
            .expect("unavailable frame commit");
        assert!(
            commit.instance_count > 20,
            "unavailable Network page must still render full shell + unavailable card (>20 instances), got {}",
            commit.instance_count
        );
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
}
