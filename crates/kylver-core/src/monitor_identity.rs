// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_tokens::{EdidIdentifier, MonitorIdentity, MonitorKey, MonitorSelector, NormalizedRect};

use crate::Rect;

pub const SELECTOR_RANK_ID: u8 = 5;
pub const SELECTOR_RANK_EDID_ID: u8 = 4;
pub const SELECTOR_RANK_EDID_HASH: u8 = 3;
pub const SELECTOR_RANK_MST_PATH: u8 = 2;
pub const SELECTOR_RANK_CONNECTOR: u8 = 1;

#[must_use]
pub fn resolve_monitor_keys(identities: &[MonitorIdentity]) -> Vec<MonitorKey> {
    let mut edid_counts: BTreeMap<EdidIdentifier, usize> = BTreeMap::new();
    let mut hash_counts: BTreeMap<u64, usize> = BTreeMap::new();
    let mut mst_counts: BTreeMap<&str, usize> = BTreeMap::new();

    for identity in identities {
        if let Some(edid) = identity.edid_identifier_tuple() {
            *edid_counts.entry(edid).or_insert(0) += 1;
        }
        if identity.edid_valid
            && let Some(hash) = identity.edid_hash
        {
            *hash_counts.entry(hash).or_insert(0) += 1;
        }
        if let Some(path) = identity
            .mst_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            *mst_counts.entry(path).or_insert(0) += 1;
        }
    }

    identities
        .iter()
        .map(|identity| select_unique_key(identity, &edid_counts, &hash_counts, &mst_counts))
        .collect()
}

fn select_unique_key(
    identity: &MonitorIdentity,
    edid_counts: &BTreeMap<EdidIdentifier, usize>,
    hash_counts: &BTreeMap<u64, usize>,
    mst_counts: &BTreeMap<&str, usize>,
) -> MonitorKey {
    if let Some(edid) = identity.edid_identifier_tuple()
        && edid_counts.get(&edid).copied() == Some(1)
    {
        return MonitorKey::EdidIdentifier(edid);
    }
    if identity.edid_valid
        && let Some(hash) = identity.edid_hash
        && hash_counts.get(&hash).copied() == Some(1)
    {
        return MonitorKey::EdidHash(hash);
    }
    if let Some(path) = identity
        .mst_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        && mst_counts.get(path).copied() == Some(1)
    {
        return MonitorKey::MstPath(path.to_owned());
    }
    MonitorKey::ConnectorName(identity.connector_name.trim().to_owned())
}

#[must_use]
pub fn guard_empty_edid(
    previous: Option<&MonitorIdentity>,
    incoming: MonitorIdentity,
) -> MonitorIdentity {
    let incoming = incoming.normalized();
    if incoming.edid_valid {
        return incoming;
    }
    let Some(prev) = previous else {
        return incoming;
    };
    if !prev.edid_valid || prev.connector_name.trim() != incoming.connector_name {
        return incoming;
    }
    let mut retained = prev.clone();
    if incoming.mst_path.is_some() {
        retained.mst_path = incoming.mst_path;
    }
    retained
}

#[must_use]
pub fn monitor_selector_matches(
    selector: &MonitorSelector,
    identity: &MonitorIdentity,
    saved_id: Option<&str>,
) -> bool {
    monitor_selector_specificity(selector, identity, saved_id).is_some()
}

#[must_use]
pub fn monitor_selector_specificity(
    selector: &MonitorSelector,
    identity: &MonitorIdentity,
    saved_id: Option<&str>,
) -> Option<u8> {
    if selector.is_empty() {
        return None;
    }
    if let Some(rank) = match_selector_id(selector, identity, saved_id) {
        return Some(rank);
    }
    if selector.id.is_some() {
        return None;
    }
    if !other_selector_fields_match(selector, identity) {
        return None;
    }
    if has_edid_selector_fields(selector) {
        return Some(SELECTOR_RANK_EDID_ID);
    }
    if selector.edid_hash.is_some() {
        return Some(SELECTOR_RANK_EDID_HASH);
    }
    if selector
        .mst_path
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Some(SELECTOR_RANK_MST_PATH);
    }
    selector
        .connector_name
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        .then_some(SELECTOR_RANK_CONNECTOR)
}

fn match_selector_id(
    selector: &MonitorSelector,
    identity: &MonitorIdentity,
    saved_id: Option<&str>,
) -> Option<u8> {
    let target = selector
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let id_rank = if saved_id.map(str::trim) == Some(target) {
        SELECTOR_RANK_ID
    } else if identity.connector_name.trim() == target {
        SELECTOR_RANK_CONNECTOR
    } else if identity.edid_valid
        && !identity.serial.trim().is_empty()
        && identity.serial.trim() == target
    {
        SELECTOR_RANK_EDID_ID
    } else {
        return None;
    };
    if !other_selector_fields_match(selector, identity) {
        return None;
    }
    Some(id_rank)
}

fn other_selector_fields_match(selector: &MonitorSelector, identity: &MonitorIdentity) -> bool {
    if has_edid_selector_fields(selector) && match_edid_fields(selector, identity).is_none() {
        return false;
    }
    if let Some(hash) = selector.edid_hash
        && !(identity.edid_valid && identity.edid_hash == Some(hash))
    {
        return false;
    }
    if let Some(path) = selector
        .mst_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && identity.mst_path.as_deref().map(str::trim) != Some(path)
    {
        return false;
    }
    if let Some(req_name) = selector
        .connector_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && identity.connector_name.trim() != req_name
    {
        return false;
    }
    true
}

fn has_edid_selector_fields(selector: &MonitorSelector) -> bool {
    selector
        .pnp_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || selector.product_code.is_some()
        || selector
            .serial
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || selector.manufacture_week.is_some()
        || selector.manufacture_year.is_some()
}

fn match_edid_fields(selector: &MonitorSelector, identity: &MonitorIdentity) -> Option<u8> {
    if !has_edid_selector_fields(selector) || !identity.edid_valid {
        return None;
    }
    if let Some(req_pnp) = selector
        .pnp_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && identity.pnp_id.trim() != req_pnp
    {
        return None;
    }
    if let Some(req_prod) = selector.product_code
        && identity.product_code != Some(req_prod)
    {
        return None;
    }
    if let Some(req_serial) = selector
        .serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && (identity.serial.trim().is_empty() || identity.serial.trim() != req_serial)
    {
        return None;
    }
    if let Some(req_week) = selector.manufacture_week
        && identity.manufacture_week != Some(req_week)
    {
        return None;
    }
    if let Some(req_year) = selector.manufacture_year
        && identity.manufacture_year != Some(req_year)
    {
        return None;
    }
    Some(SELECTOR_RANK_EDID_ID)
}

#[must_use]
pub fn normalize_rect_in_output(rect: Rect, output_rect: Rect) -> NormalizedRect {
    let out_w = output_rect.width.max(1.0);
    let out_h = output_rect.height.max(1.0);
    NormalizedRect::new(
        (rect.x - output_rect.x) / out_w,
        (rect.y - output_rect.y) / out_h,
        rect.width / out_w,
        rect.height / out_h,
    )
    .clamped()
}

#[must_use]
pub fn denormalize_rect_in_output(rel: NormalizedRect, output_rect: Rect) -> Rect {
    let rel = rel.clamped();
    let out_w = output_rect.width.max(1.0);
    let out_h = output_rect.height.max(1.0);
    Rect::new(
        output_rect.x + rel.x * out_w,
        output_rect.y + rel.y * out_h,
        (rel.width * out_w).max(1.0),
        (rel.height * out_h).max(1.0),
    )
}
