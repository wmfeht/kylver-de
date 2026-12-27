// SPDX-License-Identifier: MIT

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

pub(super) use super::gpu_discovery::choose_seat_drm_gpus;
use super::modes::{DrmModeCandidate, build_mode_summaries, select_best_mode};
use crate::edid::{EdidHdrCapabilities, ParsedEdid, parse_edid};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ConnectorCrtcCandidate {
    pub(super) connector: connector::Handle,
    pub(super) name: String,
    pub(super) possible_crtcs: Vec<crtc::Handle>,
}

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

pub(super) fn is_non_desktop_connector_props<'a>(
    props: impl IntoIterator<Item = (&'a [u8], u64)>,
) -> bool {
    props
        .into_iter()
        .any(|(name, value)| name == b"non-desktop" && value != 0)
}

pub(super) fn connector_is_non_desktop(
    drm: &impl ControlDevice,
    connector: connector::Handle,
) -> bool {
    connector_has_matching_prop(drm, connector, |pair| is_non_desktop_connector_props(pair))
}

pub(super) fn is_vrr_capable_connector_props<'a>(
    props: impl IntoIterator<Item = (&'a [u8], u64)>,
) -> bool {
    props
        .into_iter()
        .any(|(name, value)| name == b"vrr_capable" && value != 0)
}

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

pub(super) fn probe_desktop_connectors_summary(drm: &DrmDevice, probe: bool) -> (usize, bool) {
    let Ok(resources) = drm.resource_handles() else {
        return (0, false);
    };
    let mut connected_total = 0_usize;
    let mut desktop_count = 0_usize;
    for &conn_handle in resources.connectors() {
        let Ok(conn) = drm.get_connector(conn_handle, probe) else {
            continue;
        };
        if conn.state() != connector::State::Connected {
            continue;
        }
        connected_total += 1;
        if !connector_is_non_desktop(drm, conn_handle) {
            desktop_count += 1;
        }
    }
    let non_desktop_only = connected_total > 0 && desktop_count == 0;
    (desktop_count, non_desktop_only)
}

pub(super) fn discover_connected_outputs(
    drm: &DrmDevice,
    probe: bool,
    gpu_pci_slot: Option<&str>,
) -> anyhow::Result<Vec<DiscoveredConnector>> {
    let resources = drm
        .resource_handles()
        .context("failed to query DRM resource handles")?;
    let probe_ctx = ConnectorProbeContext {
        resources: &resources,
        probe,
        gpu_pci_slot,
    };

    let discovered = resources
        .connectors()
        .iter()
        .filter_map(|&conn_handle| probe_discovered_connector(drm, conn_handle, probe_ctx))
        .collect();

    Ok(discovered)
}

#[derive(Clone, Copy)]
struct ConnectorProbeContext<'a> {
    resources: &'a ResourceHandles,
    probe: bool,
    gpu_pci_slot: Option<&'a str>,
}

fn probe_discovered_connector(
    drm: &DrmDevice,
    conn_handle: connector::Handle,
    ctx: ConnectorProbeContext<'_>,
) -> Option<DiscoveredConnector> {
    let conn = drm.get_connector(conn_handle, ctx.probe).ok()?;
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
    let possible_crtcs = collect_connector_possible_crtcs(drm, ctx.resources, &conn);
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
        gpu_pci_slot: ctx.gpu_pci_slot,
    };
    Some(assemble_discovered_connector(drm, &conn, spec))
}

struct DiscoveredConnectorSpec<'a> {
    name: String,
    preferred_mode: Mode,
    possible_crtcs: Vec<crtc::Handle>,
    gpu_pci_slot: Option<&'a str>,
}

fn assemble_discovered_connector(
    drm: &DrmDevice,
    conn: &connector::Info,
    spec: DiscoveredConnectorSpec<'_>,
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
    let monitor_identity =
        build_monitor_identity(&spec.name, edid.as_ref(), mst_path, spec.gpu_pci_slot);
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
    gpu_pci_slot: Option<&str>,
) -> kylver_tokens::MonitorIdentity {
    let gpu_pci_slot = gpu_pci_slot.map(str::to_owned);
    match edid {
        Some(parsed) => kylver_tokens::MonitorIdentity {
            pnp_id: parsed.make.clone(),
            product_code: parsed.product_code,
            serial: parsed.serial.clone(),
            manufacture_week: parsed.manufacture_week,
            manufacture_year: parsed.manufacture_year,
            edid_hash: parsed.edid_hash,
            mst_path,
            gpu_pci_slot,
            connector_name: connector_name.to_owned(),
            edid_valid: true,
        },
        None => kylver_tokens::MonitorIdentity {
            mst_path,
            gpu_pci_slot,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_monitor_identity_stamps_gpu_pci_slot_with_and_without_edid() {
        let without_edid = build_monitor_identity("HDMI-A-1", None, None, Some("0000:01:00.0"));
        assert_eq!(without_edid.gpu_pci_slot.as_deref(), Some("0000:01:00.0"));
        assert_eq!(without_edid.connector_name, "HDMI-A-1");
        assert!(!without_edid.edid_valid);

        let parsed = ParsedEdid {
            make: "DEL".to_owned(),
            product_code: Some(0x1234),
            serial: "ABC".to_owned(),
            manufacture_week: Some(1),
            manufacture_year: Some(2024),
            edid_hash: Some(7),
            model: "U2723QE".to_owned(),
            description: "DEL U2723QE".to_owned(),
            physical_mm: (600, 340),
            hdr_caps: EdidHdrCapabilities::default(),
        };
        let with_edid = build_monitor_identity(
            "DP-1",
            Some(&parsed),
            Some("mst-1".to_owned()),
            Some("0000:00:02.0"),
        );
        assert_eq!(with_edid.gpu_pci_slot.as_deref(), Some("0000:00:02.0"));
        assert_eq!(with_edid.mst_path.as_deref(), Some("mst-1"));
        assert!(with_edid.edid_valid);
    }
}
