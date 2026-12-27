// SPDX-License-Identifier: MIT

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use kylver_core::OutputId;
use kylver_gpu::DrmFormatModifier;
use kylver_tokens::hdr::OutputBpc;
use smithay::backend::{
    allocator::gbm::GbmDevice,
    drm::{DrmDeviceFd, DrmNode},
};

use super::validator::{
    CrtcFreeHdrProbe, ValidatorActiveSlot, ValidatorOverflowConnector,
    connector_is_hdr_capable_crtc_free,
};
use crate::{
    backend::drm::{
        formats::negotiate_scanout_format_for_hdr,
        gpu_state::ActiveDrmGpu,
        hdr::{
            DrmHdrController, HDR_OUTPUT_METADATA_LEN, HdrCapabilityInputs, HdrOutputMetadataInput,
            pack_hdr_output_metadata,
        },
        runtime::DrmRuntime,
    },
    color_management::edid_calibration_from_summary,
    edid::EdidHdrCapabilities,
    state::HdrCapabilityResolver,
};

#[derive(Debug, Clone)]
pub(in crate::backend::drm) struct DrmGpuValidatorEntry {
    pub(in crate::backend::drm) is_atomic: bool,
    pub(in crate::backend::drm) drm_fd: DrmDeviceFd,
    pub(in crate::backend::drm) gbm: Option<GbmDevice<DrmDeviceFd>>,
    pub(in crate::backend::drm) active_slots: Vec<ValidatorActiveSlot>,
    pub(in crate::backend::drm) overflow_connectors: Vec<ValidatorOverflowConnector>,
}

#[derive(Debug, Clone, Default)]
pub(in crate::backend::drm) struct DrmValidatorSnapshot {
    pub(in crate::backend::drm) supports_dmabuf_export: bool,
    pub(in crate::backend::drm) session_active: bool,
    pub(in crate::backend::drm) vulkan_modifiers: Vec<DrmFormatModifier>,
    pub(in crate::backend::drm) primary_node: Option<DrmNode>,
    pub(in crate::backend::drm) gpus: HashMap<DrmNode, DrmGpuValidatorEntry>,
}

impl DrmValidatorSnapshot {
    pub(in crate::backend::drm) fn evict_gpu(&mut self, node: DrmNode) -> bool {
        self.gpus.remove(&node).is_some()
    }

    pub(in crate::backend::drm) fn find_gpu_for_output(&self, name: &str) -> Option<DrmNode> {
        self.gpus.iter().find_map(|(&node, entry)| {
            let matches_active = entry.active_slots.iter().any(|s| s.name == name);
            let matches_overflow = entry.overflow_connectors.iter().any(|o| o.name == name);
            (matches_active || matches_overflow).then_some(node)
        })
    }

    pub(in crate::backend::drm) fn is_primary_gpu(&self, node: DrmNode) -> bool {
        self.primary_node == Some(node)
    }
}

pub(in crate::backend::drm) type SharedDrmValidatorSnapshot = Rc<RefCell<DrmValidatorSnapshot>>;

pub(in crate::backend::drm) fn evict_gpu_from_validator_snapshot(
    shared: &SharedDrmValidatorSnapshot,
    node: DrmNode,
) -> bool {
    shared.borrow_mut().evict_gpu(node)
}

fn resolve_entry_output_hdr(
    snap: &DrmValidatorSnapshot,
    entry: &DrmGpuValidatorEntry,
    output_id: OutputId,
    force_hdr_capable: bool,
) -> Option<bool> {
    if let Some(active) = entry.active_slots.iter().find(|s| s.output_id == output_id) {
        let has_10bit = negotiate_scanout_format_for_hdr(
            &active.primary_plane_formats,
            &snap.vulkan_modifiers,
            snap.supports_dmabuf_export,
            true,
        )
        .is_some();
        return Some(
            HdrCapabilityInputs {
                is_atomic: entry.is_atomic,
                supports_dmabuf_export: snap.supports_dmabuf_export,
                hdr_props_supported: active.hdr_props.is_supported(),
                has_shared_10bit_pq_format: has_10bit,
                edid_is_hdr_capable: active.edid_is_hdr_capable,
                force_hdr_capable,
            }
            .is_hdr_capable(),
        );
    }
    let overflow = entry
        .overflow_connectors
        .iter()
        .find(|o| o.output_id == output_id)?;
    Some(connector_is_hdr_capable_crtc_free(
        &entry.drm_fd,
        CrtcFreeHdrProbe {
            is_atomic: entry.is_atomic,
            supports_dmabuf_export: snap.supports_dmabuf_export,
            hdr_props_supported: overflow.hdr_props.is_supported(),
            edid_is_hdr_capable: overflow.edid_is_hdr_capable,
            force_hdr_capable,
            possible_crtcs: &overflow.possible_crtcs,
            vulkan_modifiers: &snap.vulkan_modifiers,
        },
    ))
}

pub(in crate::backend::drm) fn build_drm_hdr_capability_resolver(
    snapshot: SharedDrmValidatorSnapshot,
) -> HdrCapabilityResolver {
    Box::new(move |output_id, _summary, force_hdr_capable| {
        let snap = snapshot.borrow();
        snap.gpus
            .iter()
            .find_map(|(&node, entry)| {
                // Secondary and dumb-only GPUs run SDR CPU fallback in this runtime.
                if !snap.is_primary_gpu(node) || entry.gbm.is_none() {
                    return None;
                }
                resolve_entry_output_hdr(&snap, entry, output_id, force_hdr_capable)
            })
            .unwrap_or(false)
    })
}

fn build_active_validator_slots(rt: &DrmRuntime, node: DrmNode) -> Vec<ValidatorActiveSlot> {
    rt.outputs
        .iter()
        .filter(|(_, slot)| slot.gpu_node == node)
        .filter_map(|(&output_id, slot)| {
            let surface = slot.drm_surface.as_ref()?;
            let (output_bpc, hdr_metadata_bytes) =
                compute_slot_hdr_metadata_config(rt, output_id, &slot.name, &slot.edid_hdr_caps);
            Some(ValidatorActiveSlot {
                output_id,
                name: slot.name.clone(),
                connector: slot.connector,
                crtc: slot.crtc,
                primary_plane: surface.plane(),
                cursor_plane: slot.hw_cursor.cursor_plane(),
                overlay_planes: slot.overlay_plane_handles.clone(),
                primary_plane_formats: slot.primary_plane_formats.clone(),
                available_modes: slot.available_modes.clone(),
                current_mode: slot.current_mode,
                hdr_props: slot.hdr.props().clone(),
                edid_is_hdr_capable: slot.edid_hdr_caps.is_hdr_capable(),
                output_bpc,
                hdr_metadata_bytes,
                enabled: slot.enabled,
            })
        })
        .collect()
}

fn build_overflow_validator_connectors(
    rt: &DrmRuntime,
    node: DrmNode,
    active: &ActiveDrmGpu,
) -> Vec<ValidatorOverflowConnector> {
    rt.overflow_connectors
        .iter()
        .filter(|(_, (owner, _))| *owner == node)
        .map(|(&output_id, (_, disc))| {
            let resolved_name = rt
                .state
                .outputs
                .get(output_id)
                .map_or(disc.name.as_str(), |m| m.info.name.as_str());
            let hdr_ctrl = DrmHdrController::probe(&active.drm, disc.connector);
            let (output_bpc, hdr_metadata_bytes) =
                compute_slot_hdr_metadata_config(rt, output_id, resolved_name, &disc.edid_hdr_caps);
            ValidatorOverflowConnector {
                output_id,
                name: resolved_name.to_owned(),
                connector: disc.connector,
                possible_crtcs: disc.possible_crtcs.clone(),
                available_modes: disc.available_modes.clone(),
                preferred_mode: Some(disc.preferred_mode),
                hdr_props: hdr_ctrl.props().clone(),
                edid_is_hdr_capable: disc.edid_hdr_caps.is_hdr_capable(),
                output_bpc,
                hdr_metadata_bytes,
            }
        })
        .collect()
}

pub(in crate::backend::drm) fn refresh_drm_validator_snapshot(rt: &DrmRuntime) {
    let Some(ref shared) = rt.validator_snapshot else {
        return;
    };
    let mut snap = shared.borrow_mut();
    snap.supports_dmabuf_export = rt.panel_host.context().supports_dmabuf_export();
    snap.session_active = rt.session_active;
    snap.vulkan_modifiers = rt.panel_host.context().drm_format_modifiers().to_vec();
    snap.primary_node = Some(rt.primary_node);
    // Rebuild solely from Active GPUs so Dormant/removed GPUs never retain cloned handles.
    snap.gpus = rt
        .gpus
        .iter()
        .filter_map(|(&node, gpu_slot)| {
            let active = gpu_slot.active()?;
            let entry = DrmGpuValidatorEntry {
                is_atomic: active.drm.is_atomic(),
                drm_fd: active.drm_fd.clone(),
                gbm: active.gbm.clone(),
                active_slots: build_active_validator_slots(rt, node),
                overflow_connectors: build_overflow_validator_connectors(rt, node, active),
            };
            Some((node, entry))
        })
        .collect();
}

pub(in crate::backend::drm) fn compute_slot_hdr_metadata_config(
    rt: &DrmRuntime,
    output_id: OutputId,
    name: &str,
    edid_hdr_caps: &EdidHdrCapabilities,
) -> (OutputBpc, [u8; HDR_OUTPUT_METADATA_LEN]) {
    let (serial, edid_cal) = rt
        .state
        .outputs
        .get(output_id)
        .map(|m| {
            let s = (!m.info.serial.trim().is_empty()).then(|| m.info.serial.clone());
            (s, edid_calibration_from_summary(&m.info))
        })
        .unwrap_or_default();
    let cal = rt
        .state
        .hdr_store
        .effective_calibration(name, serial.as_deref(), edid_cal);
    let bytes =
        pack_hdr_output_metadata(HdrOutputMetadataInput::from_calibration(cal, edid_hdr_caps));
    (cal.output_bpc, bytes)
}
