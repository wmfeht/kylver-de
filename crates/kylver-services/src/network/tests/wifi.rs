// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::zvariant::{OwnedValue, Value};

use super::super::refresh::parse_saved_connection_settings;
use super::super::vpn_actions::validate_nmcli_uuid;
use super::super::wifi_actions::{
    WifiConnectPlan, build_nmcli_delete_uuid_args, build_nmcli_wifi_up_args,
    ensure_saved_uuid_is_wifi, ensure_wifi_connection_settings, plan_wifi_connect,
    resolve_saved_wifi_connection, update_wifi_psk_settings,
};
use super::{
    NetworkDeviceInfo, NetworkKind, NetworkService, NetworkSnapshot, SavedConnectionInfo,
    ServiceError,
};

fn saved_wifi(path: &str, uuid: &str, name: &str, ssid: Option<&str>) -> SavedConnectionInfo {
    SavedConnectionInfo {
        settings_path: path.to_owned(),
        uuid: uuid.to_owned(),
        name: name.to_owned(),
        conn_type: "802-11-wireless".to_owned(),
        ssid: ssid.map(str::to_owned),
    }
}

#[test]
fn parse_saved_connection_settings_extracts_wifi_ssid() {
    let mut conn_section = HashMap::new();
    conn_section.insert(
        "uuid".to_owned(),
        OwnedValue::try_from(Value::from("wifi-kylver-0001")).expect("uuid"),
    );
    conn_section.insert(
        "id".to_owned(),
        OwnedValue::try_from(Value::from("Office Primary")).expect("id"),
    );
    conn_section.insert(
        "type".to_owned(),
        OwnedValue::try_from(Value::from("802-11-wireless")).expect("type"),
    );
    let mut wifi_section = HashMap::new();
    wifi_section.insert(
        "ssid".to_owned(),
        OwnedValue::try_from(Value::from(b"Kylver-5G".to_vec())).expect("ssid"),
    );
    let mut settings = HashMap::new();
    settings.insert("connection".to_owned(), conn_section);
    settings.insert("802-11-wireless".to_owned(), wifi_section);

    let parsed =
        parse_saved_connection_settings("/org/freedesktop/NetworkManager/Settings/7", &settings)
            .expect("parsed wifi connection");
    assert_eq!(parsed.uuid, "wifi-kylver-0001");
    assert_eq!(parsed.name, "Office Primary");
    assert_eq!(parsed.ssid.as_deref(), Some("Kylver-5G"));
}

#[test]
fn resolve_saved_wifi_matches_uuid_then_unique_ssid_then_name() {
    let saved = vec![
        saved_wifi(
            "/org/freedesktop/NetworkManager/Settings/1",
            "wifi-kylver-0001",
            "Renamed Home",
            Some("Kylver-5G"),
        ),
        saved_wifi(
            "/org/freedesktop/NetworkManager/Settings/2",
            "wifi-dup-a",
            "Shared-A",
            Some("Shared"),
        ),
        saved_wifi(
            "/org/freedesktop/NetworkManager/Settings/3",
            "wifi-dup-b",
            "Shared-B",
            Some("Shared"),
        ),
        saved_wifi(
            "/org/freedesktop/NetworkManager/Settings/4",
            "wifi-legacy-0004",
            "Cafe-Open",
            None,
        ),
        SavedConnectionInfo {
            settings_path: "/org/freedesktop/NetworkManager/Settings/5".to_owned(),
            uuid: "eth-0005".to_owned(),
            name: "Wired-5G".to_owned(),
            conn_type: "802-3-ethernet".to_owned(),
            ssid: None,
        },
    ];

    assert_eq!(
        resolve_saved_wifi_connection(&saved, "Ignored", Some("wifi-dup-b"))
            .expect("uuid match")
            .uuid,
        "wifi-dup-b"
    );
    assert_eq!(
        resolve_saved_wifi_connection(&saved, "Kylver-5G", None)
            .expect("ssid match")
            .uuid,
        "wifi-kylver-0001"
    );
    assert!(resolve_saved_wifi_connection(&saved, "Shared", None).is_none());
    assert_eq!(
        resolve_saved_wifi_connection(&saved, "Cafe-Open", None)
            .expect("name fallback match")
            .uuid,
        "wifi-legacy-0004"
    );
    assert!(resolve_saved_wifi_connection(&saved, "Wired-5G", None).is_none());
    assert!(resolve_saved_wifi_connection(&saved, "Wired-5G", Some("eth-0005")).is_none());
}

#[test]
fn plan_wifi_connect_activates_saved_profiles_and_preserves_new_network_flow() {
    let saved = vec![saved_wifi(
        "/org/freedesktop/NetworkManager/Settings/7",
        "wifi-kylver-0001",
        "Kylver-5G",
        Some("Kylver-5G"),
    )];

    assert_eq!(
        plan_wifi_connect("Kylver-5G", None, Some("wifi-kylver-0001"), &saved),
        WifiConnectPlan::ActivateExisting {
            uuid: "wifi-kylver-0001".to_owned(),
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/7".to_owned()),
        }
    );
    assert_eq!(
        plan_wifi_connect("Kylver-5G", None, Some("wifi-stale-0009"), &saved),
        WifiConnectPlan::ActivateExisting {
            uuid: "wifi-stale-0009".to_owned(),
            settings_path: None,
        }
    );
    assert_eq!(
        plan_wifi_connect(
            "Kylver-5G",
            Some("new-secret"),
            Some("wifi-kylver-0001"),
            &saved
        ),
        WifiConnectPlan::UpdateAndActivate {
            uuid: "wifi-kylver-0001".to_owned(),
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/7".to_owned()),
            psk: "new-secret".to_owned(),
        }
    );
    assert_eq!(
        plan_wifi_connect("Kylver-5G", None, None, &saved),
        WifiConnectPlan::ActivateExisting {
            uuid: "wifi-kylver-0001".to_owned(),
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/7".to_owned()),
        }
    );
    assert_eq!(
        plan_wifi_connect("Kylver-5G", Some("rotated"), None, &saved),
        WifiConnectPlan::UpdateAndActivate {
            uuid: "wifi-kylver-0001".to_owned(),
            settings_path: Some("/org/freedesktop/NetworkManager/Settings/7".to_owned()),
            psk: "rotated".to_owned(),
        }
    );
    assert_eq!(
        plan_wifi_connect("Studio-Guest", Some("guest-pass"), None, &saved),
        WifiConnectPlan::AddAndActivate {
            ssid: "Studio-Guest".to_owned(),
            psk: Some("guest-pass".to_owned()),
        }
    );
    assert_eq!(
        plan_wifi_connect("New-Open", None, None, &saved),
        WifiConnectPlan::AddAndActivate {
            ssid: "New-Open".to_owned(),
            psk: None,
        }
    );
}

#[test]
fn update_wifi_psk_settings_preserves_key_mgmt_and_clears_psk_flags() {
    let mut settings = HashMap::new();
    let mut sec = HashMap::new();
    sec.insert(
        "key-mgmt".to_owned(),
        OwnedValue::try_from(Value::from("sae")).expect("key-mgmt"),
    );
    sec.insert(
        "psk-flags".to_owned(),
        OwnedValue::try_from(Value::from(1u32)).expect("psk-flags"),
    );
    settings.insert("802-11-wireless-security".to_owned(), sec);

    update_wifi_psk_settings(&mut settings, "updated-secret").expect("update sae");
    let updated = settings.get("802-11-wireless-security").expect("sec");
    assert_eq!(
        String::try_from(updated["key-mgmt"].clone()).expect("km"),
        "sae"
    );
    assert_eq!(
        String::try_from(updated["psk"].clone()).expect("psk"),
        "updated-secret"
    );
    assert!(!updated.contains_key("psk-flags"));

    let mut fresh = HashMap::new();
    update_wifi_psk_settings(&mut fresh, "first-secret").expect("update default");
    let created = fresh.get("802-11-wireless-security").expect("sec");
    assert_eq!(
        String::try_from(created["key-mgmt"].clone()).expect("km"),
        "wpa-psk"
    );
    assert_eq!(
        String::try_from(created["psk"].clone()).expect("psk"),
        "first-secret"
    );
}

#[test]
fn nmcli_wifi_up_args_reject_option_injection() {
    assert_eq!(
        build_nmcli_wifi_up_args("wifi-kylver-0001").expect("valid uuid"),
        vec!["connection", "up", "uuid", "wifi-kylver-0001"]
    );
    for bad in ["--ask", "-evil", "bad uuid", ""] {
        let err = build_nmcli_wifi_up_args(bad).expect_err(bad);
        assert!(
            err.to_string().contains("invalid Wi-Fi UUID"),
            "unexpected error for {bad:?}: {err}"
        );
    }
    let vpn_err = validate_nmcli_uuid("--evil").expect_err("invalid vpn uuid");
    assert!(
        vpn_err.to_string().contains("invalid VPN UUID"),
        "unexpected vpn error: {vpn_err}"
    );
}

#[test]
fn ensure_wifi_connection_settings_rejects_non_wifi_profiles() {
    let mut wifi_conn = HashMap::new();
    wifi_conn.insert(
        "type".to_owned(),
        OwnedValue::try_from(Value::from("802-11-wireless")).expect("type"),
    );
    let mut wifi_settings = HashMap::new();
    wifi_settings.insert("connection".to_owned(), wifi_conn);
    assert!(ensure_wifi_connection_settings("wifi-0001", &wifi_settings).is_ok());

    let mut eth_conn = HashMap::new();
    eth_conn.insert(
        "type".to_owned(),
        OwnedValue::try_from(Value::from("802-3-ethernet")).expect("type"),
    );
    let mut eth_settings = HashMap::new();
    eth_settings.insert("connection".to_owned(), eth_conn);
    assert!(matches!(
        ensure_wifi_connection_settings("eth-0005", &eth_settings),
        Err(ServiceError::InvalidArgs(_))
    ));

    let empty_settings = HashMap::new();
    assert!(matches!(
        ensure_wifi_connection_settings("missing-type", &empty_settings),
        Err(ServiceError::InvalidArgs(_))
    ));
}

#[test]
fn ensure_saved_uuid_is_wifi_rejects_non_wifi_entries() {
    let saved = vec![
        saved_wifi(
            "/org/freedesktop/NetworkManager/Settings/1",
            "wifi-kylver-0001",
            "Kylver-5G",
            Some("Kylver-5G"),
        ),
        SavedConnectionInfo {
            settings_path: "/org/freedesktop/NetworkManager/Settings/5".to_owned(),
            uuid: "eth-0005".to_owned(),
            name: "Wired".to_owned(),
            conn_type: "802-3-ethernet".to_owned(),
            ssid: None,
        },
    ];

    assert!(ensure_saved_uuid_is_wifi("wifi-kylver-0001", &saved).is_ok());
    assert!(ensure_saved_uuid_is_wifi("wifi-unknown-0009", &saved).is_ok());
    assert!(matches!(
        ensure_saved_uuid_is_wifi("eth-0005", &saved),
        Err(ServiceError::InvalidArgs(_))
    ));
}

#[tokio::test]
async fn offline_wifi_connect_profile_validates_inputs_before_dbus() {
    let svc = NetworkService::offline();
    svc.set_snapshot(NetworkSnapshot {
        devices: vec![NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
            iface: "wlan0".to_owned(),
            kind: NetworkKind::Wifi,
            state: 30,
            connected: false,
            ipv4_address: None,
            gateway: None,
            speed_mbps: None,
            carrier: None,
        }],
        ..NetworkSnapshot::default()
    });
    *svc.inner
        .saved_connections
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = vec![SavedConnectionInfo {
        settings_path: "/org/freedesktop/NetworkManager/Settings/5".to_owned(),
        uuid: "eth-0005".to_owned(),
        name: "Wired".to_owned(),
        conn_type: "802-3-ethernet".to_owned(),
        ssid: None,
    }];

    assert!(matches!(
        svc.wifi_connect_profile("", Some("wifi-kylver-0001"), None)
            .await,
        Err(ServiceError::InvalidArgs(_))
    ));
    let uuid_err = svc
        .wifi_connect_profile("Kylver-5G", Some("--evil"), None)
        .await
        .expect_err("invalid wifi uuid");
    assert!(
        matches!(uuid_err, ServiceError::InvalidArgs(_))
            && uuid_err.to_string().contains("invalid Wi-Fi UUID"),
        "unexpected error: {uuid_err}"
    );
    assert!(matches!(
        svc.wifi_connect_profile("Kylver-5G", Some("eth-0005"), None)
            .await,
        Err(ServiceError::InvalidArgs(_))
    ));
    assert!(matches!(
        svc.wifi_connect_profile("Kylver-5G", Some("wifi-kylver-0001"), None)
            .await,
        Err(ServiceError::Dbus(_))
    ));
}

#[test]
fn build_nmcli_delete_uuid_args_uses_uuid_and_rejects_invalid_values() {
    assert_eq!(
        build_nmcli_delete_uuid_args("  wifi-dup-0002  ").expect("valid uuid"),
        vec!["connection", "delete", "uuid", "wifi-dup-0002"]
    );
    for invalid in ["", "   ", "-flag", "bad uuid", "a;rm -rf /", "a/b"] {
        assert!(
            matches!(
                build_nmcli_delete_uuid_args(invalid),
                Err(ServiceError::InvalidArgs(_))
            ),
            "expected invalid uuid error for `{invalid}`"
        );
    }
}

#[tokio::test]
async fn connection_forget_uuid_rejects_invalid_uuid_before_spawning_nmcli() {
    let svc = NetworkService::offline();
    for invalid in ["", "   ", "--delete", "has space"] {
        let err = svc
            .connection_forget_uuid(invalid)
            .await
            .expect_err("invalid uuid must fail");
        assert!(
            matches!(err, ServiceError::InvalidArgs(_)),
            "unexpected error for `{invalid}`: {err}"
        );
    }
}

#[tokio::test]
async fn offline_forget_methods_fail_without_invoking_nmcli() {
    let svc = NetworkService::offline();
    assert!(matches!(
        svc.wifi_forget("   ").await,
        Err(ServiceError::InvalidArgs(_))
    ));
    let wifi_err = svc
        .wifi_forget("Studio-5G")
        .await
        .expect_err("offline wifi_forget must fail");
    assert!(
        matches!(wifi_err, ServiceError::Dbus(ref msg) if msg.contains("not connected")),
        "unexpected error for wifi_forget: {wifi_err}"
    );
    let uuid_err = svc
        .connection_forget_uuid("550e8400-e29b-41d4-a716-446655440000")
        .await
        .expect_err("offline connection_forget_uuid must fail");
    assert!(
        matches!(uuid_err, ServiceError::Dbus(ref msg) if msg.contains("not connected")),
        "unexpected error for connection_forget_uuid: {uuid_err}"
    );
}
