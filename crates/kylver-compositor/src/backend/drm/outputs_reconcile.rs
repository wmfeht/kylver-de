// SPDX-License-Identifier: MIT

//! DRM output slot creation and runtime hotplug/post-resume CRTC reconciliation.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use anyhow::Context;
use kylver_core::{DpmsMode, OutputId, Size};
use kylver_gpu::{
    BackdropBlurPipeline, DirectScanoutStats, OutputTransform, OverlayPlaneCaps, PanelId,
    ScanoutCpuFallback, ScanoutSwapchain, TearingPolicy, VulkanHostContext,
};
use kylver_protocol::ipc::{OutputSummary, VrrMode};
use smithay::{
    backend::{
        allocator::{
            Swapchain,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{DrmDevice, DrmDeviceFd, DrmSurface, VrrSupport},
    },
    reexports::drm::control::{Mode, connector, crtc, plane, property},
};
use tracing::{debug, info, warn};

use super::{
    buffers::CpuDumbRing,
    connectors::{
        ConnectorCrtcCandidate, DiscoveredConnector, allocate_connector_crtcs,
        discover_connected_outputs,
    },
    cursor_hw::{DrmHardwareCursor, DrmHardwareCursorConfig},
    cursor_plan::DrmCursorPlaneAtomicProps,
    cursor_sync::sync_all_hw_cursors,
    dpms_lid::{
        disable_internal_panels_for_clamshell, has_enabled_external_display, power_off_drm_slots,
        restore_clamshell_disabled_panels, sync_core_dpms_mode,
    },
    formats::{
        collect_primary_plane_formats, extract_overlay_planes, log_selected_scanout_config,
        negotiate_scanout_format, negotiate_scanout_format_for_hdr,
        query_plane_supported_transforms, query_primary_plane_in_fence_support,
    },
    frame_callbacks::flush_overlay_frame_dones,
    gamma::{DrmGammaController, sync_drm_gamma_and_night_light},
    hdr::{
        DrmHdrController, HdrCapabilityInputs, clear_slot_crtc_atomic,
        commit::{
            rebuild_slot_swapchain_for_polarity, rebuild_slot_swapchain_with_sdr_fallback,
            refresh_hdr_metadata_after_edid_change,
        },
        is_hdr_scanout_fourcc, scanout_polarity_matches,
        validator::{overflow_connector_is_hdr_capable, refresh_drm_validator_snapshot},
    },
    modes::{
        OutputSummarySpec, build_output_summary_for_connector, edid_hdr_luminance_summary,
        mode_refresh_mhz, non_empty_str, resolve_connector_mode_and_scale,
    },
    output_changes::reset_slot_buffers_after_modeset,
    planes::probe_plane_fb_damage_clips_prop,
    runtime::{DrmAsyncFlipIdleCbState, DrmOutputSlot, DrmRuntime, KmsErrorEscalationState},
    vrr::{DrmVrrController, VrrProbeSpec},
};
use crate::{
    backend::damage::OutputDamageTracker,
    ctm::DrmCtmController,
    dpms::{DrmConnectorDpms, OutputPowerState, should_keep_internal_clamshell_off},
    edid::EdidHdrCapabilities,
    frame_scheduling::OutputFrameScheduler,
    monitors::MonitorConfigStore,
    presentation::{DrmContentTypeController, DrmPrimaryPlaneAsyncProps},
};

/// Shared DRM/GBM/Vulkan device handles required to initialize a new [`DrmOutputSlot`].
pub(super) struct OutputSlotDevices<'a> {
    pub(super) drm: &'a mut DrmDevice,
    pub(super) drm_fd: &'a DrmDeviceFd,
    pub(super) gbm: &'a GbmDevice<DrmDeviceFd>,
    pub(super) vulkan_ctx: &'a VulkanHostContext,
}

/// Connector, CRTC, mode, layout, and policy configuration for creating a [`DrmOutputSlot`].
pub(super) struct OutputSlotBuildSpec<'a> {
    pub(super) output_id: OutputId,
    pub(super) disc: &'a DiscoveredConnector,
    pub(super) crtc_handle: crtc::Handle,
    pub(super) mode: Mode,
    pub(super) scale_120: u32,
    pub(super) transform: u8,
    pub(super) mirror_of: Option<OutputId>,
    pub(super) tearing_policy: TearingPolicy,
    pub(super) vrr_mode: VrrMode,
    pub(super) hdr_enabled: bool,
    pub(super) force_hdr_capable: bool,
}

/// Evaluates the 5-part HDR capability contract for an active/allocated [`DrmOutputSlot`].
pub(super) fn slot_is_hdr_capable(
    slot: &DrmOutputSlot,
    is_atomic: bool,
    supports_dmabuf_export: bool,
    vulkan_modifiers: &[kylver_gpu::DrmFormatModifier],
    force_hdr_capable: bool,
) -> bool {
    let has_shared_10bit_pq_format = negotiate_scanout_format_for_hdr(
        &slot.primary_plane_formats,
        vulkan_modifiers,
        supports_dmabuf_export,
        true,
    )
    .is_some();
    HdrCapabilityInputs {
        is_atomic,
        supports_dmabuf_export,
        hdr_props_supported: slot.hdr.is_supported(),
        has_shared_10bit_pq_format,
        edid_is_hdr_capable: slot.edid_hdr_caps.is_hdr_capable(),
        force_hdr_capable,
    }
    .is_hdr_capable()
}

/// Evaluates the 5-part HDR capability check directly from raw probed slot fields.
pub(super) fn raw_hdr_capable(
    is_atomic: bool,
    supports_dmabuf_export: bool,
    hdr: &DrmHdrController,
    primary_plane_formats: &[kylver_gpu::ScanoutFormatModifier],
    vulkan_modifiers: &[kylver_gpu::DrmFormatModifier],
    edid_hdr_caps: &EdidHdrCapabilities,
    force_hdr_capable: bool,
) -> bool {
    let has_shared_10bit_pq_format = negotiate_scanout_format_for_hdr(
        primary_plane_formats,
        vulkan_modifiers,
        supports_dmabuf_export,
        true,
    )
    .is_some();
    HdrCapabilityInputs {
        is_atomic,
        supports_dmabuf_export,
        hdr_props_supported: hdr.is_supported(),
        has_shared_10bit_pq_format,
        edid_is_hdr_capable: edid_hdr_caps.is_hdr_capable(),
        force_hdr_capable,
    }
    .is_hdr_capable()
}

/// Returns `true` when a connected DRM head is eligible for CRTC allocation during
/// startup/reconciliation, preserving live-enabled overflow connectors even if `monitors.toml`
/// still carries a stale `enabled = false` entry.
pub(super) fn is_crtc_candidate_eligible(
    connector: connector::Handle,
    name: &str,
    serial: &str,
    monitor_store: &MonitorConfigStore,
    currently_disabled_connectors: &HashSet<connector::Handle>,
    live_enabled_connectors: &HashSet<connector::Handle>,
) -> bool {
    if currently_disabled_connectors.contains(&connector) {
        return false;
    }
    if live_enabled_connectors.contains(&connector) {
        return true;
    }
    let saved = monitor_store.get_for_output(name, non_empty_str(serial));
    saved.and_then(|c| c.enabled) != Some(false)
}

pub(super) fn select_crtc_candidates(
    discovered: &[DiscoveredConnector],
    monitor_store: &MonitorConfigStore,
    currently_disabled_connectors: &HashSet<connector::Handle>,
    live_enabled_connectors: &HashSet<connector::Handle>,
) -> Vec<ConnectorCrtcCandidate> {
    let mut candidates: Vec<ConnectorCrtcCandidate> = discovered
        .iter()
        .filter(|disc| {
            is_crtc_candidate_eligible(
                disc.connector,
                &disc.name,
                &disc.serial,
                monitor_store,
                currently_disabled_connectors,
                live_enabled_connectors,
            )
        })
        .map(DiscoveredConnector::to_candidate)
        .collect();
    if candidates.is_empty()
        && let Some(first) = discovered.first()
    {
        candidates.push(first.to_candidate());
    }
    candidates
}

struct ProbedSurfacePlanes {
    primary_plane_formats: Vec<kylver_gpu::ScanoutFormatModifier>,
    primary_plane_supported_transforms: Vec<OutputTransform>,
    primary_async_props: DrmPrimaryPlaneAsyncProps,
    primary_fb_damage_clips_prop: Option<property::Handle>,
    overlay_plane_handles: Vec<plane::Handle>,
    overlay_plane_caps: Vec<OverlayPlaneCaps>,
    overlay_plane_supported_transforms: Vec<Vec<OutputTransform>>,
    supports_in_fence: bool,
}

fn probe_surface_planes(drm_surface: &DrmSurface) -> ProbedSurfacePlanes {
    let primary_plane_formats = collect_primary_plane_formats(drm_surface.plane_info());
    let primary_plane_supported_transforms =
        query_plane_supported_transforms(drm_surface, drm_surface.plane());
    let (primary_async_props, primary_fb_damage_clips_prop) = if drm_surface.is_legacy() {
        (DrmPrimaryPlaneAsyncProps::default(), None)
    } else {
        (
            DrmPrimaryPlaneAsyncProps::probe(drm_surface, drm_surface.plane()),
            probe_plane_fb_damage_clips_prop(drm_surface, drm_surface.plane()),
        )
    };
    let (overlay_plane_handles, overlay_plane_caps, overlay_plane_supported_transforms) =
        probe_overlay_planes(drm_surface);
    let supports_in_fence = query_primary_plane_in_fence_support(drm_surface);

    ProbedSurfacePlanes {
        primary_plane_formats,
        primary_plane_supported_transforms,
        primary_async_props,
        primary_fb_damage_clips_prop,
        overlay_plane_handles,
        overlay_plane_caps,
        overlay_plane_supported_transforms,
        supports_in_fence,
    }
}

fn probe_overlay_planes(
    drm_surface: &DrmSurface,
) -> (
    Vec<plane::Handle>,
    Vec<OverlayPlaneCaps>,
    Vec<Vec<OutputTransform>>,
) {
    if drm_surface.is_legacy() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let (handles, caps) = extract_overlay_planes(&drm_surface.planes().overlay);
    let transforms = handles
        .iter()
        .map(|&h| query_plane_supported_transforms(drm_surface, h))
        .collect();
    (handles, caps, transforms)
}

fn create_slot_hw_cursor(
    drm: &DrmDevice,
    drm_fd: &DrmDeviceFd,
    drm_surface: &DrmSurface,
    crtc_handle: crtc::Handle,
) -> DrmHardwareCursor {
    let cursor_plane_info = (!drm_surface.is_legacy())
        .then(|| drm_surface.planes().cursor.first().cloned())
        .flatten();
    let atomic_move_props = cursor_plane_info
        .as_ref()
        .map(|info| DrmCursorPlaneAtomicProps::probe(drm_surface, info.handle))
        .unwrap_or_default();
    let supported_transforms = cursor_plane_info
        .as_ref()
        .map(|info| query_plane_supported_transforms(drm_surface, info.handle))
        .unwrap_or_else(|| vec![OutputTransform::Normal]);
    DrmHardwareCursor::new(DrmHardwareCursorConfig {
        drm_fd: drm_fd.clone(),
        crtc: crtc_handle,
        cursor_size: drm.cursor_size(),
        cursor_plane_info: cursor_plane_info.as_ref(),
        atomic_move_props,
        supported_transforms,
        is_legacy: drm_surface.is_legacy(),
    })
}

struct ProbedSlotControllers {
    planes: ProbedSurfacePlanes,
    hw_cursor: DrmHardwareCursor,
    ctm: DrmCtmController,
    gamma: DrmGammaController,
    content_type: DrmContentTypeController,
    dpms_prop: DrmConnectorDpms,
    vrr: DrmVrrController,
    hdr: DrmHdrController,
    hdr_enabled: bool,
    scanout_config: super::formats::ScanoutFormatSelection,
    gbm_swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>,
}

fn probe_slot_controllers(
    devices: &OutputSlotDevices<'_>,
    drm_surface: &DrmSurface,
    spec: &OutputSlotBuildSpec<'_>,
) -> ProbedSlotControllers {
    let (mode_w, mode_h) = spec.mode.size();
    let planes = probe_surface_planes(drm_surface);
    let hw_cursor =
        create_slot_hw_cursor(devices.drm, devices.drm_fd, drm_surface, spec.crtc_handle);
    let ctm = DrmCtmController::probe(devices.drm, spec.crtc_handle);
    let gamma = DrmGammaController::probe(devices.drm, spec.crtc_handle);
    let content_type = DrmContentTypeController::probe(devices.drm, spec.disc.connector);
    let dpms_prop = DrmConnectorDpms::probe(devices.drm, spec.disc.connector);
    let vrr = DrmVrrController::probe(
        devices.drm,
        drm_surface,
        VrrProbeSpec {
            connector: spec.disc.connector,
            crtc: spec.crtc_handle,
            connector_vrr_capable: spec.disc.vrr_capable,
            mode: spec.vrr_mode,
        },
    );
    let mut hdr = DrmHdrController::probe(devices.drm, spec.disc.connector);
    let can_hdr = raw_hdr_capable(
        devices.drm.is_atomic(),
        devices.vulkan_ctx.supports_dmabuf_export(),
        &hdr,
        &planes.primary_plane_formats,
        devices.vulkan_ctx.drm_format_modifiers(),
        &spec.disc.edid_hdr_caps,
        spec.force_hdr_capable,
    );
    let want_hdr = spec.hdr_enabled && can_hdr;
    let scanout_config = negotiate_scanout_format_for_hdr(
        &planes.primary_plane_formats,
        devices.vulkan_ctx.drm_format_modifiers(),
        devices.vulkan_ctx.supports_dmabuf_export(),
        want_hdr,
    )
    .unwrap_or_else(|| {
        negotiate_scanout_format(
            &planes.primary_plane_formats,
            devices.vulkan_ctx.drm_format_modifiers(),
            devices.vulkan_ctx.supports_dmabuf_export(),
        )
    });
    let hdr_enabled = want_hdr && is_hdr_scanout_fourcc(scanout_config.fourcc);
    log_selected_scanout_config(&spec.disc.name, hdr_enabled, &scanout_config);
    if !hdr_enabled
        && devices.drm.is_atomic()
        && hdr.has_non_default_kernel_state(devices.drm, spec.disc.connector)
    {
        hdr.reset(devices.drm, spec.disc.connector);
    }
    let allocator = GbmAllocator::new(
        devices.gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let gbm_swapchain = Swapchain::new(
        allocator,
        u32::from(mode_w),
        u32::from(mode_h),
        scanout_config.fourcc,
        scanout_config.modifiers.clone(),
    );
    ProbedSlotControllers {
        planes,
        hw_cursor,
        ctm,
        gamma,
        content_type,
        dpms_prop,
        vrr,
        hdr,
        hdr_enabled,
        scanout_config,
        gbm_swapchain,
    }
}

pub(super) fn create_drm_output_slot(
    devices: OutputSlotDevices<'_>,
    spec: OutputSlotBuildSpec<'_>,
    power_on: bool,
) -> anyhow::Result<DrmOutputSlot> {
    let drm_surface = devices
        .drm
        .create_surface(spec.crtc_handle, spec.mode, &[spec.disc.connector])
        .with_context(|| {
            format!(
                "failed to create DRM KMS surface for {} on {:?}",
                spec.disc.name, spec.crtc_handle
            )
        })?;
    let controllers = probe_slot_controllers(&devices, &drm_surface, &spec);
    let slot = assemble_drm_output_slot(spec, drm_surface, controllers);
    if power_on
        && let Err(err) =
            slot.dpms_prop
                .set_power(devices.drm, slot.connector, OutputPowerState::On)
    {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            error = %err,
            "best-effort DRM connector DPMS=On property update failed on slot creation"
        );
    }
    Ok(slot)
}

fn assemble_drm_output_slot(
    spec: OutputSlotBuildSpec<'_>,
    drm_surface: DrmSurface,
    c: ProbedSlotControllers,
) -> DrmOutputSlot {
    let (mode_w, mode_h) = spec.mode.size();
    DrmOutputSlot {
        output_id: spec.output_id,
        name: spec.disc.name.clone(),
        connector: spec.disc.connector,
        crtc: spec.crtc_handle,
        drm_surface: Some(drm_surface),
        available_modes: spec.disc.available_modes.clone(),
        current_mode: spec.mode,
        physical_size: Size::new(i32::from(mode_w), i32::from(mode_h)),
        scale_120: spec.scale_120,
        transform: spec.transform,
        mirror_of: spec.mirror_of,
        enabled: true,
        primary_plane_formats: c.planes.primary_plane_formats,
        primary_plane_supported_transforms: c.planes.primary_plane_supported_transforms,
        primary_async_props: c.planes.primary_async_props,
        primary_fb_damage_clips_prop: c.planes.primary_fb_damage_clips_prop,
        primary_plane_has_damage_clips: false,
        overlay_plane_handles: c.planes.overlay_plane_handles,
        overlay_plane_caps: c.planes.overlay_plane_caps,
        overlay_plane_supported_transforms: c.planes.overlay_plane_supported_transforms,
        active_overlay_planes: Vec::new(),
        hw_cursor: c.hw_cursor,
        ctm: c.ctm,
        gamma: c.gamma,
        content_type: c.content_type,
        dpms_prop: c.dpms_prop,
        vrr: c.vrr,
        supports_in_fence: c.planes.supports_in_fence,
        tearing_policy: spec.tearing_policy,
        scanout_config: c.scanout_config,
        gbm_swapchain: c.gbm_swapchain,
        scanout_swapchain: ScanoutSwapchain::new(),
        cpu_dumb_ring: CpuDumbRing::new(),
        cpu_fallback: ScanoutCpuFallback::new(),
        backdrop_blur: BackdropBlurPipeline::new(),
        damage_tracker: OutputDamageTracker::new(),
        rendered: Default::default(),
        current_frame: None,
        pending_frame: None,
        last_vblank: None,
        vblank_pending: false,
        scheduler: OutputFrameScheduler::new(),
        busy_retry_at: None,
        dpms_off: false,
        locked_frame_pending: false,
        locked_frame_presented: false,
        session_lock_frame_pending: false,
        needs_redraw: true,
        first_frame: true,
        last_frame_direct_scanout: false,
        last_frame_async_flip: false,
        async_flip_idle_cb: DrmAsyncFlipIdleCbState::default(),
        last_direct_scanout_format: None,
        rejected_async_flip_formats: HashSet::new(),
        scanout_stats: DirectScanoutStats::new(),
        shader_ctm: None,
        has_ctm_color_override: false,
        last_night_light_sync: None,
        hw_ctm_failure_logged: false,
        last_client_frame_cb: Instant::now(),
        pending_overlay_frame_dones: Vec::new(),
        edid_hdr_caps: spec.disc.edid_hdr_caps.clone(),
        hdr: c.hdr,
        hdr_enabled: c.hdr_enabled,
        hdr_scene_target: None,
        hdr_needs_modeset_commit: c.hdr_enabled,
        sync_sdr_pending_mode: None,
        deferred_hdr_mode_sync: None,
        kms_error_escalation: KmsErrorEscalationState::new(),
    }
}

/// Reconciliation action for an existing disabled [`DrmOutputSlot`] after CRTC re-allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisabledSlotReconcileAction {
    /// Demote the disabled slot into `overflow_connectors` and drop its `DrmSurface` because
    /// another connector claimed its CRTC or this connector was rescued onto a different CRTC.
    DemoteToOverflow,
    /// Re-enable the disabled slot in-place because it was rescued (e.g. last active output
    /// disconnected) and allocated its existing CRTC.
    RescueInPlace,
    /// Keep the disabled slot untouched.
    KeepDisabled,
}

/// Classifies how a disabled [`DrmOutputSlot`] (`connector`, `crtc`) must be reconciled against
/// `allocated_map` produced by [`allocate_connector_crtcs`].
pub(super) fn classify_disabled_slot_reconcile_action(
    connector: connector::Handle,
    crtc: crtc::Handle,
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> DisabledSlotReconcileAction {
    let crtc_claimed_by_other = allocated_map
        .iter()
        .any(|(&other_conn, &other_crtc)| other_crtc == crtc && other_conn != connector);
    if crtc_claimed_by_other {
        return DisabledSlotReconcileAction::DemoteToOverflow;
    }
    match allocated_map.get(&connector).copied() {
        Some(assigned_crtc) if assigned_crtc != crtc => {
            DisabledSlotReconcileAction::DemoteToOverflow
        }
        Some(_) => DisabledSlotReconcileAction::RescueInPlace,
        None => DisabledSlotReconcileAction::KeepDisabled,
    }
}

/// Runtime hotplug & post-resume DRM output reconciliation:
/// 1. Probes all connectors via `discover_connected_outputs(&rt.drm, force_probe)` and recomputes
///    CRTC assignments via [`allocate_connector_crtcs`] while preserving active CRTC bindings.
/// 2. Tears down disconnected [`DrmOutputSlot`]s and overflow connectors cleanly.
/// 3. Refreshes mode lists & EDID metadata on existing connected outputs (e.g. KVM/AVR changes)
///    and promotes previously CRTC-starved overflow connectors when CRTCs free up.
/// 4. Initializes newly connected displays using `MonitorConfigStore::get_for_output` (with EDID
///    serial fallback) and `auto_place_origin()`.
/// 5. Syncs `zwlr_output_management_v1`, XWayland scale, pointer clamping, cursors, gamma/Night
///    Light, and shell state snapshots.
pub(super) fn reconcile_drm_outputs(rt: &mut DrmRuntime, force_probe: bool) {
    reconcile_drm_outputs_inner(rt, force_probe, false);
}

pub(super) fn reconcile_drm_outputs_for_resume(rt: &mut DrmRuntime, preserve_dpms_off: bool) {
    reconcile_drm_outputs_inner(rt, true, preserve_dpms_off);
}

fn reconcile_drm_outputs_inner(rt: &mut DrmRuntime, force_probe: bool, preserve_dpms_off: bool) {
    let discovered = match discover_connected_outputs(&rt.drm, force_probe) {
        Ok(list) => list,
        Err(err) => {
            warn!(error = %err, "failed to probe DRM connectors during reconciliation");
            return;
        }
    };

    let connected_by_handle: HashMap<connector::Handle, &DiscoveredConnector> = discovered
        .iter()
        .map(|disc| (disc.connector, disc))
        .collect();
    let allocated_map = compute_reconcile_crtc_allocations(rt, &discovered, &connected_by_handle);

    teardown_disconnected_outputs(rt, &connected_by_handle);
    refresh_existing_connected_slots(rt, &connected_by_handle);
    refresh_existing_overflow_connectors(rt, &connected_by_handle);
    let mut activated_slot_ids = reconcile_disabled_slots(rt, &connected_by_handle, &allocated_map);
    activated_slot_ids.extend(promote_overflow_connectors(
        rt,
        &connected_by_handle,
        &allocated_map,
    ));
    activated_slot_ids.extend(initialize_new_connectors(rt, &discovered, &allocated_map));
    finalize_reconciled_outputs(rt, &activated_slot_ids, preserve_dpms_off);
}

fn compute_reconcile_crtc_allocations(
    rt: &DrmRuntime,
    discovered: &[DiscoveredConnector],
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
) -> HashMap<connector::Handle, crtc::Handle> {
    // Existing active `(connector, crtc)` pairs must be preserved first to avoid flicker.
    let existing_bindings: Vec<(connector::Handle, crtc::Handle)> = rt
        .outputs
        .values()
        .filter(|slot| slot.enabled && connected_by_handle.contains_key(&slot.connector))
        .map(|slot| (slot.connector, slot.crtc))
        .collect();
    let disabled_connectors: HashSet<connector::Handle> = rt
        .outputs
        .values()
        .filter(|slot| !slot.enabled && connected_by_handle.contains_key(&slot.connector))
        .map(|slot| slot.connector)
        .collect();
    // Preserve live-enabled overflow connectors (e.g. unconfirmed HDR / deferred monitors.toml).
    let live_enabled_connectors: HashSet<connector::Handle> = rt
        .overflow_connectors
        .iter()
        .filter(|(id, _)| rt.state.outputs.get(**id).is_some_and(|m| m.info.enabled))
        .map(|(_, disc)| disc.connector)
        .collect();
    let candidates = select_crtc_candidates(
        discovered,
        &rt.state.monitor_store,
        &disabled_connectors,
        &live_enabled_connectors,
    );
    allocate_connector_crtcs(&candidates, &existing_bindings)
        .into_iter()
        .collect()
}

fn teardown_disconnected_outputs(
    rt: &mut DrmRuntime,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
) {
    let disconnected_slot_ids: Vec<OutputId> = rt
        .outputs
        .iter()
        .filter(|(_, slot)| !connected_by_handle.contains_key(&slot.connector))
        .map(|(&id, _)| id)
        .collect();
    for output_id in disconnected_slot_ids {
        teardown_disconnected_slot(rt, output_id);
    }

    let disconnected_overflow_ids: Vec<OutputId> = rt
        .overflow_connectors
        .iter()
        .filter(|(_, disc)| !connected_by_handle.contains_key(&disc.connector))
        .map(|(&id, _)| id)
        .collect();
    for output_id in disconnected_overflow_ids {
        if let Some(disc) = rt.overflow_connectors.remove(&output_id) {
            info!(
                ?output_id,
                connector = %disc.name,
                "disconnected disabled/overflow DRM connector removed"
            );
            let _ = rt.state.remove_output(output_id);
        }
    }
}

fn teardown_disconnected_slot(rt: &mut DrmRuntime, output_id: OutputId) {
    let Some(slot) = rt.outputs.remove(&output_id) else {
        return;
    };
    teardown_detached_slot_after_escape_failure(rt, output_id, slot);
}

/// Executes the full disconnected-slot teardown sequence for an already removed [`DrmOutputSlot`]
/// (also called when the `Option<DrmSurface>` escape hatch fails to recreate a surface).
pub(super) fn teardown_detached_slot_after_escape_failure(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    mut slot: DrmOutputSlot,
) {
    info!(
        ?output_id,
        connector = %slot.name,
        crtc = ?slot.crtc,
        "DRM output disconnected or detached; tearing down slot and migrating windows"
    );
    let overlay_dones = std::mem::take(&mut slot.pending_overlay_frame_dones);
    slot.discard_pending_feedbacks();
    slot.hw_cursor.release();
    slot.ctm.reset(&rt.drm, slot.crtc);
    slot.gamma.reset(&rt.drm, slot.crtc);
    slot.content_type.reset(&rt.drm, slot.connector);
    if rt.session_active {
        clear_slot_crtc_atomic(&rt.drm, &mut slot, true);
    } else {
        slot.hdr.destroy_active_blob(&rt.drm);
    }
    rt.dpms.unregister_output(&slot.name);
    rt.crtc_to_output.remove(&slot.crtc);
    let _ = rt
        .scene
        .compositor
        .evict_cached_backdrops_for_output(output_id.0);
    drop(slot);
    flush_overlay_frame_dones(&rt.state, overlay_dones);
    rt.state.clear_output_vblank(output_id);
    let _ = rt.state.remove_output(output_id);
}

fn reload_slot_calibration(rt: &mut DrmRuntime, output_id: OutputId) {
    if let Some(info) = rt.state.outputs.get(output_id).map(|m| m.info.clone()) {
        let _ = rt
            .state
            .reload_output_calibration_with_primaries(output_id, &info);
    }
}

fn update_overflow_connector_summary(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    disc: &DiscoveredConnector,
    hdr_capable: bool,
) -> bool {
    let Some(mut summary) = rt.state.outputs.get(output_id).map(|m| m.info.clone()) else {
        return false;
    };
    let (max_lum, max_fall, min_lum_10000th) = edid_hdr_luminance_summary(&disc.edid_hdr_caps);
    summary.available_modes = disc.mode_summaries();
    summary.make = disc.make.clone();
    summary.model = disc.model.clone();
    summary.serial = disc.serial.clone();
    summary.description = disc.description.clone();
    summary.physical_width_mm = disc.physical_width_mm;
    summary.physical_height_mm = disc.physical_height_mm;
    summary.edid_max_luminance_nits = max_lum;
    summary.edid_max_fall_nits = max_fall;
    summary.edid_min_luminance_10000th_nits = min_lum_10000th;
    summary.hdr_capable = hdr_capable;
    let dropped_hdr_to_sdr = !hdr_capable && summary.hdr_enabled;
    if dropped_hdr_to_sdr {
        summary.hdr_enabled = false;
        summary.hdr_active = false;
        if rt
            .state
            .pending_display_confirmations
            .remove(&output_id)
            .is_some()
        {
            rt.state
                .queue_hdr_revert_event(summary.name.clone(), 0, String::new());
        }
    }
    let _ = rt.state.reconfigure_output(output_id, summary);
    dropped_hdr_to_sdr
}

fn overflow_connector_changed(old_disc: &DiscoveredConnector, disc: &DiscoveredConnector) -> bool {
    old_disc.edid_hdr_caps != disc.edid_hdr_caps
        || old_disc.available_modes != disc.available_modes
        || old_disc.make != disc.make
        || old_disc.model != disc.model
        || old_disc.serial != disc.serial
        || old_disc.description != disc.description
        || old_disc.physical_width_mm != disc.physical_width_mm
        || old_disc.physical_height_mm != disc.physical_height_mm
}

fn refresh_existing_overflow_connectors(
    rt: &mut DrmRuntime,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
) {
    let overflow_ids: Vec<OutputId> = rt.overflow_connectors.keys().copied().collect();
    for output_id in overflow_ids {
        let Some(old_disc) = rt.overflow_connectors.get(&output_id).cloned() else {
            continue;
        };
        let Some(&disc) = connected_by_handle.get(&old_disc.connector) else {
            continue;
        };
        if !overflow_connector_changed(&old_disc, disc) {
            continue;
        }
        rt.overflow_connectors.insert(output_id, disc.clone());
        let force_hdr_capable = rt
            .state
            .hdr_store
            .output_config_for(&disc.name, non_empty_str(&disc.serial))
            .is_some_and(|c| c.force_hdr_capable);
        let hdr_capable = overflow_connector_is_hdr_capable(rt, disc, force_hdr_capable);
        let edid_changed = old_disc.edid_hdr_caps != disc.edid_hdr_caps;
        let dropped_hdr_to_sdr =
            update_overflow_connector_summary(rt, output_id, disc, hdr_capable);
        if edid_changed || dropped_hdr_to_sdr {
            rt.state.sync_output_calibration_edid(
                output_id,
                disc.edid_hdr_caps.chromaticity,
                dropped_hdr_to_sdr,
            );
        }
    }
}

fn refresh_existing_connected_slots(
    rt: &mut DrmRuntime,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
) {
    let existing_slot_ids: Vec<OutputId> = rt.outputs.keys().copied().collect();
    for output_id in existing_slot_ids {
        let Some(connector_handle) = rt.outputs.get(&output_id).map(|s| s.connector) else {
            continue;
        };
        let Some(&disc) = connected_by_handle.get(&connector_handle) else {
            continue;
        };
        refresh_single_existing_slot(rt, output_id, disc);
    }
}

fn probe_slot_effective_vrr_capability(
    slot: &DrmOutputSlot,
    disc: &DiscoveredConnector,
) -> (bool, bool) {
    let Some(surface) = slot.drm_surface.as_ref() else {
        return (false, false);
    };
    if surface.is_legacy() {
        return (false, false);
    }
    match surface.vrr_supported(disc.connector) {
        Ok(VrrSupport::Supported) => (disc.vrr_capable, false),
        Ok(VrrSupport::RequiresModeset) => (disc.vrr_capable, true),
        Ok(VrrSupport::NotSupported) | Err(_) => (false, false),
    }
}

#[derive(Clone, Copy)]
struct ConnectorMetadata<'a> {
    make: &'a str,
    model: &'a str,
    serial: &'a str,
    description: &'a str,
    physical_width_mm: u32,
    physical_height_mm: u32,
    edid_hdr_caps: &'a EdidHdrCapabilities,
}

impl<'a> ConnectorMetadata<'a> {
    fn from_discovered(disc: &'a DiscoveredConnector) -> Self {
        Self {
            make: &disc.make,
            model: &disc.model,
            serial: &disc.serial,
            description: &disc.description,
            physical_width_mm: disc.physical_width_mm,
            physical_height_mm: disc.physical_height_mm,
            edid_hdr_caps: &disc.edid_hdr_caps,
        }
    }
}

fn output_metadata_changed(
    info: &OutputSummary,
    slot_edid_hdr_caps: &EdidHdrCapabilities,
    meta: ConnectorMetadata<'_>,
) -> bool {
    info.make != meta.make
        || info.model != meta.model
        || info.serial != meta.serial
        || info.description != meta.description
        || info.physical_width_mm != meta.physical_width_mm
        || info.physical_height_mm != meta.physical_height_mm
        || slot_edid_hdr_caps != meta.edid_hdr_caps
}

fn slot_metadata_changed(rt: &DrmRuntime, output_id: OutputId, disc: &DiscoveredConnector) -> bool {
    let Some(managed) = rt.state.outputs.get(output_id) else {
        return false;
    };
    let Some(slot) = rt.outputs.get(&output_id) else {
        return false;
    };
    output_metadata_changed(
        &managed.info,
        &slot.edid_hdr_caps,
        ConnectorMetadata::from_discovered(disc),
    )
}

fn refresh_single_existing_slot(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    disc: &DiscoveredConnector,
) {
    let (effective_capable, requires_modeset) =
        rt.outputs.get(&output_id).map_or((false, false), |slot| {
            probe_slot_effective_vrr_capability(slot, disc)
        });
    let needs_mode_refresh = rt.outputs.get(&output_id).is_some_and(|slot| {
        slot.available_modes != disc.available_modes
            || slot.name != disc.name
            || slot.vrr.connector_capable() != effective_capable
    });
    if !needs_mode_refresh && !slot_metadata_changed(rt, output_id, disc) {
        return;
    }

    let mut refresh_outcome =
        apply_slot_mode_and_vrr_refresh(rt, output_id, disc, (effective_capable, requires_modeset));
    let overlay_dones = std::mem::take(&mut refresh_outcome.overlay_dones);
    flush_overlay_frame_dones(&rt.state, overlay_dones);
    update_registry_after_slot_refresh(rt, output_id, disc, &refresh_outcome);
}

struct SlotRefreshOutcome {
    switched_mode: Option<Mode>,
    overlay_dones: Vec<(PanelId, u32, u32)>,
    updated_vrr_state: Option<(bool, bool)>,
    hdr_capable: Option<bool>,
    hdr_enabled: Option<bool>,
    dropped_hdr_to_sdr: bool,
    notify_cm_changed: bool,
}

fn apply_slot_mode_and_vrr_refresh(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    disc: &DiscoveredConnector,
    vrr_cap: (bool, bool),
) -> SlotRefreshOutcome {
    let saved = rt
        .state
        .monitor_store
        .get_for_output(&disc.name, non_empty_str(&disc.serial))
        .cloned();
    let force_hdr_capable = rt
        .state
        .hdr_store
        .output_config_for(&disc.name, non_empty_str(&disc.serial))
        .is_some_and(|c| c.force_hdr_capable);
    let vulkan_modifiers = rt.panel_host.context().drm_format_modifiers().to_vec();
    let supports_dmabuf_export = rt.panel_host.context().supports_dmabuf_export();
    let is_atomic = rt.drm.is_atomic();
    let mut overlay_dones = Vec::new();
    let mut dropped_hdr_to_sdr = false;
    let mut refresh_metadata_live = false;
    let mut notify_cm_changed = false;

    let prev_identity = rt.state.core.output_identity(output_id);
    let guarded_identity =
        kylver_core::guard_empty_edid(prev_identity, disc.monitor_identity.clone());
    let identity_changed = prev_identity != Some(&guarded_identity);
    if identity_changed {
        rt.state
            .dispatch(kylver_core::Action::SetOutputMonitorIdentity {
                output: output_id,
                identity: Box::new(guarded_identity),
            });
        rt.state.reload_workspace_layouts();
    }

    let Some(slot) = rt.outputs.get_mut(&output_id) else {
        return SlotRefreshOutcome {
            switched_mode: None,
            overlay_dones,
            updated_vrr_state: None,
            hdr_capable: None,
            hdr_enabled: None,
            dropped_hdr_to_sdr: false,
            notify_cm_changed: false,
        };
    };

    let edid_hdr_changed = slot.edid_hdr_caps != disc.edid_hdr_caps;
    let was_hdr = slot.hdr_enabled;
    slot.available_modes = disc.available_modes.clone();
    slot.edid_hdr_caps = disc.edid_hdr_caps.clone();
    let can_hdr = slot_is_hdr_capable(
        slot,
        is_atomic,
        supports_dmabuf_export,
        &vulkan_modifiers,
        force_hdr_capable,
    );
    let next_hdr = was_hdr && can_hdr;
    slot.hdr_enabled = next_hdr;

    let was_capable = slot.vrr.is_capable();
    slot.vrr.refresh_connector_capable(vrr_cap.0, vrr_cap.1);
    if slot.vrr.is_capable() != was_capable && slot.is_active() {
        slot.needs_redraw = true;
    }

    let (switched_mode, mode_dones) = refresh_slot_mode_if_invalidated(
        slot,
        disc,
        saved.as_ref(),
        &mut rt.scene.compositor,
        (was_hdr, next_hdr),
    );
    overlay_dones.extend(mode_dones);

    if was_hdr && !next_hdr {
        dropped_hdr_to_sdr = true;
        notify_cm_changed = true;
        // Same-resolution EDID HDR -> SDR swaps return early from `refresh_slot_mode_if_invalidated`;
        // unconditionally apply the HDR -> SDR bypass + live-FB-preserving buffer reset here.
        if let Some(surface) = slot.drm_surface.as_ref() {
            let _ = surface.use_vrr(false);
        }
        slot.deferred_hdr_mode_sync = None;
        slot.sync_sdr_pending_mode = Some(slot.current_mode);
        slot.hdr_scene_target = None;
        slot.hdr_needs_modeset_commit = true;
        let _ = rebuild_slot_swapchain_for_polarity(
            slot,
            &rt.gbm,
            &vulkan_modifiers,
            supports_dmabuf_export,
            false,
        );
        if switched_mode.is_none() {
            reset_slot_buffers_after_modeset(
                slot,
                slot.physical_size,
                &mut rt.scene.compositor,
                &mut overlay_dones,
                true,
            );
        }
        slot.needs_redraw = slot.is_active();
    } else if was_hdr && next_hdr && edid_hdr_changed {
        refresh_metadata_live = true;
        notify_cm_changed = true;
    }

    let updated_vrr_state = Some((slot.vrr.is_capable(), slot.vrr.is_active()));
    if refresh_metadata_live {
        let mut slot_removed = rt.outputs.remove(&output_id);
        if let Some(ref mut s) = slot_removed {
            refresh_hdr_metadata_after_edid_change(rt, s);
        }
        if let Some(s) = slot_removed {
            rt.outputs.insert(output_id, s);
        }
    }

    SlotRefreshOutcome {
        switched_mode,
        overlay_dones,
        updated_vrr_state,
        hdr_capable: Some(can_hdr),
        hdr_enabled: Some(next_hdr),
        dropped_hdr_to_sdr,
        notify_cm_changed,
    }
}

fn refresh_slot_mode_if_invalidated(
    slot: &mut DrmOutputSlot,
    disc: &DiscoveredConnector,
    saved: Option<&crate::monitors::SavedMonitorConfig>,
    compositor: &mut kylver_gpu::SceneCompositor,
    hdr_transition: (bool, bool),
) -> (Option<Mode>, Vec<(PanelId, u32, u32)>) {
    if !slot.enabled || slot.available_modes.contains(&slot.current_mode) {
        return (None, Vec::new());
    }
    let (replacement, _, _) = resolve_connector_mode_and_scale(disc, saved);
    let mut overlay_dones = Vec::new();
    if !apply_replacement_mode_to_slot(
        slot,
        replacement,
        compositor,
        hdr_transition,
        &mut overlay_dones,
    ) {
        return (None, Vec::new());
    }
    (Some(replacement), overlay_dones)
}

fn apply_replacement_mode_to_slot(
    slot: &mut DrmOutputSlot,
    replacement: Mode,
    compositor: &mut kylver_gpu::SceneCompositor,
    hdr_transition: (bool, bool),
    overlay_dones: &mut Vec<(PanelId, u32, u32)>,
) -> bool {
    let (was_hdr, next_hdr) = hdr_transition;
    match (was_hdr, next_hdr) {
        (true, false) => {
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
            }
            slot.sync_sdr_pending_mode = Some(replacement);
            slot.deferred_hdr_mode_sync = None;
            slot.hdr_needs_modeset_commit = true;
        }
        (true, true) => {
            slot.hdr_needs_modeset_commit = true;
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
                if surface.use_mode(replacement).is_err() {
                    slot.deferred_hdr_mode_sync = Some(replacement);
                } else {
                    slot.deferred_hdr_mode_sync = None;
                }
            }
        }
        _ => {
            let Some(surface) = slot.drm_surface.as_ref() else {
                return false;
            };
            if let Err(err) = surface.use_mode(replacement) {
                warn!(
                    output_id = ?slot.output_id,
                    connector = %slot.name,
                    error = %err,
                    "failed to switch DRM mode after connector EDID/mode refresh"
                );
                return false;
            }
        }
    }
    let (w, h) = replacement.size();
    slot.current_mode = replacement;
    reset_slot_buffers_after_modeset(
        slot,
        Size::new(i32::from(w), i32::from(h)),
        compositor,
        overlay_dones,
        true,
    );
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.needs_redraw = true;
    true
}

fn update_registry_after_slot_refresh(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    disc: &DiscoveredConnector,
    outcome: &SlotRefreshOutcome,
) {
    let Some(mut summary) = rt.state.outputs.get(output_id).map(|m| m.info.clone()) else {
        return;
    };
    let (max_lum, max_fall, min_lum_10000th) = edid_hdr_luminance_summary(&disc.edid_hdr_caps);
    summary.available_modes = disc.mode_summaries();
    summary.make = disc.make.clone();
    summary.model = disc.model.clone();
    summary.serial = disc.serial.clone();
    summary.description = disc.description.clone();
    summary.physical_width_mm = disc.physical_width_mm;
    summary.physical_height_mm = disc.physical_height_mm;
    summary.edid_max_luminance_nits = max_lum;
    summary.edid_max_fall_nits = max_fall;
    summary.edid_min_luminance_10000th_nits = min_lum_10000th;
    if let Some((capable, active)) = outcome.updated_vrr_state {
        summary.vrr_capable = capable;
        summary.vrr_active = active;
    }
    if let Some(capable) = outcome.hdr_capable {
        summary.hdr_capable = capable;
    }
    if let Some(enabled) = outcome.hdr_enabled {
        summary.hdr_enabled = enabled;
    }
    if let Some(mode) = outcome.switched_mode {
        let (w, h) = mode.size();
        summary.width = u32::from(w);
        summary.height = u32::from(h);
        summary.refresh_mhz = u32::try_from(mode_refresh_mhz(&mode).max(1_000)).unwrap_or(60_000);
    }
    if let Err(err) = rt.state.reconfigure_output(output_id, summary) {
        warn!(
            ?output_id,
            connector = %disc.name,
            error = %err,
            "failed to update OutputRegistry after connector mode/EDID refresh"
        );
    }
    rt.state.sync_output_calibration_edid(
        output_id,
        disc.edid_hdr_caps.chromaticity,
        outcome.dropped_hdr_to_sdr,
    );
    if outcome.dropped_hdr_to_sdr
        && rt
            .state
            .pending_display_confirmations
            .remove(&output_id)
            .is_some()
    {
        rt.state
            .queue_hdr_revert_event(disc.name.clone(), 0, String::new());
    }
    if outcome.notify_cm_changed {
        rt.state.notify_color_management_output_changed(output_id);
    }
}

fn reconcile_disabled_slots(
    rt: &mut DrmRuntime,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> Vec<OutputId> {
    let (demote, rescue) = classify_all_disabled_slots(rt, connected_by_handle, allocated_map);
    for (slot_id, disc) in demote {
        demote_disabled_slot_to_overflow(rt, slot_id, disc);
    }
    for &slot_id in &rescue {
        rescue_disabled_slot_in_place(rt, slot_id);
    }
    rescue
}

fn classify_all_disabled_slots(
    rt: &DrmRuntime,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> (Vec<(OutputId, DiscoveredConnector)>, Vec<OutputId>) {
    let mut demote = Vec::new();
    let mut rescue = Vec::new();
    for (&slot_id, slot) in rt.outputs.iter().filter(|(_, slot)| !slot.enabled) {
        match classify_disabled_slot_reconcile_action(slot.connector, slot.crtc, allocated_map) {
            DisabledSlotReconcileAction::DemoteToOverflow => {
                if let Some(&disc) = connected_by_handle.get(&slot.connector) {
                    demote.push((slot_id, disc.clone()));
                }
            }
            DisabledSlotReconcileAction::RescueInPlace => rescue.push(slot_id),
            DisabledSlotReconcileAction::KeepDisabled => {}
        }
    }
    (demote, rescue)
}

fn demote_disabled_slot_to_overflow(
    rt: &mut DrmRuntime,
    slot_id: OutputId,
    disc: DiscoveredConnector,
) {
    let Some(mut slot) = rt.outputs.remove(&slot_id) else {
        return;
    };
    let overlay_dones = std::mem::take(&mut slot.pending_overlay_frame_dones);
    slot.hw_cursor.release();
    slot.ctm.reset(&rt.drm, slot.crtc);
    slot.gamma.reset(&rt.drm, slot.crtc);
    if rt.session_active {
        clear_slot_crtc_atomic(&rt.drm, &mut slot, true);
    } else {
        slot.hdr.destroy_active_blob(&rt.drm);
    }
    rt.dpms.unregister_output(&slot.name);
    rt.crtc_to_output.remove(&slot.crtc);
    drop(slot);
    flush_overlay_frame_dones(&rt.state, overlay_dones);
    rt.state.set_output_gamma_size(slot_id, 0);
    rt.state.set_output_hdr_active(slot_id, false);
    rt.overflow_connectors.insert(slot_id, disc);
}

fn rescue_disabled_slot_in_place(rt: &mut DrmRuntime, slot_id: OutputId) {
    let mut gamma_size = 0_u32;
    let managed_hdr_req = rt
        .state
        .outputs
        .get(slot_id)
        .is_some_and(|m| m.info.hdr_enabled);
    let serial = rt
        .state
        .outputs
        .get(slot_id)
        .and_then(|m| (!m.info.serial.trim().is_empty()).then_some(m.info.serial.as_str()));
    let connector_name = rt
        .outputs
        .get(&slot_id)
        .map(|s| s.name.clone())
        .unwrap_or_default();
    let force_hdr_capable = rt
        .state
        .hdr_store
        .output_config_for(&connector_name, serial)
        .is_some_and(|c| c.force_hdr_capable);
    let vulkan_modifiers = rt.panel_host.context().drm_format_modifiers().to_vec();
    let supports_dmabuf_export = rt.panel_host.context().supports_dmabuf_export();
    let is_atomic = rt.drm.is_atomic();
    let mut rescued_hdr = false;
    let mut rescued_can_hdr = false;

    if let Some(slot) = rt.outputs.get_mut(&slot_id) {
        slot.enabled = true;
        slot.dpms_off = false;
        slot.session_lock_frame_pending = false;
        rescued_can_hdr = slot_is_hdr_capable(
            slot,
            is_atomic,
            supports_dmabuf_export,
            &vulkan_modifiers,
            force_hdr_capable,
        );
        let mut next_hdr = managed_hdr_req && rescued_can_hdr;
        if !scanout_polarity_matches(slot.scanout_config.fourcc, next_hdr) {
            next_hdr = rebuild_slot_swapchain_with_sdr_fallback(
                slot,
                &rt.gbm,
                &vulkan_modifiers,
                supports_dmabuf_export,
                next_hdr,
            );
            slot.scanout_swapchain.clear();
            slot.backdrop_blur.invalidate();
            let _ = rt
                .scene
                .compositor
                .evict_cached_backdrops_for_output(slot_id.0);
        }
        if !next_hdr {
            slot.hdr_scene_target = None;
        }
        slot.hdr_enabled = next_hdr;
        slot.hdr_needs_modeset_commit = next_hdr;
        rescued_hdr = next_hdr;

        slot.hw_cursor.reinitialize();
        slot.current_frame = None;
        slot.pending_frame = None;
        slot.vblank_pending = false;
        slot.scheduler.reset_vblank_phase();
        slot.vrr.reset_committed_state();
        slot.last_frame_direct_scanout = false;
        slot.clear_async_flip_state();
        slot.last_direct_scanout_format = None;
        slot.rejected_async_flip_formats.clear();
        slot.primary_plane_has_damage_clips = false;
        slot.damage_tracker.invalidate_full();
        slot.busy_retry_at = None;
        slot.kms_error_escalation.reset();
        slot.last_night_light_sync = None;
        slot.first_frame = true;
        slot.needs_redraw = true;
        gamma_size = slot.gamma.gamma_size();
        info!(
            output_id = ?slot_id,
            connector = %slot.name,
            crtc = ?slot.crtc,
            hdr_enabled = rescued_hdr,
            "rescued previously disabled DRM output slot after last active display disconnected"
        );
    }
    finalize_rescued_slot_registry(rt, slot_id, (gamma_size, rescued_can_hdr, rescued_hdr));
}

fn finalize_rescued_slot_registry(
    rt: &mut DrmRuntime,
    slot_id: OutputId,
    state: (u32, bool, bool),
) {
    let (gamma_size, rescued_can_hdr, rescued_hdr) = state;
    if let Some(mut summary) = rt.state.outputs.get(slot_id).map(|m| m.info.clone()) {
        summary.enabled = true;
        summary.vrr_active = false;
        summary.hdr_capable = rescued_can_hdr;
        summary.hdr_enabled = rescued_hdr;
        if let Err(err) = rt.state.reconfigure_output(slot_id, summary) {
            warn!(
                output_id = ?slot_id,
                error = %err,
                "failed to re-enable rescued DRM output in OutputRegistry"
            );
        }
    }
    rt.state.set_output_gamma_size(slot_id, gamma_size);
    rt.state.set_output_hdr_active(slot_id, rescued_hdr);
    reload_slot_calibration(rt, slot_id);
}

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

fn resolve_connector_defaults(
    rt: &DrmRuntime,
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
        driver_async_capable: rt.async_flip_caps.supports_for_surface(!rt.drm.is_atomic()),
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

fn promote_overflow_connectors(
    rt: &mut DrmRuntime,
    connected_by_handle: &HashMap<connector::Handle, &DiscoveredConnector>,
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> Vec<OutputId> {
    let promotable: Vec<(OutputId, crtc::Handle, DiscoveredConnector)> = rt
        .overflow_connectors
        .iter()
        .filter_map(|(&output_id, old_disc)| {
            let disc = connected_by_handle.get(&old_disc.connector).copied()?;
            let crtc_handle = allocated_map.get(&disc.connector).copied()?;
            Some((output_id, crtc_handle, disc.clone()))
        })
        .collect();
    let mut promoted_ids = Vec::new();
    for (output_id, crtc_handle, disc) in promotable {
        if promote_single_overflow_connector(rt, output_id, crtc_handle, &disc) {
            promoted_ids.push(output_id);
        }
    }
    promoted_ids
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
    if let Some(mode) = super::modes::find_matching_drm_mode(
        &disc.available_modes,
        super::modes::ModeMatchQuery {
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

fn promote_single_overflow_connector(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    crtc_handle: crtc::Handle,
    disc: &DiscoveredConnector,
) -> bool {
    let mut defs = resolve_connector_defaults(rt, disc);
    apply_live_registry_defaults(rt, output_id, disc, &mut defs);
    let mut summary =
        build_output_summary_for_connector(disc, summary_spec_from_defaults(&defs, true, false));
    let slot_res = create_drm_output_slot(
        OutputSlotDevices {
            drm: &mut rt.drm,
            drm_fd: &rt.drm_fd,
            gbm: &rt.gbm,
            vulkan_ctx: rt.panel_host.context(),
        },
        OutputSlotBuildSpec {
            output_id,
            disc,
            crtc_handle,
            mode: defs.mode,
            scale_120: defs.scale_120,
            transform: defs.transform,
            mirror_of: None,
            tearing_policy: defs.tearing_policy,
            vrr_mode: defs.vrr_mode,
            hdr_enabled: defs.hdr_enabled,
            force_hdr_capable: defs.force_hdr_capable,
        },
        false,
    );
    match slot_res {
        Ok(mut slot) => {
            rt.overflow_connectors.remove(&output_id);
            let can_hdr = slot_is_hdr_capable(
                &slot,
                rt.drm.is_atomic(),
                rt.panel_host.context().supports_dmabuf_export(),
                rt.panel_host.context().drm_format_modifiers(),
                defs.force_hdr_capable,
            );
            summary.async_flip_capable = slot.async_flip_capable(rt.async_flip_caps);
            summary.hdr_capable = can_hdr;
            summary.hdr_enabled = slot.hdr_enabled;
            if let Err(err) = rt.state.reconfigure_output(output_id, summary) {
                warn!(
                    ?output_id,
                    connector = %disc.name,
                    error = %err,
                    "failed to enable promoted DRM output in OutputRegistry"
                );
            }
            slot.mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
            rt.state
                .set_output_gamma_size(output_id, slot.gamma.gamma_size());
            rt.state.set_output_hdr_active(output_id, slot.hdr_enabled);
            let _ = rt.state.set_output_vrr_state(
                output_id,
                slot.vrr.is_capable(),
                slot.vrr.is_active(),
            );
            rt.crtc_to_output.insert(crtc_handle, output_id);
            rt.outputs.insert(output_id, slot);
            reload_slot_calibration(rt, output_id);
            info!(
                ?output_id,
                connector = %disc.name,
                ?crtc_handle,
                "promoted previously CRTC-starved DRM display onto newly available CRTC"
            );
            true
        }
        Err(err) => {
            warn!(
                ?output_id,
                connector = %disc.name,
                ?crtc_handle,
                error = %err,
                "failed to promote overflow DRM connector onto free CRTC"
            );
            false
        }
    }
}

fn initialize_new_connectors(
    rt: &mut DrmRuntime,
    discovered: &[DiscoveredConnector],
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> Vec<OutputId> {
    let known_connectors: HashSet<connector::Handle> = rt
        .outputs
        .values()
        .map(|s| s.connector)
        .chain(rt.overflow_connectors.values().map(|d| d.connector))
        .collect();

    let mut attached_ids = Vec::new();
    for disc in discovered {
        if known_connectors.contains(&disc.connector) {
            continue;
        }
        let defs = resolve_connector_defaults(rt, disc);
        if let Some(&crtc_handle) = allocated_map.get(&disc.connector) {
            if let Some(output_id) = attach_new_active_connector(rt, disc, crtc_handle, &defs) {
                attached_ids.push(output_id);
            }
        } else {
            register_new_overflow_connector(
                rt,
                disc,
                &defs,
                (discovered.len(), allocated_map.len()),
            );
        }
    }
    attached_ids
}

fn attach_new_active_connector(
    rt: &mut DrmRuntime,
    disc: &DiscoveredConnector,
    crtc_handle: crtc::Handle,
    defs: &ResolvedConnectorDefaults,
) -> Option<OutputId> {
    let summary = build_output_summary_for_connector(
        disc,
        summary_spec_from_defaults(defs, true, rt.outputs.is_empty()),
    );
    let output_id = rt
        .state
        .add_output_with_identity(summary, disc.monitor_identity.clone());
    rt.state
        .color_management
        .set_output_edid_primaries(output_id, disc.edid_hdr_caps.chromaticity);
    rt.state.reload_workspace_layouts();
    let mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
    let slot_res = create_drm_output_slot(
        OutputSlotDevices {
            drm: &mut rt.drm,
            drm_fd: &rt.drm_fd,
            gbm: &rt.gbm,
            vulkan_ctx: rt.panel_host.context(),
        },
        OutputSlotBuildSpec {
            output_id,
            disc,
            crtc_handle,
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
    );
    match slot_res {
        Ok(slot) => {
            finish_hotplugged_slot(rt, (defs.x, defs.y), defs.force_hdr_capable, slot);
            Some(output_id)
        }
        Err(err) => {
            warn!(
                ?output_id,
                connector = %disc.name,
                ?crtc_handle,
                error = %err,
                "failed to initialize hotplugged DRM output; leaving disabled"
            );
            disable_failed_hotplug_output(rt, output_id, disc);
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
    let output_id = slot.output_id;
    let crtc_handle = slot.crtc;
    let slot_async_capable = slot.async_flip_capable(rt.async_flip_caps);
    let can_hdr = slot_is_hdr_capable(
        &slot,
        rt.drm.is_atomic(),
        rt.panel_host.context().supports_dmabuf_export(),
        rt.panel_host.context().drm_format_modifiers(),
        force_hdr_capable,
    );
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
    rt.crtc_to_output.insert(crtc_handle, output_id);
    rt.outputs.insert(output_id, slot);
    reload_slot_calibration(rt, output_id);
}

fn disable_failed_hotplug_output(
    rt: &mut DrmRuntime,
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
    rt.overflow_connectors.insert(output_id, disc.clone());
}

fn register_new_overflow_connector(
    rt: &mut DrmRuntime,
    disc: &DiscoveredConnector,
    defs: &ResolvedConnectorDefaults,
    counts: (usize, usize),
) {
    if !defs.explicitly_disabled {
        warn!(
            connector = %disc.name,
            connected_outputs = counts.0,
            allocated_crtcs = counts.1,
            "DRM CRTC starvation on hotplug: leaving overflow display disabled in OutputRegistry"
        );
    }
    let mut summary =
        build_output_summary_for_connector(disc, summary_spec_from_defaults(defs, false, false));
    summary.hdr_capable = overflow_connector_is_hdr_capable(rt, disc, defs.force_hdr_capable);
    let output_id = rt
        .state
        .add_output_with_identity(summary, disc.monitor_identity.clone());
    rt.state
        .color_management
        .set_output_edid_primaries(output_id, disc.edid_hdr_caps.chromaticity);
    rt.state.set_output_gamma_size(output_id, 0);
    rt.state.set_output_hdr_active(output_id, false);
    rt.overflow_connectors.insert(output_id, disc.clone());
}

fn finalize_reconciled_outputs(
    rt: &mut DrmRuntime,
    activated_slot_ids: &[OutputId],
    preserve_dpms_off: bool,
) {
    if !rt.outputs.is_empty() {
        rt.last_empty_output_reprobe = None;
    }
    sync_reconciled_slot_dpms_and_mirrors(rt);
    apply_reconciled_clamshell_policy(rt, preserve_dpms_off);
    power_on_non_suppressed_reconciled_slots(rt, activated_slot_ids, preserve_dpms_off);
    if !preserve_dpms_off
        && !activated_slot_ids.is_empty()
        && rt.outputs.values().any(DrmOutputSlot::is_active)
        && !rt.state.core.is_dpms_on()
    {
        sync_core_dpms_mode(rt, DpmsMode::On);
    }
    refresh_drm_validator_snapshot(rt);
    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.state.sync_cursor_output_membership();
    rt.state.sync_output_management();
    rt.state.sync_xwayland_scale();
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
    rt.state.push_shell_state_snapshot();
}

fn power_on_non_suppressed_reconciled_slots(
    rt: &mut DrmRuntime,
    activated_slot_ids: &[OutputId],
    preserve_dpms_off: bool,
) {
    if preserve_dpms_off {
        let now = Instant::now();
        for &output_id in activated_slot_ids {
            if let Some(slot) = rt.outputs.get_mut(&output_id) {
                slot.dpms_off = true;
                slot.needs_redraw = false;
                rt.dpms
                    .mark_output_state(&slot.name, OutputPowerState::Off, now);
            }
        }
        return;
    }
    if !rt.session_active {
        return;
    }
    for &output_id in activated_slot_ids {
        let is_active = rt
            .outputs
            .get(&output_id)
            .is_some_and(DrmOutputSlot::is_active);
        if !is_active {
            continue;
        }
        let _ = rt.state.set_output_powered_for_lock(output_id, true);
        if let Some(slot) = rt.outputs.get(&output_id)
            && let Err(err) =
                slot.dpms_prop
                    .set_power(&rt.drm, slot.connector, OutputPowerState::On)
        {
            debug!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                error = %err,
                "best-effort DRM connector DPMS=On property update failed after reconciliation"
            );
        }
    }
}

fn sync_reconciled_slot_dpms_and_mirrors(rt: &mut DrmRuntime) {
    let mut unmirrored_hdr_ids: Vec<(OutputId, bool)> = Vec::new();
    for (&output_id, slot) in &mut rt.outputs {
        let was_mirror = slot.mirror_of.is_some();
        let next_mirror = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
        slot.mirror_of = next_mirror;
        if was_mirror && next_mirror.is_none() && slot.hdr_enabled {
            unmirrored_hdr_ids.push((output_id, slot.hdr_enabled));
        }
        if slot.enabled {
            let power_state = if slot.dpms_off {
                OutputPowerState::Off
            } else {
                OutputPowerState::On
            };
            rt.dpms.register_output(&slot.name, power_state);
        } else {
            rt.dpms.unregister_output(&slot.name);
        }
        if slot.is_active() {
            slot.needs_redraw = true;
            slot.last_night_light_sync = None;
        }
    }
    for (output_id, hdr_enabled) in unmirrored_hdr_ids {
        rt.state.set_output_hdr_active(output_id, hdr_enabled);
    }
}

fn apply_reconciled_clamshell_policy(rt: &mut DrmRuntime, preserve_dpms_off: bool) {
    if preserve_dpms_off || !rt.session_active {
        return;
    }
    let has_external = has_enabled_external_display(rt);
    if should_keep_internal_clamshell_off(
        rt.dpms.is_lid_closed(),
        rt.lock_policy.lid_close_action,
        has_external,
    ) {
        let _ = power_off_drm_slots(rt, true, None, Instant::now());
        disable_internal_panels_for_clamshell(rt);
    } else if !rt.dpms.is_lid_closed() || !has_external {
        restore_clamshell_disabled_panels(rt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_summary() -> OutputSummary {
        OutputSummary {
            name: "DP-1".to_owned(),
            make: "DEL".to_owned(),
            model: "AW3225QF".to_owned(),
            serial: "SN1234".to_owned(),
            description: "DEL AW3225QF (DP-1)".to_owned(),
            physical_width_mm: 597,
            physical_height_mm: 336,
            ..OutputSummary::default()
        }
    }

    fn meta_with_caps<'a>(
        summary: &'a OutputSummary,
        edid_hdr_caps: &'a EdidHdrCapabilities,
    ) -> ConnectorMetadata<'a> {
        ConnectorMetadata {
            make: &summary.make,
            model: &summary.model,
            serial: &summary.serial,
            description: &summary.description,
            physical_width_mm: summary.physical_width_mm,
            physical_height_mm: summary.physical_height_mm,
            edid_hdr_caps,
        }
    }

    #[test]
    fn output_metadata_changed_detects_edid_hdr_caps_only_change() {
        let summary = test_summary();
        let sdr_caps = EdidHdrCapabilities::default();
        let hdr_caps = EdidHdrCapabilities {
            color_bit_depth: Some(10),
            supports_bt2020_rgb: true,
            supports_pq_st2084: true,
            supports_static_metadata_type1: true,
            max_luminance_cv: Some(139),
            ..EdidHdrCapabilities::default()
        };

        assert!(!output_metadata_changed(
            &summary,
            &sdr_caps,
            meta_with_caps(&summary, &sdr_caps)
        ));
        assert!(output_metadata_changed(
            &summary,
            &sdr_caps,
            meta_with_caps(&summary, &hdr_caps)
        ));

        let mut updated_lum = hdr_caps.clone();
        updated_lum.max_luminance_cv = Some(96);
        assert!(output_metadata_changed(
            &summary,
            &hdr_caps,
            meta_with_caps(&summary, &updated_lum)
        ));
    }
}
