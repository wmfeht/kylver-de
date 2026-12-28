// SPDX-License-Identifier: MIT

use kylver_core::hdr::EffectiveOutputCalibration;
use kylver_gpu::wgpu;
use kylver_tokens::hdr::HdrMetadataMode;
use smithay::backend::allocator::Fourcc;

use crate::edid::EdidHdrCapabilities;

pub(in crate::backend::drm) const HDR_OUTPUT_METADATA_LEN: usize = 32;

const HDMI_STATIC_METADATA_TYPE1: u32 = 0;

const HDMI_EOTF_SMPTE_ST2084: u8 = 2;

pub(in crate::backend::drm) const CIE_XY_MAX_ENCODED: u16 = 0xC350;

pub(in crate::backend::drm) const BT2020_RGB_XY: [[f32; 2]; 3] =
    [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];

pub(in crate::backend::drm) const D65_WHITE_XY: [f32; 2] = [0.3127, 0.3290];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::backend::drm) struct HdrOutputMetadataInput {
    pub(in crate::backend::drm) primaries_xy: [[f32; 2]; 3],
    pub(in crate::backend::drm) white_point_xy: [f32; 2],
    pub(in crate::backend::drm) max_display_mastering_lum: f32,
    pub(in crate::backend::drm) min_display_mastering_lum: f32,
    pub(in crate::backend::drm) max_cll: f32,
    pub(in crate::backend::drm) max_fall: f32,
}

impl HdrOutputMetadataInput {
    pub(in crate::backend::drm) fn from_calibration(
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

#[must_use]
pub(in crate::backend::drm) fn pack_hdr_output_metadata(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::backend::drm) struct HdrCapabilityInputs {
    pub(in crate::backend::drm) is_atomic: bool,
    pub(in crate::backend::drm) supports_dmabuf_export: bool,
    pub(in crate::backend::drm) hdr_props_supported: bool,
    pub(in crate::backend::drm) has_shared_10bit_pq_format: bool,
    pub(in crate::backend::drm) edid_is_hdr_capable: bool,
    pub(in crate::backend::drm) force_hdr_capable: bool,
}

impl HdrCapabilityInputs {
    #[must_use]
    pub(in crate::backend::drm) const fn is_hdr_capable(self) -> bool {
        self.is_atomic
            && self.supports_dmabuf_export
            && self.hdr_props_supported
            && self.has_shared_10bit_pq_format
            && (self.edid_is_hdr_capable || self.force_hdr_capable)
    }
}

#[must_use]
pub(in crate::backend::drm) const fn is_hdr_scanout_fourcc(fourcc: Fourcc) -> bool {
    matches!(
        fourcc,
        Fourcc::Xbgr2101010 | Fourcc::Abgr2101010 | Fourcc::Xrgb2101010 | Fourcc::Argb2101010
    )
}

#[must_use]
pub(in crate::backend::drm) const fn expected_scanout_wgpu_format(
    hdr_enabled: bool,
) -> wgpu::TextureFormat {
    if hdr_enabled {
        wgpu::TextureFormat::Rgb10a2Unorm
    } else {
        wgpu::TextureFormat::Bgra8Unorm
    }
}

#[must_use]
pub(in crate::backend::drm) const fn scanout_polarity_matches(
    fourcc: Fourcc,
    hdr_enabled: bool,
) -> bool {
    is_hdr_scanout_fourcc(fourcc) == hdr_enabled
}
