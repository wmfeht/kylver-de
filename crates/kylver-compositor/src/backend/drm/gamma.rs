// SPDX-License-Identifier: MIT

//! DRM CRTC gamma LUT controller (`GAMMA_LUT` blob / legacy `set_gamma`) and Night Light CTM sync.

use std::{collections::HashSet, io};

use anyhow::{Context, bail};
use kylver_core::OutputId;
use smithay::reexports::drm::control::{Device as ControlDevice, crtc, property};
use tracing::{debug, warn};

use super::runtime::DrmRuntime;
use crate::{
    ctm::ColorTransformMatrix,
    gamma_control::{GammaLut, MAX_GAMMA_LUT_SIZE, PendingGammaUpdate},
    night_light::apply_output_color_plan,
};

pub(super) type LegacySetGamma<D> = fn(&D, crtc::Handle, &[u16], &[u16], &[u16]) -> io::Result<()>;

/// Select the unbound ioctl per device so tests can observe the exact channel order used
/// by both LUT uploads and identity resets.
pub(super) trait GammaDevice: ControlDevice + Sized {
    const SET_GAMMA: LegacySetGamma<Self> = Self::set_gamma;

    fn set_legacy_gamma(&self, crtc: crtc::Handle, lut: &GammaLut) -> io::Result<()> {
        (Self::SET_GAMMA)(self, crtc, &lut.red, &lut.green, &lut.blue)
    }
}

impl GammaDevice for smithay::backend::drm::DrmDevice {}

/// Creates a DRM property blob for a serialized `struct drm_color_lut` slice (`8` bytes/entry)
/// using exact heap-allocated fixed-size arrays (100% safe Rust, zero stack bloat).
///
/// Returns `Ok(None)` if `blob_bytes.len()` does not match a standard kernel LUT entry count so
/// [`DrmGammaController`] can fall back transparently to legacy `ControlDevice::set_gamma`.
fn create_gamma_lut_property_blob(
    drm: &impl ControlDevice,
    blob_bytes: &[u8],
) -> anyhow::Result<Option<u64>> {
    if !blob_bytes.len().is_multiple_of(8) {
        return Ok(None);
    }
    let entry_count = blob_bytes.len() / 8;

    macro_rules! dispatch_lut_sizes {
        ($($entries:literal),+ $(,)?) => {
            match entry_count {
                $(
                    $entries => create_fixed_gamma_blob::<{ $entries * 8 }>(drm, blob_bytes, $entries),
                )+
                _ => Ok(None),
            }
        };
    }

    dispatch_lut_sizes!(
        1, 2, 4, 8, 16, 32, 64, 128, 256, 257, 512, 513, 1024, 1025, 2048, 2049, 4096
    )
}

fn create_fixed_gamma_blob<const N: usize>(
    drm: &impl ControlDevice,
    blob_bytes: &[u8],
    entries: usize,
) -> anyhow::Result<Option<u64>> {
    let boxed: Box<[u8; N]> = blob_bytes
        .to_vec()
        .into_boxed_slice()
        .try_into()
        .map_err(|_| {
            anyhow::anyhow!("gamma LUT blob byte length mismatch for {entries} entries")
        })?;
    let value = drm
        .create_property_blob(&*boxed)
        .context("failed to create DRM GAMMA_LUT property blob")?;
    let Some(id) = value.as_blob() else {
        bail!("DRM create_property_blob returned non-blob property value: {value:?}");
    };
    Ok(Some(id))
}

/// Safe controller managing a DRM/KMS CRTC's `"GAMMA_LUT"` blob property with zero-leak error
/// cleanup and automatic fallback to legacy `ControlDevice::set_gamma`.
///
/// Mirrors [`crate::ctm::DrmCtmController`]'s blob ownership invariants: unchanged LUTs are
/// deduplicated with zero ioctls, newly created blobs are destroyed immediately if `set_property`
/// fails, superseded blobs are destroyed only after the replacement commit succeeds, and `reset()`
/// always releases any owned kernel blob and invalidates the deduplication cache.
#[derive(Debug)]
pub(super) struct DrmGammaController {
    gamma_lut_property: Option<property::Handle>,
    gamma_size: u32,
    active_blob: Option<u64>,
    applied_lut: Option<GammaLut>,
}

impl DrmGammaController {
    /// Returns a no-op controller representing a CRTC without hardware gamma LUT support.
    pub(super) const fn unsupported() -> Self {
        Self {
            gamma_lut_property: None,
            gamma_size: 0,
            active_blob: None,
            applied_lut: None,
        }
    }

    /// Probes `crtc` on `drm` for atomic `"GAMMA_LUT"` + `"GAMMA_LUT_SIZE"` properties, falling
    /// back to legacy `drm.get_crtc(crtc)?.gamma_length()` when atomic gamma properties are absent.
    pub(super) fn probe(drm: &impl ControlDevice, crtc: crtc::Handle) -> Self {
        if let Some((prop, lut_size)) = probe_atomic_gamma_props(drm, crtc) {
            debug!(
                ?crtc,
                ?prop,
                gamma_size = lut_size,
                "probed DRM CRTC atomic GAMMA_LUT support"
            );
            return Self::from_parts(Some(prop), lut_size);
        }

        if let Some(legacy_size) = probe_legacy_gamma_size(drm, crtc) {
            debug!(
                ?crtc,
                gamma_size = legacy_size,
                "probed DRM CRTC legacy set_gamma fallback support"
            );
            return Self::from_parts(None, legacy_size);
        }

        debug!(
            ?crtc,
            "DRM CRTC exposes neither GAMMA_LUT nor legacy gamma ramp; gamma control disabled"
        );
        Self::unsupported()
    }

    const fn from_parts(gamma_lut_property: Option<property::Handle>, gamma_size: u32) -> Self {
        Self {
            gamma_lut_property,
            gamma_size,
            active_blob: None,
            applied_lut: None,
        }
    }

    /// Returns the hardware CRTC gamma LUT ramp length (`0` when unsupported).
    pub(super) const fn gamma_size(&self) -> u32 {
        self.gamma_size
    }

    #[cfg(test)]
    pub(super) const fn supported(&self) -> bool {
        self.gamma_size > 0
    }

    #[cfg(test)]
    pub(super) const fn active_blob_id(&self) -> Option<u64> {
        self.active_blob
    }

    /// Programs `lut` onto `crtc` via `"GAMMA_LUT"` blob property (or legacy `drm.set_gamma`).
    ///
    /// Returns `Ok(false)` when hardware gamma is unsupported on this CRTC, or `Ok(true)` when
    /// `lut` was applied or already active (0 ioctls).
    pub(super) fn apply_lut(
        &mut self,
        drm: &impl GammaDevice,
        crtc: crtc::Handle,
        lut: &GammaLut,
    ) -> anyhow::Result<bool> {
        if self.gamma_size == 0 {
            return Ok(false);
        }
        validate_lut_length(crtc, self.gamma_size as usize, lut)?;

        if self.applied_lut.as_ref() == Some(lut) {
            return Ok(true);
        }

        if self.gamma_lut_property.is_some() && self.try_apply_atomic_lut(drm, crtc, lut)? {
            return Ok(true);
        }

        self.apply_legacy_lut(drm, crtc, lut)?;
        Ok(true)
    }

    fn try_apply_atomic_lut(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        lut: &GammaLut,
    ) -> anyhow::Result<bool> {
        let Some(prop) = self.gamma_lut_property else {
            return Ok(false);
        };
        let blob_bytes = lut.to_drm_lut_blob();
        let Some(new_blob_id) = create_gamma_lut_property_blob(drm, &blob_bytes)? else {
            return Ok(false);
        };

        if let Err(err) = drm.set_property(crtc, prop, new_blob_id) {
            // Kernel CRTC state is uncertain; invalidate dedup cache while preserving
            // `active_blob` so the previous owned blob is cleaned up on next commit/reset.
            self.applied_lut = None;
            destroy_blob_with_warn(
                drm,
                crtc,
                new_blob_id,
                "failed to destroy newly created DRM GAMMA_LUT blob after set_property error",
            );
            return Err(err).with_context(|| {
                format!("failed to apply DRM GAMMA_LUT property blob {new_blob_id} on {crtc:?}")
            });
        }

        self.replace_active_blob(drm, crtc, new_blob_id);
        self.applied_lut = Some(lut.clone());
        debug!(
            ?crtc,
            blob = new_blob_id,
            gamma_size = self.gamma_size,
            "applied DRM CRTC GAMMA_LUT blob"
        );
        Ok(true)
    }

    fn replace_active_blob(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        new_blob_id: u64,
    ) {
        let Some(old_blob) = self.active_blob.replace(new_blob_id) else {
            return;
        };
        if old_blob == new_blob_id {
            return;
        }
        destroy_blob_with_warn(
            drm,
            crtc,
            old_blob,
            "failed to destroy previous DRM GAMMA_LUT property blob after replacement",
        );
    }

    fn apply_legacy_lut(
        &mut self,
        drm: &impl GammaDevice,
        crtc: crtc::Handle,
        lut: &GammaLut,
    ) -> anyhow::Result<()> {
        // Fallback to legacy `DRM_IOCTL_MODE_SETGAMMA` when `"GAMMA_LUT"` property is absent or
        // uses a non-standard entry count.
        if let Err(err) = drm.set_legacy_gamma(crtc, lut) {
            self.applied_lut = None;
            return Err(err).with_context(|| format!("failed legacy DRM set_gamma on {crtc:?}"));
        }
        self.applied_lut = Some(lut.clone());
        debug!(
            ?crtc,
            gamma_size = self.gamma_size,
            "applied DRM CRTC legacy gamma ramp"
        );
        Ok(())
    }

    /// Resets `crtc` gamma back to identity (null `"GAMMA_LUT"` blob `0` or legacy identity ramp)
    /// and destroys any owned kernel blob even if the DRM ioctl fails.
    pub(super) fn reset(&mut self, drm: &impl GammaDevice, crtc: crtc::Handle) {
        if self.gamma_size == 0 {
            return;
        }
        if let Some(prop) = self.gamma_lut_property {
            self.reset_atomic_gamma(drm, crtc, prop);
        } else {
            reset_legacy_gamma(drm, crtc, self.gamma_size as usize);
        }
        self.applied_lut = None;
    }

    /// Records that an atomic modeset commit cleared `"GAMMA_LUT"` to `0`, releasing any owned
    /// kernel blob without issuing a redundant legacy `set_property` ioctl.
    pub(super) fn mark_cleared_atomically(&mut self, drm: &impl ControlDevice, crtc: crtc::Handle) {
        if let Some(old_blob) = self.active_blob.take() {
            destroy_blob_with_warn(
                drm,
                crtc,
                old_blob,
                "failed to destroy DRM GAMMA_LUT property blob after atomic clear",
            );
        }
        self.applied_lut = None;
    }

    fn reset_atomic_gamma(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        prop: property::Handle,
    ) {
        if let Err(err) = drm.set_property(crtc, prop, 0) {
            warn!(
                ?crtc,
                error = %err,
                "failed to clear DRM CRTC GAMMA_LUT property back to identity"
            );
        }
        if let Some(old_blob) = self.active_blob.take() {
            destroy_blob_with_warn(
                drm,
                crtc,
                old_blob,
                "failed to destroy DRM GAMMA_LUT property blob during reset",
            );
        }
    }

    /// Applies a queued [`PendingGammaUpdate`] from `zwlr_gamma_control_v1`.
    pub(super) fn apply_pending_update(
        &mut self,
        drm: &impl GammaDevice,
        crtc: crtc::Handle,
        update: PendingGammaUpdate,
    ) -> anyhow::Result<bool> {
        match update {
            PendingGammaUpdate::Set(lut) => self.apply_lut(drm, crtc, &lut),
            PendingGammaUpdate::Reset => {
                self.reset(drm, crtc);
                Ok(true)
            }
        }
    }

    /// Re-programs `active_lut` after VT resume/modeset (or resets back to identity when `None`).
    pub(super) fn reapply_or_reset(
        &mut self,
        drm: &impl GammaDevice,
        crtc: crtc::Handle,
        active_lut: Option<&GammaLut>,
    ) {
        self.applied_lut = None;
        if let Some(lut) = active_lut {
            if let Err(err) = self.apply_lut(drm, crtc, lut) {
                warn!(
                    ?crtc,
                    error = %err,
                    "failed to restore active zwlr_gamma_control_v1 LUT on DRM CRTC"
                );
            }
        } else {
            self.reset(drm, crtc);
        }
    }

    #[cfg(test)]
    pub(super) const fn from_probed_for_test(
        gamma_lut_property: Option<property::Handle>,
        gamma_size: u32,
    ) -> Self {
        Self::from_parts(gamma_lut_property, gamma_size)
    }
}

fn probe_atomic_gamma_props(
    drm: &impl ControlDevice,
    crtc: crtc::Handle,
) -> Option<(property::Handle, u32)> {
    let props = drm.get_properties(crtc).ok()?;
    let mut lut_prop = None;
    let mut lut_size = 0u32;

    for (&handle, &raw_value) in props.iter() {
        let Ok(info) = drm.get_property(handle) else {
            continue;
        };
        match info.name().to_bytes() {
            b"GAMMA_LUT" if is_mutable_blob_prop(&info) => lut_prop = Some(handle),
            b"GAMMA_LUT_SIZE" => {
                if let Some(sz) = parse_valid_gamma_size(raw_value) {
                    lut_size = sz;
                }
            }
            _ => {}
        }
    }

    lut_prop
        .filter(|_| lut_size > 0)
        .map(|prop| (prop, lut_size))
}

fn is_mutable_blob_prop(info: &property::Info) -> bool {
    info.mutable() && matches!(info.value_type(), property::ValueType::Blob)
}

fn parse_valid_gamma_size(raw_value: u64) -> Option<u32> {
    let sz = u32::try_from(raw_value).ok()?;
    (sz > 0 && (sz as usize) <= MAX_GAMMA_LUT_SIZE).then_some(sz)
}

fn probe_legacy_gamma_size(drm: &impl ControlDevice, crtc: crtc::Handle) -> Option<u32> {
    let crtc_info = drm.get_crtc(crtc).ok()?;
    let legacy_size = crtc_info.gamma_length();
    (legacy_size > 0 && (legacy_size as usize) <= MAX_GAMMA_LUT_SIZE).then_some(legacy_size)
}

fn validate_lut_length(
    crtc: crtc::Handle,
    expected_size: usize,
    lut: &GammaLut,
) -> anyhow::Result<()> {
    let matches_len = lut.size == expected_size
        && lut.red.len() == expected_size
        && lut.green.len() == expected_size
        && lut.blue.len() == expected_size;
    if !matches_len {
        bail!(
            "gamma LUT length mismatch for {crtc:?}: expected {expected_size} entries, got {} (r={}, g={}, b={})",
            lut.size,
            lut.red.len(),
            lut.green.len(),
            lut.blue.len()
        );
    }
    Ok(())
}

fn destroy_blob_with_warn(
    drm: &impl ControlDevice,
    crtc: crtc::Handle,
    blob_id: u64,
    message: &str,
) {
    if let Err(err) = drm.destroy_property_blob(blob_id) {
        warn!(?crtc, blob = blob_id, error = %err, "{message}");
    }
}

fn reset_legacy_gamma(drm: &impl GammaDevice, crtc: crtc::Handle, gamma_size: usize) {
    let identity = GammaLut::identity(gamma_size);
    if let Err(err) = drm.set_legacy_gamma(crtc, &identity) {
        warn!(
            ?crtc,
            error = %err,
            "failed to reset legacy DRM CRTC gamma ramp to identity"
        );
    }
}

/// Applies queued `zwlr_gamma_control_v1` updates via each slot's [`DrmGammaController`] and
/// arbitrates per-output Night Light hardware CTM vs GPU shader fallback across all enabled slots.
pub(super) fn sync_drm_gamma_and_night_light(rt: &mut DrmRuntime) {
    let resumed_outputs: HashSet<OutputId> = rt
        .state
        .gamma_control
        .take_night_light_resume_needed()
        .into_iter()
        .collect();
    let kelvin = rt.state.night_light.effective_kelvin();
    let mut any_hw_ctm_active = false;

    let slot_ids: Vec<OutputId> = rt.outputs.keys().copied().collect();
    for output_id in slot_ids {
        any_hw_ctm_active |= sync_slot_gamma_and_night_light(
            rt,
            output_id,
            resumed_outputs.contains(&output_id),
            kelvin,
        );
    }

    if rt
        .state
        .night_light
        .set_hardware_ctm_active(any_hw_ctm_active)
    {
        rt.state.push_shell_state_snapshot();
    }
}

fn sync_slot_gamma_and_night_light(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    resumed: bool,
    kelvin: u32,
) -> bool {
    let pending_gamma = rt.state.take_pending_gamma_update_for(output_id);
    let gamma_owner_active = rt.state.gamma_control.has_active_lut(output_id);
    let Some(slot) = rt.outputs.get_mut(&output_id) else {
        return false;
    };
    if !slot.is_active() {
        return false;
    }

    let gamma_updated = apply_slot_pending_gamma(&rt.drm, slot, output_id, pending_gamma);
    let force_resync = resumed || gamma_updated;
    let sync_key = (gamma_owner_active, kelvin);
    if slot.hdr_enabled {
        sync_slot_hdr_ctm_bypass(&rt.drm, slot, force_resync, sync_key);
        return false;
    }
    if !force_resync && slot.last_night_light_sync == Some(sync_key) {
        return slot.ctm.is_active();
    }

    let sync = NightLightSyncInput {
        output_id,
        gamma_owner_active,
        kelvin,
        force_resync,
    };
    sync_slot_night_light_ctm(&rt.drm, slot, sync)
}

struct NightLightSyncInput {
    output_id: OutputId,
    gamma_owner_active: bool,
    kelvin: u32,
    force_resync: bool,
}

fn clear_hdr_ctm_to_identity(drm: &impl ControlDevice, slot: &mut super::runtime::DrmOutputSlot) {
    // Let a pending unified HDR modeset commit clear `CTM = 0` atomically, and avoid issuing
    // synchronous legacy `set_property` ioctls while a flip is pending or CTM is already identity.
    if slot.hdr_needs_modeset_commit || slot.vblank_pending {
        return;
    }
    if let Err(err) = slot
        .ctm
        .apply_matrix(drm, slot.crtc, ColorTransformMatrix::IDENTITY)
    {
        warn!(
            output_id = ?slot.output_id,
            crtc = ?slot.crtc,
            error = %err,
            "failed to clear DRM CRTC CTM property to identity for HDR output"
        );
    }
}

fn sync_slot_hdr_ctm_bypass(
    drm: &impl ControlDevice,
    slot: &mut super::runtime::DrmOutputSlot,
    force_resync: bool,
    sync_key: (bool, u32),
) {
    let prev_ctm_active = slot.has_ctm_color_override;
    clear_hdr_ctm_to_identity(drm, slot);
    slot.shader_ctm = None;
    slot.has_ctm_color_override = false;
    let state_changed = force_resync || prev_ctm_active;
    if state_changed || slot.last_night_light_sync != Some(sync_key) {
        slot.last_night_light_sync = Some(sync_key);
        slot.needs_redraw = true;
    }
}

fn apply_slot_pending_gamma(
    drm: &impl GammaDevice,
    slot: &mut super::runtime::DrmOutputSlot,
    output_id: OutputId,
    pending_gamma: Option<PendingGammaUpdate>,
) -> bool {
    let Some(update) = pending_gamma else {
        return false;
    };
    if slot.hdr_enabled && matches!(update, PendingGammaUpdate::Set(_)) {
        debug!(
            ?output_id,
            connector = %slot.name,
            "ignoring zwlr_gamma_control_v1 LUT upload while output is in HDR mode"
        );
        return false;
    }
    if slot.hdr_enabled && slot.hdr_needs_modeset_commit {
        // The upcoming unified HDR modeset commit clears `GAMMA_LUT = 0` atomically; skip the
        // synchronous legacy `set_property` ioctl here to avoid colliding with in-flight flips.
        slot.needs_redraw = true;
        return true;
    }
    if let Err(err) = slot.gamma.apply_pending_update(drm, slot.crtc, update) {
        warn!(
            ?output_id,
            connector = %slot.name,
            crtc = ?slot.crtc,
            error = %err,
            "failed to apply zwlr_gamma_control_v1 LUT update to DRM CRTC"
        );
    }
    slot.needs_redraw = true;
    true
}

fn sync_slot_night_light_ctm(
    drm: &impl ControlDevice,
    slot: &mut super::runtime::DrmOutputSlot,
    sync: NightLightSyncInput,
) -> bool {
    slot.last_night_light_sync = Some((sync.gamma_owner_active, sync.kelvin));
    let applied = apply_output_color_plan(
        drm,
        slot.crtc,
        &mut slot.ctm,
        sync.output_id,
        sync.gamma_owner_active,
        sync.kelvin,
        &mut slot.hw_ctm_failure_logged,
    );
    let changed = slot.shader_ctm != applied.plan.shader_ctm
        || slot.has_ctm_color_override != applied.plan.has_ctm_color_override;
    slot.shader_ctm = applied.plan.shader_ctm;
    slot.has_ctm_color_override = applied.plan.has_ctm_color_override;
    if sync.force_resync || changed {
        slot.needs_redraw = true;
    }
    applied.hardware_ctm_active
}
