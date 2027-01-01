// SPDX-License-Identifier: MIT

mod devices;
mod reconciliation;
mod wifi;

use super::refresh::parse_saved_connection_settings;
use super::vpn_actions::{NmcliVpnAction, build_nmcli_vpn_args, is_dbus_auth_error};
use super::*;
use std::fs;
use zbus::zvariant::OwnedValue;

fn saved_conn(path: &str, uuid: &str, name: &str, conn_type: &str) -> SavedConnectionInfo {
    SavedConnectionInfo {
        settings_path: path.to_owned(),
        uuid: uuid.to_owned(),
        name: name.to_owned(),
        conn_type: conn_type.to_owned(),
        ssid: None,
    }
}

fn assert_rates(rates: &NetworkStats) {
    assert!((rates.rx_bytes_per_sec - 10_000.0).abs() < 1e-6);
    assert!((rates.tx_bytes_per_sec - 2_000.0).abs() < 1e-6);
}

#[test]
fn sys_class_net_reads_counters_and_computes_rate_deltas() {
    let dir = tempfile::tempdir().expect("tempdir");
    let stats_dir = dir.path().join("wlan0/statistics");
    fs::create_dir_all(&stats_dir).expect("mkdir");
    fs::write(stats_dir.join("rx_bytes"), "10000\n").expect("write rx");
    fs::write(stats_dir.join("tx_bytes"), "2000\n").expect("write tx");

    let c1 = read_iface_bytes(dir.path(), "wlan0").expect("read c1");
    assert_eq!(c1.rx_bytes, 10_000);
    assert_eq!(c1.tx_bytes, 2_000);

    fs::write(stats_dir.join("rx_bytes"), "25000\n").expect("write rx2");
    fs::write(stats_dir.join("tx_bytes"), "5000\n").expect("write tx2");
    let c2 = read_iface_bytes(dir.path(), "wlan0").expect("read c2");

    let rates = compute_net_rates("wlan0", c1, c2, 1.5);
    assert_eq!(rates.iface, "wlan0");
    assert_eq!(rates.rx_bytes, 25_000);
    assert_eq!(rates.tx_bytes, 5_000);
    assert_rates(&rates);

    // Rejects path traversal in interface name.
    assert!(read_iface_bytes(dir.path(), "../etc").is_err());
}

#[test]
fn connectivity_and_frequency_band_mapping() {
    for (code, expected) in [
        (4, ConnectivityState::Full),
        (2, ConnectivityState::Portal),
        (3, ConnectivityState::Limited),
        (1, ConnectivityState::None),
    ] {
        assert_eq!(ConnectivityState::from_nm_u32(code), expected);
    }
    for (freq, expected) in [
        (2437, "2.4ghz"),
        (5180, "5ghz"),
        (6115, "6ghz"),
        (900, "unknown"),
    ] {
        assert_eq!(frequency_to_band(freq), expected);
    }
}

#[test]
fn parse_saved_connection_settings_extracts_vpn_metadata() {
    let mut conn_section: HashMap<String, OwnedValue> = HashMap::new();
    conn_section.insert(
        "uuid".to_owned(),
        OwnedValue::try_from(Value::from("550e8400-e29b-41d4-a716-446655440000"))
            .expect("owned uuid"),
    );
    conn_section.insert(
        "id".to_owned(),
        OwnedValue::try_from(Value::from("Work WireGuard")).expect("owned id"),
    );
    conn_section.insert(
        "type".to_owned(),
        OwnedValue::try_from(Value::from("wireguard")).expect("owned type"),
    );
    let mut settings = HashMap::new();
    settings.insert("connection".to_owned(), conn_section);

    let parsed =
        parse_saved_connection_settings("/org/freedesktop/NetworkManager/Settings/42", &settings)
            .expect("parsed connection");
    assert_eq!(
        parsed,
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/42",
            "550e8400-e29b-41d4-a716-446655440000",
            "Work WireGuard",
            "wireguard"
        )
    );
}

#[test]
fn network_snapshot_deserializes_without_vpn_fields_backwards_compatibly() {
    let legacy_json = r#"{
            "available": true,
            "wireless_enabled": true,
            "connectivity": "full",
            "active_kind": "wifi",
            "active_iface": "wlan0",
            "active_ssid": "Studio-5G",
            "signal_strength": 80,
            "devices": [],
            "access_points": []
        }"#;
    let snap: NetworkSnapshot =
        serde_json::from_str(legacy_json).expect("legacy NetworkSnapshot json");
    assert!(snap.available);
    assert_eq!(snap.active_ssid.as_deref(), Some("Studio-5G"));
    assert_no_vpn(&snap);

    // Serializing a default snapshot omits optional active_vpn while keeping vpns.
    let serialized = serde_json::to_string(&snap).expect("serialize");
    assert!(!serialized.contains("active_vpn"));
    assert!(serialized.contains("\"vpns\":[]"));
}

fn assert_no_vpn(snap: &NetworkSnapshot) {
    assert!(snap.vpns.is_empty());
    assert_eq!(snap.active_vpn, None);
}

#[test]
fn resolve_vpn_connection_prefers_uuid_then_exact_then_unique_ci() {
    let vpns = vec![
        VpnConnection {
            uuid: "11111111-1111-1111-1111-111111111111".to_owned(),
            name: "Work".to_owned(),
            vpn_type: "vpn".to_owned(),
            active: true,
            state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            settings_path: Some("/s/1".to_owned()),
            active_path: Some("/a/1".to_owned()),
        },
        VpnConnection {
            uuid: "22222222-2222-2222-2222-222222222222".to_owned(),
            name: "work".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: false,
            state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
            settings_path: Some("/s/2".to_owned()),
            active_path: None,
        },
        VpnConnection {
            uuid: "33333333-3333-3333-3333-333333333333".to_owned(),
            name: "Home Tunnel".to_owned(),
            vpn_type: "wireguard".to_owned(),
            active: false,
            state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
            settings_path: Some("/s/3".to_owned()),
            active_path: None,
        },
    ];

    assert_eq!(
        resolve_vpn_connection(&vpns, "22222222-2222-2222-2222-222222222222")
            .expect("uuid match")
            .name,
        "work"
    );
    assert_eq!(
        resolve_vpn_connection(&vpns, "Work")
            .expect("exact name match")
            .uuid,
        "11111111-1111-1111-1111-111111111111"
    );
    assert_eq!(
        resolve_vpn_connection(&vpns, "home tunnel")
            .expect("unique case-insensitive match")
            .uuid,
        "33333333-3333-3333-3333-333333333333"
    );
    for identifier in ["WORK", "missing"] {
        assert!(matches!(
            resolve_vpn_connection(&vpns, identifier),
            Err(ServiceError::InvalidArgs(_))
        ));
    }
}

#[test]
fn nmcli_args_guard_option_injection() {
    let up = build_nmcli_vpn_args(NmcliVpnAction::Up, "550e8400-e29b-41d4-a716-446655440000")
        .expect("valid up uuid");
    assert_eq!(
        up,
        vec![
            "connection",
            "up",
            "uuid",
            "550e8400-e29b-41d4-a716-446655440000"
        ]
    );
    let down = build_nmcli_vpn_args(NmcliVpnAction::Down, "550e8400-e29b-41d4-a716-446655440000")
        .expect("valid down uuid");
    assert_eq!(
        down,
        vec![
            "connection",
            "down",
            "uuid",
            "550e8400-e29b-41d4-a716-446655440000"
        ]
    );
    for (action, uuid) in [
        (NmcliVpnAction::Up, "--ask"),
        (NmcliVpnAction::Down, "-evil"),
        (NmcliVpnAction::Up, "bad uuid"),
        (NmcliVpnAction::Up, ""),
    ] {
        assert!(build_nmcli_vpn_args(action, uuid).is_err());
    }
}

#[test]
fn dbus_auth_errors_exclude_unknown_connections() {
    for message in [
        "org.freedesktop.NetworkManager.PermissionDenied: Not authorized",
        "org.freedesktop.PolicyKit1.Error.NotAuthorized",
        "org.freedesktop.DBus.Error.AccessDenied",
    ] {
        assert!(is_dbus_auth_error(message));
    }
    assert!(!is_dbus_auth_error(
        "org.freedesktop.NetworkManager.UnknownConnection"
    ));
}

fn offline_with_vpns() -> NetworkService {
    let svc = NetworkService::offline();
    svc.set_snapshot(NetworkSnapshot {
        available: false,
        vpns: vec![
            VpnConnection {
                uuid: "550e8400-e29b-41d4-a716-446655440001".to_owned(),
                name: "Work VPN".to_owned(),
                vpn_type: "vpn".to_owned(),
                active: true,
                state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/1".to_owned()),
                active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned()),
            },
            VpnConnection {
                uuid: "550e8400-e29b-41d4-a716-446655440002".to_owned(),
                name: "Home WG".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: false,
                state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
                settings_path: None,
                active_path: None,
            },
            VpnConnection {
                uuid: "550e8400-e29b-41d4-a716-446655440003".to_owned(),
                name: "Connecting VPN".to_owned(),
                vpn_type: "vpn".to_owned(),
                active: false,
                state: NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/3".to_owned()),
                active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/3".to_owned()),
            },
        ],
        active_vpn: Some("Work VPN".to_owned()),
        ..NetworkSnapshot::default()
    });
    svc
}

fn assert_invalid<T>(result: Result<T, ServiceError>) {
    assert!(matches!(result, Err(ServiceError::InvalidArgs(_))));
}
fn assert_offline<T>(result: Result<T, ServiceError>) {
    assert!(matches!(result, Err(ServiceError::Dbus(_))));
}

#[tokio::test]
async fn offline_vpn_connect_and_disconnect_reject_cleanly_without_host_calls() {
    let svc = offline_with_vpns();

    // Empty / whitespace identifiers rejected as InvalidArgs.
    assert_invalid(svc.vpn_connect("").await);
    assert_invalid(svc.vpn_connect("   ").await);
    assert_invalid(svc.vpn_disconnect("").await);

    // Option-injection and control-character identifiers rejected as InvalidArgs.
    assert_invalid(svc.vpn_connect("--help").await);
    assert_invalid(svc.vpn_disconnect("-f").await);
    assert_invalid(svc.vpn_connect("Work\nVPN").await);

    // Unknown VPN rejected as InvalidArgs.
    assert_invalid(svc.vpn_connect("nonexistent").await);
    assert_invalid(svc.vpn_disconnect("nonexistent").await);

    // Disconnecting an inactive VPN rejected as InvalidArgs.
    assert_invalid(svc.vpn_disconnect("Home WG").await);

    // Known VPNs while offline return ServiceError::Dbus without touching D-Bus or nmcli,
    // even when settings_path is None (verifies nmcli fallback is not invoked offline).
    assert_offline(svc.vpn_connect("Work VPN").await);
    assert_offline(svc.vpn_connect("Home WG").await);
    assert_offline(svc.vpn_disconnect("Work VPN").await);
    assert_offline(
        svc.vpn_disconnect("550e8400-e29b-41d4-a716-446655440001")
            .await,
    );
    // An activating VPN is disconnectable (passes validation and reaches offline D-Bus error).
    assert_offline(svc.vpn_disconnect("Connecting VPN").await);
    assert_offline(svc.refresh().await);
}

#[test]
fn offline_network_service_does_not_read_host_sys_class_net() {
    let svc = NetworkService::offline();
    assert!(svc.sample_stats(Some("lo")).is_err());
}
