// SPDX-License-Identifier: MIT

//! Shared synchronous DRM `OutputConfigValidator` (`TEST_ONLY | ALLOW_MODESET`) backed by a
//! live [`DrmValidatorSnapshot`], plus CRTC-free primary-plane format probing for overflow
//! connectors.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

use kylver_core::OutputId;
use kylver_gpu::{DrmFormatModifier, ScanoutFormatModifier};
use kylver_tokens::hdr::OutputBpc;
use smithay::{
    backend::{
        allocator::{
            Allocator, Fourcc,
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDeviceFd,
            gbm::{GbmFramebuffer, framebuffer_from_bo},
        },
    },
    reexports::drm::control::{
        AtomicCommitFlags, Device as ControlDevice, Mode, atomic::AtomicModeReq, connector, crtc,
        dumbbuffer::DumbBuffer, framebuffer, plane, property,
    },
    utils::Transform,
};

use crate::{
    color_management::edid_calibration_from_summary, monitors::PendingOutputChange,
    output_management::OutputConfigValidator,
};

use super::super::{
    connectors::DiscoveredConnector,
    formats::{ScanoutFormatSelection, negotiate_scanout_format_for_hdr},
    hdr::{
        CrtcAtomicProps, DrmHdrController, HDR_OUTPUT_METADATA_LEN, HdrCapabilityInputs,
        HdrOutputMetadataInput, PlaneAtomicProps, ProbedHdrProps, ScopedPropertyBlob,
        is_io_error_busy, overlay_planes_attached_to_crtc, pack_hdr_output_metadata,
    },
    modes::{ModeMatchQuery, find_matching_drm_mode},
    runtime::DrmRuntime,
};

/// Linux DRM `DRM_PLANE_TYPE_PRIMARY` property value.
const DRM_PLANE_TYPE_PRIMARY: u64 = 1;

/// Snapshot of a single active/allocated [`super::super::runtime::DrmOutputSlot`] for dry-run
/// validation.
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

/// Snapshot of a CRTC-starved overflow connector eligible for tentative CRTC binding in dry-run
/// atomic validation.
#[derive(Debug, Clone)]
pub(in crate::backend::drm) struct ValidatorOverflowConnector {
    pub(in crate::backend::drm) output_id: OutputId,
    pub(in crate::backend::drm) name: String,
    pub(in crate::backend::drm) connector: connector::Handle,
    pub(in crate::backend::drm) possible_crtcs: Vec<crtc::Handle>,
    pub(in crate::backend::drm) available_modes: Vec<Mode>,
    pub(in crate::backend::drm) preferred_mode: Mode,
    pub(in crate::backend::drm) hdr_props: ProbedHdrProps,
    pub(in crate::backend::drm) edid_is_hdr_capable: bool,
    pub(in crate::backend::drm) output_bpc: OutputBpc,
    pub(in crate::backend::drm) hdr_metadata_bytes: [u8; HDR_OUTPUT_METADATA_LEN],
}

/// Mutable backend state shared with the installed [`OutputConfigValidator`] closure.
#[derive(Debug, Clone, Default)]
pub(in crate::backend::drm) struct DrmValidatorSnapshot {
    pub(in crate::backend::drm) is_atomic: bool,
    pub(in crate::backend::drm) supports_dmabuf_export: bool,
    pub(in crate::backend::drm) session_active: bool,
    pub(in crate::backend::drm) vulkan_modifiers: Vec<DrmFormatModifier>,
    pub(in crate::backend::drm) active_slots: Vec<ValidatorActiveSlot>,
    pub(in crate::backend::drm) overflow_connectors: Vec<ValidatorOverflowConnector>,
}

/// Shared handle held on [`DrmRuntime`] and cloned into `state.output_management.set_validator`.
pub(in crate::backend::drm) type SharedDrmValidatorSnapshot = Rc<RefCell<DrmValidatorSnapshot>>;

/// RAII dumb buffer + DRM framebuffer used as an SDR dry-run fallback in `OutputConfigValidator`.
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

/// Holds temporary framebuffers and GBM buffer objects alive across a dry-run atomic commit.
/// Field order ensures `GbmFramebuffer`s drop before their backing `GbmBuffer`s.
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

/// Pure pre-commit validation checks covering non-atomic KMS, missing DMA-BUF export, and inactive
/// VT states.
pub(in crate::backend::drm) fn precheck_validator_changes(
    snap: &DrmValidatorSnapshot,
    changes: &[PendingOutputChange],
) -> Result<bool, String> {
    if !snap.is_atomic {
        if let Some(hdr_head) = changes.iter().find(|c| c.hdr) {
            return Err(format!(
                "cannot enable HDR on `{}`: atomic KMS is required",
                hdr_head.name
            ));
        }
        return Ok(false);
    }
    if let Some(bad) = changes
        .iter()
        .find(|c| c.enabled && c.hdr && !snap.supports_dmabuf_export)
    {
        return Err(format!(
            "cannot enable HDR on `{}`: Vulkan DMA-BUF export is unavailable",
            bad.name
        ));
    }
    if !snap.session_active {
        return Err(
            "cannot validate display configuration while session VT is inactive".to_owned(),
        );
    }
    Ok(true)
}

/// Orders validation entries so all disables (`enabled == false`) execute strictly before enables.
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

/// Pure CRTC reservation helper used by [`seed_occupied_crtcs`] and unit tests without requiring
/// `drm::control::Mode` values.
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

/// Seeds initially occupied CRTCs for dry-run validation, reserving CRTCs for any active slot
/// that is currently enabled OR being re-enabled in the same batch before removing disabled slots,
/// so an overflow connector cannot steal a disabled active slot's CRTC during re-enable.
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

/// Builds a shared `OutputConfigValidator` bound to `drm_fd`, `gbm`, and `snapshot`.
pub(in crate::backend::drm) fn build_drm_output_validator(
    drm_fd: DrmDeviceFd,
    gbm: GbmDevice<DrmDeviceFd>,
    snapshot: SharedDrmValidatorSnapshot,
) -> OutputConfigValidator {
    Box::new(move |changes| {
        let snap = snapshot.borrow();
        validate_changes_with_snapshot(&drm_fd, &gbm, &snap, changes)
    })
}

fn validate_changes_with_snapshot(
    drm_fd: &DrmDeviceFd,
    gbm: &GbmDevice<DrmDeviceFd>,
    snap: &DrmValidatorSnapshot,
    changes: &[PendingOutputChange],
) -> Result<(), String> {
    if !precheck_validator_changes(snap, changes)? {
        return Ok(());
    }
    if changes.is_empty() {
        return Ok(());
    }

    let (disables, enables) = order_validation_changes(changes);
    let mut req = AtomicModeReq::new();
    let mut resources = TempValidationResources::new();
    let mut occupied_crtcs = seed_occupied_crtcs(&snap.active_slots, &disables, &enables);
    let active_by_name: HashMap<&str, &ValidatorActiveSlot> = snap
        .active_slots
        .iter()
        .map(|s| (s.name.as_str(), s))
        .collect();
    let overflow_by_name: HashMap<&str, &ValidatorOverflowConnector> = snap
        .overflow_connectors
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();

    for change in disables {
        if let Some(slot) = active_by_name.get(change.name.as_str()) {
            add_disable_slot_to_req(drm_fd, &mut req, slot);
        }
    }

    let mut allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    for change in enables {
        if let Some(slot) = active_by_name.get(change.name.as_str()) {
            add_enable_active_slot_to_req(
                drm_fd,
                &mut allocator,
                snap,
                slot,
                change,
                &mut req,
                &mut resources,
            )?;
            occupied_crtcs.insert(slot.crtc);
        } else if let Some(overflow) = overflow_by_name.get(change.name.as_str()) {
            let claimed_crtc = add_enable_overflow_to_req(
                drm_fd,
                &mut allocator,
                snap,
                overflow,
                change,
                &occupied_crtcs,
                &mut req,
                &mut resources,
            )?;
            occupied_crtcs.insert(claimed_crtc);
        }
    }

    commit_test_only_with_ebusy_retry(drm_fd, req)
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
    allocator: &mut GbmAllocator<DrmDeviceFd>,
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
    allocator: &mut GbmAllocator<DrmDeviceFd>,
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
    let target_mode =
        resolve_change_mode(&overflow.available_modes, overflow.preferred_mode, change);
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
    allocator: &mut GbmAllocator<DrmDeviceFd>,
    size: (u32, u32),
    selection: &ScanoutFormatSelection,
    hdr_enabled: bool,
    supports_dmabuf_export: bool,
    resources: &mut TempValidationResources<'a>,
) -> Result<framebuffer::Handle, String> {
    if supports_dmabuf_export {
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
        return Err("HDR requires Vulkan DMA-BUF export for validation".to_owned());
    }

    let dumb = ScopedDumbBuffer::create(drm_fd, size)?;
    let handle = dumb.fb();
    resources.dumb_fbs.push(dumb);
    Ok(handle)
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

/// Probes a compatible primary plane and its supported `(fourcc, modifier)` pairs for `crtc`
/// without allocating a `DrmSurface`.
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

/// Parses a Linux KMS `IN_FORMATS` property blob (`struct drm_format_modifier_blob`) safely.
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

/// Shared inputs for CRTC-free 5-part HDR capability checks across startup, overflow refresh, and
/// the dynamic `HdrCapabilityResolver`.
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

/// Evaluates the 5-part HDR capability contract without allocating a `DrmSurface`.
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

/// Evaluates the 5-part HDR capability check for a connector without requiring a `DrmSurface`.
pub(in crate::backend::drm) fn overflow_connector_is_hdr_capable(
    rt: &DrmRuntime,
    disc: &DiscoveredConnector,
    force_hdr_capable: bool,
) -> bool {
    let hdr_ctrl = DrmHdrController::probe(&rt.drm, disc.connector);
    connector_is_hdr_capable_crtc_free(
        &rt.drm,
        CrtcFreeHdrProbe {
            is_atomic: rt.drm.is_atomic(),
            supports_dmabuf_export: rt.panel_host.context().supports_dmabuf_export(),
            hdr_props_supported: hdr_ctrl.is_supported(),
            edid_is_hdr_capable: disc.edid_hdr_caps.is_hdr_capable(),
            force_hdr_capable,
            possible_crtcs: &disc.possible_crtcs,
            vulkan_modifiers: rt.panel_host.context().drm_format_modifiers(),
        },
    )
}

/// Refreshes the shared [`DrmValidatorSnapshot`] from the current live [`DrmRuntime`] state.
///
/// Note: `hdr_metadata_bytes` and `output_bpc` are computed here from `hdr_store` + EDID whenever
/// outputs change; live metadata commits use `compute_slot_hdr_metadata_config` directly.
pub(in crate::backend::drm) fn refresh_drm_validator_snapshot(rt: &DrmRuntime) {
    let Some(ref shared) = rt.validator_snapshot else {
        return;
    };
    let mut snap = shared.borrow_mut();
    snap.is_atomic = rt.drm.is_atomic();
    snap.supports_dmabuf_export = rt.panel_host.context().supports_dmabuf_export();
    snap.session_active = rt.session_active;
    snap.vulkan_modifiers = rt.panel_host.context().drm_format_modifiers().to_vec();
    snap.active_slots = rt
        .outputs
        .iter()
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
        .collect();
    snap.overflow_connectors = rt
        .overflow_connectors
        .iter()
        .map(|(&output_id, disc)| {
            let hdr_ctrl = DrmHdrController::probe(&rt.drm, disc.connector);
            let (output_bpc, hdr_metadata_bytes) =
                compute_slot_hdr_metadata_config(rt, output_id, &disc.name, &disc.edid_hdr_caps);
            ValidatorOverflowConnector {
                output_id,
                name: disc.name.clone(),
                connector: disc.connector,
                possible_crtcs: disc.possible_crtcs.clone(),
                available_modes: disc.available_modes.clone(),
                preferred_mode: disc.preferred_mode,
                hdr_props: hdr_ctrl.props().clone(),
                edid_is_hdr_capable: disc.edid_hdr_caps.is_hdr_capable(),
                output_bpc,
                hdr_metadata_bytes,
            }
        })
        .collect();
}

/// Computes `(OutputBpc, 32-byte hdr_output_metadata)` for an output from `hdr_store` + EDID.
pub(super) fn compute_slot_hdr_metadata_config(
    rt: &DrmRuntime,
    output_id: OutputId,
    name: &str,
    edid_hdr_caps: &crate::edid::EdidHdrCapabilities,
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
