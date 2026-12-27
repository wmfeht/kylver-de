// SPDX-License-Identifier: MIT

use super::{access_point_matches, device_matches, format_band_label, keyed_group_card};
use crate::controls::{
    ActionButton, BadgeTone, RowSpec, action_button, badge_pill, card_surface, compact_font,
    control_border, option_row, readable_body_ink, row_desc_font, row_title_font, switch_row,
};
use crate::host::SavedNetworkProfile;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook};
use kylver_services::NetworkKind;
use kylver_services::{NetworkSnapshot, WifiAccessPoint};
use rune::{Color, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text, text_input};
use std::collections::HashMap;

const WIFI_META: SearchMeta = SearchMeta::new(
    "network-wifi-radio",
    "Wi-Fi",
    "Turn the wireless radio on or off. Available networks scan.",
    "wifi wi-fi wireless radio scan ssid passphrase password signal band frequency",
);

fn matches_wifi_device(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .network
        .snapshot
        .devices
        .iter()
        .any(|d| d.kind == NetworkKind::Wifi && device_matches(d, query))
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if WIFI_META.matches(query) || matches_wifi_device(state, query) {
        return true;
    }
    let snap = &state.network.snapshot;
    sort_and_dedup_access_points(&snap.access_points, snap.active_ssid.as_deref())
        .iter()
        .any(|ap| access_point_matches(ap, query))
}

pub(super) fn wifi_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let snap = &state.network.snapshot;
    let sorted_aps = sort_and_dedup_access_points(&snap.access_points, snap.active_ssid.as_deref());
    let static_wifi_match = WIFI_META.matches(query) || matches_wifi_device(state, query);
    let matching_aps = filtered_access_points(&sorted_aps, static_wifi_match, query);

    if !static_wifi_match && matching_aps.is_empty() {
        return None;
    }

    let mut rows = Vec::new();
    if static_wifi_match {
        rows.push(("radio".to_owned(), radio_row(look, snap)));
        rows.push(("scan".to_owned(), scan_row(look, snap, &sorted_aps)));
    }
    append_wifi_rows(state, &matching_aps, &mut rows);
    keyed_group_card(look, "network-card-wifi", rows)
}

fn filtered_access_points<'a>(
    sorted_aps: &'a [WifiAccessPoint],
    static_wifi_match: bool,
    query: &SearchQuery,
) -> Vec<&'a WifiAccessPoint> {
    sorted_aps
        .iter()
        .filter(|ap| static_wifi_match || access_point_matches(ap, query))
        .collect()
}

fn append_wifi_rows(
    state: &SettingsState,
    matching_aps: &[&WifiAccessPoint],
    rows: &mut Vec<(String, El)>,
) {
    let wireless_enabled = state.network.snapshot.wireless_enabled;
    if !wireless_enabled || matching_aps.is_empty() {
        rows.push(empty_wifi_row(&state.look, wireless_enabled));
        return;
    }
    for ap in matching_aps {
        append_access_point(state, ap, rows);
    }
}

fn radio_row(look: &KylverLook, snap: &NetworkSnapshot) -> El {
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
    )
}

fn scan_row(look: &KylverLook, snap: &NetworkSnapshot, sorted_aps: &[WifiAccessPoint]) -> El {
    let count_desc = if !snap.wireless_enabled {
        "Radio is turned off".to_owned()
    } else if sorted_aps.is_empty() {
        "No nearby access points discovered".to_owned()
    } else if sorted_aps.len() == 1 {
        "1 network in range".to_owned()
    } else {
        format!("{} networks in range", sorted_aps.len())
    };

    option_row(
        look,
        RowSpec::new("network-wifi-scan-row", "Available networks", &count_desc),
        action_button(
            look,
            "network-wifi-scan-btn".to_owned(),
            "Scan",
            Some(IconName::Refresh),
            false,
            !snap.wireless_enabled,
            |s, _| s.network_scan(),
        ),
    )
}

fn empty_wifi_row(look: &KylverLook, enabled: bool) -> (String, El) {
    let (key, icon, title, description) = if enabled {
        (
            "empty",
            IconName::Wifi,
            "No Wi-Fi networks found",
            "Click Scan to search for nearby wireless access points.",
        )
    } else {
        (
            "radio-off",
            IconName::WifiOff,
            "Wi-Fi radio is turned off",
            "Enable Wi-Fi above to scan for and connect to wireless networks.",
        )
    };
    let c = &look.kit.c;
    (
        key.to_owned(),
        row()
            .key(format!("network-wifi-{key}"))
            .w_full()
            .px(18.0)
            .py(14.0)
            .gap(10.0)
            .items_center()
            .child(look.icon_el(icon, 15.0, c.text_muted))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(text(title).font(row_title_font(look)).color(c.text_muted))
                    .child(
                        text(description)
                            .font(row_desc_font(look))
                            .color(c.text_weak)
                            .wrap(),
                    ),
            ),
    )
}

fn format_ap_subtitle(ap: &WifiAccessPoint, band: Option<&str>, saved: bool) -> String {
    let mut parts = Vec::with_capacity(4);
    if let Some(band_label) = band {
        parts.push(band_label.to_owned());
    }
    parts.push(format!("{}%", ap.strength.min(100)));
    parts.push(if ap.secured { "Secured" } else { "Open" }.to_owned());
    if saved && !ap.active {
        parts.push("Saved".to_owned());
    }
    parts.join(" \u{00B7} ")
}

fn access_point_header(
    look: &KylverLook,
    ap: &WifiAccessPoint,
    subtitle: String,
    row_fill: Option<Color>,
) -> El {
    let passphrase_open = row_fill.is_some();
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let (subtitle_ink, icon_ink, icon_name) = match row_fill {
        Some(fill) => (
            readable_body_ink(look, backdrop, fill, c.text_base),
            readable_body_ink(look, backdrop, fill, c.text_accent),
            IconName::Lock,
        ),
        None => (c.text_muted, c.text_muted, IconName::Wifi),
    };
    let title_line = access_point_title(look, ap, passphrase_open, row_fill);
    row()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .gap(12.0)
        .items_center()
        .child(
            el().size(18.0, 18.0)
                .center()
                .child(look.icon_el(icon_name, 16.0, icon_ink)),
        )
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
                        .color(subtitle_ink)
                        .truncate(),
                ),
        )
}

fn append_access_point(state: &SettingsState, ap: &WifiAccessPoint, rows: &mut Vec<(String, El)>) {
    let look = &state.look;
    let saved = is_saved_ssid(&state.network.saved_profiles, &ap.ssid);
    let band = format_band_label(ap.frequency_mhz, &ap.band);
    let passphrase_open = state.wifi_passphrase_target_ssid.as_deref() == Some(ap.ssid.as_str());
    let row_fill = passphrase_open.then(|| look.kit.alpha(look.kit.c.bg_accent, 0.14));
    let subtitle = format_ap_subtitle(ap, band, saved);
    let header = access_point_header(look, ap, subtitle, row_fill);

    let mut ap_row = row()
        .key(format!("network-wifi-ap-{}", ap.ssid))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .child(header);
    if let Some(controls) = access_point_controls(look, ap, passphrase_open) {
        ap_row = ap_row.child(controls);
    }

    if let Some(fill) = row_fill {
        let group = col()
            .key(format!("network-wifi-ap-group-{}", ap.ssid))
            .w_full()
            .min_w(0.0)
            .fill(fill)
            .border_sides([0.0, 0.0, 0.0, 3.0], look.border_accent)
            .child(ap_row)
            .child(passphrase_row(state, ap, fill));
        rows.push((format!("ap-{}", ap.ssid), group));
    } else {
        rows.push((format!("ap-{}", ap.ssid), ap_row));
    }
}

fn access_point_title(
    look: &KylverLook,
    ap: &WifiAccessPoint,
    passphrase_open: bool,
    row_fill: Option<Color>,
) -> El {
    let c = &look.kit.c;
    let title_ink = if passphrase_open {
        let fill = row_fill.unwrap_or(Color::TRANSPARENT);
        readable_body_ink(look, card_surface(look), fill, c.text_accent)
    } else {
        c.text_base
    };
    let mut title_line = row()
        .key(format!("network-wifi-title-{}", ap.ssid))
        .gap(8.0)
        .items_center()
        .min_w(0.0)
        .child(
            text(ap.ssid.clone())
                .key(format!("network-wifi-ssid-{}", ap.ssid))
                .font(row_title_font(look))
                .color(title_ink)
                .truncate(),
        );
    if ap.active {
        title_line = title_line.child(
            badge_pill(look, "Connected", BadgeTone::Success)
                .key(format!("network-wifi-connected-{}", ap.ssid)),
        );
    }
    title_line
}

fn access_point_controls(
    look: &KylverLook,
    ap: &WifiAccessPoint,
    passphrase_open: bool,
) -> Option<El> {
    if !ap.active && passphrase_open {
        return None;
    }
    let button = if ap.active {
        action_button(
            look,
            format!("network-wifi-disconnect-{}", ap.ssid),
            format!("Disconnect {}", ap.ssid),
            None,
            false,
            false,
            |s, _| disconnect_wifi_network(s),
        )
    } else {
        let ssid_connect = ap.ssid.clone();
        action_button(
            look,
            format!("network-wifi-connect-{}", ap.ssid),
            format!("Connect to {}", ap.ssid),
            None,
            false,
            false,
            move |s, tx| connect_wifi_network_tx(s, &ssid_connect, tx),
        )
    };
    Some(
        row()
            .key(format!("network-wifi-controls-{}", ap.ssid))
            .gap(8.0)
            .flex_wrap()
            .min_w(0.0)
            .max_w_full()
            .items_center()
            .child(button),
    )
}

fn passphrase_row(state: &SettingsState, ap: &WifiAccessPoint, row_fill: Color) -> El {
    let look = &state.look;
    let c = &look.kit.c;
    let ssid_submit = ap.ssid.clone();
    let passphrase_empty = extract_wifi_passphrase(state, &ap.ssid).is_empty();
    let label_ink = readable_body_ink(look, card_surface(look), row_fill, c.text_base);
    row()
        .key(format!("network-wifi-passphrase-row-{}", ap.ssid))
        .w_full()
        .min_w(0.0)
        .pl(48.0)
        .pr(18.0)
        .pt(2.0)
        .pb(12.0)
        .flex_wrap()
        .gaps(8.0, 10.0)
        .items_center()
        .child(
            text("Passphrase")
                .font(row_desc_font(look))
                .color(label_ink),
        )
        .child(wifi_passphrase_field(state, look, &ap.ssid))
        .child(
            row()
                .gap(8.0)
                .flex_wrap()
                .items_center()
                .child(action_button(
                    look,
                    format!("network-wifi-passphrase-cancel-{}", ap.ssid),
                    "Cancel",
                    None,
                    false,
                    false,
                    |s, tx| s.cancel_wifi_passphrase_with_focus(tx),
                ))
                .child(
                    ActionButton::new(
                        format!("network-wifi-passphrase-connect-{}", ap.ssid),
                        format!("Join {}", ap.ssid),
                    )
                    .accent()
                    .backdrop(row_fill)
                    .disabled(passphrase_empty)
                    .build(look, move |s, _| submit_wifi_passphrase(s, &ssid_submit)),
                ),
        )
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
            move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| match ev.key {
                Key::Enter => {
                    submit_wifi_passphrase(s, &ssid_submit);
                    true
                }
                Key::Escape => {
                    s.cancel_wifi_passphrase_with_focus(tx);
                    true
                }
                _ => false,
            },
        );

    row()
        .key(format!("network-wifi-passphrase-box-{ssid}"))
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            if focused { 1.5 } else { 1.0 },
            if focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(input)
}

pub(super) fn sort_and_dedup_access_points(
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

    if let Some(entry) = active_ssid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|name| by_ssid.get_mut(name))
        .filter(|entry| !entry.active)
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

pub(super) fn saved_wifi_uuid<'a>(
    saved_profiles: &'a [SavedNetworkProfile],
    ssid: &str,
) -> Option<&'a str> {
    let target = ssid.trim();
    if target.is_empty() {
        return None;
    }
    saved_profiles
        .iter()
        .find(|p| p.name.trim() == target && is_wifi_profile_kind(&p.kind))
        .map(|p| p.uuid.trim())
        .filter(|uuid| !uuid.is_empty())
}

pub(super) fn is_saved_ssid(saved_profiles: &[SavedNetworkProfile], ssid: &str) -> bool {
    saved_wifi_uuid(saved_profiles, ssid).is_some()
}

pub(super) fn is_wifi_credentials_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    [
        "no-secrets",
        "no secrets",
        "secrets were required",
        "secrets required",
        "secrets-required",
        "missing secret",
        "wrong password",
        "wrong-password",
        "bad password",
        "bad-password",
        "incorrect password",
        "invalid password",
        "invalid passphrase",
        "bad psk",
        "invalid psk",
        "4-way handshake",
        "4way-handshake",
        "supplicant-disconnect",
        "authentication failed",
        "auth failed",
        "credentials failed",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn wifi_device_iface(snap: &NetworkSnapshot) -> Option<String> {
    snap.devices
        .iter()
        .find(|d| d.kind == NetworkKind::Wifi && d.connected)
        .or_else(|| snap.devices.iter().find(|d| d.kind == NetworkKind::Wifi))
        .map(|d| d.iface.clone())
}

pub(super) fn wifi_passphrase_draft_key(ssid: &str) -> String {
    format!("wifi-passphrase-{ssid}")
}

pub(super) fn extract_wifi_passphrase(state: &SettingsState, ssid: &str) -> String {
    let key = wifi_passphrase_draft_key(ssid);
    if let Some(edit) = state.draft_edits.get(&key) {
        edit.text.clone()
    } else {
        state.wifi_passphrase_draft.clone()
    }
}

pub(super) fn submit_wifi_passphrase(state: &mut SettingsState, ssid: &str) {
    let secret = extract_wifi_passphrase(state, ssid);
    if secret.is_empty() {
        state.save_error = Some(format!(
            "Enter a Wi-Fi passphrase for `{ssid}` before connecting."
        ));
        return;
    }
    let uuid = saved_wifi_uuid(&state.network.saved_profiles, ssid).map(str::to_owned);
    if let Some(uuid) = uuid {
        state.network_connect_profile(ssid, &uuid, Some(&secret));
    } else {
        state.network_connect(ssid, Some(&secret));
    }
}

fn connect_saved_wifi(state: &mut SettingsState, ssid: &str, uuid: &str, secured: bool) {
    state.network_connect_profile(ssid, uuid, None);
    let prompt_needed = secured
        && state
            .save_error
            .as_deref()
            .is_some_and(is_wifi_credentials_error);
    if prompt_needed {
        state.open_wifi_passphrase(ssid);
    }
}

fn connect_wifi_network_tx(state: &mut SettingsState, ssid: &str, tx: &mut Tx) {
    let was_open = state.wifi_passphrase_target_ssid.as_deref() == Some(ssid);
    connect_wifi_network(state, ssid);
    if !was_open && state.wifi_passphrase_target_ssid.as_deref() == Some(ssid) {
        tx.focus(
            format!("settings-text-{}", wifi_passphrase_draft_key(ssid)),
            true,
        );
    }
}

pub(super) fn connect_wifi_network(state: &mut SettingsState, ssid: &str) {
    let saved_uuid = saved_wifi_uuid(&state.network.saved_profiles, ssid).map(str::to_owned);
    let secured = state
        .network
        .snapshot
        .access_points
        .iter()
        .filter(|ap| ap.ssid.trim() == ssid)
        .any(|ap| ap.secured);
    if let Some(uuid) = saved_uuid {
        connect_saved_wifi(state, ssid, &uuid, secured);
    } else if !secured {
        state.network_connect(ssid, None);
    } else if state.wifi_passphrase_target_ssid.as_deref() != Some(ssid) {
        state.open_wifi_passphrase(ssid);
    }
}

pub(super) fn disconnect_wifi_network(state: &mut SettingsState) {
    if let Some(iface) = wifi_device_iface(&state.network.snapshot) {
        state.network_disconnect(Some(&iface));
    } else if state.network.snapshot.active_kind == NetworkKind::Wifi {
        state.network_disconnect(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frequency_to_band_label_maps_24_5_and_6_ghz_with_fallback() {
        for (frequency, hint, expected) in [
            (2437, "", Some("2.4 GHz")),
            (5180, "", Some("5 GHz")),
            (6115, "", Some("6 GHz")),
            (0, "5ghz", Some("5 GHz")),
            (0, "6 GHz", Some("6 GHz")),
            (0, "2.4ghz", Some("2.4 GHz")),
            (0, "unknown", None),
        ] {
            assert_eq!(
                format_band_label(frequency, hint),
                expected,
                "{frequency}, {hint}"
            );
        }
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
        let office = &sorted[1];
        assert_eq!(office.ssid, "Office");
        assert_eq!(office.strength, 88);
        assert_eq!(office.frequency_mhz, 5200);
        let last = &sorted[2];
        assert_eq!(last.ssid, "Cafe");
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
        for unsaved in ["Studio-Guest", "Wired-Office", ""] {
            assert!(!is_saved_ssid(&profiles, unsaved), "{unsaved}");
        }
    }

    #[test]
    fn matches_query_uses_deduped_non_empty_access_points() {
        let host = std::sync::Arc::new(crate::host::InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, crate::state::SettingsPage::Network);
        state.network.snapshot = NetworkSnapshot {
            available: true,
            wireless_enabled: true,
            access_points: vec![
                WifiAccessPoint {
                    ssid: "   ".to_owned(),
                    bssid: "00:00:00:00:00:01".to_owned(),
                    strength: 95,
                    frequency_mhz: 6115,
                    band: "6ghz".to_owned(),
                    secured: true,
                    active: false,
                },
                WifiAccessPoint {
                    ssid: "OfficeMesh".to_owned(),
                    bssid: "AA:AA:AA:00:00:01".to_owned(),
                    strength: 48,
                    frequency_mhz: 2437,
                    band: "2.4ghz".to_owned(),
                    secured: true,
                    active: false,
                },
                WifiAccessPoint {
                    ssid: "OfficeMesh".to_owned(),
                    bssid: "AA:AA:AA:00:00:02".to_owned(),
                    strength: 88,
                    frequency_mhz: 5200,
                    band: "5ghz".to_owned(),
                    secured: true,
                    active: false,
                },
            ],
            ..NetworkSnapshot::default()
        };

        for non_visible in ["2.4 GHz", "6 GHz"] {
            let query = SearchQuery::parse(non_visible);
            assert!(
                !matches_query(&state, &query),
                "deduped/hidden AP band `{non_visible}` must not match"
            );
            assert!(
                wifi_section(&state, &state.look, &query).is_none(),
                "deduped/hidden AP band `{non_visible}` must not render"
            );
        }

        let winning_band = SearchQuery::parse("5 GHz");
        assert!(matches_query(&state, &winning_band));
        assert!(wifi_section(&state, &state.look, &winning_band).is_some());
    }
}
