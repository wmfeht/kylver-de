// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::network::{
    NM_ACTIVE_CONNECTION_STATE_ACTIVATING, NetworkStats, VpnConnection,
};
use kylver_services::{
    ConnectivityState, NetworkDeviceInfo, NetworkKind, NetworkSnapshot, WifiAccessPoint,
};
use kylver_shell_core::CpuPanelRuntime;
use rune::{FontSmoothing, TextEdit};

use super::active::{format_throughput_rate, resolve_active_link_detail};
use super::wifi::{
    connect_wifi_network, disconnect_wifi_network, extract_wifi_passphrase, is_saved_ssid,
    is_wifi_credentials_error, saved_wifi_uuid, sort_and_dedup_access_points,
    submit_wifi_passphrase, wifi_passphrase_draft_key,
};
use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{SettingsPage, SettingsState};

mod copy;
mod ethernet;
use crate::view::view;
use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH};

fn make_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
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
    for (rate, expected) in [
        (0.0, "0 B/s"),
        (-42.0, "0 B/s"),
        (f64::NAN, "0 B/s"),
        (f64::INFINITY, "0 B/s"),
        (512.4, "512 B/s"),
        (1536.0, "1.5 KB/s"),
        (2.5 * 1024.0 * 1024.0, "2.5 MB/s"),
        (1.25 * 1024.0 * 1024.0 * 1024.0, "1.25 GB/s"),
    ] {
        assert_eq!(format_throughput_rate(rate), expected, "rate {rate}");
    }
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

    check_guest_connection(&mut state);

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
    state.network_forget("wifi-Studio-Guest");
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

fn check_guest_connection(state: &mut SettingsState) {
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
        extract_wifi_passphrase(state, "Studio-Guest"),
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
    let secret = extract_wifi_passphrase(state, "Studio-Guest");
    state.network_connect("Studio-Guest", Some(&secret));
    assert!(state.wifi_passphrase_target_ssid.is_none());
    assert_eq!(
        state.network.snapshot.active_ssid.as_deref(),
        Some("Studio-Guest")
    );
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
    let active = &deduped[0];
    assert!(active.active);
    assert_eq!(active.bssid, "AA:BB:CC:00:00:02");
    assert_eq!((active.strength, active.frequency_mhz), (54, 2437));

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

fn configure_connected_network(state: &mut SettingsState) {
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
        carrier: Some(true),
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
        carrier: None,
    });
    state.network_vpn_toggle("wg-work-0001", true);
}

#[test]
fn headless_rune_renders_connected_passphrase_and_unavailable_states() {
    let (_host, mut state) = make_state();
    configure_connected_network(&mut state);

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

    check_passphrase_frame(&mut rt);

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

fn assert_connect_ok_and_closed(
    state: &SettingsState,
    host: &InMemorySettingsHost,
    expected_profiles: usize,
    expected_last: (&str, Option<&str>, bool),
) {
    assert!(state.save_error.is_none());
    assert!(state.wifi_passphrase_target_ssid.is_none());
    assert_eq!(state.network.saved_profiles.len(), expected_profiles);
    let actual_last = host.recorded_network_connects().pop();
    assert_eq!(
        actual_last,
        Some((
            expected_last.0.to_owned(),
            expected_last.1.map(str::to_owned),
            expected_last.2
        ))
    );
}

#[test]
fn saved_secured_wifi_activates_by_uuid_and_prompts_only_on_credentials_failure() {
    let (host, mut state) = make_state();
    let initial_profiles = state.network.saved_profiles.len();
    assert_eq!(
        saved_wifi_uuid(&state.network.saved_profiles, "Kylver-5G"),
        Some("wifi-kylver-0001")
    );

    connect_wifi_network(&mut state, "Kylver-5G");
    assert_connect_ok_and_closed(
        &state,
        &host,
        initial_profiles,
        ("Kylver-5G", Some("wifi-kylver-0001"), false),
    );

    host.set_wifi_connect_error(
        "wifi-kylver-0001",
        Some("NetworkManager system D-Bus not connected".to_owned()),
    );
    connect_wifi_network(&mut state, "Kylver-5G");
    assert!(state.save_error.is_some());
    assert!(state.wifi_passphrase_target_ssid.is_none());
    assert!(!is_wifi_credentials_error(
        "NetworkManager system D-Bus not connected"
    ));

    let cred_err = "ActivateConnection failed: Secrets were required, but not provided";
    assert!(is_wifi_credentials_error(cred_err));
    assert!(!is_wifi_credentials_error(
        "ActivateConnection failed: PermissionDenied"
    ));
    host.set_wifi_connect_error("wifi-kylver-0001", Some(cred_err.to_owned()));
    connect_wifi_network(&mut state, "Kylver-5G");
    assert_eq!(
        state.wifi_passphrase_target_ssid.as_deref(),
        Some("Kylver-5G")
    );
    assert_eq!(state.save_error.as_deref(), Some(cred_err));

    host.set_wifi_connect_error("wifi-kylver-0001", None);
    state.draft_edits.insert(
        wifi_passphrase_draft_key("Kylver-5G"),
        TextEdit::new("rotated-secret").secure(),
    );
    submit_wifi_passphrase(&mut state, "Kylver-5G");
    assert_connect_ok_and_closed(
        &state,
        &host,
        initial_profiles,
        ("Kylver-5G", Some("wifi-kylver-0001"), true),
    );
}

#[test]
fn unsaved_secured_wifi_keeps_new_network_flow_without_uuid() {
    let (host, mut state) = make_state();
    let initial_profiles = state.network.saved_profiles.len();

    connect_wifi_network(&mut state, "Studio-Guest");
    assert_eq!(
        state.wifi_passphrase_target_ssid.as_deref(),
        Some("Studio-Guest")
    );
    assert!(host.recorded_network_connects().is_empty());

    state.draft_edits.insert(
        wifi_passphrase_draft_key("Studio-Guest"),
        TextEdit::new("guest-secret").secure(),
    );
    submit_wifi_passphrase(&mut state, "Studio-Guest");
    assert_connect_ok_and_closed(
        &state,
        &host,
        initial_profiles + 1,
        ("Studio-Guest", None, true),
    );
}

fn check_passphrase_frame(rt: &mut CpuPanelRuntime<SettingsState>) {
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
}

#[test]
fn network_expanded_passphrase_and_accent_button_meet_body_contrast() {
    use crate::controls::{
        MIN_BODY_CONTRAST, card_surface, composite_srgb_over, linear_contrast_ratio,
        readable_body_ink,
    };

    let (_host, mut state) = make_state();
    for preset in ["kylver-dark", "kylver-light"] {
        state.theme_snapshot = kylver_tokens::ThemeSnapshot {
            tokens: kylver_tokens::bundled_presets()
                .into_iter()
                .find(|p| p.name == preset)
                .expect("preset exists"),
            ..state.theme_snapshot.clone()
        };
        state.rebuild_look();
        let look = &state.look;
        let c = &look.kit.c;
        let base_bg = look.transparency.opaque(c.bg_base);
        let backdrop = composite_srgb_over(card_surface(look), base_bg);
        let group_fill = composite_srgb_over(look.kit.alpha(c.bg_accent, 0.14), backdrop);

        for (label, fg) in [
            (
                "expanded SSID title",
                readable_body_ink(look, backdrop, group_fill, c.text_accent),
            ),
            (
                "expanded subtitle and Passphrase label",
                readable_body_ink(look, backdrop, group_fill, c.text_base),
            ),
        ] {
            let ratio = linear_contrast_ratio(composite_srgb_over(fg, group_fill), group_fill);
            assert!(
                ratio >= MIN_BODY_CONTRAST,
                "{preset} {label}: contrast {ratio:.2}:1 < {MIN_BODY_CONTRAST}:1"
            );
        }

        let rest_alpha = look.kit.alpha(c.bg_accent, 0.18);
        let hover_alpha = look.kit.alpha(c.bg_accent, 0.26);
        let btn_ink = crate::controls::readable_body_ink_for_fills(
            look,
            group_fill,
            &[rest_alpha, hover_alpha],
            c.text_accent,
        );
        for (state_label, alpha_fill) in [("rest", rest_alpha), ("hover", hover_alpha)] {
            let btn_fill = composite_srgb_over(alpha_fill, group_fill);
            let btn_ratio = linear_contrast_ratio(composite_srgb_over(btn_ink, btn_fill), btn_fill);
            assert!(
                btn_ratio >= MIN_BODY_CONTRAST,
                "{preset} enabled Join accent button ({state_label}): contrast {btn_ratio:.2}:1 < {MIN_BODY_CONTRAST}:1"
            );
        }
    }
}
