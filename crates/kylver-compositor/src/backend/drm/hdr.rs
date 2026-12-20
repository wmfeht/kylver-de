//! DRM/KMS connector HDR controller, 32-byte native-endian `hdr_output_metadata` packing,
//! atomic teardown helper, synchronous multi-head validator, and unified HDR modeset/steady-state
//! atomic commit helpers.
//!
//! This module is 100% safe Rust (zero `unsafe`).

pub(super) mod commit;
pub(super) mod validator;

use std::time::Duration;

use kylver_core::hdr::EffectiveOutputCalibration;
use kylver_tokens::hdr::{HdrMetadataMode, OutputBpc};
use smithay::{
    backend::drm::DrmDevice,
    reexports::drm::control::{
        AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq, connector, crtc, plane,
        property,
    },
    utils::Transform,
};
use tracing::{debug, warn};

use crate::edid::EdidHdrCapabilities;

use super::runtime::DrmOutputSlot;

/// Exact byte length of Linux UAPI `struct hdr_output_metadata` (30 payload + 2 trailing pad).
pub(super) const HDR_OUTPUT_METADATA_LEN: usize = 32;

/// `HDMI_STATIC_METADATA_TYPE1` (`drm_mode.h`).
const HDMI_STATIC_METADATA_TYPE1: u32 = 0;

/// `HDMI_EOTF_SMPTE_ST2084` (`drm_mode.h`).
const HDMI_EOTF_SMPTE_ST2084: u8 = 2;

/// Maximum encoded CIE 1931 chromaticity value (`50000` == `0xC350`, representing `1.0`).
pub(super) const CIE_XY_MAX_ENCODED: u16 = 0xC350;

/// Required connector `"Colorspace"` enum value for RGB HDR10 scanout (never `"BT2020_YCC"`).
const COLORSPACE_BT2020_RGB: &[u8] = b"BT2020_RGB";

/// Default connector `"Colorspace"` enum value when resetting back to SDR.
const COLORSPACE_DEFAULT: &[u8] = b"Default";

/// Fallback retry delay when a non-`EBUSY` modeset/recovery commit fails on a slot.
pub(super) const HDR_MODESET_RETRY_BACKOFF: Duration = Duration::from_millis(100);

/// Fallback timer protecting against `libseat`/`logind` no-op VT switches that return `Ok(())`
/// without delivering `SessionEvent::PauseSession`.
pub(super) const VT_SWITCH_HDR_RECOVERY_TIMEOUT: Duration = Duration::from_millis(500);

/// Standard BT.2020 RGB CIE 1931 xy primaries `[R, G, B]`.
pub(super) const BT2020_RGB_XY: [[f32; 2]; 3] = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];

/// Standard CIE D65 white point `(x, y)`.
pub(super) const D65_WHITE_XY: [f32; 2] = [0.3127, 0.3290];

/// DRM plane `"rotation"` bitmask constants (`drm_mode.h`).
const DRM_MODE_ROTATE_0: u64 = 1 << 0;
const DRM_MODE_ROTATE_90: u64 = 1 << 1;
const DRM_MODE_ROTATE_180: u64 = 1 << 2;
const DRM_MODE_ROTATE_270: u64 = 1 << 3;
const DRM_MODE_REFLECT_X: u64 = 1 << 4;

/// Input parameters for packing a 32-byte native-endian Linux UAPI `struct hdr_output_metadata`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct HdrOutputMetadataInput {
    pub(super) primaries_xy: [[f32; 2]; 3],
    pub(super) white_point_xy: [f32; 2],
    pub(super) max_display_mastering_lum: f32,
    pub(super) min_display_mastering_lum: f32,
    pub(super) max_cll: f32,
    pub(super) max_fall: f32,
}

impl HdrOutputMetadataInput {
    /// Builds static metadata bytes from effective display calibration and optional EDID primaries.
    pub(super) fn from_calibration(
        cal: EffectiveOutputCalibration,
        edid_hdr_caps: &EdidHdrCapabilities,
    ) -> Self {
        let (primaries_xy, white_point_xy) = if cal.hdr_metadata_mode == HdrMetadataMode::AutoEdid
            && let Some(chrom) = edid_hdr_caps.chromaticity
        {
            let (rx, ry) = chrom.red.to_f32();
            let (gx, gy) = chrom.green.to_f32();
            let (bx, by) = chrom.blue.to_f32();
            let (wx, wy) = chrom.white.to_f32();
            ([[rx, ry], [gx, gy], [bx, by]], [wx, wy])
        } else {
            (BT2020_RGB_XY, D65_WHITE_XY)
        };
        Self {
            primaries_xy,
            white_point_xy,
            max_display_mastering_lum: cal.peak_luminance_nits,
            min_display_mastering_lum: cal.min_luminance_nits,
            max_cll: cal.effective_peak_nits,
            max_fall: cal.max_frame_avg_luminance_nits,
        }
    }
}

/// Encodes one CIE 1931 chromaticity coordinate scaled by `50000`, clamped to `0..=0xC350`.
fn encode_cie_xy_u16(value: f32) -> u16 {
    if !value.is_finite() {
        return 0;
    }
    (value * 50_000.0)
        .round()
        .clamp(0.0, f32::from(CIE_XY_MAX_ENCODED)) as u16
}

fn encode_nits_u16(value: f32) -> u16 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    value.round().clamp(0.0, f32::from(u16::MAX)) as u16
}

fn encode_min_nits_u16(value: f32) -> u16 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    (value * 10_000.0).round().clamp(0.0, f32::from(u16::MAX)) as u16
}

fn write_u16_ne(buf: &mut [u8; HDR_OUTPUT_METADATA_LEN], offset: usize, value: u16) {
    buf[offset..offset + 2].copy_from_slice(&value.to_ne_bytes());
}

/// Packs Linux UAPI `struct hdr_output_metadata` Type 1 ST 2084 PQ into an exact 32-byte
/// native-endian buffer (30 payload bytes + 2 trailing zero alignment bytes).
#[must_use]
pub(super) fn pack_hdr_output_metadata(
    input: HdrOutputMetadataInput,
) -> [u8; HDR_OUTPUT_METADATA_LEN] {
    let mut out = [0_u8; HDR_OUTPUT_METADATA_LEN];
    out[0..4].copy_from_slice(&HDMI_STATIC_METADATA_TYPE1.to_ne_bytes());
    out[4] = HDMI_EOTF_SMPTE_ST2084;
    out[5] = 0;

    for (idx, [x, y]) in input.primaries_xy.into_iter().enumerate() {
        let base = 6 + idx * 4;
        write_u16_ne(&mut out, base, encode_cie_xy_u16(x));
        write_u16_ne(&mut out, base + 2, encode_cie_xy_u16(y));
    }
    write_u16_ne(&mut out, 18, encode_cie_xy_u16(input.white_point_xy[0]));
    write_u16_ne(&mut out, 20, encode_cie_xy_u16(input.white_point_xy[1]));
    write_u16_ne(
        &mut out,
        22,
        encode_nits_u16(input.max_display_mastering_lum),
    );
    write_u16_ne(
        &mut out,
        24,
        encode_min_nits_u16(input.min_display_mastering_lum),
    );
    write_u16_ne(&mut out, 26, encode_nits_u16(input.max_cll));
    write_u16_ne(&mut out, 28, encode_nits_u16(input.max_fall));
    out[30] = 0;
    out[31] = 0;
    out
}

/// Converts a Smithay [`Transform`] into its DRM plane `"rotation"` bitmask value.
#[must_use]
pub(super) const fn drm_transform_rotation_bits(transform: Transform) -> u64 {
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
pub(super) fn resolve_colorspace_enum_values(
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
pub(super) struct ScopedPropertyBlob<'a, D: ControlDevice> {
    drm: &'a D,
    id: u64,
}

impl<'a, D: ControlDevice> ScopedPropertyBlob<'a, D> {
    pub(super) fn create<T>(drm: &'a D, data: &T) -> std::io::Result<Self> {
        let value = drm.create_property_blob(data)?;
        let Some(id) = value.as_blob() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "DRM create_property_blob returned non-blob value",
            ));
        };
        Ok(Self { drm, id })
    }

    pub(super) const fn value(&self) -> property::Value<'static> {
        property::Value::Blob(self.id)
    }

    pub(super) const fn id(&self) -> u64 {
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
pub(super) struct CrtcAtomicProps {
    pub(super) active: Option<property::Handle>,
    pub(super) mode_id: Option<property::Handle>,
    pub(super) vrr_enabled: Option<property::Handle>,
    pub(super) ctm: Option<property::Handle>,
    pub(super) gamma_lut: Option<property::Handle>,
    pub(super) degamma_lut: Option<property::Handle>,
}

impl CrtcAtomicProps {
    pub(super) fn probe(drm: &impl ControlDevice, crtc: crtc::Handle) -> Self {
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

    pub(super) fn add_disable(&self, req: &mut AtomicModeReq, crtc: crtc::Handle) {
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

    pub(super) fn add_clear_color_luts(&self, req: &mut AtomicModeReq, crtc: crtc::Handle) {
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
pub(super) struct PlaneAtomicProps {
    pub(super) crtc_id: Option<property::Handle>,
    pub(super) fb_id: Option<property::Handle>,
    pub(super) src_x: Option<property::Handle>,
    pub(super) src_y: Option<property::Handle>,
    pub(super) src_w: Option<property::Handle>,
    pub(super) src_h: Option<property::Handle>,
    pub(super) crtc_x: Option<property::Handle>,
    pub(super) crtc_y: Option<property::Handle>,
    pub(super) crtc_w: Option<property::Handle>,
    pub(super) crtc_h: Option<property::Handle>,
    pub(super) rotation: Option<property::Handle>,
    pub(super) alpha: Option<property::Handle>,
    pub(super) fb_damage_clips: Option<property::Handle>,
    pub(super) in_fence_fd: Option<property::Handle>,
}

impl PlaneAtomicProps {
    pub(super) fn probe(drm: &impl ControlDevice, plane_handle: plane::Handle) -> Self {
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

    pub(super) fn add_detach(&self, req: &mut AtomicModeReq, plane_handle: plane::Handle) {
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

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the complete atomic KMS plane property tuple for a single plane update"
    )]
    pub(super) fn add_fullscreen_fb(
        &self,
        req: &mut AtomicModeReq,
        plane_handle: plane::Handle,
        crtc: crtc::Handle,
        fb: smithay::reexports::drm::control::framebuffer::Handle,
        size: (u32, u32),
        rotation: Transform,
        damage_clips: Option<property::Value<'_>>,
        in_fence_fd: Option<i64>,
    ) {
        let (w, h) = size;
        if let Some(prop) = self.crtc_id {
            req.add_property(plane_handle, prop, property::Value::CRTC(Some(crtc)));
        }
        if let Some(prop) = self.fb_id {
            req.add_property(plane_handle, prop, property::Value::Framebuffer(Some(fb)));
        }
        if let Some(prop) = self.src_x {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(0));
        }
        if let Some(prop) = self.src_y {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(0));
        }
        if let Some(prop) = self.src_w {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(u64::from(w) << 16),
            );
        }
        if let Some(prop) = self.src_h {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(u64::from(h) << 16),
            );
        }
        if let Some(prop) = self.crtc_x {
            req.add_property(plane_handle, prop, property::Value::SignedRange(0));
        }
        if let Some(prop) = self.crtc_y {
            req.add_property(plane_handle, prop, property::Value::SignedRange(0));
        }
        if let Some(prop) = self.crtc_w {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(u64::from(w)),
            );
        }
        if let Some(prop) = self.crtc_h {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(u64::from(h)),
            );
        }
        if let Some(prop) = self.rotation {
            req.add_property(
                plane_handle,
                prop,
                property::Value::Bitmask(drm_transform_rotation_bits(rotation)),
            );
        }
        if let Some(prop) = self.alpha {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(u64::from(u16::MAX)),
            );
        }
        if let Some(prop) = self.fb_damage_clips {
            let val = damage_clips.unwrap_or(property::Value::Blob(0));
            req.add_property(plane_handle, prop, val);
        }
        if let Some(prop) = self.in_fence_fd {
            req.add_property(
                plane_handle,
                prop,
                property::Value::SignedRange(in_fence_fd.unwrap_or(-1)),
            );
        }
    }

    pub(super) fn add_plane_state(
        &self,
        req: &mut AtomicModeReq,
        plane_handle: plane::Handle,
        crtc: crtc::Handle,
        config: &smithay::backend::drm::PlaneConfig<'_>,
    ) {
        use std::os::fd::AsRawFd;
        if let Some(prop) = self.crtc_id {
            req.add_property(plane_handle, prop, property::Value::CRTC(Some(crtc)));
        }
        if let Some(prop) = self.fb_id {
            req.add_property(
                plane_handle,
                prop,
                property::Value::Framebuffer(Some(config.fb)),
            );
        }
        let src_x = (config.src.loc.x * 65_536.0).round().max(0.0) as u64;
        let src_y = (config.src.loc.y * 65_536.0).round().max(0.0) as u64;
        let src_w = (config.src.size.w * 65_536.0).round().max(0.0) as u64;
        let src_h = (config.src.size.h * 65_536.0).round().max(0.0) as u64;
        if let Some(prop) = self.src_x {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(src_x));
        }
        if let Some(prop) = self.src_y {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(src_y));
        }
        if let Some(prop) = self.src_w {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(src_w));
        }
        if let Some(prop) = self.src_h {
            req.add_property(plane_handle, prop, property::Value::UnsignedRange(src_h));
        }
        if let Some(prop) = self.crtc_x {
            req.add_property(
                plane_handle,
                prop,
                property::Value::SignedRange(i64::from(config.dst.loc.x)),
            );
        }
        if let Some(prop) = self.crtc_y {
            req.add_property(
                plane_handle,
                prop,
                property::Value::SignedRange(i64::from(config.dst.loc.y)),
            );
        }
        if let Some(prop) = self.crtc_w {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(
                    u64::try_from(config.dst.size.w.max(0)).unwrap_or(0),
                ),
            );
        }
        if let Some(prop) = self.crtc_h {
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(
                    u64::try_from(config.dst.size.h.max(0)).unwrap_or(0),
                ),
            );
        }
        if let Some(prop) = self.rotation {
            req.add_property(
                plane_handle,
                prop,
                property::Value::Bitmask(drm_transform_rotation_bits(config.transform)),
            );
        }
        if let Some(prop) = self.alpha {
            let alpha_u64 = (config.alpha.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u64;
            req.add_property(
                plane_handle,
                prop,
                property::Value::UnsignedRange(alpha_u64),
            );
        }
        if let Some(prop) = self.fb_damage_clips {
            let val = config.damage_clips.unwrap_or(property::Value::Blob(0));
            req.add_property(plane_handle, prop, val);
        }
        if let Some(prop) = self.in_fence_fd {
            let fd = config
                .fence
                .as_ref()
                .map_or(-1_i64, |f| i64::from(f.as_raw_fd()));
            req.add_property(plane_handle, prop, property::Value::SignedRange(fd));
        }
    }
}

/// Probed connector HDR handles and cached static metadata blob ownership.
#[derive(Debug, Clone, Default)]
pub(super) struct ProbedHdrProps {
    pub(super) crtc_id_prop: Option<property::Handle>,
    pub(super) colorspace_prop: Option<property::Handle>,
    pub(super) colorspace_bt2020_rgb: Option<u64>,
    pub(super) colorspace_default: Option<u64>,
    pub(super) max_bpc_prop: Option<property::Handle>,
    pub(super) max_bpc_range: Option<(u64, u64)>,
    pub(super) initial_max_bpc: Option<u64>,
    pub(super) hdr_metadata_prop: Option<property::Handle>,
}

impl ProbedHdrProps {
    pub(super) const fn is_supported(&self) -> bool {
        self.colorspace_prop.is_some()
            && self.colorspace_bt2020_rgb.is_some()
            && self.colorspace_default.is_some()
            && self.hdr_metadata_prop.is_some()
    }

    pub(super) const fn has_any_hdr_prop(&self) -> bool {
        self.colorspace_prop.is_some()
            || self.max_bpc_prop.is_some()
            || self.hdr_metadata_prop.is_some()
    }

    pub(super) fn target_max_bpc(&self, output_bpc: OutputBpc) -> Option<u64> {
        let (min_bpc, max_bpc) = self.max_bpc_range?;
        let desired = u64::from(output_bpc.as_u8().unwrap_or(10));
        Some(desired.clamp(min_bpc, max_bpc))
    }

    pub(super) fn add_enable_props(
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

    pub(super) fn add_reset_props(&self, req: &mut AtomicModeReq, connector: connector::Handle) {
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
pub(super) struct DrmHdrController {
    props: ProbedHdrProps,
    active_metadata_blob: Option<u64>,
    applied_metadata_bytes: Option<[u8; HDR_OUTPUT_METADATA_LEN]>,
}

impl DrmHdrController {
    pub(super) fn probe(drm: &impl ControlDevice, connector: connector::Handle) -> Self {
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

    pub(super) const fn props(&self) -> &ProbedHdrProps {
        &self.props
    }

    pub(super) const fn is_supported(&self) -> bool {
        self.props.is_supported()
    }

    pub(super) const fn has_any_prop(&self) -> bool {
        self.props.has_any_hdr_prop()
    }

    #[cfg(test)]
    pub(super) const fn active_metadata_blob(&self) -> Option<u64> {
        self.active_metadata_blob
    }

    #[cfg(test)]
    pub(super) fn applied_metadata_bytes(&self) -> Option<&[u8; HDR_OUTPUT_METADATA_LEN]> {
        self.applied_metadata_bytes.as_ref()
    }

    pub(super) fn invalidate_cache(&mut self) {
        self.applied_metadata_bytes = None;
    }

    pub(super) fn has_non_default_kernel_state(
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

    pub(super) fn replace_active_metadata_blob(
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

    pub(super) fn destroy_active_blob(&mut self, drm: &impl ControlDevice) {
        if let Some(old_blob) = self.active_metadata_blob.take() {
            destroy_metadata_blob_with_warn(drm, old_blob);
        }
        self.applied_metadata_bytes = None;
    }

    /// Resets `HDR_OUTPUT_METADATA = 0`, `Colorspace = "Default"`, and restored initial `"max bpc"`
    /// in a single `ALLOW_MODESET` `AtomicModeReq`, unconditionally destroying any owned metadata
    /// blob afterward.
    pub(super) fn reset(&mut self, drm: &impl ControlDevice, connector: connector::Handle) {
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
pub(super) fn overlay_planes_attached_to_crtc(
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
pub(super) fn clear_slot_crtc_atomic(drm: &DrmDevice, slot: &mut DrmOutputSlot, reset_hdr: bool) {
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

/// Evaluates the 5-part HDR capability contract for an output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct HdrCapabilityInputs {
    pub(super) is_atomic: bool,
    pub(super) supports_dmabuf_export: bool,
    pub(super) hdr_props_supported: bool,
    pub(super) has_shared_10bit_pq_format: bool,
    pub(super) edid_is_hdr_capable: bool,
    pub(super) force_hdr_capable: bool,
}

impl HdrCapabilityInputs {
    #[must_use]
    pub(super) const fn is_hdr_capable(self) -> bool {
        self.is_atomic
            && self.supports_dmabuf_export
            && self.hdr_props_supported
            && self.has_shared_10bit_pq_format
            && (self.edid_is_hdr_capable || self.force_hdr_capable)
    }
}

/// Returns `true` if `fourcc` is one of the 10-bit HDR scanout FourCCs (`XB30`/`AB30`/`XR30`/`AR30`).
#[must_use]
pub(super) const fn is_hdr_scanout_fourcc(fourcc: smithay::backend::allocator::Fourcc) -> bool {
    matches!(
        fourcc,
        smithay::backend::allocator::Fourcc::Xbgr2101010
            | smithay::backend::allocator::Fourcc::Abgr2101010
            | smithay::backend::allocator::Fourcc::Xrgb2101010
            | smithay::backend::allocator::Fourcc::Argb2101010
    )
}

/// Returns the `wgpu::TextureFormat` expected for a DRM output slot's negotiated scanout config.
#[must_use]
pub(super) const fn expected_scanout_wgpu_format(hdr_enabled: bool) -> wgpu::TextureFormat {
    if hdr_enabled {
        wgpu::TextureFormat::Rgb10a2Unorm
    } else {
        wgpu::TextureFormat::Bgra8Unorm
    }
}

/// Helper checking whether a live slot's `swapchain` FourCC matches `hdr_enabled` polarity.
#[must_use]
pub(super) const fn scanout_polarity_matches(
    fourcc: smithay::backend::allocator::Fourcc,
    hdr_enabled: bool,
) -> bool {
    is_hdr_scanout_fourcc(fourcc) == hdr_enabled
}

// Re-export commit error check cleanly for submodules.
pub(super) fn is_io_error_busy(err: &std::io::Error) -> bool {
    super::cursor_plan::is_io_error_busy(err)
}
