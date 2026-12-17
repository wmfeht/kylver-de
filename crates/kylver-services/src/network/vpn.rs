// SPDX-License-Identifier: MIT

//! Merge saved VPN profiles and live NetworkManager connections by UUID.

use super::{
    ActiveConnectionInfo, NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
    NM_ACTIVE_CONNECTION_STATE_ACTIVATING, NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
    NM_ACTIVE_CONNECTION_STATE_DEACTIVATING, NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
    SavedConnectionInfo, VpnConnection, is_vpn_connection_type, normalize_object_path,
};
use std::collections::HashMap;

fn normalize_vpn_type(conn_type: &str) -> String {
    if conn_type.trim().eq_ignore_ascii_case("wireguard") {
        "wireguard".to_owned()
    } else {
        "vpn".to_owned()
    }
}

const fn vpn_state_sort_rank(state: u32) -> u8 {
    match state {
        NM_ACTIVE_CONNECTION_STATE_ACTIVATED => 0,
        NM_ACTIVE_CONNECTION_STATE_ACTIVATING => 1,
        NM_ACTIVE_CONNECTION_STATE_DEACTIVATING => 2,
        _ => 3,
    }
}

/// Reconciles NetworkManager saved connection profiles and active connections into a
/// deterministically sorted list of [`VpnConnection`] entries and the active VPN display name.
///
/// Rules:
/// - Saved connections are filtered to `connection.type` in `{"vpn", "wireguard"}` (ignoring
///   `802-11-wireless`, `802-3-ethernet`, `loopback`, `bridge`, etc.).
/// - Active connections matching a saved VPN UUID, having `Type` in `{"vpn", "wireguard"}`, or
///   reporting `Vpn == true` are cross-referenced to populate `active`, `state`, and `active_path`
///   (and also surface active VPNs missing from `ListConnections`).
/// - `active` is `true` strictly when `state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED` (`2`);
///   `activating` (`1`) and `deactivating` (`3`) preserve `state` and `active_path` with
///   `active = false`. `deactivated` (`4`) entries are treated as inactive.
/// - Sorting order: activated (`2`) -> activating (`1`) -> deactivating (`3`) -> inactive (`0`),
///   then case-insensitive alphabetical by `name`, then exact `name`, then `uuid` tie-breaker.
/// - `active_vpn` is the `name` of the first activated (`active == true`) VPN, or `None` if no VPN
///   is currently activated.
#[must_use]
pub fn reconcile_vpn_connections(
    saved: &[SavedConnectionInfo],
    active: &[ActiveConnectionInfo],
) -> (Vec<VpnConnection>, Option<String>) {
    let mut by_uuid: HashMap<String, VpnConnection> = HashMap::new();

    for entry in saved {
        add_profile(&mut by_uuid, entry);
    }
    for act in active {
        merge_connection(&mut by_uuid, act);
    }

    let mut vpns: Vec<VpnConnection> = by_uuid.into_values().collect();
    vpns.sort_by(|a, b| {
        vpn_state_sort_rank(a.state)
            .cmp(&vpn_state_sort_rank(b.state))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.uuid.cmp(&b.uuid))
    });

    let active_vpn = vpns.iter().find(|v| v.active).map(|v| v.name.clone());
    (vpns, active_vpn)
}

fn display_name(name: &str, uuid: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() { uuid } else { trimmed }.to_owned()
}

fn add_profile(by_uuid: &mut HashMap<String, VpnConnection>, entry: &SavedConnectionInfo) {
    if !is_vpn_connection_type(&entry.conn_type) {
        return;
    }
    let uuid = entry.uuid.trim();
    if uuid.is_empty() {
        return;
    }
    let name = display_name(&entry.name, uuid);
    let settings_path = normalize_object_path(&entry.settings_path);
    let vpn_type = normalize_vpn_type(&entry.conn_type);

    by_uuid
        .entry(uuid.to_owned())
        .and_modify(|existing| {
            if existing.settings_path.is_none() {
                existing.settings_path = settings_path.clone();
            }
        })
        .or_insert(VpnConnection {
            uuid: uuid.to_owned(),
            name,
            vpn_type,
            active: false,
            state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
            settings_path,
            active_path: None,
        });
}

fn merge_connection(by_uuid: &mut HashMap<String, VpnConnection>, act: &ActiveConnectionInfo) {
    if act.state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATED {
        return;
    }
    let uuid = act.uuid.trim();
    if uuid.is_empty() {
        return;
    }
    if !by_uuid.contains_key(uuid) && !reports_vpn(act) {
        return;
    }

    let active_path = normalize_object_path(&act.active_path);
    let settings_path = act.settings_path.as_deref().and_then(normalize_object_path);
    let is_activated = act.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED;

    if let Some(existing) = by_uuid.get_mut(uuid) {
        update_connection(existing, act.state, active_path, settings_path);
    } else {
        let name = display_name(&act.name, uuid);
        let vpn_type = normalize_vpn_type(&act.conn_type);
        by_uuid.insert(
            uuid.to_owned(),
            VpnConnection {
                uuid: uuid.to_owned(),
                name,
                vpn_type,
                active: is_activated,
                state: act.state,
                settings_path,
                active_path,
            },
        );
    }
}

fn reports_vpn(act: &ActiveConnectionInfo) -> bool {
    is_vpn_connection_type(&act.conn_type) || act.is_vpn
}

fn update_connection(
    existing: &mut VpnConnection,
    state: u32,
    active_path: Option<String>,
    settings_path: Option<String>,
) {
    let incoming_rank = vpn_state_sort_rank(state);
    let current_rank = vpn_state_sort_rank(existing.state);
    let should_replace = incoming_rank < current_rank
        || (incoming_rank == current_rank
            && existing.active_path.is_none()
            && active_path.is_some());
    if should_replace {
        existing.state = state;
        existing.active = state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED;
        existing.active_path = active_path;
    }
    if existing.settings_path.is_none() {
        existing.settings_path = settings_path;
    }
}
