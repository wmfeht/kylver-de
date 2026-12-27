// SPDX-License-Identifier: MIT

use super::{keyed_group_card, mono_pill};
use crate::controls::{
    ActionButton, BadgeTone, action_button, badge_pill, danger_action_button, mono_font,
    row_desc_font, row_title_font, small_medium_font, switch_control,
};
use crate::host::SavedNetworkProfile;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use kylver_services::NetworkDeviceInfo;
use kylver_services::NetworkSnapshot;
use kylver_services::network::{
    NM_ACTIVE_CONNECTION_STATE_ACTIVATING, NM_ACTIVE_CONNECTION_STATE_DEACTIVATING, VpnConnection,
};
use rune::{El, col, row, text};

const SAVED_EMPTY_DESC: &str = "No saved network profiles. Joined Wi-Fi and Ethernet profiles stored by NetworkManager appear here.";
const SAVED_META: SearchMeta = SearchMeta::new(
    "network-saved-empty",
    "Saved Networks",
    "",
    "saved networks profiles autoconnect auto-connect forget wifi ethernet",
);
const VPN_EMPTY_TITLE: &str = "No VPN profiles configured";
const VPN_EMPTY_DESC: &str =
    "Import a WireGuard or OpenVPN profile in NetworkManager to connect from Settings.";
const VPN_META: SearchMeta = SearchMeta::new(
    "network-vpn-empty",
    "VPN Connections",
    "",
    "vpn connections wireguard openvpn tunnel shield security",
);

fn saved_meta_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    if state.network.saved_profiles.is_empty() {
        SAVED_META.matches_with(query, &[SAVED_EMPTY_DESC])
    } else {
        SAVED_META.matches(query)
    }
}

fn vpn_meta_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    if state.network.snapshot.vpns.is_empty() {
        VPN_META.matches_with(query, &[VPN_EMPTY_TITLE, VPN_EMPTY_DESC])
    } else {
        VPN_META.matches(query)
    }
}

pub(super) fn saved_matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    saved_meta_matches(state, query)
        || state
            .network
            .saved_profiles
            .iter()
            .any(|p| profile_matches(&p.name, &p.kind, query, || format_profile_kind(&p.kind)))
}

pub(super) fn vpn_matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    vpn_meta_matches(state, query)
        || state.network.snapshot.vpns.iter().any(|vpn| {
            profile_matches(&vpn.name, &vpn.vpn_type, query, || {
                format_vpn_protocol(&vpn.vpn_type)
            })
        })
}

fn profile_matches<S: AsRef<str>>(
    name: &str,
    kind: &str,
    query: &SearchQuery,
    label: impl FnOnce() -> S,
) -> bool {
    let kind_label = label();
    query.matches_fields(&[name, kind, kind_label.as_ref()])
}

fn profile_rows<T>(
    profiles: &[T],
    matches: impl Fn(&T) -> bool,
    empty: impl FnOnce() -> Option<El>,
    render: impl Fn(usize, &T) -> (String, El),
) -> Vec<(String, El)> {
    if profiles.is_empty() {
        return empty()
            .map(|row| ("empty".to_owned(), row))
            .into_iter()
            .collect();
    }
    let visible: Vec<_> = profiles
        .iter()
        .enumerate()
        .filter(|(_, profile)| matches(profile))
        .collect();
    visible
        .into_iter()
        .map(|(idx, profile)| render(idx, profile))
        .collect()
}

pub(super) fn saved_networks_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let profiles = &state.network.saved_profiles;

    let static_match = saved_meta_matches(state, query);
    let rows = profile_rows(
        profiles,
        |p| {
            static_match
                || profile_matches(&p.name, &p.kind, query, || format_profile_kind(&p.kind))
        },
        || static_match.then(|| empty_saved_profiles(look)),
        |idx, profile| {
            let row = saved_row(state, look, idx, profile);
            (format!("saved-{idx}-{}", profile.uuid), row)
        },
    );
    keyed_group_card(look, "network-card-saved", rows)
}

fn empty_saved_profiles(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .key("network-saved-empty")
        .w_full()
        .px(18.0)
        .py(14.0)
        .child(
            text(SAVED_EMPTY_DESC)
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        )
}

fn has_duplicate_name(profiles: &[SavedNetworkProfile], name: &str) -> bool {
    profiles.iter().filter(|p| p.name == name).take(2).count() > 1
}

fn saved_row(
    state: &SettingsState,
    look: &KylverLook,
    idx: usize,
    profile: &SavedNetworkProfile,
) -> El {
    let c = &look.kit.c;
    let kind_label = format_profile_kind(&profile.kind);
    let subtitle = if profile.autoconnect {
        "Automatically connects when available"
    } else {
        "Manual connection only"
    };
    let duplicate_name = has_duplicate_name(&state.network.saved_profiles, &profile.name);
    let confirming = !profile.uuid.trim().is_empty()
        && state.network_forget_confirm_uuid.as_deref() == Some(profile.uuid.as_str());
    let show_uuid = duplicate_name || confirming;

    let title_line = profile_title(look, &profile.name, kind_label);
    let mut info = col()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .gap(2.0)
        .child(title_line)
        .child(
            text(subtitle)
                .font(row_desc_font(look))
                .color(c.text_muted)
                .truncate(),
        );
    if show_uuid {
        info = info.child(
            text(format!("UUID: {}", profile.uuid))
                .key(format!("network-saved-uuid-{idx}-{}", profile.uuid))
                .font(mono_font(look))
                .color(c.text_muted)
                .truncate(),
        );
    }
    let controls = if confirming {
        forget_confirmation(look, idx, profile)
    } else {
        saved_controls(look, idx, profile, duplicate_name)
    };
    row()
        .key(format!("network-saved-row-{idx}-{}", profile.uuid))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .child(info)
        .child(controls)
}

fn forget_confirmation(look: &KylverLook, idx: usize, profile: &SavedNetworkProfile) -> El {
    let uuid_forget = profile.uuid.clone();
    row()
        .key(format!("network-saved-forget-bar-{idx}-{}", profile.uuid))
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(action_button(
            look,
            format!("network-saved-forget-cancel-{idx}-{}", profile.uuid),
            "Cancel",
            None,
            false,
            false,
            |s, _| s.cancel_network_forget(),
        ))
        .child(danger_action_button(
            look,
            format!("network-saved-forget-confirm-{idx}-{}", profile.uuid),
            "Forget",
            Some(IconName::Trash),
            false,
            move |s, _| s.network_forget(&uuid_forget),
        ))
}

fn profile_title(look: &KylverLook, name: &str, kind_label: &str) -> El {
    let c = &look.kit.c;
    row()
        .gap(8.0)
        .items_center()
        .min_w(0.0)
        .child(
            text(name.to_owned())
                .font(row_title_font(look))
                .color(c.text_base)
                .truncate(),
        )
        .child(badge_pill(look, kind_label, BadgeTone::Muted))
}

fn saved_controls(
    look: &KylverLook,
    idx: usize,
    profile: &SavedNetworkProfile,
    duplicate_name: bool,
) -> El {
    let c = &look.kit.c;
    let uuid_toggle = profile.uuid.clone();
    let uuid_arm = profile.uuid.clone();
    let forget_label = if duplicate_name {
        format!("Forget {} ({})", profile.name, profile.uuid)
    } else {
        format!("Forget {}", profile.name)
    };
    row()
        .gaps(6.0, 10.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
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
        .child(
            ActionButton::new(
                format!("network-saved-forget-{idx}-{}", profile.uuid),
                "Forget",
            )
            .a11y_label(forget_label)
            .icon(IconName::Trash)
            .build(look, move |s, _| s.arm_network_forget(&uuid_arm)),
        )
}

pub(super) fn vpn_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let snap = &state.network.snapshot;
    let vpns = &snap.vpns;

    let static_match = vpn_meta_matches(state, query);
    let rows = profile_rows(
        vpns,
        |vpn| {
            static_match
                || profile_matches(&vpn.name, &vpn.vpn_type, query, || {
                    format_vpn_protocol(&vpn.vpn_type)
                })
        },
        || static_match.then(|| empty_vpns(look)),
        |idx, vpn| {
            let row = vpn_row(look, idx, vpn, snap);
            (format!("vpn-{idx}-{}", vpn.uuid), row)
        },
    );
    keyed_group_card(look, "network-card-vpn", rows)
}

fn empty_vpns(look: &KylverLook) -> El {
    let c = &look.kit.c;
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
                    text(VPN_EMPTY_TITLE)
                        .font(row_title_font(look))
                        .color(c.text_muted),
                )
                .child(
                    text(VPN_EMPTY_DESC)
                        .font(row_desc_font(look))
                        .color(c.text_weak)
                        .wrap(),
                ),
        )
}

fn vpn_row(look: &KylverLook, idx: usize, vpn: &VpnConnection, snap: &NetworkSnapshot) -> El {
    let c = &look.kit.c;
    let protocol = format_vpn_protocol(&vpn.vpn_type);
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

    let title_line = profile_title(look, &vpn.name, &protocol);
    let controls = vpn_controls(look, idx, vpn, active_ip);
    let header = row()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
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
        );
    row()
        .key(format!("network-vpn-row-{idx}-{}", vpn.uuid))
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

fn vpn_action_button(look: &KylverLook, idx: usize, vpn: &VpnConnection) -> El {
    let key = format!("network-vpn-toggle-{idx}-{}", vpn.uuid);
    if vpn.state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATING {
        return action_button(
            look,
            key,
            format!("Disconnecting {}\u{2026}", vpn.name),
            None,
            false,
            true,
            |_, _| {},
        );
    }
    let uuid_toggle = vpn.uuid.clone();
    let (label, target_active) = if vpn.active || vpn.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATING
    {
        (format!("Disconnect {}", vpn.name), false)
    } else {
        (format!("Connect to {}", vpn.name), true)
    };
    action_button(look, key, label, None, false, false, move |s, _| {
        s.network_vpn_toggle(&uuid_toggle, target_active);
    })
}

fn vpn_controls(
    look: &KylverLook,
    idx: usize,
    vpn: &VpnConnection,
    active_ip: Option<String>,
) -> El {
    let mut controls = row()
        .key(format!("network-vpn-controls-{idx}-{}", vpn.uuid))
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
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

    controls.child(vpn_action_button(look, idx, vpn))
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

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_services::NetworkKind;
    use kylver_services::network::NM_ACTIVE_CONNECTION_STATE_ACTIVATED;
    #[test]
    fn profile_kind_vpn_protocol_and_active_vpn_ip_helpers() {
        for (kind, label) in [
            ("802-11-wireless", "Wi-Fi"),
            ("802-3-ethernet", "Ethernet"),
            ("wireguard", "WireGuard"),
            ("vpn", "VPN"),
        ] {
            assert_eq!(format_profile_kind(kind), label);
        }
        for (protocol, label) in [
            ("wireguard", "WireGuard"),
            ("openvpn", "OpenVPN"),
            ("vpn", "VPN"),
            ("tailscale", "Tailscale"),
        ] {
            assert_eq!(format_vpn_protocol(protocol), label);
        }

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
            carrier: None,
        }];
        assert_eq!(
            resolve_vpn_active_ip(&wg_vpn, &devices).as_deref(),
            Some("10.200.0.2")
        );
    }

    fn tunnel_devices() -> Vec<NetworkDeviceInfo> {
        vec![
            NetworkDeviceInfo {
                object_path: "/dev/tun0".to_owned(),
                iface: "tun0".to_owned(),
                kind: NetworkKind::Disconnected,
                state: 100,
                connected: true,
                ipv4_address: Some("10.9.0.5".to_owned()),
                gateway: None,
                speed_mbps: None,
                carrier: None,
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
                carrier: None,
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
                carrier: None,
            },
        ]
    }

    #[test]
    fn vpn_active_ip_prefers_exact_iface_and_separates_wireguard_from_tun_tap() {
        let devices = tunnel_devices();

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
    fn empty_state_copy_only_matches_when_profile_lists_are_empty() {
        let host = std::sync::Arc::new(crate::host::InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, crate::state::SettingsPage::Network);
        assert!(!state.network.saved_profiles.is_empty());
        assert!(!state.network.snapshot.vpns.is_empty());

        let no_saved = SearchQuery::parse("No saved");
        assert!(!saved_matches_query(&state, &no_saved));
        assert!(saved_networks_section(&state, &state.look, &no_saved).is_none());

        state.network.saved_profiles.clear();
        assert!(saved_matches_query(&state, &no_saved));
        assert!(saved_networks_section(&state, &state.look, &no_saved).is_some());

        let import_vpn = SearchQuery::parse("Import WireGuard");
        assert!(!vpn_matches_query(&state, &import_vpn));
        assert!(vpn_section(&state, &state.look, &import_vpn).is_none());

        state.network.snapshot.vpns.clear();
        assert!(vpn_matches_query(&state, &import_vpn));
        assert!(vpn_section(&state, &state.look, &import_vpn).is_some());
    }
}
