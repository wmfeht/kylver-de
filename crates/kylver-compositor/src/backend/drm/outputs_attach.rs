// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::OutputId;
use kylver_gpu::TearingPolicy;
use kylver_protocol::ipc::VrrMode;
use smithay::{
    backend::drm::DrmNode,
    reexports::drm::control::{Mode, connector, crtc},
};
use tracing::{info, warn};

use super::{
    connectors::DiscoveredConnector,
    gpu_state::DrmGpuSlot,
    hdr::validator::overflow_connector_is_hdr_capable,
    modes::{
        ModeMatchQuery, OutputSummarySpec, build_output_summary_for_connector,
        find_matching_drm_mode, non_empty_str, resolve_connector_mode_and_scale,
    },
    outputs_reconcile::{
        OutputSlotBuildSpec, OutputSlotDevices, create_drm_output_slot, reload_slot_calibration,
        slot_is_hdr_capable,
    },
    runtime::{DrmOutputSlot, DrmRuntime},
};

struct ResolvedConnectorDefaults {
    mode: Mode,
    scale_120: u32,
    transform: u8,
    x: i32,
    y: i32,
    mirror_name: Option<String>,
    tearing_policy: TearingPolicy,
    vrr_mode: VrrMode,
    hdr_enabled: bool,
    force_hdr_capable: bool,
    explicitly_disabled: bool,
    driver_async_capable: bool,
}

struct AttachConnectorTarget<'a> {
    gpu_node: DrmNode,
    disc: &'a DiscoveredConnector,
    crtc_handle: crtc::Handle,
    output_id: Option<OutputId>,
}

fn resolve_connector_defaults(
    rt: &DrmRuntime,
    gpu_node: DrmNode,
    disc: &DiscoveredConnector,
) -> ResolvedConnectorDefaults {
    let serial = non_empty_str(&disc.serial);
    let saved_cfg = rt
        .state
        .monitor_store
        .get_for_output(&disc.name, serial)
        .cloned();
    let force_hdr_capable = rt
        .state
        .hdr_store
        .output_config_for(&disc.name, serial)
        .is_some_and(|c| c.force_hdr_capable);
    let (mode, scale_120, transform) = resolve_connector_mode_and_scale(disc, saved_cfg.as_ref());
    let (x, y) = saved_cfg
        .as_ref()
        .and_then(|c| c.x.zip(c.y))
        .unwrap_or_else(|| rt.state.outputs.auto_place_origin());
    let driver_async_capable = rt.gpu_active(gpu_node).is_some_and(|gpu| {
        gpu.async_flip_caps
            .supports_for_surface(!gpu.drm.is_atomic())
    });
    ResolvedConnectorDefaults {
        mode,
        scale_120,
        transform,
        x,
        y,
        mirror_name: saved_cfg.as_ref().and_then(|c| c.mirror_of.clone()),
        tearing_policy: saved_cfg.as_ref().map_or(TearingPolicy::Off, |c| c.tearing),
        vrr_mode: saved_cfg.as_ref().map_or(VrrMode::Off, |c| c.vrr),
        hdr_enabled: saved_cfg.as_ref().is_some_and(|c| c.hdr),
        force_hdr_capable,
        explicitly_disabled: saved_cfg.as_ref().and_then(|c| c.enabled) == Some(false),
        driver_async_capable,
    }
}

fn summary_spec_from_defaults(
    defs: &ResolvedConnectorDefaults,
    enabled: bool,
    focused: bool,
) -> OutputSummarySpec {
    OutputSummarySpec {
        mode: defs.mode,
        scale_120: defs.scale_120,
        transform: defs.transform,
        x: defs.x,
        y: defs.y,
        enabled,
        focused,
        mirror_of: defs.mirror_name.clone(),
        vrr: defs.vrr_mode,
        tearing: defs.tearing_policy,
        async_flip_capable: defs.driver_async_capable,
    }
}

fn apply_live_registry_defaults(
    rt: &DrmRuntime,
    output_id: OutputId,
    disc: &DiscoveredConnector,
    defs: &mut ResolvedConnectorDefaults,
) {
    let Some(live) = rt.state.outputs.get(output_id).map(|m| &m.info) else {
        return;
    };
    if let Some(mode) = find_matching_drm_mode(
        &disc.available_modes,
        ModeMatchQuery {
            width: live.width,
            height: live.height,
            refresh_mhz: Some(live.refresh_mhz),
        },
    ) {
        defs.mode = mode;
    }
    defs.scale_120 = live.scale_120;
    defs.transform = live.transform;
    defs.x = live.x;
    defs.y = live.y;
    defs.mirror_name = live.mirror_of.clone();
    defs.tearing_policy = live.tearing;
    defs.vrr_mode = live.vrr;
    defs.hdr_enabled = live.hdr_enabled;
}

fn create_slot_on_gpu(
    rt: &mut DrmRuntime,
    target: &AttachConnectorTarget<'_>,
    defs: &ResolvedConnectorDefaults,
    id_and_mirror: (OutputId, Option<OutputId>),
) -> Option<anyhow::Result<DrmOutputSlot>> {
    let (output_id, mirror_of) = id_and_mirror;
    let is_primary_gpu = target.gpu_node == rt.primary_node;
    let gpu = rt
        .gpus
        .get_mut(&target.gpu_node)
        .and_then(DrmGpuSlot::active_mut)?;
    Some(create_drm_output_slot(
        OutputSlotDevices {
            drm: &mut gpu.drm,
            drm_fd: &gpu.drm_fd,
            gbm: gpu.gbm.as_ref(),
            vulkan_ctx: rt.panel_host.context(),
        },
        OutputSlotBuildSpec {
            gpu_node: target.gpu_node,
            is_primary_gpu,
            output_id,
            disc: target.disc,
            crtc_handle: target.crtc_handle,
            mode: defs.mode,
            scale_120: defs.scale_120,
            transform: defs.transform,
            mirror_of,
            tearing_policy: defs.tearing_policy,
            vrr_mode: defs.vrr_mode,
            hdr_enabled: defs.hdr_enabled,
            force_hdr_capable: defs.force_hdr_capable,
        },
        false,
    ))
}

fn gpu_slot_hdr_and_async_caps(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    force_hdr_capable: bool,
) -> (bool, bool) {
    let (is_atomic, has_gbm, async_flip_caps) = rt
        .gpu_active(slot.gpu_node)
        .map(|g| (g.drm.is_atomic(), g.gbm.is_some(), g.async_flip_caps))
        .unwrap_or_default();
    let async_capable = slot.async_flip_capable(async_flip_caps);
    let can_hdr = slot.gpu_node == rt.primary_node
        && has_gbm
        && slot_is_hdr_capable(
            slot,
            is_atomic,
            rt.panel_host.context().supports_dmabuf_export(),
            rt.panel_host.context().drm_format_modifiers(),
            force_hdr_capable,
        );
    (async_capable, can_hdr)
}

pub(super) fn promote_overflow_connectors(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> Vec<OutputId> {
    let promotable: Vec<(OutputId, crtc::Handle, DiscoveredConnector)> = rt
        .overflow_connectors
        .iter()
        .filter_map(|(&output_id, (owner, old_disc))| {
            if *owner != gpu_node {
                return None;
            }
            let disc = connected_by_handle.get(&old_disc.connector).copied()?;
            let crtc_handle = allocated_map.get(&disc.connector).copied()?;
            Some((output_id, crtc_handle, disc.clone()))
        })
        .collect();
    let mut promoted_ids = Vec::new();
    for (output_id, crtc_handle, disc) in promotable {
        let target = AttachConnectorTarget {
            gpu_node,
            disc: &disc,
            crtc_handle,
            output_id: Some(output_id),
        };
        if promote_single_overflow_connector(rt, &target) {
            promoted_ids.push(output_id);
        }
    }
    promoted_ids
}

fn promote_single_overflow_connector(
    rt: &mut DrmRuntime,
    target: &AttachConnectorTarget<'_>,
) -> bool {
    let Some(output_id) = target.output_id else {
        return false;
    };
    let mut defs = resolve_connector_defaults(rt, target.gpu_node, target.disc);
    apply_live_registry_defaults(rt, output_id, target.disc, &mut defs);
    let mut summary = build_output_summary_for_connector(
        target.disc,
        summary_spec_from_defaults(&defs, true, false),
    );
    let Some(slot_res) = create_slot_on_gpu(rt, target, &defs, (output_id, None)) else {
        return false;
    };
    let mut slot = match slot_res {
        Ok(slot) => slot,
        Err(err) => {
            warn!(
                ?output_id,
                gpu_node = ?target.gpu_node,
                connector = %target.disc.name,
                crtc_handle = ?target.crtc_handle,
                error = %err,
                "failed to promote overflow DRM connector onto free CRTC"
            );
            return false;
        }
    };
    rt.overflow_connectors.remove(&output_id);
    let (async_capable, can_hdr) = gpu_slot_hdr_and_async_caps(rt, &slot, defs.force_hdr_capable);
    summary.async_flip_capable = async_capable;
    summary.hdr_capable = can_hdr;
    summary.hdr_enabled = slot.hdr_enabled;
    if rt.state.display_transaction().is_awaiting(output_id) && !summary.hdr_enabled {
        let _ = rt
            .state
            .report_display_apply_failure(output_id, "HDR failed to initialize; reverted to SDR");
    } else if let Err(err) = rt.state.normalize_display_mode(output_id, summary) {
        warn!(
            ?output_id,
            connector = %target.disc.name,
            error = %err,
            "failed to enable promoted DRM output in OutputRegistry"
        );
    }
    slot.mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
    rt.state
        .set_output_gamma_size(output_id, slot.gamma.gamma_size());
    rt.state.set_output_hdr_active(output_id, slot.hdr_enabled);
    let _ = rt
        .state
        .set_output_vrr_state(output_id, slot.vrr.is_capable(), slot.vrr.is_active());
    rt.crtc_to_output
        .insert((target.gpu_node, target.crtc_handle), output_id);
    rt.outputs.insert(output_id, slot);
    reload_slot_calibration(rt, output_id);
    info!(
        ?output_id,
        gpu_node = ?target.gpu_node,
        connector = %target.disc.name,
        crtc_handle = ?target.crtc_handle,
        "promoted previously CRTC-starved DRM display onto newly available CRTC"
    );
    true
}

pub(super) fn initialize_new_connectors(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    discovered: &[DiscoveredConnector],
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> Vec<OutputId> {
    let known_connectors: HashSet<connector::Handle> = rt
        .outputs
        .values()
        .filter(|s| s.gpu_node == gpu_node)
        .map(|s| s.connector)
        .chain(
            rt.overflow_connectors
                .values()
                .filter(|(owner, _)| *owner == gpu_node)
                .map(|(_, d)| d.connector),
        )
        .collect();

    let mut attached_ids = Vec::new();
    for disc in discovered {
        if known_connectors.contains(&disc.connector) {
            continue;
        }
        let defs = resolve_connector_defaults(rt, gpu_node, disc);
        if let Some(&crtc_handle) = allocated_map.get(&disc.connector) {
            let target = AttachConnectorTarget {
                gpu_node,
                disc,
                crtc_handle,
                output_id: None,
            };
            if let Some(output_id) = attach_new_active_connector(rt, &target, &defs) {
                attached_ids.push(output_id);
            }
        } else {
            register_new_overflow_connector(
                rt,
                (gpu_node, disc),
                &defs,
                (discovered.len(), allocated_map.len()),
            );
        }
    }
    attached_ids
}

fn attach_new_active_connector(
    rt: &mut DrmRuntime,
    target: &AttachConnectorTarget<'_>,
    defs: &ResolvedConnectorDefaults,
) -> Option<OutputId> {
    let summary = build_output_summary_for_connector(
        target.disc,
        summary_spec_from_defaults(defs, true, rt.outputs.is_empty()),
    );
    let output_id = rt
        .state
        .add_output_with_identity(summary, target.disc.monitor_identity.clone());
    rt.state
        .color_management
        .set_output_edid_primaries(output_id, target.disc.edid_hdr_caps.chromaticity);
    rt.state.reload_workspace_layouts();
    let mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
    let slot_res = create_slot_on_gpu(rt, target, defs, (output_id, mirror_of))?;
    match slot_res {
        Ok(slot) => {
            finish_hotplugged_slot(rt, (defs.x, defs.y), defs.force_hdr_capable, slot);
            Some(output_id)
        }
        Err(err) => {
            warn!(
                ?output_id,
                gpu_node = ?target.gpu_node,
                connector = %target.disc.name,
                crtc_handle = ?target.crtc_handle,
                error = %err,
                "failed to initialize hotplugged DRM output; leaving disabled"
            );
            disable_failed_hotplug_output(rt, target.gpu_node, output_id, target.disc);
            None
        }
    }
}

fn finish_hotplugged_slot(
    rt: &mut DrmRuntime,
    pos: (i32, i32),
    force_hdr_capable: bool,
    slot: DrmOutputSlot,
) {
    let gpu_node = slot.gpu_node;
    let output_id = slot.output_id;
    let crtc_handle = slot.crtc;
    let (slot_async_capable, can_hdr) = gpu_slot_hdr_and_async_caps(rt, &slot, force_hdr_capable);
    if let Some(managed) = rt.state.outputs.get_mut(output_id) {
        managed.info.async_flip_capable = slot_async_capable;
        managed.info.hdr_capable = can_hdr;
        managed.info.hdr_enabled = slot.hdr_enabled;
    }
    rt.state
        .set_output_gamma_size(output_id, slot.gamma.gamma_size());
    rt.state.set_output_hdr_active(output_id, slot.hdr_enabled);
    let _ = rt
        .state
        .set_output_vrr_state(output_id, slot.vrr.is_capable(), slot.vrr.is_active());
    info!(
        ?output_id,
        ?gpu_node,
        connector = %slot.name,
        ?crtc_handle,
        width = slot.physical_size.width,
        height = slot.physical_size.height,
        x = pos.0,
        y = pos.1,
        scale = f64::from(slot.scale_120) / 120.0,
        vrr_mode = ?slot.vrr.mode(),
        vrr_capable = slot.vrr.is_capable(),
        hdr_capable = can_hdr,
        hdr_enabled = slot.hdr_enabled,
        async_flip_capable = slot_async_capable,
        tearing = ?slot.tearing_policy,
        gamma_size = slot.gamma.gamma_size(),
        "hotplugged new DRM output slot"
    );
    rt.crtc_to_output.insert((gpu_node, crtc_handle), output_id);
    rt.outputs.insert(output_id, slot);
    reload_slot_calibration(rt, output_id);
}

fn disable_failed_hotplug_output(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    output_id: OutputId,
    disc: &DiscoveredConnector,
) {
    if let Some(mut info) = rt.state.outputs.get(output_id).map(|m| m.info.clone()) {
        info.enabled = false;
        info.vrr_active = false;
        info.hdr_enabled = false;
        info.hdr_active = false;
        let _ = rt.state.reconfigure_output(output_id, info);
    }
    rt.state.set_output_gamma_size(output_id, 0);
    rt.state.set_output_hdr_active(output_id, false);
    rt.overflow_connectors
        .insert(output_id, (gpu_node, disc.clone()));
}

fn register_new_overflow_connector(
    rt: &mut DrmRuntime,
    gpu_disc: (DrmNode, &DiscoveredConnector),
    defs: &ResolvedConnectorDefaults,
    counts: (usize, usize),
) {
    let (gpu_node, disc) = gpu_disc;
    if !defs.explicitly_disabled {
        warn!(
            ?gpu_node,
            connector = %disc.name,
            connected_outputs = counts.0,
            allocated_crtcs = counts.1,
            "DRM CRTC starvation on hotplug: leaving overflow display disabled in OutputRegistry"
        );
    }
    let mut summary =
        build_output_summary_for_connector(disc, summary_spec_from_defaults(defs, false, false));
    summary.hdr_capable =
        overflow_connector_is_hdr_capable(rt, gpu_node, disc, defs.force_hdr_capable);
    let output_id = rt
        .state
        .add_output_with_identity(summary, disc.monitor_identity.clone());
    rt.state
        .color_management
        .set_output_edid_primaries(output_id, disc.edid_hdr_caps.chromaticity);
    rt.state.set_output_gamma_size(output_id, 0);
    rt.state.set_output_hdr_active(output_id, false);
    rt.overflow_connectors
        .insert(output_id, (gpu_node, disc.clone()));
}
