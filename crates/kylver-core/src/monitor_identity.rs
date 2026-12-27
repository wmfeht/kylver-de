// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_tokens::{EdidIdentifier, MonitorIdentity, MonitorKey, MonitorSelector, NormalizedRect};

use crate::Rect;

pub const SELECTOR_RANK_ID: u8 = 5;
pub const SELECTOR_RANK_EDID_ID: u8 = 4;
pub const SELECTOR_RANK_EDID_HASH: u8 = 3;
pub const SELECTOR_RANK_MST_PATH: u8 = 2;
pub const SELECTOR_RANK_CONNECTOR: u8 = 1;

struct IdentityCounts<'a> {
    edid: BTreeMap<EdidIdentifier, usize>,
    hash: BTreeMap<u64, usize>,
    mst: BTreeMap<&'a str, usize>,
    conn_gpu_slots: BTreeMap<&'a str, Vec<Option<&'a str>>>,
}

impl<'a> IdentityCounts<'a> {
    fn from_identities(identities: &'a [MonitorIdentity]) -> Self {
        let mut counts = Self {
            edid: BTreeMap::new(),
            hash: BTreeMap::new(),
            mst: BTreeMap::new(),
            conn_gpu_slots: BTreeMap::new(),
        };
        for identity in identities {
            counts.record(identity);
        }
        counts
    }

    fn record(&mut self, identity: &'a MonitorIdentity) {
        if let Some(edid) = identity.edid_identifier_tuple() {
            *self.edid.entry(edid).or_insert(0) += 1;
        }
        if identity.edid_valid
            && let Some(hash) = identity.edid_hash
        {
            *self.hash.entry(hash).or_insert(0) += 1;
        }
        if let Some(path) = trimmed_non_empty(identity.mst_path.as_deref()) {
            *self.mst.entry(path).or_insert(0) += 1;
        }
        let slot = normalized_gpu_slot(identity);
        let slots = self
            .conn_gpu_slots
            .entry(identity.connector_name.trim())
            .or_default();
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    }

    fn has_cross_gpu_collision(&self, connector_name: &str) -> bool {
        self.conn_gpu_slots
            .get(connector_name.trim())
            .is_some_and(|slots| slots.len() > 1)
    }
}

#[must_use]
pub fn resolve_monitor_keys(identities: &[MonitorIdentity]) -> Vec<MonitorKey> {
    let counts = IdentityCounts::from_identities(identities);
    identities
        .iter()
        .map(|identity| select_unique_key(identity, &counts))
        .collect()
}

fn trimmed_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

fn normalized_gpu_slot(identity: &MonitorIdentity) -> Option<&str> {
    trimmed_non_empty(identity.gpu_pci_slot.as_deref())
}

fn select_unique_key(identity: &MonitorIdentity, counts: &IdentityCounts<'_>) -> MonitorKey {
    if let Some(edid) = identity.edid_identifier_tuple()
        && counts.edid.get(&edid).copied() == Some(1)
    {
        return MonitorKey::EdidIdentifier(edid);
    }
    if identity.edid_valid
        && let Some(hash) = identity.edid_hash
        && counts.hash.get(&hash).copied() == Some(1)
    {
        return MonitorKey::EdidHash(hash);
    }
    if let Some(path) = trimmed_non_empty(identity.mst_path.as_deref())
        && counts.mst.get(path).copied() == Some(1)
    {
        return MonitorKey::MstPath(path.to_owned());
    }
    connector_tier_key(identity, counts)
}

fn connector_tier_key(identity: &MonitorIdentity, counts: &IdentityCounts<'_>) -> MonitorKey {
    let conn = identity.connector_name.trim();
    let label = if counts.has_cross_gpu_collision(conn) {
        match normalized_gpu_slot(identity) {
            Some(slot) => format!("{conn}@{slot}"),
            None => conn.to_owned(),
        }
    } else {
        conn.to_owned()
    };
    MonitorKey::ConnectorName(label)
}

fn same_physical_connector(prev: &MonitorIdentity, incoming: &MonitorIdentity) -> bool {
    prev.connector_name.trim() == incoming.connector_name
        && normalized_gpu_slot(prev) == normalized_gpu_slot(incoming)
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
    if !prev.edid_valid || !same_physical_connector(prev, &incoming) {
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
