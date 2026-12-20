// SPDX-License-Identifier: MIT

//! Atomic KMS CRTC/plane/connector property helpers, RAII property blob guard,
//! [`DrmHdrController`], and legacy-guarded atomic CRTC/plane teardown.

use std::os::fd::AsRawFd;

use kylver_tokens::hdr::OutputBpc;
use smithay::{
    backend::drm::{DrmDevice, PlaneConfig},
    reexports::drm::control::{
        AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq, connector, crtc,
        framebuffer, plane, property,
    },
    utils::Transform,
};
use tracing::{debug, warn};

use super::super::runtime::DrmOutputSlot;
use super::metadata::HDR_OUTPUT_METADATA_LEN;

/// Required connector `"Colorspace"` enum value for RGB HDR10 scanout (never `"BT2020_YCC"`).
const COLORSPACE_BT2020_RGB: &[u8] = b"BT2020_RGB";

/// Default connector `"Colorspace"` enum value when resetting back to SDR.
const COLORSPACE_DEFAULT: &[u8] = b"Default";

/// DRM plane `"rotation"` bitmask constants (`drm_mode.h`).
const DRM_MODE_ROTATE_0: u64 = 1 << 0;
const DRM_MODE_ROTATE_90: u64 = 1 << 1;
const DRM_MODE_ROTATE_180: u64 = 1 << 2;
const DRM_MODE_ROTATE_270: u64 = 1 << 3;
const DRM_MODE_REFLECT_X: u64 = 1 << 4;

/// Converts a Smithay [`Transform`] into its DRM plane `"rotation"` bitmask value.
#[must_use]
pub(in crate::backend::drm) const fn drm_transform_rotation_bits(transform: Transform) -> u64 {
    match transform {
        Transform::Normal => DRM_MODE_ROTATE_0,
        Transform::_90 => DRM_MODE_ROTATE_90,
        Transform::_180 => DRM_MODE_ROTATE_180,
        Transform::_270 => DRM_MODE_ROTATE_270,
        Transform::Flipped => DRM_MODE_ROTATE_0 | DRM_MODE_REFLECT_X,
        Transform::Flipped90 => DRM_MODE_ROTATE_90 | DRM_MODE_REFLECT_X,
        Transform::Flipped180 => DRM_MODE_ROTATE_180 | DRM_MODE_REFLECT_X,
        Transform::Flipped270 => DRM_MODE_ROTATE_270 | DRM_MODE_REFLECT_X,
    }
}

/// Checks whether a connector `"Colorspace"` enum property supports both `"BT2020_RGB"` and
/// `"Default"`, rejecting `"BT2020_YCC"`-only or `"BT2020_CYCC"`-only connectors.
pub(in crate::backend::drm) fn resolve_colorspace_enum_values(
    entries: &[(&[u8], u64)],
) -> (Option<u64>, Option<u64>) {
    let mut bt2020_rgb = None;
    let mut default_val = None;
    for &(name, value) in entries {
        if name == COLORSPACE_BT2020_RGB {
            bt2020_rgb = Some(value);
        } else if name == COLORSPACE_DEFAULT {
            default_val = Some(value);
        }
    }
    (bt2020_rgb, default_val)
}

/// RAII wrapper destroying a temporary DRM property blob on drop.
pub(in crate::backend::drm) struct ScopedPropertyBlob<'a, D: ControlDevice> {
    drm: &'a D,
    id: u64,
}

impl<'a, D: ControlDevice> ScopedPropertyBlob<'a, D> {
    pub(in crate::backend::drm) fn create<T>(drm: &'a D, data: &T) -> std::io::Result<Self> {
        let value = drm.create_property_blob(data)?;
        let Some(id) = value.as_blob() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "DRM create_property_blob returned non-blob value",
            ));
        };
        Ok(Self { drm, id })
    }

    pub(in crate::backend::drm) const fn value(&self) -> property::Value<'static> {
        property::Value::Blob(self.id)
    }

    pub(in crate::backend::drm) const fn id(&self) -> u64 {
        self.id
    }
}

impl<D: ControlDevice> Drop for ScopedPropertyBlob<'_, D> {
    fn drop(&mut self) {
        if self.id != 0
            && let Err(err) = self.drm.destroy_property_blob(self.id)
        {
            debug!(blob = self.id, error = %err, "failed to destroy temporary DRM property blob");
        }
    }
}

/// Cached atomic CRTC property handles used by unified HDR modeset and steady-state HDR commits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::backend::drm) struct CrtcAtomicProps {
    pub(in crate::backend::drm) active: Option<property::Handle>,
    pub(in crate::backend::drm) mode_id: Option<property::Handle>,
    pub(in crate::backend::drm) vrr_enabled: Option<property::Handle>,
    pub(in crate::backend::drm) ctm: Option<property::Handle>,
    pub(in crate::backend::drm) gamma_lut: Option<property::Handle>,
    pub(in crate::backend::drm) degamma_lut: Option<property::Handle>,
}

impl CrtcAtomicProps {
    pub(in crate::backend::drm) fn probe(drm: &impl ControlDevice, crtc: crtc::Handle) -> Self {
        let Ok(props) = drm.get_properties(crtc) else {
            return Self::default();
        };
        let mut out = Self::default();
        for (&handle, _) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            if !info.mutable() {
                continue;
            }
            match info.name().to_bytes() {
                b"ACTIVE" => out.active = Some(handle),
                b"MODE_ID" => out.mode_id = Some(handle),
                b"VRR_ENABLED" => out.vrr_enabled = Some(handle),
                b"CTM" => out.ctm = Some(handle),
                b"GAMMA_LUT" => out.gamma_lut = Some(handle),
                b"DEGAMMA_LUT" => out.degamma_lut = Some(handle),
                _ => {}
            }
        }
        out
    }

    pub(in crate::backend::drm) fn add_disable(&self, req: &mut AtomicModeReq, crtc: crtc::Handle) {
        if let Some(prop) = self.active {
            req.add_property(crtc, prop, property::Value::Boolean(false));
        }
        if let Some(prop) = self.mode_id {
            req.add_property(crtc, prop, property::Value::Blob(0));
        }
        if let Some(prop) = self.vrr_enabled {
            req.add_property(crtc, prop, property::Value::Boolean(false));
        }
    }

    pub(in crate::backend::drm) fn add_clear_color_luts(
        &self,
        req: &mut AtomicModeReq,
        crtc: crtc::Handle,
    ) {
        if let Some(prop) = self.ctm {
            req.add_property(crtc, prop, property::Value::Blob(0));
        }
        if let Some(prop) = self.gamma_lut {
            req.add_property(crtc, prop, property::Value::Blob(0));
        }
        if let Some(prop) = self.degamma_lut {
            req.add_property(crtc, prop, property::Value::Blob(0));
        }
    }
}

/// Cached atomic plane property handles used for detaching and configuring KMS planes directly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::backend::drm) struct PlaneAtomicProps {
    pub(in crate::backend::drm) crtc_id: Option<property::Handle>,
    pub(in crate::backend::drm) fb_id: Option<property::Handle>,
    pub(in crate::backend::drm) src_x: Option<property::Handle>,
    pub(in crate::backend::drm) src_y: Option<property::Handle>,
    pub(in crate::backend::drm) src_w: Option<property::Handle>,
    pub(in crate::backend::drm) src_h: Option<property::Handle>,
    pub(in crate::backend::drm) crtc_x: Option<property::Handle>,
    pub(in crate::backend::drm) crtc_y: Option<property::Handle>,
    pub(in crate::backend::drm) crtc_w: Option<property::Handle>,
    pub(in crate::backend::drm) crtc_h: Option<property::Handle>,
    pub(in crate::backend::drm) rotation: Option<property::Handle>,
    pub(in crate::backend::drm) alpha: Option<property::Handle>,
    pub(in crate::backend::drm) fb_damage_clips: Option<property::Handle>,
    pub(in crate::backend::drm) in_fence_fd: Option<property::Handle>,
}

struct PlaneGeomValues<'a> {
    fb: framebuffer::Handle,
    src_16_16: (u64, u64, u64, u64),
    dst: (i64, i64, u64, u64),
    rotation: Transform,
    alpha_u64: u64,
    damage_clips: Option<property::Value<'a>>,
    in_fence_fd: i64,
}

impl PlaneAtomicProps {
    pub(in crate::backend::drm) fn probe(
        drm: &impl ControlDevice,
        plane_handle: plane::Handle,
    ) -> Self {
        let Ok(props) = drm.get_properties(plane_handle) else {
            return Self::default();
        };
        let mut out = Self::default();
        for (&handle, _) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            if !info.mutable() {
                continue;
            }
            match info.name().to_bytes() {
                b"CRTC_ID" => out.crtc_id = Some(handle),
                b"FB_ID" => out.fb_id = Some(handle),
                b"SRC_X" => out.src_x = Some(handle),
                b"SRC_Y" => out.src_y = Some(handle),
                b"SRC_W" => out.src_w = Some(handle),
                b"SRC_H" => out.src_h = Some(handle),
                b"CRTC_X" => out.crtc_x = Some(handle),
                b"CRTC_Y" => out.crtc_y = Some(handle),
                b"CRTC_W" => out.crtc_w = Some(handle),
                b"CRTC_H" => out.crtc_h = Some(handle),
                b"rotation" => out.rotation = Some(handle),
                b"alpha" => out.alpha = Some(handle),
                b"FB_DAMAGE_CLIPS" => out.fb_damage_clips = Some(handle),
                b"IN_FENCE_FD" => out.in_fence_fd = Some(handle),
                _ => {}
            }
        }
        out
    }

    pub(in crate::backend::drm) fn add_detach(
        &self,
        req: &mut AtomicModeReq,
        plane_handle: plane::Handle,
    ) {
        if let Some(prop) = self.crtc_id {
            req.add_property(plane_handle, prop, property::Value::CRTC(None));
        }
        if let Some(prop) = self.fb_id {
            req.add_property(plane_handle, prop, property::Value::Framebuffer(None));
        }
        for prop in [self.src_x, self.src_y, self.src_w, self.src_h]
            .into_iter()
            .flatten()
        {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(0));
        }
        for prop in [self.crtc_x, self.crtc_y].into_iter().flatten() {
            req.add_property(plane_handle, prop, property::Value::SignedRange(0));
        }
        for prop in [self.crtc_w, self.crtc_h].into_iter().flatten() {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(0));
        }
    }

    fn apply_geom(
        &self,
        req: &mut AtomicModeReq,
        plane_handle: plane::Handle,
        crtc: crtc::Handle,
        v: PlaneGeomValues<'_>,
    ) {
        if let Some(prop) = self.crtc_id {
            req.add_property(plane_handle, prop, property::Value::CRTC(Some(crtc)));
        }
        if let Some(prop) = self.fb_id {
            req.add_property(plane_handle, prop, property::Value::Framebuffer(Some(v.fb)));
        }
        for (opt, val) in [
            (self.src_x, v.src_16_16.0),
            (self.src_y, v.src_16_16.1),
            (self.src_w, v.src_16_16.2),
            (self.src_h, v.src_16_16.3),
        ] {
            if let Some(prop) = opt {
                req.add_property(plane_handle, prop, property::Value::UnsignedRange(val));
            }
        }
        for (opt, val) in [(self.crtc_x, v.dst.0), (self.crtc_y, v.dst.1)] {
            if let Some(prop) = opt {
                req.add_property(plane_handle, prop, property::Value::SignedRange(val));
            }
        }
        for (opt, val) in [(self.crtc_w, v.dst.2), (self.crtc_h, v.dst.3)] {
            if let Some(prop) = opt {
                req.add_property(plane_handle, prop, property::Value::UnsignedRange(val));
            }
        }
        if let Some(prop) = self.rotation {
            req.add_property(
                plane_handle,
                prop,
                property::Value::Bitmask(drm_transform_rotation_bits(v.rotation)),
            );
        }
        if let Some(prop) = self.alpha {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(v.alpha_u64),
            );
        }
        if let Some(prop) = self.fb_damage_clips {
            req.add_property(
                plane_handle,
                prop,
                v.damage_clips.unwrap_or(property::Value::Blob(0)),
            );
        }
        if let Some(prop) = self.in_fence_fd {
            req.add_property(
                plane_handle,
                prop,
                property::Value::SignedRange(v.in_fence_fd),
            );
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the complete atomic KMS plane property tuple for a single fullscreen update"
    )]
    pub(in crate::backend::drm) fn add_fullscreen_fb(
        &self,
        req: &mut AtomicModeReq,
        plane_handle: plane::Handle,
        crtc: crtc::Handle,
        fb: framebuffer::Handle,
        size: (u32, u32),
        rotation: Transform,
        damage_clips: Option<property::Value<'_>>,
        in_fence_fd: Option<i64>,
    ) {
        let (w, h) = size;
        self.apply_geom(
            req,
            plane_handle,
            crtc,
            PlaneGeomValues {
                fb,
                src_16_16: (0, 0, u64::from(w) << 16, u64::from(h) << 16),
                dst: (0, 0, u64::from(w), u64::from(h)),
                rotation,
                alpha_u64: u64::from(u16::MAX),
                damage_clips,
                in_fence_fd: in_fence_fd.unwrap_or(-1),
            },
        );
    }

    pub(in crate::backend::drm) fn add_plane_state(
        &self,
        req: &mut AtomicModeReq,
        plane_handle: plane::Handle,
        crtc: crtc::Handle,
        config: &PlaneConfig<'_>,
    ) {
        let src_16_16 = (
            (config.src.loc.x * 65_536.0).round().max(0.0) as u64,
            (config.src.loc.y * 65_536.0).round().max(0.0) as u64,
            (config.src.size.w * 65_536.0).round().max(0.0) as u64,
            (config.src.size.h * 65_536.0).round().max(0.0) as u64,
        );
        let dst = (
            i64::from(config.dst.loc.x),
            i64::from(config.dst.loc.y),
            u64::try_from(config.dst.size.w.max(0)).unwrap_or(0),
            u64::try_from(config.dst.size.h.max(0)).unwrap_or(0),
        );
        let alpha_u64 = (config.alpha.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u64;
        let in_fence_fd = config
            .fence
            .as_ref()
            .map_or(-1_i64, |f| i64::from(f.as_raw_fd()));
        self.apply_geom(
            req,
            plane_handle,
            crtc,
            PlaneGeomValues {
                fb: config.fb,
                src_16_16,
                dst,
                rotation: config.transform,
                alpha_u64,
                damage_clips: config.damage_clips,
                in_fence_fd,
            },
        );
    }
}

/// Probed connector HDR handles and cached static metadata blob ownership.
#[derive(Debug, Clone, Default)]
pub(in crate::backend::drm) struct ProbedHdrProps {
    pub(in crate::backend::drm) crtc_id_prop: Option<property::Handle>,
    pub(in crate::backend::drm) colorspace_prop: Option<property::Handle>,
    pub(in crate::backend::drm) colorspace_bt2020_rgb: Option<u64>,
    pub(in crate::backend::drm) colorspace_default: Option<u64>,
    pub(in crate::backend::drm) max_bpc_prop: Option<property::Handle>,
    pub(in crate::backend::drm) max_bpc_range: Option<(u64, u64)>,
    pub(in crate::backend::drm) initial_max_bpc: Option<u64>,
    pub(in crate::backend::drm) hdr_metadata_prop: Option<property::Handle>,
}

impl ProbedHdrProps {
    pub(in crate::backend::drm) const fn is_supported(&self) -> bool {
        self.colorspace_prop.is_some()
            && self.colorspace_bt2020_rgb.is_some()
            && self.colorspace_default.is_some()
            && self.hdr_metadata_prop.is_some()
    }

    pub(in crate::backend::drm) const fn has_any_hdr_prop(&self) -> bool {
        self.colorspace_prop.is_some()
            || self.max_bpc_prop.is_some()
            || self.hdr_metadata_prop.is_some()
    }

    pub(in crate::backend::drm) fn target_max_bpc(&self, output_bpc: OutputBpc) -> Option<u64> {
        let (min_bpc, max_bpc) = self.max_bpc_range?;
        let desired = u64::from(output_bpc.as_u8().unwrap_or(10));
        Some(desired.clamp(min_bpc, max_bpc))
    }

    pub(in crate::backend::drm) fn add_enable_props(
        &self,
        req: &mut AtomicModeReq,
        connector: connector::Handle,
        output_bpc: OutputBpc,
        metadata_blob_id: u64,
    ) {
        if let (Some(prop), Some(val)) = (self.colorspace_prop, self.colorspace_bt2020_rgb) {
            req.add_raw_property(connector.into(), prop, val);
        }
        if let (Some(prop), Some(val)) = (self.max_bpc_prop, self.target_max_bpc(output_bpc)) {
            req.add_property(connector, prop, property::Value::UnsignedRange(val));
        }
        if let Some(prop) = self.hdr_metadata_prop {
            req.add_property(connector, prop, property::Value::Blob(metadata_blob_id));
        }
    }

    pub(in crate::backend::drm) fn add_reset_props(
        &self,
        req: &mut AtomicModeReq,
        connector: connector::Handle,
    ) {
        if let Some(prop) = self.hdr_metadata_prop {
            req.add_property(connector, prop, property::Value::Blob(0));
        }
        if let (Some(prop), Some(val)) = (self.colorspace_prop, self.colorspace_default) {
            req.add_raw_property(connector.into(), prop, val);
        }
        if let (Some(prop), Some(val)) = (self.max_bpc_prop, self.initial_max_bpc) {
            req.add_property(connector, prop, property::Value::UnsignedRange(val));
        }
    }
}

/// Per-output DRM connector HDR controller owning probed properties and any active kernel
/// `HDR_OUTPUT_METADATA` blob handle.
#[derive(Debug, Default)]
pub(in crate::backend::drm) struct DrmHdrController {
    props: ProbedHdrProps,
    active_metadata_blob: Option<u64>,
    applied_metadata_bytes: Option<[u8; HDR_OUTPUT_METADATA_LEN]>,
}

impl DrmHdrController {
    pub(in crate::backend::drm) fn probe(
        drm: &impl ControlDevice,
        connector: connector::Handle,
    ) -> Self {
        let mut probed = ProbedHdrProps::default();
        let Ok(props) = drm.get_properties(connector) else {
            return Self::default();
        };
        for (&handle, &raw_value) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            if !info.mutable() {
                continue;
            }
            match info.name().to_bytes() {
                b"CRTC_ID" => probed.crtc_id_prop = Some(handle),
                b"Colorspace" => probe_colorspace_prop(&info, handle, &mut probed),
                b"max bpc" => probe_max_bpc_prop(&info, handle, raw_value, &mut probed),
                b"HDR_OUTPUT_METADATA"
                    if matches!(info.value_type(), property::ValueType::Blob) =>
                {
                    probed.hdr_metadata_prop = Some(handle);
                }
                _ => {}
            }
        }
        Self {
            props: probed,
            active_metadata_blob: None,
            applied_metadata_bytes: None,
        }
    }

    pub(in crate::backend::drm) const fn props(&self) -> &ProbedHdrProps {
        &self.props
    }

    pub(in crate::backend::drm) const fn is_supported(&self) -> bool {
        self.props.is_supported()
    }

    pub(in crate::backend::drm) const fn has_any_prop(&self) -> bool {
        self.props.has_any_hdr_prop()
    }

    #[cfg(test)]
    pub(in crate::backend::drm) const fn active_metadata_blob(&self) -> Option<u64> {
        self.active_metadata_blob
    }

    #[cfg(test)]
    pub(in crate::backend::drm) fn applied_metadata_bytes(
        &self,
    ) -> Option<&[u8; HDR_OUTPUT_METADATA_LEN]> {
        self.applied_metadata_bytes.as_ref()
    }

    pub(in crate::backend::drm) fn invalidate_cache(&mut self) {
        self.applied_metadata_bytes = None;
    }

    pub(in crate::backend::drm) fn has_non_default_kernel_state(
        &self,
        drm: &impl ControlDevice,
        connector: connector::Handle,
    ) -> bool {
        if !self.has_any_prop() {
            return false;
        }
        let Ok(props) = drm.get_properties(connector) else {
            return false;
        };
        for (&handle, &raw_value) in props.iter() {
            if Some(handle) == self.props.hdr_metadata_prop && raw_value != 0 {
                return true;
            }
            if Some(handle) == self.props.colorspace_prop
                && let Some(default_val) = self.props.colorspace_default
                && raw_value != default_val
            {
                return true;
            }
        }
        false
    }

    pub(in crate::backend::drm) fn replace_active_metadata_blob(
        &mut self,
        drm: &impl ControlDevice,
        new_blob: u64,
        bytes: [u8; HDR_OUTPUT_METADATA_LEN],
    ) {
        if let Some(old_blob) = self.active_metadata_blob.replace(new_blob)
            && old_blob != new_blob
        {
            destroy_metadata_blob_with_warn(drm, old_blob);
        }
        self.applied_metadata_bytes = Some(bytes);
    }

    pub(in crate::backend::drm) fn destroy_active_blob(&mut self, drm: &impl ControlDevice) {
        if let Some(old_blob) = self.active_metadata_blob.take() {
            destroy_metadata_blob_with_warn(drm, old_blob);
        }
        self.applied_metadata_bytes = None;
    }

    /// Resets `HDR_OUTPUT_METADATA = 0`, `Colorspace = "Default"`, and restored initial `"max bpc"`
    /// in a single `ALLOW_MODESET` `AtomicModeReq`, unconditionally destroying any owned metadata
    /// blob afterward.
    pub(in crate::backend::drm) fn reset(
        &mut self,
        drm: &impl ControlDevice,
        connector: connector::Handle,
    ) {
        if self.has_any_prop() {
            let mut req = AtomicModeReq::new();
            self.props.add_reset_props(&mut req, connector);
            if let Err(err) = drm.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
                warn!(
                    ?connector,
                    error = %err,
                    "failed to atomically reset DRM connector HDR properties to SDR defaults"
                );
            }
        }
        self.destroy_active_blob(drm);
    }
}

fn probe_colorspace_prop(
    info: &property::Info,
    handle: property::Handle,
    probed: &mut ProbedHdrProps,
) {
    let property::ValueType::Enum(ref values) = info.value_type() else {
        return;
    };
    let entries: Vec<(&[u8], u64)> = values
        .values()
        .1
        .iter()
        .map(|ev| (ev.name().to_bytes(), ev.value()))
        .collect();
    let (bt2020_rgb, default_val) = resolve_colorspace_enum_values(&entries);
    probed.colorspace_prop = Some(handle);
    probed.colorspace_bt2020_rgb = bt2020_rgb;
    probed.colorspace_default = default_val;
}

fn probe_max_bpc_prop(
    info: &property::Info,
    handle: property::Handle,
    raw_value: u64,
    probed: &mut ProbedHdrProps,
) {
    if let property::ValueType::UnsignedRange(min, max) = info.value_type() {
        probed.max_bpc_prop = Some(handle);
        probed.max_bpc_range = Some((min, max));
        probed.initial_max_bpc = Some(raw_value.clamp(min, max));
    }
}

fn destroy_metadata_blob_with_warn(drm: &impl ControlDevice, blob_id: u64) {
    if blob_id != 0
        && let Err(err) = drm.destroy_property_blob(blob_id)
    {
        warn!(blob = blob_id, error = %err, "failed to destroy HDR_OUTPUT_METADATA DRM blob");
    }
}

/// Returns only overlay plane handles currently attached to `target_crtc` in kernel KMS state.
pub(in crate::backend::drm) fn overlay_planes_attached_to_crtc(
    drm: &impl ControlDevice,
    overlay_handles: &[plane::Handle],
    target_crtc: crtc::Handle,
) -> Vec<plane::Handle> {
    overlay_handles
        .iter()
        .copied()
        .filter(|&p| drm.get_plane(p).ok().and_then(|info| info.crtc()) == Some(target_crtc))
        .collect()
}

/// Legacy-guarded single-`AtomicModeReq` CRTC/plane teardown and optional HDR property reset.
///
/// Purges CRTC-attached overlay planes from Smithay's `AtomicDrmSurface::used_planes` first via
/// `clear_plane(p)` so `Drop` never disturbs sibling CRTCs, disables VRR while active, submits
/// one `ALLOW_MODESET` commit detaching primary + cursor + attached overlays + connector (+ HDR
/// reset when `reset_hdr == true`) + CRTC (`ACTIVE=0, MODE_ID=0`), calls `reset_state()`, and
/// retries `use_vrr(false)` after HDR reset if `vrr_enabled()` remained `true`.
pub(in crate::backend::drm) fn clear_slot_crtc_atomic(
    drm: &DrmDevice,
    slot: &mut DrmOutputSlot,
    reset_hdr: bool,
) {
    let Some(surface) = slot.drm_surface.as_ref() else {
        if reset_hdr {
            slot.hdr.destroy_active_blob(drm);
        }
        return;
    };
    if surface.is_legacy() {
        let _ = surface.clear();
        return;
    }

    let attached_overlays =
        overlay_planes_attached_to_crtc(drm, &slot.overlay_plane_handles, slot.crtc);
    for &overlay in &attached_overlays {
        let _ = surface.clear_plane(overlay);
    }
    let _ = surface.use_vrr(false);

    let mut req = AtomicModeReq::new();
    PlaneAtomicProps::probe(drm, surface.plane()).add_detach(&mut req, surface.plane());
    if let Some(cursor_plane) = slot.hw_cursor.cursor_plane() {
        PlaneAtomicProps::probe(drm, cursor_plane).add_detach(&mut req, cursor_plane);
    }
    for overlay in attached_overlays {
        PlaneAtomicProps::probe(drm, overlay).add_detach(&mut req, overlay);
    }
    if let Some(conn_crtc_prop) = slot.hdr.props().crtc_id_prop {
        req.add_property(slot.connector, conn_crtc_prop, property::Value::CRTC(None));
    }
    if reset_hdr {
        slot.hdr.props().add_reset_props(&mut req, slot.connector);
    }
    CrtcAtomicProps::probe(drm, slot.crtc).add_disable(&mut req, slot.crtc);

    if let Err(err) = drm.atomic_commit(AtomicCommitFlags::ALLOW_MODESET, req) {
        warn!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            crtc = ?slot.crtc,
            reset_hdr,
            error = %err,
            "failed to atomically clear DRM CRTC/planes"
        );
    }

    if let Err(err) = surface.reset_state() {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            error = %err,
            "failed to reset Smithay DrmSurface state after clear_slot_crtc_atomic"
        );
    }
    if reset_hdr {
        slot.hdr.destroy_active_blob(drm);
        if surface.vrr_enabled() {
            let _ = surface.use_vrr(false);
        }
    }
}
