// SPDX-License-Identifier: MIT

use super::*;

fn active_conn(
    active_path: &str,
    profile: &SavedConnectionInfo,
    is_vpn: bool,
    state: u32,
) -> ActiveConnectionInfo {
    ActiveConnectionInfo {
        active_path: active_path.to_owned(),
        settings_path: Some(profile.settings_path.clone()),
        uuid: profile.uuid.clone(),
        name: profile.name.clone(),
        conn_type: profile.conn_type.clone(),
        is_vpn,
        state,
    }
}

fn assert_state(vpn: &VpnConnection, active: bool, state: u32) {
    assert_eq!(vpn.active, active);
    assert_eq!(vpn.state, state);
}

fn assert_profile(vpn: &VpnConnection, uuid: &str, kind: &str) {
    assert_eq!(vpn.uuid, uuid);
    assert_eq!(vpn.vpn_type, kind);
}

#[test]
fn reconcile_filters_only_vpn_and_wireguard_connections() {
    let saved = vec![
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/1",
            "uuid-wifi",
            "Studio-5G",
            "802-11-wireless",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/2",
            "uuid-eth",
            "Wired 1",
            "802-3-ethernet",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/3",
            "uuid-lo",
            "lo",
            "loopback",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/4",
            "uuid-br",
            "virbr0",
            "bridge",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/5",
            "uuid-ovpn",
            "Corp OpenVPN",
            "vpn",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/6",
            "uuid-wg",
            "Home WireGuard",
            "wireguard",
        ),
    ];
    let active = vec![active_conn(
        "/org/freedesktop/NetworkManager/ActiveConnection/1",
        &saved[0],
        false,
        NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
    )];

    let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
    assert_eq!(active_vpn, None);
    assert_eq!(vpns.len(), 2);
    assert_profile(&vpns[0], "uuid-ovpn", "vpn");
    assert_state(&vpns[0], false, NM_ACTIVE_CONNECTION_STATE_UNKNOWN);
    assert_profile(&vpns[1], "uuid-wg", "wireguard");
    assert!(!vpns[1].active);
}

fn vpn_state_profiles() -> Vec<SavedConnectionInfo> {
    vec![
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/10",
            "uuid-activated",
            "Mullvad WireGuard",
            "wireguard",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/11",
            "uuid-activating",
            "Alpha OpenVPN",
            "vpn",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/12",
            "uuid-deactivating",
            "Beta OpenVPN",
            "vpn",
        ),
        saved_conn(
            "/org/freedesktop/NetworkManager/Settings/13",
            "uuid-deactivated",
            "Gamma OpenVPN",
            "vpn",
        ),
    ]
}

fn vpn_state_connections(saved: &[SavedConnectionInfo]) -> Vec<ActiveConnectionInfo> {
    vec![
        // WireGuard typically reports Vpn == false in NetworkManager, Type == "wireguard".
        active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/10",
            &saved[0],
            false,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        ),
        active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/11",
            &saved[1],
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
        ),
        active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/12",
            &saved[2],
            true,
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
        ),
        // Deactivated entries are ignored so they remain inactive.
        active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/13",
            &saved[3],
            true,
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
        ),
        // Active VPN absent from ListConnections still surfaces cleanly.
        active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/14",
            &saved_conn(
                "/org/freedesktop/NetworkManager/Settings/14",
                "uuid-transient",
                "Transient Corp",
                "vpn",
            ),
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        ),
    ]
}

#[test]
fn reconcile_active_states_wireguard_and_transient_vpns() {
    let saved = vpn_state_profiles();
    let active = vpn_state_connections(&saved);

    let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
    assert_eq!(active_vpn.as_deref(), Some("Mullvad WireGuard"));
    assert_eq!(vpns.len(), 5);

    // Activated entries come first (alphabetically: Mullvad WireGuard, then Transient Corp).
    assert_eq!(vpns[0].uuid, "uuid-activated");
    assert_state(&vpns[0], true, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
    assert_eq!(
        vpns[0].active_path.as_deref(),
        Some("/org/freedesktop/NetworkManager/ActiveConnection/10")
    );

    assert_eq!(vpns[1].uuid, "uuid-transient");
    assert_state(&vpns[1], true, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
    assert_eq!(
        vpns[1].settings_path.as_deref(),
        Some("/org/freedesktop/NetworkManager/Settings/14")
    );

    // Activating preserves state=1 and active_path, with active=false.
    assert_eq!(vpns[2].uuid, "uuid-activating");
    assert_state(&vpns[2], false, NM_ACTIVE_CONNECTION_STATE_ACTIVATING);
    assert_eq!(
        vpns[2].active_path.as_deref(),
        Some("/org/freedesktop/NetworkManager/ActiveConnection/11")
    );

    // Deactivating preserves state=3 and active_path, with active=false.
    assert_eq!(vpns[3].uuid, "uuid-deactivating");
    assert_state(&vpns[3], false, NM_ACTIVE_CONNECTION_STATE_DEACTIVATING);
    assert_eq!(
        vpns[3].active_path.as_deref(),
        Some("/org/freedesktop/NetworkManager/ActiveConnection/12")
    );

    // Deactivated entry is treated as inactive (state=0, active_path=None).
    assert_eq!(vpns[4].uuid, "uuid-deactivated");
    assert_state(&vpns[4], false, NM_ACTIVE_CONNECTION_STATE_UNKNOWN);
    assert_eq!(vpns[4].active_path, None);
}

#[test]
fn reconcile_activating_only_leaves_active_vpn_none() {
    let saved = vec![saved_conn(
        "/org/freedesktop/NetworkManager/Settings/1",
        "uuid-1",
        "Connecting VPN",
        "vpn",
    )];
    let active = vec![active_conn(
        "/org/freedesktop/NetworkManager/ActiveConnection/1",
        &saved[0],
        true,
        NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
    )];
    let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
    assert_eq!(active_vpn, None);
    assert_eq!(vpns.len(), 1);
    assert_state(&vpns[0], false, NM_ACTIVE_CONNECTION_STATE_ACTIVATING);
}

#[test]
fn reconcile_deterministic_sorting_by_state_name_and_uuid() {
    let saved = vec![
        saved_conn("/s/1", "uuid-b", "Office", "vpn"),
        saved_conn("/s/2", "uuid-a", "office", "vpn"),
        saved_conn("/s/3", "uuid-c", "zeta", "wireguard"),
        saved_conn("/s/4", "uuid-d", "Alpha", "vpn"),
        saved_conn("/s/5", "uuid-e", "deact", "vpn"),
        saved_conn("/s/6", "uuid-f", "act-ing", "wireguard"),
        saved_conn("/s/7", "uuid-g", "Zebra Active", "vpn"),
        saved_conn("/s/8", "uuid-h", "Office", "vpn"),
    ];
    let active = vec![
        active_conn(
            "/a/5",
            &saved[4],
            true,
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
        ),
        active_conn(
            "/a/6",
            &saved[5],
            false,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
        ),
        active_conn(
            "/a/7",
            &saved[6],
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        ),
    ];

    let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
    assert_eq!(active_vpn.as_deref(), Some("Zebra Active"));
    let order: Vec<&str> = vpns.iter().map(|v| v.uuid.as_str()).collect();
    assert_eq!(
        order,
        vec![
            "uuid-g", // state=2 (activated)
            "uuid-f", // state=1 (activating)
            "uuid-e", // state=3 (deactivating)
            "uuid-d", // inactive: "Alpha"
            "uuid-b", // inactive: "Office" (uuid-b < uuid-h)
            "uuid-h", // inactive: "Office"
            "uuid-a", // inactive: "office" ('O' < 'o' in ASCII tie-break)
            "uuid-c", // inactive: "zeta"
        ]
    );
}

fn assert_corp_vpn(vpns: &[VpnConnection], active_vpn: Option<&str>, path: Option<&str>) {
    assert_eq!(active_vpn, Some("Corp VPN"));
    assert_eq!(vpns.len(), 1);
    assert_state(&vpns[0], true, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
    assert_eq!(vpns[0].active_path.as_deref(), path);
}

#[test]
fn reconcile_duplicate_uuid_active_connections_never_downgrade_priority() {
    let saved = vec![saved_conn("/s/1", "uuid-dup", "Corp VPN", "vpn")];

    // Case 1: deactivating followed by activated -> activated wins.
    let active_upgrade = vec![
        active_conn(
            "/a/1",
            &saved[0],
            true,
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
        ),
        active_conn(
            "/a/2",
            &saved[0],
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        ),
    ];
    let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active_upgrade);
    assert_corp_vpn(&vpns, active_vpn.as_deref(), Some("/a/2"));

    // Case 2: activated followed by deactivating -> activated is preserved.
    let active_no_downgrade = vec![active_upgrade[1].clone(), active_upgrade[0].clone()];
    let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active_no_downgrade);
    assert_corp_vpn(&vpns, active_vpn.as_deref(), Some("/a/2"));

    // Case 3: deactivating + activating in both orders -> activating wins.
    let deact = active_conn(
        "/a/3",
        &saved[0],
        true,
        NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
    );
    let acting = active_conn(
        "/a/4",
        &saved[0],
        true,
        NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
    );
    for pair in [
        vec![deact.clone(), acting.clone()],
        vec![acting.clone(), deact.clone()],
    ] {
        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &pair);
        assert_eq!(active_vpn, None);
        assert_eq!(vpns.len(), 1);
        assert_state(&vpns[0], false, NM_ACTIVE_CONNECTION_STATE_ACTIVATING);
        assert_eq!(vpns[0].active_path.as_deref(), Some("/a/4"));
    }

    // Case 4: higher-priority activated with active_path="/" must NOT be downgraded by
    // a lower-priority deactivating entry with a real active_path.
    let activated_root_path =
        active_conn("/", &saved[0], true, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
    let (vpns, active_vpn) =
        reconcile_vpn_connections(&saved, &[activated_root_path.clone(), deact]);
    assert_corp_vpn(&vpns, active_vpn.as_deref(), None);

    // Case 5: equal-priority activated entry with a real active_path fills missing path.
    let activated_real_path = active_conn(
        "/a/5",
        &saved[0],
        true,
        NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
    );
    let (vpns, active_vpn) =
        reconcile_vpn_connections(&saved, &[activated_root_path, activated_real_path]);
    assert_corp_vpn(&vpns, active_vpn.as_deref(), Some("/a/5"));
}
