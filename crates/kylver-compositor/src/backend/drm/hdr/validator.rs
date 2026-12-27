// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::OutputId;
use kylver_gpu::{DrmFormatModifier, ScanoutFormatModifier};
use kylver_tokens::hdr::OutputBpc;
use smithay::{
    backend::{
        allocator::{
            Allocator, Fourcc,
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags},
        },
        drm::{
            DrmDeviceFd, DrmNode,
            gbm::{GbmFramebuffer, framebuffer_from_bo},
        },
    },
    reexports::drm::control::{
        AtomicCommitFlags, Device as ControlDevice, Mode, atomic::AtomicModeReq, connector, crtc,
        dumbbuffer::DumbBuffer, framebuffer, plane, property,
    },
    utils::Transform,
};

use crate::{monitors::PendingOutputChange, output_management::OutputConfigValidator};

use super::super::{
    connectors::DiscoveredConnector,
    formats::{ScanoutFormatSelection, negotiate_scanout_format_for_hdr},
    hdr::{
        CrtcAtomicProps, DrmHdrController, HDR_OUTPUT_METADATA_LEN, HdrCapabilityInputs,
        PlaneAtomicProps, ProbedHdrProps, ScopedPropertyBlob, is_io_error_busy,
        overlay_planes_attached_to_crtc,
    },
    modes::{ModeMatchQuery, find_matching_drm_mode},
    runtime::DrmRuntime,
};

const DRM_PLANE_TYPE_PRIMARY: u64 = 1;

#[derive(Debug, Clone)]
pub(in crate::backend::drm) struct ValidatorActiveSlot {
    pub(in crate::backend::drm) output_id: OutputId,
    pub(in crate::backend::drm) name: String,
    pub(in crate::backend::drm) connector: connector::Handle,
    pub(in crate::backend::drm) crtc: crtc::Handle,
    pub(in crate::backend::drm) primary_plane: plane::Handle,
    pub(in crate::backend::drm) cursor_plane: Option<plane::Handle>,
    pub(in crate::backend::drm) overlay_planes: Vec<plane::Handle>,
    pub(in crate::backend::drm) primary_plane_formats: Vec<ScanoutFormatModifier>,
    pub(in crate::backend::drm) available_modes: Vec<Mode>,
    pub(in crate::backend::drm) current_mode: Mode,
    pub(in crate::backend::drm) hdr_props: ProbedHdrProps,
    pub(in crate::backend::drm) edid_is_hdr_capable: bool,
    pub(in crate::backend::drm) output_bpc: OutputBpc,
    pub(in crate::backend::drm) hdr_metadata_bytes: [u8; HDR_OUTPUT_METADATA_LEN],
    pub(in crate::backend::drm) enabled: bool,
}

#[derive(Debug, Clone)]
pub(in crate::backend::drm) struct ValidatorOverflowConnector {
    pub(in crate::backend::drm) output_id: OutputId,
    pub(in crate::backend::drm) name: String,
    pub(in crate::backend::drm) connector: connector::Handle,
    pub(in crate::backend::drm) possible_crtcs: Vec<crtc::Handle>,
    pub(in crate::backend::drm) available_modes: Vec<Mode>,
    pub(in crate::backend::drm) preferred_mode: Option<Mode>,
    pub(in crate::backend::drm) hdr_props: ProbedHdrProps,
    pub(in crate::backend::drm) edid_is_hdr_capable: bool,
    pub(in crate::backend::drm) output_bpc: OutputBpc,
    pub(in crate::backend::drm) hdr_metadata_bytes: [u8; HDR_OUTPUT_METADATA_LEN],
}

pub(in crate::backend::drm) use super::validator_snapshot::{
    DrmGpuValidatorEntry, DrmValidatorSnapshot, SharedDrmValidatorSnapshot,
    build_drm_hdr_capability_resolver, compute_slot_hdr_metadata_config,
    evict_gpu_from_validator_snapshot, refresh_drm_validator_snapshot,
};

struct ScopedDumbBuffer<'a> {
    drm_fd: &'a DrmDeviceFd,
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
}

impl<'a> ScopedDumbBuffer<'a> {
    fn create(drm_fd: &'a DrmDeviceFd, size: (u32, u32)) -> Result<Self, String> {
        let buffer = drm_fd
            .create_dumb_buffer(size, Fourcc::Xrgb8888, 32)
            .map_err(|err| format!("failed to allocate validation dumb buffer: {err}"))?;
        let fb = match ControlDevice::add_framebuffer(drm_fd, &buffer, 24, 32) {
            Ok(fb) => fb,
            Err(err) => {
                let _ = drm_fd.destroy_dumb_buffer(buffer);
                return Err(format!(
                    "failed to register validation dumb framebuffer: {err}"
                ));
            }
        };
        Ok(Self { drm_fd, buffer, fb })
    }

    const fn fb(&self) -> framebuffer::Handle {
        self.fb
    }
}

impl Drop for ScopedDumbBuffer<'_> {
    fn drop(&mut self) {
        let _ = self.drm_fd.destroy_framebuffer(self.fb);
        let _ = self.drm_fd.destroy_dumb_buffer(self.buffer);
    }
}

struct TempValidationResources<'a> {
    gbm_fbs: Vec<GbmFramebuffer>,
    gbm_bos: Vec<GbmBuffer>,
    dumb_fbs: Vec<ScopedDumbBuffer<'a>>,
    blobs: Vec<ScopedPropertyBlob<'a, DrmDeviceFd>>,
}

impl<'a> TempValidationResources<'a> {
    const fn new() -> Self {
        Self {
            gbm_fbs: Vec::new(),
            gbm_bos: Vec::new(),
            dumb_fbs: Vec::new(),
            blobs: Vec::new(),
        }
    }
}

fn precheck_hdr_change_allowed(
    snap: &DrmValidatorSnapshot,
    is_secondary_or_dumb: bool,
    change: &PendingOutputChange,
) -> Result<(), String> {
    if !change.enabled || !change.hdr {
        return Ok(());
    }
    if is_secondary_or_dumb {
        return Err(format!(
            "cannot enable HDR on `{}`: secondary or dumb-only GPU uses SDR CPU fallback",
            change.name
        ));
    }
    if !snap.supports_dmabuf_export {
        return Err(format!(
            "cannot enable HDR on `{}`: Vulkan DMA-BUF export is unavailable",
            change.name
        ));
    }
    Ok(())
}

pub(in crate::backend::drm) fn precheck_validator_changes(
    snap: &DrmValidatorSnapshot,
    is_atomic: bool,
    is_secondary_or_dumb: bool,
    changes: &[PendingOutputChange],
) -> Result<bool, String> {
    if !is_atomic {
        if let Some(hdr_head) = changes.iter().find(|c| c.hdr) {
            return Err(format!(
                "cannot enable HDR on `{}`: atomic KMS is required",
                hdr_head.name
            ));
        }
        return Ok(false);
    }
    for change in changes {
        precheck_hdr_change_allowed(snap, is_secondary_or_dumb, change)?;
    }
    if !snap.session_active {
        return Err(
            "cannot validate display configuration while session VT is inactive".to_owned(),
        );
    }
    Ok(true)
}

pub(in crate::backend::drm) fn order_validation_changes(
    changes: &[PendingOutputChange],
) -> (Vec<&PendingOutputChange>, Vec<&PendingOutputChange>) {
    let mut disables = Vec::new();
    let mut enables = Vec::new();
    for change in changes {
        if change.enabled {
            enables.push(change);
        } else {
            disables.push(change);
        }
    }
    (disables, enables)
}

pub(in crate::backend::drm) fn seed_occupied_crtc_handles(
    slots: &[(&str, crtc::Handle, bool)],
    disables: &[&PendingOutputChange],
    enables: &[&PendingOutputChange],
) -> HashSet<crtc::Handle> {
    let mut occupied: HashSet<crtc::Handle> = slots
        .iter()
        .filter(|(name, _, enabled)| *enabled || enables.iter().any(|c| c.name == *name))
        .map(|(_, crtc, _)| *crtc)
        .collect();
    for change in disables {
        if let Some((name, crtc, _)) = slots.iter().find(|(name, _, _)| *name == change.name)
            && !enables.iter().any(|c| c.name == *name)
        {
            occupied.remove(crtc);
        }
    }
    occupied
}

pub(in crate::backend::drm) fn seed_occupied_crtcs(
    active_slots: &[ValidatorActiveSlot],
    disables: &[&PendingOutputChange],
    enables: &[&PendingOutputChange],
) -> HashSet<crtc::Handle> {
    let tuples: Vec<(&str, crtc::Handle, bool)> = active_slots
        .iter()
        .map(|s| (s.name.as_str(), s.crtc, s.enabled))
        .collect();
    seed_occupied_crtc_handles(&tuples, disables, enables)
}

pub(in crate::backend::drm) fn build_drm_output_validator(
    snapshot: SharedDrmValidatorSnapshot,
) -> OutputConfigValidator {
    Box::new(move |changes| {
        let snap = snapshot.borrow();
        validate_changes_with_snapshot(&snap, changes)
    })
}

fn validate_changes_with_snapshot(
    snap: &DrmValidatorSnapshot,
    changes: &[PendingOutputChange],
) -> Result<(), String> {
    if changes.is_empty() {
        return Ok(());
    }

    let mut grouped: HashMap<DrmNode, Vec<PendingOutputChange>> = HashMap::new();
    for change in changes {
        if let Some(node) = snap.find_gpu_for_output(&change.name) {
            grouped.entry(node).or_default().push(change.clone());
        }
    }

    for (node, gpu_changes) in &grouped {
        let Some(entry) = snap.gpus.get(node) else {
            continue;
        };
        let is_secondary_or_dumb = !snap.is_primary_gpu(*node) || entry.gbm.is_none();
        validate_single_gpu_changes(snap, entry, is_secondary_or_dumb, gpu_changes)?;
    }
    Ok(())
}

fn validate_single_gpu_changes(
    snap: &DrmValidatorSnapshot,
    entry: &DrmGpuValidatorEntry,
    is_secondary_or_dumb: bool,
    changes: &[PendingOutputChange],
) -> Result<(), String> {
    if !precheck_validator_changes(snap, entry.is_atomic, is_secondary_or_dumb, changes)? {
        return Ok(());
    }
    let drm_fd = &entry.drm_fd;
    let (disables, enables) = order_validation_changes(changes);
    let mut req = AtomicModeReq::new();
    let mut resources = TempValidationResources::new();
    let mut occupied_crtcs = seed_occupied_crtcs(&entry.active_slots, &disables, &enables);
    let active_by_name: HashMap<&str, &ValidatorActiveSlot> = entry
        .active_slots
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let overflow_by_name: HashMap<&str, &ValidatorOverflowConnector> = entry
        .overflow_connectors
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();

    for change in disables {
        if let Some(slot) = active_by_name.get(change.name.as_str()) {
            add_disable_slot_to_req(drm_fd, &mut req, slot);
        }
    }

    let mut allocator = entry.gbm.as_ref().map(|gbm| {
        GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        )
    });
    let mut ctx = EnableChangeContext {
        drm_fd,
        allocator: allocator.as_mut(),
        snap,
        active_by_name: &active_by_name,
        overflow_by_name: &overflow_by_name,
        occupied_crtcs: &mut occupied_crtcs,
        req: &mut req,
        resources: &mut resources,
    };
    for change in enables {
        apply_enable_change_to_req(&mut ctx, change)?;
    }

    commit_test_only_with_ebusy_retry(drm_fd, req)
}

struct EnableChangeContext<'a, 'b> {
    drm_fd: &'a DrmDeviceFd,
    allocator: Option<&'b mut GbmAllocator<DrmDeviceFd>>,
    snap: &'b DrmValidatorSnapshot,
    active_by_name: &'b HashMap<&'b str, &'b ValidatorActiveSlot>,
    overflow_by_name: &'b HashMap<&'b str, &'b ValidatorOverflowConnector>,
    occupied_crtcs: &'b mut HashSet<crtc::Handle>,
    req: &'b mut AtomicModeReq,
    resources: &'b mut TempValidationResources<'a>,
}

fn apply_enable_change_to_req(
    ctx: &mut EnableChangeContext<'_, '_>,
    change: &PendingOutputChange,
) -> Result<(), String> {
    if let Some(slot) = ctx.active_by_name.get(change.name.as_str()) {
        add_enable_active_slot_to_req(
            ctx.drm_fd,
            ctx.allocator.as_deref_mut(),
            ctx.snap,
            slot,
            change,
            ctx.req,
            ctx.resources,
        )?;
        ctx.occupied_crtcs.insert(slot.crtc);
    } else if let Some(overflow) = ctx.overflow_by_name.get(change.name.as_str()) {
        let claimed_crtc = add_enable_overflow_to_req(
            ctx.drm_fd,
            ctx.allocator.as_deref_mut(),
            ctx.snap,
            overflow,
            change,
            ctx.occupied_crtcs,
            ctx.req,
            ctx.resources,
        )?;
        ctx.occupied_crtcs.insert(claimed_crtc);
    }
    Ok(())
}

fn add_disable_slot_to_req(
    drm_fd: &DrmDeviceFd,
    req: &mut AtomicModeReq,
    slot: &ValidatorActiveSlot,
) {
    PlaneAtomicProps::probe(drm_fd, slot.primary_plane).add_detach(req, slot.primary_plane);
    if let Some(cursor_plane) = slot.cursor_plane {
        PlaneAtomicProps::probe(drm_fd, cursor_plane).add_detach(req, cursor_plane);
    }
    for overlay in overlay_planes_attached_to_crtc(drm_fd, &slot.overlay_planes, slot.crtc) {
        PlaneAtomicProps::probe(drm_fd, overlay).add_detach(req, overlay);
    }
    if let Some(conn_crtc_prop) = slot.hdr_props.crtc_id_prop {
        req.add_property(slot.connector, conn_crtc_prop, property::Value::CRTC(None));
    }
    slot.hdr_props.add_reset_props(req, slot.connector);
    CrtcAtomicProps::probe(drm_fd, slot.crtc).add_disable(req, slot.crtc);
}

fn add_enable_active_slot_to_req<'a>(
    drm_fd: &'a DrmDeviceFd,
    allocator: Option<&mut GbmAllocator<DrmDeviceFd>>,
    snap: &DrmValidatorSnapshot,
    slot: &ValidatorActiveSlot,
    change: &PendingOutputChange,
    req: &mut AtomicModeReq,
    resources: &mut TempValidationResources<'a>,
) -> Result<(), String> {
    if change.hdr && !slot.hdr_props.is_supported() {
        return Err(format!(
            "cannot enable HDR on `{}`: connector lacks required BT2020_RGB/HDR_OUTPUT_METADATA properties",
            slot.name
        ));
    }
    let target_mode = resolve_change_mode(&slot.available_modes, slot.current_mode, change);
    let selection = negotiate_scanout_format_for_hdr(
        &slot.primary_plane_formats,
        &snap.vulkan_modifiers,
        snap.supports_dmabuf_export,
        change.hdr,
    )
    .ok_or_else(|| {
        format!(
            "cannot enable HDR on `{}`: no shared 10-bit PQ scanout format available",
            slot.name
        )
    })?;
    let (w, h) = target_mode.size();
    let fb = allocate_validation_fb(
        drm_fd,
        allocator,
        (u32::from(w), u32::from(h)),
        &selection,
        change.hdr,
        snap.supports_dmabuf_export,
        resources,
    )?;

    attach_validation_head(
        drm_fd,
        ValidationHeadParams {
            connector: slot.connector,
            crtc: slot.crtc,
            primary_plane: slot.primary_plane,
            cursor_plane: slot.cursor_plane,
            overlay_planes: &slot.overlay_planes,
            hdr_props: &slot.hdr_props,
            output_bpc: slot.output_bpc,
            hdr_metadata_bytes: slot.hdr_metadata_bytes,
            mode: target_mode,
            fb,
            hdr_enabled: change.hdr,
        },
        req,
        resources,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "overflow validator tentatively claims a freed CRTC and primary plane in one atomic request"
)]
fn add_enable_overflow_to_req<'a>(
    drm_fd: &'a DrmDeviceFd,
    allocator: Option<&mut GbmAllocator<DrmDeviceFd>>,
    snap: &DrmValidatorSnapshot,
    overflow: &ValidatorOverflowConnector,
    change: &PendingOutputChange,
    occupied_crtcs: &HashSet<crtc::Handle>,
    req: &mut AtomicModeReq,
    resources: &mut TempValidationResources<'a>,
) -> Result<crtc::Handle, String> {
    if change.hdr && !overflow.hdr_props.is_supported() {
        return Err(format!(
            "cannot enable HDR on `{}`: connector lacks required BT2020_RGB/HDR_OUTPUT_METADATA properties",
            overflow.name
        ));
    }
    let crtc = overflow
        .possible_crtcs
        .iter()
        .copied()
        .find(|c| !occupied_crtcs.contains(c))
        .ok_or_else(|| {
            format!(
                "no free CRTC available to enable `{}` in requested display layout",
                overflow.name
            )
        })?;
    let (primary_plane, primary_formats) = find_primary_plane_for_crtc(drm_fd, crtc)
        .ok_or_else(|| format!("no compatible primary plane found for CRTC {crtc:?}"))?;
    let target_mode = resolve_overflow_target_mode(overflow, change)?;
    let selection = negotiate_scanout_format_for_hdr(
        &primary_formats,
        &snap.vulkan_modifiers,
        snap.supports_dmabuf_export,
        change.hdr,
    )
    .ok_or_else(|| {
        format!(
            "cannot enable HDR on `{}`: no shared 10-bit PQ scanout format available",
            overflow.name
        )
    })?;
    let (w, h) = target_mode.size();
    let fb = allocate_validation_fb(
        drm_fd,
        allocator,
        (u32::from(w), u32::from(h)),
        &selection,
        change.hdr,
        snap.supports_dmabuf_export,
        resources,
    )?;

    attach_validation_head(
        drm_fd,
        ValidationHeadParams {
            connector: overflow.connector,
            crtc,
            primary_plane,
            cursor_plane: None,
            overlay_planes: &[],
            hdr_props: &overflow.hdr_props,
            output_bpc: overflow.output_bpc,
            hdr_metadata_bytes: overflow.hdr_metadata_bytes,
            mode: target_mode,
            fb,
            hdr_enabled: change.hdr,
        },
        req,
        resources,
    )?;
    Ok(crtc)
}

struct ValidationHeadParams<'a> {
    connector: connector::Handle,
    crtc: crtc::Handle,
    primary_plane: plane::Handle,
    cursor_plane: Option<plane::Handle>,
    overlay_planes: &'a [plane::Handle],
    hdr_props: &'a ProbedHdrProps,
    output_bpc: OutputBpc,
    hdr_metadata_bytes: [u8; HDR_OUTPUT_METADATA_LEN],
    mode: Mode,
    fb: framebuffer::Handle,
    hdr_enabled: bool,
}

fn attach_validation_head<'a>(
    drm_fd: &'a DrmDeviceFd,
    params: ValidationHeadParams<'_>,
    req: &mut AtomicModeReq,
    resources: &mut TempValidationResources<'a>,
) -> Result<(), String> {
    let mode_blob = ScopedPropertyBlob::create(drm_fd, &params.mode)
        .map_err(|err| format!("failed to create validation MODE_ID blob: {err}"))?;
    let mode_blob_val = mode_blob.value();
    resources.blobs.push(mode_blob);

    let crtc_props = CrtcAtomicProps::probe(drm_fd, params.crtc);
    if let Some(prop) = crtc_props.active {
        req.add_property(params.crtc, prop, property::Value::Boolean(true));
    }
    if let Some(prop) = crtc_props.mode_id {
        req.add_property(params.crtc, prop, mode_blob_val);
    }
    if let Some(prop) = crtc_props.vrr_enabled {
        req.add_property(params.crtc, prop, property::Value::Boolean(false));
    }
    if params.hdr_enabled {
        crtc_props.add_clear_color_luts(req, params.crtc);
    }

    if let Some(conn_crtc_prop) = params.hdr_props.crtc_id_prop {
        req.add_property(
            params.connector,
            conn_crtc_prop,
            property::Value::CRTC(Some(params.crtc)),
        );
    }
    if params.hdr_enabled {
        let meta_blob =
            ScopedPropertyBlob::create(drm_fd, &params.hdr_metadata_bytes).map_err(|err| {
                format!("failed to create validation HDR_OUTPUT_METADATA blob: {err}")
            })?;
        let meta_blob_id = meta_blob.id();
        resources.blobs.push(meta_blob);
        params
            .hdr_props
            .add_enable_props(req, params.connector, params.output_bpc, meta_blob_id);
    } else if params.hdr_props.has_any_hdr_prop() {
        params.hdr_props.add_reset_props(req, params.connector);
    }

    let (w, h) = params.mode.size();
    PlaneAtomicProps::probe(drm_fd, params.primary_plane).add_fullscreen_fb(
        req,
        params.primary_plane,
        params.crtc,
        params.fb,
        (u32::from(w), u32::from(h)),
        Transform::Normal,
        Some(property::Value::Blob(0)),
        None,
    );

    // Unconditionally detach cursor + CRTC-attached overlay planes on both HDR and SDR validation.
    if let Some(cursor_plane) = params.cursor_plane {
        PlaneAtomicProps::probe(drm_fd, cursor_plane).add_detach(req, cursor_plane);
    }
    for overlay in overlay_planes_attached_to_crtc(drm_fd, params.overlay_planes, params.crtc) {
        PlaneAtomicProps::probe(drm_fd, overlay).add_detach(req, overlay);
    }
    Ok(())
}

fn allocate_validation_fb<'a>(
    drm_fd: &'a DrmDeviceFd,
    allocator: Option<&mut GbmAllocator<DrmDeviceFd>>,
    size: (u32, u32),
    selection: &ScanoutFormatSelection,
    hdr_enabled: bool,
    supports_dmabuf_export: bool,
    resources: &mut TempValidationResources<'a>,
) -> Result<framebuffer::Handle, String> {
    if supports_dmabuf_export && let Some(allocator) = allocator {
        let gbm_res = allocator
            .create_buffer(size.0, size.1, selection.fourcc, &selection.modifiers)
            .map_err(|err| format!("GBM validation buffer allocation failed: {err}"))
            .and_then(|bo| {
                let fb = framebuffer_from_bo(drm_fd, &bo, selection.use_opaque)
                    .map_err(|err| format!("GBM validation framebuffer export failed: {err}"))?;
                Ok((bo, fb))
            });
        match gbm_res {
            Ok((bo, fb)) => {
                let handle = *fb.as_ref();
                resources.gbm_bos.push(bo);
                resources.gbm_fbs.push(fb);
                return Ok(handle);
            }
            Err(err) if hdr_enabled => return Err(err),
            Err(_) => {}
        }
    } else if hdr_enabled {
        return Err("HDR requires Vulkan DMA-BUF export and GBM for validation".to_owned());
    }

    let dumb = ScopedDumbBuffer::create(drm_fd, size)?;
    let handle = dumb.fb();
    resources.dumb_fbs.push(dumb);
    Ok(handle)
}

fn resolve_overflow_target_mode(
    overflow: &ValidatorOverflowConnector,
    change: &PendingOutputChange,
) -> Result<Mode, String> {
    overflow
        .preferred_mode
        .map(|fallback| resolve_change_mode(&overflow.available_modes, fallback, change))
        .ok_or_else(|| {
            format!(
                "no preferred mode recorded for overflow connector `{}`",
                overflow.name
            )
        })
}

fn resolve_change_mode(modes: &[Mode], fallback: Mode, change: &PendingOutputChange) -> Mode {
    find_matching_drm_mode(
        modes,
        ModeMatchQuery {
            width: change.width,
            height: change.height,
            refresh_mhz: Some(change.refresh_mhz),
        },
    )
    .unwrap_or(fallback)
}

fn commit_test_only_with_ebusy_retry(
    drm_fd: &DrmDeviceFd,
    req: AtomicModeReq,
) -> Result<(), String> {
    let flags = AtomicCommitFlags::TEST_ONLY | AtomicCommitFlags::ALLOW_MODESET;
    match drm_fd.atomic_commit(flags, req.clone()) {
        Ok(()) => Ok(()),
        Err(err) if is_io_error_busy(&err) => {
            drm_fd.atomic_commit(flags, req).map_err(|retry_err| {
                format!("DRM atomic display configuration rejected (busy after retry): {retry_err}")
            })
        }
        Err(err) => Err(format!(
            "DRM atomic display configuration exceeds link bandwidth or hardware limits: {err}"
        )),
    }
}

pub(in crate::backend::drm) fn find_primary_plane_for_crtc(
    drm: &impl ControlDevice,
    target_crtc: crtc::Handle,
) -> Option<(plane::Handle, Vec<ScanoutFormatModifier>)> {
    let resources = drm.resource_handles().ok()?;
    let planes = drm.plane_handles().ok()?;
    for plane_handle in planes {
        let Ok(info) = drm.get_plane(plane_handle) else {
            continue;
        };
        if !resources
            .filter_crtcs(info.possible_crtcs())
            .contains(&target_crtc)
        {
            continue;
        }
        if !is_primary_plane(drm, plane_handle) {
            continue;
        }
        let formats = collect_raw_plane_formats(drm, &info);
        return Some((plane_handle, formats));
    }
    None
}

fn is_primary_plane(drm: &impl ControlDevice, plane_handle: plane::Handle) -> bool {
    let Ok(props) = drm.get_properties(plane_handle) else {
        return false;
    };
    props.iter().any(|(&prop_handle, &raw_value)| {
        drm.get_property(prop_handle).is_ok_and(|info| {
            info.name().to_bytes() == b"type" && raw_value == DRM_PLANE_TYPE_PRIMARY
        })
    })
}

fn collect_raw_plane_formats(
    drm: &impl ControlDevice,
    info: &plane::Info,
) -> Vec<ScanoutFormatModifier> {
    let Ok(props) = drm.get_properties(info.handle()) else {
        return info
            .formats()
            .iter()
            .copied()
            .map(|code| ScanoutFormatModifier::new(code, 0))
            .collect();
    };
    for (&prop_handle, &raw_value) in props.iter() {
        let Ok(prop_info) = drm.get_property(prop_handle) else {
            continue;
        };
        if prop_info.name().to_bytes() == b"IN_FORMATS"
            && raw_value != 0
            && let Ok(blob) = drm.get_property_blob(raw_value)
        {
            let parsed = parse_in_formats_blob(&blob);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    info.formats()
        .iter()
        .copied()
        .map(|code| ScanoutFormatModifier::new(code, 0))
        .collect()
}

pub(in crate::backend::drm) fn parse_in_formats_blob(blob: &[u8]) -> Vec<ScanoutFormatModifier> {
    if blob.len() < 24 {
        return Vec::new();
    }
    let read_u32 = |off: usize| -> u32 {
        u32::from_ne_bytes([blob[off], blob[off + 1], blob[off + 2], blob[off + 3]])
    };
    let read_u64 = |off: usize| -> u64 {
        u64::from_ne_bytes([
            blob[off],
            blob[off + 1],
            blob[off + 2],
            blob[off + 3],
            blob[off + 4],
            blob[off + 5],
            blob[off + 6],
            blob[off + 7],
        ])
    };
    let count_formats = read_u32(8) as usize;
    let formats_offset = read_u32(12) as usize;
    let count_modifiers = read_u32(16) as usize;
    let modifiers_offset = read_u32(20) as usize;

    let Some(formats_end) = count_formats
        .checked_mul(4)
        .and_then(|n| formats_offset.checked_add(n))
    else {
        return Vec::new();
    };
    let Some(modifiers_end) = count_modifiers
        .checked_mul(24)
        .and_then(|n| modifiers_offset.checked_add(n))
    else {
        return Vec::new();
    };
    if formats_end > blob.len() || modifiers_end > blob.len() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for m_idx in 0..count_modifiers {
        let base = modifiers_offset + m_idx * 24;
        let formats_mask = read_u64(base);
        let bit_offset = read_u32(base + 8) as usize;
        let modifier = read_u64(base + 16);
        for bit in 0..64_usize {
            if (formats_mask & (1_u64 << bit)) == 0 {
                continue;
            }
            let fmt_idx = bit_offset + bit;
            if fmt_idx < count_formats {
                let fourcc = read_u32(formats_offset + fmt_idx * 4);
                out.push(ScanoutFormatModifier::new(fourcc, modifier));
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
pub(in crate::backend::drm) struct CrtcFreeHdrProbe<'a> {
    pub(in crate::backend::drm) is_atomic: bool,
    pub(in crate::backend::drm) supports_dmabuf_export: bool,
    pub(in crate::backend::drm) hdr_props_supported: bool,
    pub(in crate::backend::drm) edid_is_hdr_capable: bool,
    pub(in crate::backend::drm) force_hdr_capable: bool,
    pub(in crate::backend::drm) possible_crtcs: &'a [crtc::Handle],
    pub(in crate::backend::drm) vulkan_modifiers: &'a [DrmFormatModifier],
}

pub(in crate::backend::drm) fn connector_is_hdr_capable_crtc_free(
    drm: &impl ControlDevice,
    probe: CrtcFreeHdrProbe<'_>,
) -> bool {
    let has_shared_10bit_pq_format = probe.possible_crtcs.iter().any(|&crtc_handle| {
        find_primary_plane_for_crtc(drm, crtc_handle).is_some_and(|(_, formats)| {
            negotiate_scanout_format_for_hdr(
                &formats,
                probe.vulkan_modifiers,
                probe.supports_dmabuf_export,
                true,
            )
            .is_some()
        })
    });
    HdrCapabilityInputs {
        is_atomic: probe.is_atomic,
        supports_dmabuf_export: probe.supports_dmabuf_export,
        hdr_props_supported: probe.hdr_props_supported,
        has_shared_10bit_pq_format,
        edid_is_hdr_capable: probe.edid_is_hdr_capable,
        force_hdr_capable: probe.force_hdr_capable,
    }
    .is_hdr_capable()
}

pub(in crate::backend::drm) fn overflow_connector_is_hdr_capable(
    rt: &DrmRuntime,
    gpu_node: DrmNode,
    disc: &DiscoveredConnector,
    force_hdr_capable: bool,
) -> bool {
    if gpu_node != rt.primary_node {
        return false;
    }
    let Some(gpu) = rt.gpu_active(gpu_node) else {
        return false;
    };
    if gpu.is_dumb_only() {
        return false;
    }
    let hdr_ctrl = DrmHdrController::probe(&gpu.drm, disc.connector);
    connector_is_hdr_capable_crtc_free(
        &gpu.drm,
        CrtcFreeHdrProbe {
            is_atomic: gpu.drm.is_atomic(),
            supports_dmabuf_export: rt.panel_host.context().supports_dmabuf_export(),
            hdr_props_supported: hdr_ctrl.is_supported(),
            edid_is_hdr_capable: disc.edid_hdr_caps.is_hdr_capable(),
            force_hdr_capable,
            possible_crtcs: &disc.possible_crtcs,
            vulkan_modifiers: rt.panel_host.context().drm_format_modifiers(),
        },
    )
}
