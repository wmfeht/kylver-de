// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_core::hdr::{
    CubeLut, Mat3, bt2020_to_rec709_matrix, decode_sdr_eotf_rgb, encode_sdr_oetf_rgb, linear_to_pq,
    mul_mat3_vec3, night_light_bt2020_matrix, rec709_to_bt2020_matrix,
};
use kylver_gpu::LutShaperMode;
use kylver_tokens::hdr::SdrEotfMode;

#[derive(Debug, Clone)]
pub(super) struct CursorCalibrationLut {
    pub(super) lut: Arc<CubeLut>,
    pub(super) generation: u64,
    pub(super) shaper_mode: LutShaperMode,
    pub(super) tetrahedral: bool,
    pub(super) output_is_encoded: bool,
}

#[derive(Debug, Clone)]
pub(super) struct CursorHdrEncoding {
    pub(super) hdr_enabled: bool,
    pub(super) desktop_sdr_white_nits: f32,
    pub(super) global_hdr_luminance_scale: f32,
    pub(super) effective_peak_nits: f32,
    pub(super) night_light_kelvin: u32,
    pub(super) eotf: SdrEotfMode,
    pub(super) calibration_lut: Option<CursorCalibrationLut>,
}

impl Default for CursorHdrEncoding {
    fn default() -> Self {
        Self {
            hdr_enabled: false,
            desktop_sdr_white_nits: 203.0,
            global_hdr_luminance_scale: 1.0,
            effective_peak_nits: 1_000.0,
            night_light_kelvin: 6_500,
            eotf: SdrEotfMode::Gamma22,
            calibration_lut: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CursorLutUploadKey {
    generation: u64,
    shaper_mode: u32,
    tetrahedral: bool,
    output_is_encoded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CursorHdrUploadKey {
    hdr_enabled: bool,
    desktop_sdr_white_nits_bits: u32,
    global_scale_bits: u32,
    effective_peak_bits: u32,
    night_light_kelvin: u32,
    eotf_tag: u8,
    eotf_gamma_bits: u32,
    eotf_extra_bits: u32,
    lut: Option<CursorLutUploadKey>,
}

impl CursorHdrEncoding {
    pub(super) fn upload_key(&self) -> CursorHdrUploadKey {
        let lut = self.calibration_lut.as_ref().map(|cal| CursorLutUploadKey {
            generation: cal.generation,
            shaper_mode: cal.shaper_mode as u32,
            tetrahedral: cal.tetrahedral,
            output_is_encoded: cal.output_is_encoded,
        });
        if !self.hdr_enabled && lut.is_none() {
            return CursorHdrUploadKey {
                hdr_enabled: false,
                desktop_sdr_white_nits_bits: 0,
                global_scale_bits: 0,
                effective_peak_bits: 0,
                night_light_kelvin: 6_500,
                eotf_tag: 0,
                eotf_gamma_bits: 0,
                eotf_extra_bits: 0,
                lut: None,
            };
        }
        let (eotf_tag, eotf_gamma_bits, eotf_extra_bits) = match self.eotf {
            SdrEotfMode::SrgbPiecewise => (0, 0, 0),
            SdrEotfMode::Gamma22 => (1, 0, 0),
            SdrEotfMode::Gamma24 => (2, 0, 0),
            SdrEotfMode::Bt1886 { min_lum, max_lum } => (4, min_lum.to_bits(), max_lum.to_bits()),
            SdrEotfMode::Custom { gamma } => (3, gamma.to_bits(), 0),
        };
        CursorHdrUploadKey {
            hdr_enabled: self.hdr_enabled,
            desktop_sdr_white_nits_bits: if self.hdr_enabled {
                self.desktop_sdr_white_nits.to_bits()
            } else {
                0
            },
            global_scale_bits: self.global_hdr_luminance_scale.to_bits(),
            effective_peak_bits: if self.hdr_enabled {
                self.effective_peak_nits.to_bits()
            } else {
                0
            },
            night_light_kelvin: self.night_light_kelvin,
            eotf_tag,
            eotf_gamma_bits,
            eotf_extra_bits,
            lut,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CursorPackSpec {
    pub(super) src_w: u32,
    pub(super) src_h: u32,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
    pub(super) dst_pitch: u32,
}

impl CursorPackSpec {
    const fn has_non_zero_dims(self) -> bool {
        self.src_w > 0 && self.src_h > 0 && self.dst_w > 0 && self.dst_h > 0
    }

    const fn sprite_fits_dst(self) -> bool {
        self.src_w <= self.dst_w && self.src_h <= self.dst_h
    }
}

fn validate_cursor_pack_dimensions(spec: CursorPackSpec) -> Result<(), String> {
    if !spec.has_non_zero_dims() {
        return Err("cursor dimensions must be non-zero".to_owned());
    }
    if !spec.sprite_fits_dst() {
        return Err(format!(
            "cursor sprite ({}x{}) exceeds cursor buffer ({}x{})",
            spec.src_w, spec.src_h, spec.dst_w, spec.dst_h
        ));
    }
    let min_pitch = spec
        .dst_w
        .checked_mul(4)
        .ok_or_else(|| "cursor row pitch overflow".to_owned())?;
    if spec.dst_pitch < min_pitch {
        return Err(format!(
            "cursor dumb buffer pitch ({}) is smaller than minimum ({min_pitch})",
            spec.dst_pitch
        ));
    }
    Ok(())
}

fn validate_cursor_pack_spec(
    src_len_actual: usize,
    dst_len_actual: usize,
    spec: CursorPackSpec,
    src_label: &str,
) -> Result<(usize, usize, usize), String> {
    validate_cursor_pack_dimensions(spec)?;
    let src_len = (spec.src_w as usize)
        .checked_mul(spec.src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "cursor source size overflow".to_owned())?;
    if src_len_actual < src_len {
        return Err(format!(
            "cursor source {src_label} buffer too short: {src_len_actual} < {src_len}"
        ));
    }
    let dst_len = (spec.dst_pitch as usize)
        .checked_mul(spec.dst_h as usize)
        .ok_or_else(|| "cursor destination size overflow".to_owned())?;
    if dst_len_actual < dst_len {
        return Err(format!(
            "cursor destination buffer too short: {dst_len_actual} < {dst_len}"
        ));
    }
    Ok(((spec.src_w as usize) * 4, spec.dst_pitch as usize, dst_len))
}

fn pack_cursor_rows<F>(
    src: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
    pack_row: F,
) -> Result<(), String>
where
    F: Fn(&[u8], &mut [u8]),
{
    let (src_stride, dst_stride, dst_len) =
        validate_cursor_pack_spec(src.len(), dst.len(), spec, "ARGB8888")?;

    dst[..dst_len].fill(0);

    for y in 0..(spec.src_h as usize) {
        let src_row = &src[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + src_stride];
        pack_row(src_row, dst_row);
    }
    Ok(())
}

fn pack_argb8888_premul_cursor(
    src_bgra: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
) -> Result<(), String> {
    pack_cursor_rows(src_bgra, dst, spec, |src_row, dst_row| {
        dst_row.copy_from_slice(src_row);
    })
}

pub(super) fn pack_argb8888_premul_cursor_hdr(
    src_bgra: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
    enc: &CursorHdrEncoding,
) -> Result<(), String> {
    if !enc.hdr_enabled && enc.calibration_lut.is_none() {
        return pack_argb8888_premul_cursor(src_bgra, dst, spec);
    }
    let encoder = CursorPixelEncoder {
        enc,
        rec709_to_bt2020: rec709_to_bt2020_matrix(),
        nl_matrix: night_light_bt2020_matrix(enc.night_light_kelvin),
        bt2020_to_rec709: bt2020_to_rec709_matrix(),
        scale_nits: enc.desktop_sdr_white_nits.max(0.0)
            * enc.global_hdr_luminance_scale.clamp(0.25, 1.0),
        peak_nits: enc.effective_peak_nits.max(1.0),
    };
    pack_cursor_rows(src_bgra, dst, spec, |src_row, dst_row| {
        encoder.encode_row(src_row, dst_row, spec.src_w as usize);
    })
}

struct CursorPixelEncoder<'a> {
    enc: &'a CursorHdrEncoding,
    rec709_to_bt2020: Mat3,
    nl_matrix: Mat3,
    bt2020_to_rec709: Mat3,
    scale_nits: f32,
    peak_nits: f32,
}

impl CursorPixelEncoder<'_> {
    fn encode_row(&self, src_row: &[u8], dst_row: &mut [u8], width: usize) {
        for x in 0..width {
            let off = x * 4;
            let a_u8 = src_row[off + 3];
            if a_u8 == 0 {
                dst_row[off..off + 4].fill(0);
                continue;
            }
            let a = f32::from(a_u8) / 255.0;
            let srgb = [
                (f32::from(src_row[off + 2]) / 255.0 / a).clamp(0.0, 1.0),
                (f32::from(src_row[off + 1]) / 255.0 / a).clamp(0.0, 1.0),
                (f32::from(src_row[off]) / 255.0 / a).clamp(0.0, 1.0),
            ];
            let out_rgb = if self.enc.hdr_enabled {
                self.encode_hdr_pixel(srgb)
            } else {
                self.encode_calibrated_sdr_pixel(srgb)
            };
            let quantize = |v: f32| (v * a * 255.0).round().clamp(0.0, 255.0) as u8;
            dst_row[off] = quantize(out_rgb[2]);
            dst_row[off + 1] = quantize(out_rgb[1]);
            dst_row[off + 2] = quantize(out_rgb[0]);
            dst_row[off + 3] = a_u8;
        }
    }

    fn encode_hdr_pixel(&self, srgb: [f32; 3]) -> [f32; 3] {
        let lin_709 = decode_sdr_eotf_rgb(srgb, self.enc.eotf);
        let nits_2020 =
            mul_mat3_vec3(self.rec709_to_bt2020, lin_709).map(|c| c.max(0.0) * self.scale_nits);
        let clamped =
            mul_mat3_vec3(self.nl_matrix, nits_2020).map(|c| c.clamp(0.0, self.peak_nits));
        let to_pq = |rgb: [f32; 3]| rgb.map(|c| linear_to_pq(c.clamp(0.0, 10_000.0) / 10_000.0));
        let Some(cal) = self.enc.calibration_lut.as_ref() else {
            return to_pq(clamped);
        };
        let u0 = if cal.shaper_mode == LutShaperMode::Pq {
            to_pq(clamped)
        } else {
            clamped.map(|c| c.clamp(0.0, 1.0))
        };
        let lut_out = cal.lut.sample(u0, cal.tetrahedral);
        if cal.output_is_encoded {
            lut_out.map(|c| c.clamp(0.0, 1.0))
        } else {
            to_pq(lut_out)
        }
    }

    fn encode_calibrated_sdr_pixel(&self, srgb: [f32; 3]) -> [f32; 3] {
        let Some(cal) = self.enc.calibration_lut.as_ref() else {
            return srgb;
        };
        let dimmer = self.enc.global_hdr_luminance_scale.clamp(0.25, 1.0);
        let lin_709 = decode_sdr_eotf_rgb(srgb, self.enc.eotf);
        let lin_2020 = mul_mat3_vec3(self.rec709_to_bt2020, lin_709).map(|c| c.max(0.0) * dimmer);
        let nl_2020 = mul_mat3_vec3(self.nl_matrix, lin_2020).map(|c| c.clamp(0.0, 1.0));
        let u0 = if cal.shaper_mode == LutShaperMode::SdrElectrical {
            let nl_709 = mul_mat3_vec3(self.bt2020_to_rec709, nl_2020).map(|c| c.clamp(0.0, 1.0));
            encode_sdr_oetf_rgb(nl_709, self.enc.eotf)
        } else {
            nl_2020
        };
        let lut_out = cal
            .lut
            .sample(u0, cal.tetrahedral)
            .map(|c| c.clamp(0.0, 1.0));
        if cal.output_is_encoded {
            lut_out
        } else {
            encode_sdr_oetf_rgb(lut_out, self.enc.eotf)
        }
    }
}

#[cfg(test)]
pub(super) fn pack_rgba_to_argb8888_cursor(
    src_rgba: &[u8],
    dst: &mut [u8],
    spec: CursorPackSpec,
) -> Result<(), String> {
    pack_cursor_rows(src_rgba, dst, spec, |src_row, dst_row| {
        premultiply_rgba_row_to_argb8888(src_row, dst_row, spec.src_w as usize);
    })
}

#[cfg(test)]
fn premultiply_rgba_row_to_argb8888(src_row: &[u8], dst_row: &mut [u8], width: usize) {
    for x in 0..width {
        let offset = x * 4;
        let r = src_row[offset];
        let g = src_row[offset + 1];
        let b = src_row[offset + 2];
        let a = src_row[offset + 3];
        let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u8;
        let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u8;
        let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u8;
        dst_row[offset] = pb;
        dst_row[offset + 1] = pg;
        dst_row[offset + 2] = pr;
        dst_row[offset + 3] = a;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibrated_sdr_cursor_applies_luminance_dimmer_and_exact_bt1886_key() {
        let size = 17_usize;
        let mut cube = format!("LUT_3D_SIZE {size}\n");
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let rf = (r as f32) / ((size - 1) as f32);
                    let gf = (g as f32) / ((size - 1) as f32);
                    let bf = (b as f32) / ((size - 1) as f32);
                    cube.push_str(&format!("{rf:.6} {gf:.6} {bf:.6}\n"));
                }
            }
        }
        let lut = Arc::new(kylver_core::hdr::parse_cube(&cube).expect("identity cube"));
        let cal = CursorCalibrationLut {
            lut,
            generation: 7,
            shaper_mode: LutShaperMode::SdrElectrical,
            tetrahedral: true,
            output_is_encoded: true,
        };
        let enc_full = CursorHdrEncoding {
            hdr_enabled: false,
            global_hdr_luminance_scale: 1.0,
            eotf: SdrEotfMode::Bt1886 {
                min_lum: 0.005,
                max_lum: 200.0,
            },
            calibration_lut: Some(cal),
            ..CursorHdrEncoding::default()
        };
        let enc_dim = CursorHdrEncoding {
            global_hdr_luminance_scale: 0.5,
            ..enc_full.clone()
        };
        let enc_other_bt1886 = CursorHdrEncoding {
            eotf: SdrEotfMode::Bt1886 {
                min_lum: 0.01,
                max_lum: 200.0,
            },
            ..enc_full.clone()
        };
        assert_ne!(enc_full.upload_key(), enc_dim.upload_key());
        assert_ne!(enc_full.upload_key(), enc_other_bt1886.upload_key());

        let src = [255_u8, 255, 255, 255];
        let spec = CursorPackSpec {
            src_w: 1,
            src_h: 1,
            dst_w: 1,
            dst_h: 1,
            dst_pitch: 4,
        };
        let mut dst_full = [0_u8; 4];
        let mut dst_dim = [0_u8; 4];
        pack_argb8888_premul_cursor_hdr(&src, &mut dst_full, spec, &enc_full).expect("full sdr");
        pack_argb8888_premul_cursor_hdr(&src, &mut dst_dim, spec, &enc_dim).expect("dim sdr");
        assert!(dst_dim[0] < dst_full[0] && dst_dim[1] < dst_full[1] && dst_dim[2] < dst_full[2]);
    }
}
