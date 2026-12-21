// SPDX-License-Identifier: MIT

//! DRM connector discovery, EDID/property probing, and bipartite CRTC allocation.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::Context;
use kylver_protocol::ipc::OutputModeSummary;
use smithay::{
    backend::{drm::DrmDevice, udev},
    reexports::drm::control::{
        Device as ControlDevice, Mode, ResourceHandles, connector, crtc, property,
    },
};
use tracing::{debug, warn};

use super::modes::{DrmModeCandidate, build_mode_summaries, select_best_mode};
use crate::edid::{EdidHdrCapabilities, ParsedEdid, parse_edid};

/// Pure connector candidate descriptor consumed by [`allocate_connector_crtcs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConnectorCrtcCandidate {
    pub(super) connector: connector::Handle,
    pub(super) name: String,
    pub(super) possible_crtcs: Vec<crtc::Handle>,
}

/// Discovered connected DRM connector with parsed EDID metadata, available modes, and eligible
/// CRTC handles.
#[derive(Debug, Clone)]
pub(super) struct DiscoveredConnector {
    pub(super) connector: connector::Handle,
    pub(super) name: String,
    pub(super) available_modes: Vec<Mode>,
    pub(super) preferred_mode: Mode,
    pub(super) possible_crtcs: Vec<crtc::Handle>,
    pub(super) physical_width_mm: u32,
    pub(super) physical_height_mm: u32,
    pub(super) make: String,
    pub(super) model: String,
    pub(super) serial: String,
    pub(super) description: String,
    pub(super) vrr_capable: bool,
    pub(super) edid_hdr_caps: EdidHdrCapabilities,
    pub(super) monitor_identity: kylver_tokens::MonitorIdentity,
}

impl DiscoveredConnector {
    pub(super) fn to_candidate(&self) -> ConnectorCrtcCandidate {
        ConnectorCrtcCandidate {
            connector: self.connector,
            name: self.name.clone(),
            possible_crtcs: self.possible_crtcs.clone(),
        }
    }

    pub(super) fn mode_summaries(&self) -> Vec<OutputModeSummary> {
        let candidates: Vec<DrmModeCandidate> = self
            .available_modes
            .iter()
            .map(DrmModeCandidate::from_drm_mode)
            .collect();
        let preferred = DrmModeCandidate::from_drm_mode(&self.preferred_mode);
        build_mode_summaries(&candidates, preferred)
    }
}

struct CrtcAllocator<'a> {
    connectors: Vec<&'a ConnectorCrtcCandidate>,
    assigned_crtc: Vec<Option<crtc::Handle>>,
    crtc_owner: HashMap<crtc::Handle, usize>,
    locked_crtcs: HashSet<crtc::Handle>,
}

impl<'a> CrtcAllocator<'a> {
    fn new(connectors: &'a [ConnectorCrtcCandidate]) -> Self {
        let mut unique_connectors = Vec::with_capacity(connectors.len());
        let mut seen = HashSet::with_capacity(connectors.len());
        for candidate in connectors {
            if seen.insert(candidate.connector) {
                unique_connectors.push(candidate);
            }
        }
        let n = unique_connectors.len();
        Self {
            connectors: unique_connectors,
            assigned_crtc: vec![None; n],
            crtc_owner: HashMap::new(),
            locked_crtcs: HashSet::new(),
        }
    }

    fn lock_existing(&mut self, existing: &[(connector::Handle, crtc::Handle)]) {
        for &(conn_handle, crtc_handle) in existing {
            if self.locked_crtcs.contains(&crtc_handle) {
                continue;
            }
            let Some(idx) = self.eligible_unassigned_index(conn_handle, crtc_handle) else {
                continue;
            };
            self.assigned_crtc[idx] = Some(crtc_handle);
            self.crtc_owner.insert(crtc_handle, idx);
            self.locked_crtcs.insert(crtc_handle);
        }
    }

    fn eligible_unassigned_index(
        &self,
        conn_handle: connector::Handle,
        crtc_handle: crtc::Handle,
    ) -> Option<usize> {
        let idx = self
            .connectors
            .iter()
            .position(|c| c.connector == conn_handle)?;
        let eligible = self.assigned_crtc[idx].is_none()
            && self.connectors[idx].possible_crtcs.contains(&crtc_handle);
        eligible.then_some(idx)
    }

    fn match_remaining(&mut self) {
        for idx in 0..self.connectors.len() {
            if self.assigned_crtc[idx].is_some() {
                continue;
            }
            let mut visited = HashSet::new();
            let _ = self.try_augment(idx, &mut visited);
        }
    }

    fn try_augment(&mut self, conn_idx: usize, visited: &mut HashSet<crtc::Handle>) -> bool {
        let possible = self.connectors[conn_idx].possible_crtcs.clone();
        for crtc_handle in possible {
            if self.locked_crtcs.contains(&crtc_handle) || !visited.insert(crtc_handle) {
                continue;
            }
            if self.can_claim_crtc(crtc_handle, visited) {
                self.crtc_owner.insert(crtc_handle, conn_idx);
                self.assigned_crtc[conn_idx] = Some(crtc_handle);
                return true;
            }
        }
        false
    }

    fn can_claim_crtc(
        &mut self,
        crtc_handle: crtc::Handle,
        visited: &mut HashSet<crtc::Handle>,
    ) -> bool {
        match self.crtc_owner.get(&crtc_handle).copied() {
            None => true,
            Some(prev_owner) => self.try_augment(prev_owner, visited),
        }
    }

    fn into_bindings(self) -> Vec<(connector::Handle, crtc::Handle)> {
        self.connectors
            .into_iter()
            .zip(self.assigned_crtc)
            .filter_map(|(candidate, maybe_crtc)| {
                maybe_crtc.map(|crtc| (candidate.connector, crtc))
            })
            .collect()
    }
}

/// Deterministic augmenting-path (Kuhn) bipartite matcher allocating distinct physical CRTCs to
/// connected DRM connectors.
///
/// Guarantees:
/// 1. Every active `(connector, crtc)` pair in `existing` whose `connector` is still connected and
///    whose `crtc` remains eligible in `possible_crtcs` is preserved and locked first (preventing
///    flicker or unnecessary modesets on already-active displays during hotplug).
/// 2. Remaining unmatched connectors are matched in deterministic input order via Kuhn augmenting
///    paths over non-locked CRTCs so overlapping `possible_crtcs` masks (e.g. DisplayPort MST
///    docks) achieve maximum cardinality without disturbing active outputs.
/// 3. If more connectors are connected than physical CRTCs permit, overflow connectors are omitted
///    from the returned bindings so the caller can log CRTC starvation and register them disabled.
pub(super) fn allocate_connector_crtcs(
    connectors: &[ConnectorCrtcCandidate],
    existing: &[(connector::Handle, crtc::Handle)],
) -> Vec<(connector::Handle, crtc::Handle)> {
    let mut allocator = CrtcAllocator::new(connectors);
    allocator.lock_existing(existing);
    allocator.match_remaining();
    allocator.into_bindings()
}

pub(super) fn discover_primary_gpu(seat: &str) -> anyhow::Result<PathBuf> {
    if let Ok(Some(path)) = udev::primary_gpu(seat) {
        return Ok(path);
    }

    let mut cards: Vec<PathBuf> = std::fs::read_dir(Path::new("/dev/dri"))
        .context("failed to inspect /dev/dri for DRM cards")?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_dri_card_path(path))
        .collect();
    cards.sort();
    cards
        .into_iter()
        .next()
        .context("no DRM card found under /dev/dri")
}

fn is_dri_card_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with("card"))
}

/// Reads and decodes the `"EDID"` property blob on `connector`, returning `None` when the blob is
/// absent, empty, or fails EDID v1.3/v1.4 validation.
pub(super) fn read_connector_edid(
    drm: &impl ControlDevice,
    connector: connector::Handle,
) -> Option<ParsedEdid> {
    let blob_id = find_connector_blob_id(drm, connector, b"EDID")?;
    decode_connector_edid_blob(drm, connector, blob_id)
}

pub(super) fn read_connector_mst_path(
    drm: &impl ControlDevice,
    connector: connector::Handle,
) -> Option<String> {
    let blob_id = find_connector_blob_id(drm, connector, b"PATH")?;
    let bytes = drm.get_property_blob(blob_id).ok()?;
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
    let path = std::str::from_utf8(trimmed).ok()?.trim();
    (!path.is_empty()).then(|| path.to_owned())
}

fn find_connector_blob_id(
    drm: &impl ControlDevice,
    connector: connector::Handle,
    prop_name: &[u8],
) -> Option<u64> {
    let props = drm.get_properties(connector).ok()?;
    for (&prop_handle, &raw_value) in props.iter() {
        let Ok(info) = drm.get_property(prop_handle) else {
            continue;
        };
        if info.name().to_bytes() != prop_name {
            continue;
        }
        if !matches!(info.value_type(), property::ValueType::Blob) {
            continue;
        }
        return (raw_value != 0).then_some(raw_value);
    }
    None
}

fn decode_connector_edid_blob(
    drm: &impl ControlDevice,
    connector: connector::Handle,
    blob_id: u64,
) -> Option<ParsedEdid> {
    let bytes = match drm.get_property_blob(blob_id) {
        Ok(bytes) => bytes,
        Err(err) => {
            debug!(
                ?connector,
                blob = blob_id,
                error = %err,
                "failed to read DRM connector EDID property blob"
            );
            return None;
        }
    };
    match parse_edid(&bytes) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            debug!(
                ?connector,
                blob = blob_id,
                error = %err,
                "ignoring unparsable DRM connector EDID blob"
            );
            None
        }
    }
}

/// Collects every CRTC handle eligible to drive `conn` across its encoders, placing the currently
/// active encoder's CRTC first when present so initial allocation avoids unnecessary modesets.
pub(super) fn collect_connector_possible_crtcs(
    drm: &DrmDevice,
    resources: &ResourceHandles,
    conn: &connector::Info,
) -> Vec<crtc::Handle> {
    let mut crtcs = Vec::new();
    if let Some(active_crtc) = current_encoder_crtc(drm, conn) {
        crtcs.push(active_crtc);
    }
    append_encoder_possible_crtcs(drm, resources, conn, &mut crtcs);
    crtcs
}

fn current_encoder_crtc(drm: &DrmDevice, conn: &connector::Info) -> Option<crtc::Handle> {
    let enc_handle = conn.current_encoder()?;
    let enc = drm.get_encoder(enc_handle).ok()?;
    enc.crtc()
}

fn append_encoder_possible_crtcs(
    drm: &DrmDevice,
    resources: &ResourceHandles,
    conn: &connector::Info,
    crtcs: &mut Vec<crtc::Handle>,
) {
    for &enc_handle in conn.encoders() {
        let Ok(enc) = drm.get_encoder(enc_handle) else {
            continue;
        };
        for crtc_handle in resources.filter_crtcs(enc.possible_crtcs()) {
            if !crtcs.contains(&crtc_handle) {
                crtcs.push(crtc_handle);
            }
        }
    }
}

/// Returns `true` if a connector's `(property_name, raw_value)` pairs include the DRM
/// `"non-desktop"` property with a non-zero value (such as VR headsets intended for DRM leasing
/// rather than desktop compositing).
pub(super) fn is_non_desktop_connector_props<'a>(
    props: impl IntoIterator<Item = (&'a [u8], u64)>,
) -> bool {
    props
        .into_iter()
        .any(|(name, value)| name == b"non-desktop" && value != 0)
}

/// Probes `connector` for the DRM `"non-desktop"` property and returns `true` when its value is
/// non-zero (e.g. VR headsets that must not be configured as desktop monitors).
pub(super) fn connector_is_non_desktop(
    drm: &impl ControlDevice,
    connector: connector::Handle,
) -> bool {
    connector_has_matching_prop(drm, connector, |pair| is_non_desktop_connector_props(pair))
}

/// Returns `true` if a connector's `(property_name, raw_value)` pairs include the DRM
/// `"vrr_capable"` property with a non-zero value.
pub(super) fn is_vrr_capable_connector_props<'a>(
    props: impl IntoIterator<Item = (&'a [u8], u64)>,
) -> bool {
    props
        .into_iter()
        .any(|(name, value)| name == b"vrr_capable" && value != 0)
}

/// Probes `connector` for the read-only DRM `"vrr_capable"` property, returning `false` cleanly
/// when the driver or connector does not expose it.
pub(super) fn connector_is_vrr_capable(
    drm: &impl ControlDevice,
    connector: connector::Handle,
) -> bool {
    connector_has_matching_prop(drm, connector, |pair| is_vrr_capable_connector_props(pair))
}

fn connector_has_matching_prop<F>(
    drm: &impl ControlDevice,
    connector: connector::Handle,
    matcher: F,
) -> bool
where
    F: Fn([(&[u8], u64); 1]) -> bool,
{
    let Ok(props) = drm.get_properties(connector) else {
        return false;
    };
    props.iter().any(|(&prop_handle, &raw_value)| {
        drm.get_property(prop_handle)
            .is_ok_and(|info| matcher([(info.name().to_bytes(), raw_value)]))
    })
}

/// Probes `crtc` for a mutable `"VRR_ENABLED"` KMS property handle, returning `None` cleanly on
/// drivers or CRTCs that do not expose it.
pub(super) fn probe_crtc_vrr_enabled_prop(
    drm: &impl ControlDevice,
    crtc: crtc::Handle,
) -> Option<property::Handle> {
    let props = drm.get_properties(crtc).ok()?;
    for (&prop_handle, _) in props.iter() {
        let Ok(info) = drm.get_property(prop_handle) else {
            continue;
        };
        if info.name().to_bytes() == b"VRR_ENABLED" && info.mutable() {
            return Some(prop_handle);
        }
    }
    None
}

/// Discovers all currently connected desktop DRM connectors with at least one valid mode,
/// skipping `"non-desktop"` connectors (e.g. VR headsets), decoding EDID metadata, and
/// enumerating each connector's eligible CRTC handles.
pub(super) fn discover_connected_outputs(
    drm: &DrmDevice,
    probe: bool,
) -> anyhow::Result<Vec<DiscoveredConnector>> {
    let resources = drm
        .resource_handles()
        .context("failed to query DRM resource handles")?;

    let discovered = resources
        .connectors()
        .iter()
        .filter_map(|&conn_handle| probe_discovered_connector(drm, &resources, conn_handle, probe))
        .collect();

    Ok(discovered)
}

fn probe_discovered_connector(
    drm: &DrmDevice,
    resources: &ResourceHandles,
    conn_handle: connector::Handle,
    probe: bool,
) -> Option<DiscoveredConnector> {
    let conn = drm.get_connector(conn_handle, probe).ok()?;
    if conn.state() != connector::State::Connected || conn.modes().is_empty() {
        return None;
    }
    let name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());
    if connector_is_non_desktop(drm, conn_handle) {
        debug!(
            connector = ?conn_handle,
            name = %name,
            "skipping non-desktop DRM connector (e.g. VR headset)"
        );
        return None;
    }
    let preferred_mode = select_best_mode(conn.modes())?;
    let possible_crtcs = collect_connector_possible_crtcs(drm, resources, &conn);
    if possible_crtcs.is_empty() {
        warn!(
            connector = ?conn_handle,
            name = %name,
            "connected DRM connector reports zero eligible CRTCs; skipping"
        );
        return None;
    }

    let spec = DiscoveredConnectorSpec {
        name,
        preferred_mode,
        possible_crtcs,
    };
    Some(assemble_discovered_connector(drm, &conn, spec))
}

struct DiscoveredConnectorSpec {
    name: String,
    preferred_mode: Mode,
    possible_crtcs: Vec<crtc::Handle>,
}

fn assemble_discovered_connector(
    drm: &DrmDevice,
    conn: &connector::Info,
    spec: DiscoveredConnectorSpec,
) -> DiscoveredConnector {
    let conn_handle = conn.handle();
    let edid = read_connector_edid(drm, conn_handle);
    let mst_path = read_connector_mst_path(drm, conn_handle);
    let (physical_width_mm, physical_height_mm) =
        resolve_connector_physical_mm(conn, edid.as_ref());
    let edid_hdr_caps = edid
        .as_ref()
        .map(|parsed| parsed.hdr_caps.clone())
        .unwrap_or_default();
    let monitor_identity = build_monitor_identity(&spec.name, edid.as_ref(), mst_path);
    let (make, model, serial, description) = resolve_connector_edid_strings(edid, &spec.name);
    let vrr_capable = connector_is_vrr_capable(drm, conn_handle);

    DiscoveredConnector {
        connector: conn_handle,
        name: spec.name,
        available_modes: conn.modes().to_vec(),
        preferred_mode: spec.preferred_mode,
        possible_crtcs: spec.possible_crtcs,
        physical_width_mm,
        physical_height_mm,
        make,
        model,
        serial,
        description,
        vrr_capable,
        edid_hdr_caps,
        monitor_identity,
    }
}

fn build_monitor_identity(
    connector_name: &str,
    edid: Option<&ParsedEdid>,
    mst_path: Option<String>,
) -> kylver_tokens::MonitorIdentity {
    match edid {
        Some(parsed) => kylver_tokens::MonitorIdentity {
            pnp_id: parsed.make.clone(),
            product_code: parsed.product_code,
            serial: parsed.serial.clone(),
            manufacture_week: parsed.manufacture_week,
            manufacture_year: parsed.manufacture_year,
            edid_hash: parsed.edid_hash,
            mst_path,
            connector_name: connector_name.to_owned(),
            edid_valid: true,
        },
        None => kylver_tokens::MonitorIdentity {
            mst_path,
            connector_name: connector_name.to_owned(),
            ..kylver_tokens::MonitorIdentity::default()
        },
    }
}

fn resolve_connector_physical_mm(conn: &connector::Info, edid: Option<&ParsedEdid>) -> (u32, u32) {
    let conn_mm = conn.size().unwrap_or((0, 0));
    if conn_mm.0 > 0 && conn_mm.1 > 0 {
        return conn_mm;
    }
    edid.map_or((0, 0), |parsed| parsed.physical_mm)
}

fn resolve_connector_edid_strings(
    edid: Option<ParsedEdid>,
    connector_name: &str,
) -> (String, String, String, String) {
    match edid {
        Some(parsed) => {
            let description = parsed.description_with_connector(connector_name);
            (parsed.make, parsed.model, parsed.serial, description)
        }
        None => (
            String::new(),
            String::new(),
            String::new(),
            connector_name.to_owned(),
        ),
    }
}
