// SPDX-License-Identifier: MIT

use super::{device_matches, format_band_label, keyed_group_card, mono_pill};
use crate::controls::{
    ActionButton, action_button, card_surface, mono_font, panel_border, readable_accent_ink,
    readable_body_ink, row_desc_font, row_title_font, small_medium_font,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{NetworkDeviceFailure, NetworkDevicePendingOp, SettingsState};
use kylver_kit::{IconName, KylverLook};
use kylver_services::network::{
    NM_DEVICE_STATE_ACTIVATED, NM_DEVICE_STATE_CONFIG, NM_DEVICE_STATE_DEACTIVATING,
    NM_DEVICE_STATE_FAILED, NM_DEVICE_STATE_IP_CHECK, NM_DEVICE_STATE_IP_CONFIG,
    NM_DEVICE_STATE_NEED_AUTH, NM_DEVICE_STATE_PREPARE, NM_DEVICE_STATE_SECONDARIES,
    NM_DEVICE_STATE_UNAVAILABLE, NM_DEVICE_STATE_UNMANAGED,
};
use kylver_services::{ConnectivityState, NetworkDeviceInfo, NetworkKind, NetworkSnapshot};
use rune::{Color, Cursor, El, col, el, row, text};

const HERO_META: SearchMeta = SearchMeta::new(
    "network-active-hero",
    "Active Connection & Link Details",
    "Network connectivity, throughput, IPv4, gateway, DNS, MAC address, link speed, and band.",
    "active connection link details network connectivity connected limited captive portal offline throughput rx tx ipv4 ip gateway dns mac speed band",
);
const ETHERNET_META: SearchMeta = SearchMeta::new(
    "network-ethernet",
    "Ethernet",
    "Wired cable LAN interface link speed connect disconnect retry details.",
    "ethernet wired cable lan interface link speed connect disconnect retry carrier unmanaged unavailable",
);

fn hero_matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    HERO_META.matches(query)
        || matches_link_details(state, query)
        || (state.network.snapshot.active_kind == NetworkKind::Ethernet
            && ETHERNET_META.matches(query))
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if hero_matches_query(state, query) {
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

#[derive(Clone, Copy)]
struct DetailField<'a> {
    key: &'a str,
    label: &'a str,
}

impl<'a> DetailField<'a> {
    const fn new(key: &'a str, label: &'a str) -> Self {
        Self { key, label }
    }
}

fn non_empty_detail(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}

fn copy_detail_button(
    look: &KylverLook,
    field: DetailField<'_>,
    value: String,
    copied: bool,
) -> El {
    let c = &look.kit.c;
    let surface = card_surface(look);
    let (fill, border, ink, icon, a11y_label, hover) = if copied {
        let ink = readable_accent_ink(look, surface, c.success.bg, c.success.fg);
        (
            c.success.bg,
            c.success.border,
            ink,
            IconName::Check,
            format!("Copied {}", field.label),
            c.success.bg,
        )
    } else {
        let ink = readable_body_ink(look, c.bg_base, surface, c.text_muted);
        (
            Color::TRANSPARENT,
            panel_border(look),
            ink,
            IconName::Copy,
            format!("Copy {}", field.label),
            c.hover,
        )
    };
    let key_owned = field.key.to_owned();
    el().key(format!("network-detail-copy-{}", field.key))
        .role("button")
        .label(a11y_label)
        .size(24.0, 24.0)
        .center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(hover)
        .press(c.pressed)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.copy_network_detail(&key_owned, &value);
        })
        .child(look.icon_el(icon, 13.0, ink))
}

fn build_detail_cell(
    look: &KylverLook,
    field: DetailField<'_>,
    display: String,
    copy_btn: Option<El>,
) -> El {
    let c = &look.kit.c;
    let mut value_row = row()
        .min_w(0.0)
        .max_w_full()
        .min_h(24.0)
        .gap(6.0)
        .items_center()
        .child(
            text(display)
                .font(mono_font(look))
                .color(c.text_base)
                .shrink()
                .min_w(0.0)
                .wrap(),
        );
    if let Some(btn) = copy_btn {
        value_row = value_row.child(btn);
    }
    col()
        .key(format!("network-detail-{}", field.key))
        .min_w(108.0)
        .max_w_full()
        .shrink()
        .gap(2.0)
        .child(
            text(field.label.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted),
        )
        .child(value_row)
}

fn detail_cell(
    state: &SettingsState,
    look: &KylverLook,
    field: DetailField<'_>,
    value: Option<String>,
) -> El {
    let clean = non_empty_detail(value);
    let display = clean.clone().unwrap_or_else(|| "\u{2014}".to_owned());
    let copied = state.is_network_detail_copied(field.key);
    let copy_btn = clean.map(|raw| copy_detail_button(look, field, raw, copied));
    build_detail_cell(look, field, display, copy_btn)
}

fn plain_detail_cell(look: &KylverLook, field: DetailField<'_>, value: String) -> El {
    build_detail_cell(look, field, value, None)
}

pub(super) fn active_connection_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows: Vec<(String, El)> = Vec::new();
    let hero_match = hero_matches_query(state, query);

    append_non_ethernet_hero(state, look, hero_match, &mut rows);
    append_ethernet_rows(state, look, query, &mut rows);

    keyed_group_card(look, "network-card-active", rows)
}

fn append_non_ethernet_hero(
    state: &SettingsState,
    look: &KylverLook,
    hero_match: bool,
    rows: &mut Vec<(String, El)>,
) {
    let snap = &state.network.snapshot;
    if has_primary_ethernet_device(snap) || !hero_match {
        return;
    }
    rows.push(("hero".to_owned(), hero_row(snap, look)));
    if matches!(snap.active_kind, NetworkKind::Wifi | NetworkKind::Ethernet) {
        rows.push(("details".to_owned(), link_details(state, look)));
    }
}

fn has_primary_ethernet_device(snap: &NetworkSnapshot) -> bool {
    let Some(primary) = primary_ethernet_iface(snap) else {
        return false;
    };
    snap.devices
        .iter()
        .any(|d| d.kind == NetworkKind::Ethernet && d.iface == primary)
}

fn matches_ethernet_row(
    dev: &NetworkDeviceInfo,
    query: &SearchQuery,
    eth_match: bool,
    primary_hero_match: bool,
) -> bool {
    eth_match || primary_hero_match || device_matches(dev, query)
}

fn append_ethernet_rows(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    rows: &mut Vec<(String, El)>,
) {
    let snap = &state.network.snapshot;
    let hero_match = HERO_META.matches(query) || matches_link_details(state, query);
    let eth_match = ETHERNET_META.matches(query);
    let primary_eth_iface = primary_ethernet_iface(snap);
    for (idx, dev) in snap
        .devices
        .iter()
        .filter(|d| d.kind == NetworkKind::Ethernet)
        .enumerate()
    {
        let is_primary = primary_eth_iface == Some(dev.iface.as_str());
        if !matches_ethernet_row(dev, query, eth_match, is_primary && hero_match) {
            continue;
        }
        let ctx = EthernetItemCtx {
            idx,
            dev,
            is_primary,
        };
        rows.push((
            format!("eth-{idx}-{}", dev.iface),
            ethernet_item(state, look, &ctx, query),
        ));
    }
}

fn primary_ethernet_iface(snap: &NetworkSnapshot) -> Option<&str> {
    if snap.active_kind != NetworkKind::Ethernet {
        return None;
    }
    snap.active_iface.as_deref().or_else(|| {
        snap.devices
            .iter()
            .find(|d| d.kind == NetworkKind::Ethernet && d.connected)
            .map(|d| d.iface.as_str())
    })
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

fn vpn_pill(look: &KylverLook, key: &str, vpn_name: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let vpn_fill = kit.alpha(c.bg_accent, 0.14);
    let vpn_ink = readable_accent_ink(look, card_surface(look), vpn_fill, c.text_accent);
    row()
        .key(key.to_owned())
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
        )
}

fn connection_badges(snap: &NetworkSnapshot, look: &KylverLook, connected: bool) -> El {
    let mut right_cluster = row()
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center();

    if let Some(vpn_name) = snap.active_vpn.as_deref().filter(|s| !s.trim().is_empty()) {
        right_cluster = right_cluster.child(vpn_pill(look, "network-hero-vpn-pill", vpn_name));
    }

    if let Some(text_rate) = throughput_label(snap, connected) {
        right_cluster = right_cluster.child(mono_pill(
            look,
            "network-hero-throughput".to_owned(),
            text_rate,
            false,
        ));
    }

    let (label, tone) = connectivity_badge_spec(snap.connectivity, snap.active_kind);
    right_cluster.child(tone_badge(look, "network-connectivity-badge", label, tone))
}

fn throughput_label(snap: &NetworkSnapshot, connected: bool) -> Option<String> {
    if let Some(stats) = &snap.stats {
        let rx = format_throughput_rate(stats.rx_bytes_per_sec);
        let tx = format_throughput_rate(stats.tx_bytes_per_sec);
        Some(format!("\u{2193} {rx}  \u{2191} {tx}"))
    } else if connected {
        Some("\u{2193} 0 B/s  \u{2191} 0 B/s".to_owned())
    } else {
        None
    }
}

fn link_details(state: &SettingsState, look: &KylverLook) -> El {
    let net = &state.network;
    let snap = &net.snapshot;
    let active_dev = snap
        .active_iface
        .as_deref()
        .and_then(|iface| snap.devices.iter().find(|d| d.iface == iface))
        .or_else(|| snap.devices.iter().find(|d| d.connected));

    let ipv4 = non_empty_detail(snap.ipv4_address.clone())
        .or_else(|| active_dev.and_then(|d| non_empty_detail(d.ipv4_address.clone())));
    let gateway = non_empty_detail(snap.gateway.clone())
        .or_else(|| active_dev.and_then(|d| non_empty_detail(d.gateway.clone())));
    let dns = (!net.dns_servers.is_empty()).then(|| net.dns_servers.join(", "));
    let mac = non_empty_detail(net.mac_address.clone());
    let link = non_empty_detail(resolve_active_link_detail(snap));

    row()
        .key("network-link-details-row")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(10.0, 18.0)
        .child(detail_cell(
            state,
            look,
            DetailField::new("ipv4", "IPv4"),
            ipv4,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new("gateway", "Gateway"),
            gateway,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new("dns", "DNS"),
            dns,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new("mac", "MAC"),
            mac,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new("link", "Link"),
            link,
        ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EthernetAction {
    None,
    Connect,
    Disconnect,
    RetryConnect,
    RetryDisconnect,
    Pending(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EthernetRowSpec {
    pub(super) subtitle: String,
    pub(super) badge_label: &'static str,
    pub(super) badge_tone: ConnectivityTone,
    pub(super) action: EthernetAction,
}

fn is_nm_connecting(state: u32) -> bool {
    matches!(
        state,
        NM_DEVICE_STATE_PREPARE
            | NM_DEVICE_STATE_CONFIG
            | NM_DEVICE_STATE_IP_CONFIG
            | NM_DEVICE_STATE_IP_CHECK
            | NM_DEVICE_STATE_SECONDARIES
    )
}

fn has_no_cable(dev: &NetworkDeviceInfo) -> bool {
    dev.state == NM_DEVICE_STATE_UNAVAILABLE || dev.carrier == Some(false)
}

fn pending_ethernet_spec(
    dev: &NetworkDeviceInfo,
    pending: Option<NetworkDevicePendingOp>,
) -> Option<EthernetRowSpec> {
    if pending == Some(NetworkDevicePendingOp::Connecting) || is_nm_connecting(dev.state) {
        return Some(EthernetRowSpec {
            subtitle: "Establishing wired Ethernet connection\u{2026}".to_owned(),
            badge_label: "Connecting\u{2026}",
            badge_tone: ConnectivityTone::Accent,
            action: EthernetAction::Pending("Connecting\u{2026}"),
        });
    }
    if pending == Some(NetworkDevicePendingOp::Disconnecting)
        || dev.state == NM_DEVICE_STATE_DEACTIVATING
    {
        return Some(EthernetRowSpec {
            subtitle: "Disconnecting wired Ethernet interface\u{2026}".to_owned(),
            badge_label: "Disconnecting\u{2026}",
            badge_tone: ConnectivityTone::Muted,
            action: EthernetAction::Pending("Disconnecting\u{2026}"),
        });
    }
    None
}

fn connected_ethernet_spec(
    is_primary: bool,
    connectivity: ConnectivityState,
    failure: Option<&NetworkDeviceFailure>,
) -> EthernetRowSpec {
    if let Some(err) = failure.filter(|f| f.op == NetworkDevicePendingOp::Disconnecting) {
        return EthernetRowSpec {
            subtitle: err.message.clone(),
            badge_label: "Connected",
            badge_tone: ConnectivityTone::Warning,
            action: EthernetAction::RetryDisconnect,
        };
    }
    let (badge_label, badge_tone) = if is_primary {
        connectivity_badge_spec(connectivity, NetworkKind::Ethernet)
    } else {
        ("Connected", ConnectivityTone::Accent)
    };
    let subtitle = if is_primary {
        "Active wired Ethernet connection"
    } else {
        "Wired Ethernet connected"
    };
    EthernetRowSpec {
        subtitle: subtitle.to_owned(),
        badge_label,
        badge_tone,
        action: EthernetAction::Disconnect,
    }
}

pub(super) struct EthernetSpecInput<'a> {
    pub(super) dev: &'a NetworkDeviceInfo,
    pub(super) is_primary: bool,
    pub(super) connectivity: ConnectivityState,
    pub(super) pending: Option<NetworkDevicePendingOp>,
    pub(super) failure: Option<&'a NetworkDeviceFailure>,
}

struct EthernetItemCtx<'a> {
    idx: usize,
    dev: &'a NetworkDeviceInfo,
    is_primary: bool,
}

struct EthernetRowView<'a> {
    ctx: &'a EthernetItemCtx<'a>,
    spec: &'a EthernetRowSpec,
    disclosure_id: &'a str,
    expanded: bool,
}

fn failed_ethernet_spec(failure: Option<&NetworkDeviceFailure>) -> EthernetRowSpec {
    let subtitle = failure
        .map(|f| f.message.trim())
        .filter(|m| !m.is_empty())
        .map_or_else(
            || "Connection failed. Check the cable and profile settings, then retry.".to_owned(),
            str::to_owned,
        );
    EthernetRowSpec {
        subtitle,
        badge_label: "Failed",
        badge_tone: ConnectivityTone::Warning,
        action: EthernetAction::RetryConnect,
    }
}

fn disconnected_ethernet_spec(
    dev: &NetworkDeviceInfo,
    failure: Option<&NetworkDeviceFailure>,
) -> EthernetRowSpec {
    if dev.state == NM_DEVICE_STATE_UNMANAGED {
        return EthernetRowSpec {
            subtitle:
                "Managed outside NetworkManager. Enable management in NetworkManager to connect."
                    .to_owned(),
            badge_label: "Unmanaged",
            badge_tone: ConnectivityTone::Muted,
            action: EthernetAction::None,
        };
    }
    if has_no_cable(dev) {
        return EthernetRowSpec {
            subtitle: "No Ethernet cable detected. Plug in a cable to connect.".to_owned(),
            badge_label: "No cable",
            badge_tone: ConnectivityTone::Warning,
            action: EthernetAction::None,
        };
    }
    if dev.state == NM_DEVICE_STATE_NEED_AUTH {
        return EthernetRowSpec {
            subtitle:
                "Authentication required (such as 802.1X). Check your wired profile and retry."
                    .to_owned(),
            badge_label: "Auth required",
            badge_tone: ConnectivityTone::Warning,
            action: EthernetAction::RetryConnect,
        };
    }
    if dev.state == NM_DEVICE_STATE_FAILED || failure.is_some() {
        return failed_ethernet_spec(failure);
    }
    EthernetRowSpec {
        subtitle: "Ready to connect".to_owned(),
        badge_label: "Disconnected",
        badge_tone: ConnectivityTone::Muted,
        action: EthernetAction::Connect,
    }
}

pub(super) fn ethernet_row_spec(input: &EthernetSpecInput<'_>) -> EthernetRowSpec {
    if let Some(spec) = pending_ethernet_spec(input.dev, input.pending) {
        return spec;
    }
    if input.dev.connected || input.dev.state == NM_DEVICE_STATE_ACTIVATED {
        return connected_ethernet_spec(input.is_primary, input.connectivity, input.failure);
    }
    disconnected_ethernet_spec(input.dev, input.failure)
}

pub(super) fn ethernet_details_disclosure_id(iface: &str) -> String {
    format!("network-eth-details-{iface}")
}

fn ethernet_details_match_query(
    state: &SettingsState,
    ctx: &EthernetItemCtx<'_>,
    query: &SearchQuery,
) -> bool {
    if query.is_empty() {
        return false;
    }
    let speed = ctx
        .dev
        .speed_mbps
        .filter(|&mbps| mbps > 0)
        .map(|mbps| format!("{mbps} Mbps"))
        .unwrap_or_default();
    let mut fields: Vec<&str> = vec![&speed];
    if let Some(ip) = ctx.dev.ipv4_address.as_deref() {
        fields.push(ip);
    }
    if let Some(gw) = ctx.dev.gateway.as_deref() {
        fields.push(gw);
    }
    if ctx.is_primary {
        if let Some(mac) = state.network.mac_address.as_deref() {
            fields.push(mac);
        }
        if let Some(vpn) = state
            .network
            .snapshot
            .active_vpn
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            fields.push(vpn);
        }
        for dns in &state.network.dns_servers {
            fields.push(dns.as_str());
        }
    }
    query.matches_fields(&fields)
}

fn ethernet_item(
    state: &SettingsState,
    look: &KylverLook,
    ctx: &EthernetItemCtx<'_>,
    query: &SearchQuery,
) -> El {
    let snap = &state.network.snapshot;
    let spec_input = EthernetSpecInput {
        dev: ctx.dev,
        is_primary: ctx.is_primary,
        connectivity: snap.connectivity,
        pending: state.network_device_pending_op(&ctx.dev.iface),
        failure: state.network_device_failure(&ctx.dev.iface),
    };
    let spec = ethernet_row_spec(&spec_input);
    let disclosure_id = ethernet_details_disclosure_id(&ctx.dev.iface);
    let expanded = state.is_disclosure_open(
        &disclosure_id,
        ethernet_details_match_query(state, ctx, query),
    );
    let view = EthernetRowView {
        ctx,
        spec: &spec,
        disclosure_id: &disclosure_id,
        expanded,
    };

    let main_row = ethernet_row(look, &view);
    let mut wrapper = col().w_full().min_w(0.0).child(main_row);
    if expanded {
        wrapper = wrapper.child(ethernet_details_panel(state, look, ctx));
    }
    wrapper
}

fn ethernet_row(look: &KylverLook, view: &EthernetRowView<'_>) -> El {
    let c = &look.kit.c;
    let dev = view.ctx.dev;
    let idx = view.ctx.idx;
    let icon_ink = if dev.connected {
        c.icon_accent
    } else {
        c.text_muted
    };
    let header = row()
        .grow(1.0)
        .shrink()
        .min_w(210.0)
        .gap(12.0)
        .items_center()
        .child(look.icon_el(IconName::Ethernet, 16.0, icon_ink))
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
                    text(view.spec.subtitle.clone())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        );
    let controls = ethernet_controls(look, view);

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

fn ethernet_controls(look: &KylverLook, view: &EthernetRowView<'_>) -> El {
    let dev = view.ctx.dev;
    let idx = view.ctx.idx;
    let status_key = format!("network-eth-status-{idx}-{}", dev.iface);
    let mut controls = row()
        .key(format!("network-eth-controls-{idx}-{}", dev.iface))
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(tone_badge(
            look,
            &status_key,
            view.spec.badge_label,
            view.spec.badge_tone,
        ));

    let disc_owned = view.disclosure_id.to_owned();
    let expanded = view.expanded;
    let chevron = if expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    controls = controls.child(
        ActionButton::new(
            format!("network-eth-details-toggle-{idx}-{}", dev.iface),
            "Details",
        )
        .a11y_label(format!("Details for {}", dev.iface))
        .trailing_icon(chevron)
        .build(look, move |s, _| s.toggle_disclosure(&disc_owned, expanded)),
    );

    if let Some(btn) = ethernet_action_button(look, idx, &dev.iface, view.spec.action) {
        controls = controls.child(btn);
    }
    controls
}

fn ethernet_action_button(
    look: &KylverLook,
    idx: usize,
    iface: &str,
    action: EthernetAction,
) -> Option<El> {
    let target = iface.to_owned();
    match action {
        EthernetAction::None => None,
        EthernetAction::Disconnect => Some(action_button(
            look,
            format!("network-eth-disconnect-{idx}-{iface}"),
            format!("Disconnect {iface}"),
            None,
            false,
            false,
            move |s, _| s.network_disconnect(Some(&target)),
        )),
        EthernetAction::Connect => Some(action_button(
            look,
            format!("network-eth-connect-{idx}-{iface}"),
            format!("Connect to {iface}"),
            None,
            true,
            false,
            move |s, _| s.network_connect_device(&target),
        )),
        EthernetAction::RetryConnect => Some(action_button(
            look,
            format!("network-eth-retry-{idx}-{iface}"),
            format!("Retry connecting to {iface}"),
            Some(IconName::Refresh),
            false,
            false,
            move |s, _| s.network_connect_device(&target),
        )),
        EthernetAction::RetryDisconnect => Some(action_button(
            look,
            format!("network-eth-retry-{idx}-{iface}"),
            format!("Retry disconnecting {iface}"),
            Some(IconName::Refresh),
            false,
            false,
            move |s, _| s.network_disconnect(Some(&target)),
        )),
        EthernetAction::Pending(label) => {
            let qualified = if label.starts_with("Connecting") {
                format!("Connecting to {iface}\u{2026}")
            } else if label.starts_with("Disconnecting") {
                format!("Disconnecting {iface}\u{2026}")
            } else {
                label.to_owned()
            };
            Some(action_button(
                look,
                format!("network-eth-pending-{idx}-{iface}"),
                qualified,
                None,
                false,
                true,
                |_, _| {},
            ))
        }
    }
}

fn append_primary_ethernet_details(state: &SettingsState, look: &KylverLook, panel: El) -> El {
    let net = &state.network;
    let snap = &net.snapshot;
    let dns = (!net.dns_servers.is_empty()).then(|| net.dns_servers.join(", "));
    let mac = non_empty_detail(net.mac_address.clone());
    let mut panel = panel
        .child(detail_cell(
            state,
            look,
            DetailField::new("dns", "DNS"),
            dns,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new("mac", "MAC"),
            mac,
        ));
    if let Some(rate) = throughput_label(snap, true) {
        panel = panel.child(plain_detail_cell(
            look,
            DetailField::new("throughput", "Throughput"),
            rate,
        ));
    }
    if let Some(vpn_name) = snap.active_vpn.as_deref().filter(|s| !s.trim().is_empty()) {
        panel = panel.child(vpn_pill(look, "network-hero-vpn-pill", vpn_name));
    }
    panel
}

fn ethernet_details_panel(
    state: &SettingsState,
    look: &KylverLook,
    ctx: &EthernetItemCtx<'_>,
) -> El {
    let snap = &state.network.snapshot;
    let dev = ctx.dev;
    let idx = ctx.idx;
    let is_primary = ctx.is_primary;
    let ipv4 = non_empty_detail(dev.ipv4_address.clone()).or_else(|| {
        is_primary
            .then(|| non_empty_detail(snap.ipv4_address.clone()))
            .flatten()
    });
    let gateway = non_empty_detail(dev.gateway.clone()).or_else(|| {
        is_primary
            .then(|| non_empty_detail(snap.gateway.clone()))
            .flatten()
    });
    let link = dev
        .speed_mbps
        .filter(|&mbps| mbps > 0)
        .map(|mbps| format!("{mbps} Mbps"))
        .or_else(|| has_no_cable(dev).then(|| "No cable".to_owned()));

    let ipv4_key = format!("{idx}-ipv4");
    let gateway_key = format!("{idx}-gateway");
    let link_key = format!("{idx}-link");

    let panel = row()
        .key(format!("network-eth-details-{idx}-{}", dev.iface))
        .w_full()
        .min_w(0.0)
        .pl(46.0)
        .pr(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(10.0, 18.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
        .fill(look.kit.alpha(look.kit.c.bg_accent, 0.04))
        .child(detail_cell(
            state,
            look,
            DetailField::new(&ipv4_key, "IPv4"),
            ipv4,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new(&gateway_key, "Gateway"),
            gateway,
        ))
        .child(detail_cell(
            state,
            look,
            DetailField::new(&link_key, "Link"),
            link,
        ));

    if is_primary {
        append_primary_ethernet_details(state, look, panel)
    } else {
        panel
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectivityTone {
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

fn tone_badge(look: &KylverLook, key: &str, label: &str, tone: ConnectivityTone) -> El {
    let kit = &look.kit;
    let c = &kit.c;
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
        .key(key.to_owned())
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(label.to_owned())
                .font(small_medium_font(look))
                .color(ink),
        )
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
