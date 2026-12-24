// SPDX-License-Identifier: MIT

use super::{device_matches, format_band_label, keyed_group_card, mono_pill};
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, mono_font, panel_border,
    readable_accent_ink, row_desc_font, row_title_font, small_medium_font,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use kylver_services::ConnectivityState;
use kylver_services::{NetworkDeviceInfo, NetworkKind, NetworkSnapshot};
use rune::{El, col, el, row, text};

const HERO_META: SearchMeta = SearchMeta::new(
    "network-active-hero",
    "Active Connection & Link Details",
    "Network connectivity, throughput, IPv4, gateway, DNS, MAC address, link speed, and band.",
    "active connection link details network connectivity connected limited captive portal offline throughput rx tx ipv4 ip gateway dns mac speed band",
);
const ETHERNET_META: SearchMeta = SearchMeta::new(
    "network-ethernet",
    "Ethernet",
    "Wired cable LAN interface link speed connect disconnect.",
    "ethernet wired cable lan interface link speed connect disconnect",
);

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if HERO_META.matches(query) || matches_link_details(state, query) {
        return true;
    }
    state
        .network
        .snapshot
        .devices
        .iter()
        .filter(|d| d.kind == NetworkKind::Ethernet)
        .any(|d| ETHERNET_META.matches(query) || device_matches(d, query))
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

pub(super) fn active_connection_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let net = &state.network;
    let snap = &net.snapshot;
    let mut rows: Vec<(String, El)> = Vec::new();

    if HERO_META.matches(query) || matches_link_details(state, query) {
        rows.push(("hero".to_owned(), hero_row(snap, look)));
        rows.push(("details".to_owned(), link_details(state, look)));
    }

    let eth_section_match = ETHERNET_META.matches(query);
    for (idx, dev) in snap
        .devices
        .iter()
        .filter(|d| d.kind == NetworkKind::Ethernet)
        .enumerate()
    {
        if !eth_section_match && !device_matches(dev, query) {
            continue;
        }

        let eth_row = ethernet_row(look, idx, dev);
        rows.push((format!("eth-{idx}-{}", dev.iface), eth_row));
    }

    keyed_group_card(look, "network-card-active", rows)
}

fn matches_link_details(state: &SettingsState, query: &SearchQuery) -> bool {
    let net = &state.network;
    let snap = &net.snapshot;
    let fields: Vec<&str> = [
        &snap.active_iface,
        &snap.active_ssid,
        &snap.active_vpn,
        &snap.ipv4_address,
        &snap.gateway,
        &net.mac_address,
    ]
    .into_iter()
    .flatten()
    .chain(&net.dns_servers)
    .map(String::as_str)
    .collect();
    query.matches_fields(&fields)
}

fn hero_row(snap: &NetworkSnapshot, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let (transport_icon, connected) = match snap.active_kind {
        NetworkKind::Wifi => (IconName::Wifi, true),
        NetworkKind::Ethernet => (IconName::Ethernet, true),
        NetworkKind::Disconnected => (IconName::Network, false),
    };

    let (hero_title, hero_subtitle) = connection_labels(snap);
    let icon_tile = transport_tile(look, transport_icon, connected);
    let right_cluster = connection_badges(snap, look, connected);
    let header = row()
        .grow(1.0)
        .shrink()
        .min_w(200.0)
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
        );
    row()
        .key("network-active-hero")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(8.0, 14.0)
        .items_center()
        .child(header)
        .child(right_cluster)
}

fn connection_labels(snap: &NetworkSnapshot) -> (String, String) {
    match snap.active_kind {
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
    }
}

fn transport_tile(look: &KylverLook, transport_icon: IconName, connected: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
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

    el().key("network-hero-transport-icon")
        .size(40.0, 40.0)
        .center()
        .radius(look.round(10.0))
        .fill(tile_fill)
        .border(1.0, tile_border)
        .child(look.icon_el(transport_icon, 18.0, tile_ink))
}

fn connection_badges(snap: &NetworkSnapshot, look: &KylverLook, connected: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut right_cluster = row()
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center();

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

    right_cluster.child(connectivity_badge(
        look,
        snap.connectivity,
        snap.active_kind,
    ))
}

fn link_details(state: &SettingsState, look: &KylverLook) -> El {
    let net = &state.network;
    let snap = &net.snapshot;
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

    row()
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
        .child(detail_cell(look, "link", "Link", link))
}

fn ethernet_row(look: &KylverLook, idx: usize, dev: &NetworkDeviceInfo) -> El {
    let c = &look.kit.c;
    let controls = ethernet_controls(look, idx, dev);
    let desc = if dev.connected {
        "Wired Ethernet interface (active)"
    } else {
        "Wired Ethernet interface (disconnected)"
    };

    let header = row()
        .grow(1.0)
        .shrink()
        .min_w(210.0)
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
        );

    row()
        .key(format!("network-eth-row-{idx}-{}", dev.iface))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .child(header)
        .child(controls)
}

fn ethernet_controls(look: &KylverLook, idx: usize, dev: &NetworkDeviceInfo) -> El {
    let mut controls = row()
        .key(format!("network-eth-controls-{idx}-{}", dev.iface))
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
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
    controls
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

pub(super) fn format_throughput_rate(bytes_per_sec: f64) -> String {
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

pub(super) fn resolve_active_link_detail(snap: &NetworkSnapshot) -> Option<String> {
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
