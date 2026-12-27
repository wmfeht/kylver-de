// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};

use anyhow::bail;
use kylver_core::{OutputId, Rect, Size};
use kylver_gpu::TearingPolicy;
use kylver_protocol::ipc::VrrMode;
use smithay::{backend::drm::DrmNode, reexports::drm::control::crtc};
use tracing::{info, warn};

use super::{
    connectors::DiscoveredConnector,
    gpu_state::DrmGpuSlot,
    hdr::{
        DrmHdrController,
        validator::{CrtcFreeHdrProbe, connector_is_hdr_capable_crtc_free},
    },
    modes::{
        OutputSummarySpec, build_output_summary_for_connector, mode_refresh_mhz, non_empty_str,
        resolve_connector_mode_and_scale,
    },
    outputs_reconcile::{
        OutputSlotBuildSpec, OutputSlotDevices, create_drm_output_slot, slot_is_hdr_capable,
    },
    runtime::DrmOutputSlot,
    startup::DrmHardwareSetup,
};
use crate::state::KylverState;

pub(super) struct InitialOutputsState {
    pub(super) outputs: BTreeMap<OutputId, DrmOutputSlot>,
    pub(super) crtc_to_output: HashMap<(DrmNode, crtc::Handle), OutputId>,
    pub(super) overflow_connectors: BTreeMap<OutputId, (DrmNode, DiscoveredConnector)>,
}

struct StartupConnectorPlan<'a> {
    gpu_node: DrmNode,
    disc: &'a DiscoveredConnector,
    summary_spec: OutputSummarySpec,
    hdr_enabled: bool,
    force_hdr_capable: bool,
    explicitly_disabled: bool,
}

struct StartupOutputInitCtx<'a> {
    hw: &'a mut DrmHardwareSetup,
    state: &'a mut KylverState,
    first_configured: bool,
    out: InitialOutputsState,
}

fn log_initialized_slot(disc: &DiscoveredConnector, slot: &DrmOutputSlot, async_capable: bool) {
    info!(
        output_id = ?slot.output_id,
        connector = %slot.name,
        crtc_handle = ?slot.crtc,
        width = slot.physical_size.width,
        height = slot.physical_size.height,
        refresh_hz = f64::from(mode_refresh_mhz(&slot.current_mode)) / 1000.0,
        scale = f64::from(slot.scale_120) / 120.0,
        transform = slot.transform,
        in_fence_fd = slot.supports_in_fence,
        primary_plane_formats = slot.primary_plane_formats.len(),
        overlay_planes = slot.overlay_plane_caps.len(),
        hw_cursor = slot.hw_cursor.is_available(),
        hw_ctm = slot.ctm.supported(),
        hw_content_type = slot.content_type.supported(),
        async_flip_capable = async_capable,
        tearing = ?slot.tearing_policy,
        vrr_mode = ?slot.vrr.mode(),
        vrr_capable = slot.vrr.is_capable(),
        gamma_size = slot.gamma.gamma_size(),
        edid_make = %disc.make,
        edid_model = %disc.model,
        "initialized DRM output slot"
    );
}

fn build_startup_connector_plan<'a>(
    ctx: &StartupOutputInitCtx<'_>,
    gpu_node: DrmNode,
    disc: &'a DiscoveredConnector,
) -> StartupConnectorPlan<'a> {
    let serial = non_empty_str(&disc.serial);
    let saved_cfg = ctx
        .hw
        .saved_monitors
        .get_for_output(&disc.name, serial)
        .cloned();
    let force_hdr_capable = ctx
        .state
        .hdr_store
        .output_config_for(&disc.name, serial)
        .is_some_and(|c| c.force_hdr_capable);
    let (mode, scale_120, transform) = resolve_connector_mode_and_scale(disc, saved_cfg.as_ref());
    let (x, y) = match saved_cfg.as_ref().and_then(|c| c.x.zip(c.y)) {
        Some(pos) => pos,
        None if !ctx.first_configured => (0, 0),
        None => ctx.state.outputs.auto_place_origin(),
    };
    let driver_async_capable = ctx
        .hw
        .dev
        .gpus
        .get(&gpu_node)
        .and_then(DrmGpuSlot::active)
        .is_some_and(|gpu| {
            gpu.async_flip_caps
                .supports_for_surface(!gpu.drm.is_atomic())
        });
    StartupConnectorPlan {
        gpu_node,
        disc,
        summary_spec: OutputSummarySpec {
            mode,
            scale_120,
            transform,
            x,
            y,
            enabled: true,
            focused: !ctx.first_configured,
            mirror_of: saved_cfg.as_ref().and_then(|c| c.mirror_of.clone()),
            vrr: saved_cfg.as_ref().map_or(VrrMode::Off, |c| c.vrr),
            tearing: saved_cfg.as_ref().map_or(TearingPolicy::Off, |c| c.tearing),
            async_flip_capable: driver_async_capable,
        },
        hdr_enabled: saved_cfg.as_ref().is_some_and(|c| c.hdr),
        force_hdr_capable,
        explicitly_disabled: saved_cfg.as_ref().and_then(|c| c.enabled) == Some(false),
    }
}

fn register_startup_output_id(
    ctx: &mut StartupOutputInitCtx<'_>,
    plan: &StartupConnectorPlan<'_>,
    summary: kylver_protocol::ipc::OutputSummary,
) -> OutputId {
    let id = if !ctx.first_configured {
        ctx.state.configure_primary_output(summary);
        ctx.first_configured = true;
        let id = ctx
            .state
            .primary_output()
            .map_or(OutputId::DEFAULT, |primary| primary.id);
        ctx.state
            .dispatch(kylver_core::Action::SetOutputMonitorIdentity {
                output: id,
                identity: Box::new(plan.disc.monitor_identity.clone()),
            });
        id
    } else {
        ctx.state
            .add_output_with_identity(summary, plan.disc.monitor_identity.clone())
    };
    ctx.state
        .color_management
        .set_output_edid_primaries(id, plan.disc.edid_hdr_caps.chromaticity);
    id
}

fn disable_failed_startup_slot(
    ctx: &mut StartupOutputInitCtx<'_>,
    target: (DrmNode, OutputId, crtc::Handle),
    disc: &DiscoveredConnector,
    err: &anyhow::Error,
) {
    let (gpu_node, output_id, crtc_handle) = target;
    warn!(
        ?output_id,
        ?gpu_node,
        connector = %disc.name,
        ?crtc_handle,
        error = %err,
        "failed to initialize DRM output slot; leaving disabled"
    );
    if let Some(mut info) = ctx.state.outputs.get(output_id).map(|m| m.info.clone()) {
        info.enabled = false;
        info.vrr_active = false;
        let _ = ctx.state.reconfigure_output(output_id, info);
    }
    ctx.state.set_output_gamma_size(output_id, 0);
    ctx.out
        .overflow_connectors
        .insert(output_id, (gpu_node, disc.clone()));
}

fn init_allocated_startup_output(
    ctx: &mut StartupOutputInitCtx<'_>,
    plan: StartupConnectorPlan<'_>,
    crtc_handle: crtc::Handle,
) {
    let gpu_node = plan.gpu_node;
    let is_primary_gpu = gpu_node == ctx.hw.dev.primary_node;
    let build_force_hdr = plan.force_hdr_capable;
    let summary = build_output_summary_for_connector(plan.disc, plan.summary_spec.clone());
    let output_id = register_startup_output_id(ctx, &plan, summary);
    let build_spec = OutputSlotBuildSpec {
        gpu_node,
        is_primary_gpu,
        output_id,
        disc: plan.disc,
        crtc_handle,
        mode: plan.summary_spec.mode,
        scale_120: plan.summary_spec.scale_120,
        transform: plan.summary_spec.transform,
        mirror_of: ctx.state.outputs.get(output_id).and_then(|m| m.mirror_of),
        tearing_policy: plan.summary_spec.tearing,
        vrr_mode: plan.summary_spec.vrr,
        hdr_enabled: plan.hdr_enabled,
        force_hdr_capable: build_force_hdr,
    };
    let slot_res = {
        let Some(gpu) = ctx
            .hw
            .dev
            .gpus
            .get_mut(&gpu_node)
            .and_then(DrmGpuSlot::active_mut)
        else {
            return;
        };
        create_drm_output_slot(
            OutputSlotDevices {
                drm: &mut gpu.drm,
                drm_fd: &gpu.drm_fd,
                gbm: gpu.gbm.as_ref(),
                vulkan_ctx: ctx.hw.panel_host.context(),
            },
            build_spec,
            true,
        )
    };
    match slot_res {
        Ok(slot) => {
            finalize_startup_slot_state(ctx, output_id, &slot, (plan.disc, build_force_hdr));
            ctx.out
                .crtc_to_output
                .insert((gpu_node, crtc_handle), output_id);
            ctx.out.outputs.insert(output_id, slot);
        }
        Err(err) => {
            disable_failed_startup_slot(ctx, (gpu_node, output_id, crtc_handle), plan.disc, &err);
        }
    }
}

fn finalize_startup_slot_state(
    ctx: &mut StartupOutputInitCtx<'_>,
    output_id: OutputId,
    slot: &DrmOutputSlot,
    disc_and_force: (&DiscoveredConnector, bool),
) {
    let (disc, build_force_hdr) = disc_and_force;
    let (is_atomic, has_gbm, async_flip_caps) = ctx
        .hw
        .dev
        .gpus
        .get(&slot.gpu_node)
        .and_then(DrmGpuSlot::active)
        .map(|g| (g.drm.is_atomic(), g.gbm.is_some(), g.async_flip_caps))
        .unwrap_or_default();
    let slot_async_capable = slot.async_flip_capable(async_flip_caps);
    let can_hdr = slot.gpu_node == ctx.hw.dev.primary_node
        && has_gbm
        && slot_is_hdr_capable(
            slot,
            is_atomic,
            ctx.hw.panel_host.context().supports_dmabuf_export(),
            ctx.hw.panel_host.context().drm_format_modifiers(),
            build_force_hdr,
        );
    if let Some(managed) = ctx.state.outputs.get_mut(output_id) {
        managed.info.async_flip_capable = slot_async_capable;
        managed.info.hdr_capable = can_hdr;
        managed.info.hdr_enabled = slot.hdr_enabled;
    }
    ctx.state
        .set_output_gamma_size(output_id, slot.gamma.gamma_size());
    ctx.state.set_output_hdr_active(output_id, slot.hdr_enabled);
    if let Some(info) = ctx.state.outputs.get(output_id).map(|m| m.info.clone()) {
        let _ = ctx
            .state
            .reload_output_calibration_with_primaries(output_id, &info);
    }
    let _ = ctx
        .state
        .set_output_vrr_state(output_id, slot.vrr.is_capable(), slot.vrr.is_active());
    log_initialized_slot(disc, slot, slot_async_capable);
}

fn overflow_startup_hdr_capable(hw: &DrmHardwareSetup, plan: &StartupConnectorPlan<'_>) -> bool {
    if plan.gpu_node != hw.dev.primary_node {
        return false;
    }
    let Some(gpu) = hw.dev.gpus.get(&plan.gpu_node).and_then(DrmGpuSlot::active) else {
        return false;
    };
    if gpu.gbm.is_none() {
        return false;
    }
    let hdr_ctrl = DrmHdrController::probe(&gpu.drm, plan.disc.connector);
    connector_is_hdr_capable_crtc_free(
        &gpu.drm,
        CrtcFreeHdrProbe {
            is_atomic: gpu.drm.is_atomic(),
            supports_dmabuf_export: hw.panel_host.context().supports_dmabuf_export(),
            hdr_props_supported: hdr_ctrl.is_supported(),
            edid_is_hdr_capable: plan.disc.edid_hdr_caps.is_hdr_capable(),
            force_hdr_capable: plan.force_hdr_capable,
            possible_crtcs: &plan.disc.possible_crtcs,
            vulkan_modifiers: hw.panel_host.context().drm_format_modifiers(),
        },
    )
}

fn init_overflow_startup_output(
    ctx: &mut StartupOutputInitCtx<'_>,
    mut plan: StartupConnectorPlan<'_>,
) {
    let gpu_node = plan.gpu_node;
    if !plan.explicitly_disabled {
        warn!(
            ?gpu_node,
            connector = %plan.disc.name,
            connected_outputs = ctx.hw.discovered.len(),
            allocated_crtcs = ctx.hw.allocated_map.len(),
            "DRM CRTC starvation: no free CRTC for connected display; leaving disabled in OutputRegistry"
        );
    }
    plan.summary_spec.enabled = false;
    plan.summary_spec.focused = false;
    let mut summary = build_output_summary_for_connector(plan.disc, plan.summary_spec.clone());
    summary.hdr_capable = overflow_startup_hdr_capable(ctx.hw, &plan);
    let output_id = ctx
        .state
        .add_output_with_identity(summary, plan.disc.monitor_identity.clone());
    ctx.state
        .color_management
        .set_output_edid_primaries(output_id, plan.disc.edid_hdr_caps.chromaticity);
    ctx.state.set_output_gamma_size(output_id, 0);
    ctx.state.set_output_hdr_active(output_id, false);
    ctx.out
        .overflow_connectors
        .insert(output_id, (gpu_node, plan.disc.clone()));
}

pub(super) fn init_startup_outputs(
    hw: &mut DrmHardwareSetup,
    state: &mut KylverState,
    initial_logical_size: Size,
) -> anyhow::Result<InitialOutputsState> {
    let discovered = hw.discovered.clone();
    let mut ctx = StartupOutputInitCtx {
        hw,
        state,
        first_configured: false,
        out: InitialOutputsState {
            outputs: BTreeMap::new(),
            crtc_to_output: HashMap::new(),
            overflow_connectors: BTreeMap::new(),
        },
    };

    for (gpu_node, disc) in &discovered {
        let plan = build_startup_connector_plan(&ctx, *gpu_node, disc);
        if let Some(&crtc_handle) = ctx.hw.allocated_map.get(&(*gpu_node, disc.connector)) {
            init_allocated_startup_output(&mut ctx, plan, crtc_handle);
        } else {
            init_overflow_startup_output(&mut ctx, plan);
        }
    }
    if ctx.out.outputs.is_empty() {
        bail!("failed to initialize any active DRM output surface");
    }
    for (&output_id, slot) in &mut ctx.out.outputs {
        slot.mirror_of = ctx.state.outputs.get(output_id).and_then(|m| m.mirror_of);
    }
    ctx.state.reload_workspace_layouts();
    let primary_rect = ctx
        .state
        .primary_output()
        .map(|o| o.logical_rect)
        .unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                initial_logical_size.width as f32,
                initial_logical_size.height as f32,
            )
        });
    ctx.state.place_initial_pointer_at_rect_center(primary_rect);
    Ok(ctx.out)
}
