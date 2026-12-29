// SPDX-License-Identifier: MIT

use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use kylver_core::hdr::{
    HlgDisplayRange, LuminanceRange, Mat3, PQ_MAX_NITS, bt1886_k, decode_sdr_eotf_rgb,
    hlg_black_lift_beta, identity_mat3, linear_to_pq, mul_mat3_vec3, rec709_to_bt2020_matrix,
};
use kylver_tokens::hdr::{
    DEFAULT_SDR_WHITE_NITS, HdrContentConfig, InverseToneMapMode, SdrEotfMode, SdrToHdrConfig,
    ToneMapOperator,
};

use super::draws::{QuadUniforms, clamp_opacity};

pub const INPUT_KIND_SDR: u32 = 0;
pub const INPUT_KIND_PQ: u32 = 1;
pub const INPUT_KIND_HLG: u32 = 2;
pub const INPUT_KIND_EXT_LINEAR: u32 = 3;
pub const INPUT_KIND_DESKTOP_CHROME_SDR: u32 = 4;
pub const INPUT_KIND_LINEAR_BT2020_PASSTHROUGH: u32 = 5;
pub const INPUT_KIND_ICC_MATRIX_TRC: u32 = 6;
pub const INPUT_KIND_ICC_LUT_3D: u32 = 7;

pub const SDR_EOTF_SRGB_PIECEWISE: u32 = 0;
pub const SDR_EOTF_GAMMA22: u32 = 1;
pub const SDR_EOTF_GAMMA24: u32 = 2;
pub const SDR_EOTF_POWER: u32 = 3;
pub const SDR_EOTF_BT1886: u32 = 4;

pub const ALPHA_MODE_PREMULTIPLIED_ELECTRICAL: u32 = 0;
pub const ALPHA_MODE_PREMULTIPLIED_OPTICAL: u32 = 1;
pub const ALPHA_MODE_STRAIGHT: u32 = 2;

pub const ITM_MODE_OFF: u32 = 0;
pub const ITM_MODE_HIGHLIGHT_ROLLOUT: u32 = 1;
pub const ITM_MODE_AUTO_HDR: u32 = 2;

pub const HDR_TONE_MAP_PASSTHROUGH: u32 = 0;
pub const HDR_TONE_MAP_BT2390_EETF: u32 = 1;
pub const HDR_TONE_MAP_SPLINE_ROLLOFF: u32 = 2;
pub const HDR_TONE_MAP_HARD_CLIP: u32 = 3;

pub const COLOR_FLAG_ALPHA_MODE_MASK: u32 = 0b11;
pub const COLOR_FLAG_LIMITED_RANGE: u32 = 1 << 2;
pub const COLOR_FLAG_OUTPUT_IS_SDR: u32 = 1 << 3;
pub const COLOR_FLAG_TARGET_IS_SRGB_FORMAT: u32 = 1 << 4;
pub const COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED: u32 = 1 << 5;
pub const COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020: u32 = 1 << 6;
pub const COLOR_FLAG_GAMUT_INTENT_RELATIVE: u32 = 1 << 7;

pub const LIMITED_RANGE_8BIT_OFFSET: f32 = 16.0 / 255.0;
pub const LIMITED_RANGE_8BIT_SCALE: f32 = 255.0 / 219.0;
pub const LIMITED_RANGE_10BIT_OFFSET: f32 = 64.0 / 1023.0;
pub const LIMITED_RANGE_10BIT_SCALE: f32 = 1023.0 / 876.0;

pub const DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS: f32 = 80.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScenePipelineMode {
    #[default]
    SdrFast,
    HdrScene,
    SdrWithHdrTonemap,
    BrushedMetal,
}

impl ScenePipelineMode {
    #[must_use]
    pub const fn uses_hdr_shader(self) -> bool {
        matches!(self, Self::HdrScene | Self::SdrWithHdrTonemap)
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct QuadColorUniforms {
    pub input_kind: u32,
    pub sdr_eotf_mode: u32,
    pub tone_map_mode: u32,
    pub color_flags: u32,
    pub params_a: [f32; 4],
    pub params_b: [f32; 4],
    pub primaries_row0: [f32; 4],
    pub primaries_row1: [f32; 4],
    pub primaries_row2: [f32; 4],
    pub params_c: [f32; 4],
    pub black_params: [f32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct HdrQuadUniforms {
    quad: QuadUniforms,
    color: QuadColorUniforms,
}

const _: () = {
    assert!(size_of::<QuadColorUniforms>() == 128);
    assert!(size_of::<QuadColorUniforms>().is_multiple_of(16));
    assert!(size_of::<HdrQuadUniforms>() == 256);
    assert!(size_of::<HdrQuadUniforms>().is_multiple_of(16));
};

struct SimpleSdrSpec {
    input_kind: u32,
    primaries: Mat3,
    white_nits: f32,
    eotf: SdrEotfMode,
    alpha_mode: u32,
}

impl HdrQuadUniforms {
    pub(super) const fn new(quad: QuadUniforms, color: QuadColorUniforms) -> Self {
        Self { quad, color }
    }
}

impl QuadColorUniforms {
    #[must_use]
    pub const fn mat3_to_rows(m: Mat3) -> [[f32; 4]; 3] {
        [
            [m[0][0], m[0][1], m[0][2], 0.0],
            [m[1][0], m[1][1], m[1][2], 0.0],
            [m[2][0], m[2][1], m[2][2], 0.0],
        ]
    }

    #[must_use]
    pub fn sdr_eotf_params(mode: SdrEotfMode) -> (u32, f32) {
        match mode {
            SdrEotfMode::SrgbPiecewise => (SDR_EOTF_SRGB_PIECEWISE, 2.2),
            SdrEotfMode::Gamma22 => (SDR_EOTF_GAMMA22, 2.2),
            SdrEotfMode::Gamma24 => (SDR_EOTF_GAMMA24, 2.4),
            SdrEotfMode::Bt1886 { .. } => (SDR_EOTF_BT1886, 2.4),
            SdrEotfMode::Custom { gamma } => {
                let g = if gamma.is_finite() {
                    gamma.clamp(1.0, 10.0)
                } else {
                    2.2
                };
                (SDR_EOTF_POWER, g)
            }
        }
    }

    #[must_use]
    pub fn sdr_eotf_from_params(mode: u32, gamma: f32) -> SdrEotfMode {
        match mode {
            SDR_EOTF_SRGB_PIECEWISE => SdrEotfMode::SrgbPiecewise,
            SDR_EOTF_GAMMA24 | SDR_EOTF_BT1886 => SdrEotfMode::Gamma24,
            SDR_EOTF_POWER => {
                let g = if gamma.is_finite() {
                    gamma.clamp(1.0, 10.0)
                } else {
                    2.2
                };
                SdrEotfMode::Custom { gamma: g }
            }
            _ => SdrEotfMode::Gamma22,
        }
    }

    fn simple_sdr_uniforms(spec: SimpleSdrSpec) -> Self {
        let (eotf_mode, power_gamma) = Self::sdr_eotf_params(spec.eotf);
        let [r0, r1, r2] = Self::mat3_to_rows(spec.primaries);
        let safe_white = sanitize_positive(spec.white_nits, DEFAULT_SDR_WHITE_NITS);
        Self {
            input_kind: spec.input_kind,
            sdr_eotf_mode: eotf_mode,
            tone_map_mode: ITM_MODE_OFF,
            color_flags: spec.alpha_mode & COLOR_FLAG_ALPHA_MODE_MASK,
            params_a: [safe_white, power_gamma, 1.0, 1.0],
            params_b: [0.0, 0.75, safe_white, 0.0],
            primaries_row0: r0,
            primaries_row1: r1,
            primaries_row2: r2,
            params_c: [safe_white, 0.0, 1.0, sdr_eotf_bt1886_k(spec.eotf)],
            black_params: [0.0; 4],
        }
    }

    #[must_use]
    pub fn desktop_chrome_sdr(white_nits: f32, eotf: SdrEotfMode, alpha_mode: u32) -> Self {
        Self::simple_sdr_uniforms(SimpleSdrSpec {
            input_kind: INPUT_KIND_DESKTOP_CHROME_SDR,
            primaries: rec709_to_bt2020_matrix(),
            white_nits,
            eotf,
            alpha_mode,
        })
    }

    #[must_use]
    pub const fn linear_bt2020_passthrough() -> Self {
        Self {
            input_kind: INPUT_KIND_LINEAR_BT2020_PASSTHROUGH,
            sdr_eotf_mode: SDR_EOTF_SRGB_PIECEWISE,
            tone_map_mode: HDR_TONE_MAP_PASSTHROUGH,
            color_flags: ALPHA_MODE_PREMULTIPLIED_OPTICAL,
            params_a: [1.0, 1.0, 1.0, 1.0],
            params_b: [0.0, 0.0, 0.0, 0.0],
            primaries_row0: [1.0, 0.0, 0.0, 0.0],
            primaries_row1: [0.0, 1.0, 0.0, 0.0],
            primaries_row2: [0.0, 0.0, 1.0, 0.0],
            params_c: [DEFAULT_SDR_WHITE_NITS, 0.0, 1.0, 0.0],
            black_params: [0.0; 4],
        }
    }

    #[must_use]
    pub fn from_icc_matrix_trc(rgb_to_bt2020: Mat3, white_nits: f32, alpha_mode: u32) -> Self {
        Self::simple_sdr_uniforms(SimpleSdrSpec {
            input_kind: INPUT_KIND_ICC_MATRIX_TRC,
            primaries: rgb_to_bt2020,
            white_nits,
            eotf: SdrEotfMode::SrgbPiecewise,
            alpha_mode,
        })
    }

    #[must_use]
    pub fn from_icc_lut_3d(white_nits: f32, alpha_mode: u32) -> Self {
        Self::simple_sdr_uniforms(SimpleSdrSpec {
            input_kind: INPUT_KIND_ICC_LUT_3D,
            primaries: identity_mat3(),
            white_nits,
            eotf: SdrEotfMode::SrgbPiecewise,
            alpha_mode,
        })
    }

    #[must_use]
    pub fn from_sdr_config(
        cfg: &SdrToHdrConfig,
        primaries_to_bt2020: Mat3,
        alpha_mode: u32,
    ) -> Self {
        let (eotf_mode, power_gamma) = Self::sdr_eotf_params(cfg.eotf);
        let [r0, r1, r2] = Self::mat3_to_rows(primaries_to_bt2020);
        let white = sanitize_positive(cfg.sdr_white_nits, DEFAULT_SDR_WHITE_NITS);
        let contrast = sanitize_positive(cfg.contrast, 1.0);
        let saturation = sanitize_non_negative(cfg.saturation, 1.0);
        let black_offset = sanitize_finite(cfg.black_level_offset, 0.0);
        let itm_knee = sanitize_finite(cfg.itm_knee, 0.75).clamp(0.0, 0.9999);
        let itm_peak = sanitize_positive(cfg.itm_peak_nits, white).max(white);
        let itm_strength = sanitize_non_negative(cfg.itm_strength, 0.6).min(1.0);
        let itm_mode = match cfg.inverse_tone_map {
            InverseToneMapMode::Off => ITM_MODE_OFF,
            InverseToneMapMode::HighlightRollout => ITM_MODE_HIGHLIGHT_ROLLOUT,
            InverseToneMapMode::AutoHdr => ITM_MODE_AUTO_HDR,
        };
        Self {
            input_kind: INPUT_KIND_SDR,
            sdr_eotf_mode: eotf_mode,
            tone_map_mode: itm_mode,
            color_flags: alpha_mode & COLOR_FLAG_ALPHA_MODE_MASK,
            params_a: [white, power_gamma, contrast, saturation],
            params_b: [black_offset, itm_knee, itm_peak, itm_strength],
            primaries_row0: r0,
            primaries_row1: r1,
            primaries_row2: r2,
            params_c: [white, 0.0, 1.0, sdr_eotf_bt1886_k(cfg.eotf)],
            black_params: [0.0; 4],
        }
    }

    #[must_use]
    pub fn from_hdr_config(
        input_kind: u32,
        cfg: &HdrContentConfig,
        primaries_to_bt2020: Mat3,
        source_max_nits: f32,
        target_peak_nits: f32,
        alpha_mode: u32,
    ) -> Self {
        let [r0, r1, r2] = Self::mat3_to_rows(primaries_to_bt2020);
        let exposure_gain = sanitize_positive(cfg.exposure_ev.exp2(), 1.0);
        let target_peak = sanitize_positive(target_peak_nits, 1000.0);
        let base_source_max = if input_kind == INPUT_KIND_HLG {
            target_peak
        } else {
            sanitize_positive(source_max_nits, target_peak)
        };
        let source_max_eff = sanitize_positive(base_source_max * exposure_gain, target_peak);
        let midtone_gamma = sanitize_positive(cfg.midtone_gamma, 1.0);
        let rolloff_knee = sanitize_finite(cfg.rolloff_knee, 0.75).clamp(0.50, 0.95);
        let saturation = sanitize_non_negative(cfg.saturation, 1.0);
        let target_peak_pq = linear_to_pq(target_peak / PQ_MAX_NITS);
        let black_offset =
            sanitize_finite(cfg.black_level_offset, 0.0).clamp(-0.5 * target_peak_pq, 0.05);
        let tone_map_mode = match cfg.tone_map {
            ToneMapOperator::Passthrough => HDR_TONE_MAP_PASSTHROUGH,
            ToneMapOperator::Bt2390Eetf => HDR_TONE_MAP_BT2390_EETF,
            ToneMapOperator::SplineRolloff => HDR_TONE_MAP_SPLINE_ROLLOFF,
            ToneMapOperator::HardClip => HDR_TONE_MAP_HARD_CLIP,
        };
        let mut color_flags = alpha_mode & COLOR_FLAG_ALPHA_MODE_MASK;
        if cfg.tone_map == ToneMapOperator::Passthrough {
            color_flags |= COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED;
        }
        Self {
            input_kind,
            sdr_eotf_mode: SDR_EOTF_SRGB_PIECEWISE,
            tone_map_mode,
            color_flags,
            params_a: [exposure_gain, midtone_gamma, rolloff_knee, saturation],
            params_b: [
                black_offset,
                source_max_eff,
                target_peak,
                DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS,
            ],
            primaries_row0: r0,
            primaries_row1: r1,
            primaries_row2: r2,
            params_c: [DEFAULT_SDR_WHITE_NITS, 0.0, 1.0, 0.0],
            black_params: [0.0; 4],
        }
    }

    #[must_use]
    pub const fn with_alpha_mode(mut self, alpha_mode: u32) -> Self {
        self.color_flags = (self.color_flags & !COLOR_FLAG_ALPHA_MODE_MASK)
            | (alpha_mode & COLOR_FLAG_ALPHA_MODE_MASK);
        self
    }

    #[must_use]
    pub const fn with_limited_range(mut self, limited: bool, is_10bit: bool) -> Self {
        if limited {
            self.color_flags |= COLOR_FLAG_LIMITED_RANGE;
            if is_10bit {
                self.params_c[1] = LIMITED_RANGE_10BIT_OFFSET;
                self.params_c[2] = LIMITED_RANGE_10BIT_SCALE;
            } else {
                self.params_c[1] = LIMITED_RANGE_8BIT_OFFSET;
                self.params_c[2] = LIMITED_RANGE_8BIT_SCALE;
            }
        } else {
            self.color_flags &= !COLOR_FLAG_LIMITED_RANGE;
            self.params_c[1] = 0.0;
            self.params_c[2] = 1.0;
        }
        self
    }

    #[must_use]
    pub fn with_output_is_sdr(mut self, is_sdr: bool, sdr_reference_nits: f32) -> Self {
        if is_sdr {
            self.color_flags |= COLOR_FLAG_OUTPUT_IS_SDR;
            self.params_c[0] = sanitize_positive(sdr_reference_nits, DEFAULT_SDR_WHITE_NITS);
        } else {
            self.color_flags &= !COLOR_FLAG_OUTPUT_IS_SDR;
        }
        self
    }

    #[must_use]
    pub const fn with_target_is_srgb(mut self, is_srgb: bool) -> Self {
        if is_srgb {
            self.color_flags |= COLOR_FLAG_TARGET_IS_SRGB_FORMAT;
        } else {
            self.color_flags &= !COLOR_FLAG_TARGET_IS_SRGB_FORMAT;
        }
        self
    }

    #[must_use]
    pub fn with_ext_linear_primary_max_nits(mut self, max_nits: f32) -> Self {
        self.params_b[3] = sanitize_positive(max_nits, DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS);
        self
    }

    #[must_use]
    pub fn with_black_floor(mut self, source_min_nits: f32, target_min_nits: f32) -> Self {
        self.black_params[0] = sanitize_non_negative(source_min_nits, 0.0);
        self.black_params[1] = sanitize_non_negative(target_min_nits, 0.0);
        self
    }

    #[must_use]
    pub fn with_hlg_display_black(mut self, min_lum_nits: f32) -> Self {
        let peak_nits = sanitize_positive(self.params_b[2], 1000.0);
        self.black_params[2] = hlg_black_lift_beta(HlgDisplayRange {
            min_lum_nits: sanitize_non_negative(min_lum_nits, 0.0),
            peak_nits,
        });
        self
    }

    #[must_use]
    pub const fn with_relative_gamut_intent(mut self, relative: bool) -> Self {
        if relative {
            self.color_flags |= COLOR_FLAG_GAMUT_INTENT_RELATIVE;
        } else {
            self.color_flags &= !COLOR_FLAG_GAMUT_INTENT_RELATIVE;
        }
        self
    }

    #[must_use]
    pub const fn with_calibrated_sdr_linear_bt2020(mut self, enabled: bool) -> Self {
        if enabled {
            self.color_flags |= COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020;
        } else {
            self.color_flags &= !COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020;
        }
        self
    }

    pub(super) fn chrome_clear_params(chrome: Option<Self>) -> (f32, SdrEotfMode) {
        match chrome {
            Some(c) => {
                let white = sanitize_positive(c.params_a[0], DEFAULT_SDR_WHITE_NITS);
                let eotf = if c.sdr_eotf_mode == SDR_EOTF_BT1886 {
                    let k = sanitize_non_negative(c.params_c[3], 0.0).min(1.0 - f32::EPSILON);
                    SdrEotfMode::Bt1886 {
                        min_lum: k.powf(2.4) * white,
                        max_lum: white,
                    }
                } else {
                    Self::sdr_eotf_from_params(c.sdr_eotf_mode, c.params_a[1])
                };
                (white, eotf)
            }
            None => (DEFAULT_SDR_WHITE_NITS, SdrEotfMode::Gamma22),
        }
    }

    pub(super) fn fallback_chrome(alpha_mode: u32) -> Self {
        Self::desktop_chrome_sdr(DEFAULT_SDR_WHITE_NITS, SdrEotfMode::Gamma22, alpha_mode)
    }
}

#[must_use]
pub fn linearize_clear_color(
    clear_color: [f32; 4],
    white_nits: f32,
    eotf: SdrEotfMode,
) -> [f32; 4] {
    let a = clamp_opacity(clear_color[3]);
    let safe_white = sanitize_positive(white_nits, DEFAULT_SDR_WHITE_NITS);
    let linear_709 = decode_sdr_eotf_rgb([clear_color[0], clear_color[1], clear_color[2]], eotf);
    let linear_2020 = mul_mat3_vec3(rec709_to_bt2020_matrix(), linear_709);
    [
        linear_2020[0].max(0.0) * safe_white * a,
        linear_2020[1].max(0.0) * safe_white * a,
        linear_2020[2].max(0.0) * safe_white * a,
        a,
    ]
}

pub(crate) fn sanitize_positive(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

fn sanitize_non_negative(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        fallback
    }
}

fn sanitize_finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn sdr_eotf_bt1886_k(mode: SdrEotfMode) -> f32 {
    match mode {
        SdrEotfMode::Bt1886 { min_lum, max_lum } => bt1886_k(LuminanceRange {
            min_nits: min_lum,
            max_nits: max_lum,
        }),
        _ => 0.0,
    }
}

pub(super) fn select_pipeline_mode(
    target_format: wgpu::TextureFormat,
    item_color: Option<&QuadColorUniforms>,
) -> ScenePipelineMode {
    if target_format == wgpu::TextureFormat::Rgba16Float {
        ScenePipelineMode::HdrScene
    } else if item_color.is_some() {
        ScenePipelineMode::SdrWithHdrTonemap
    } else {
        ScenePipelineMode::SdrFast
    }
}

pub(super) fn resolve_color_uniforms(
    target_format: wgpu::TextureFormat,
    mode: ScenePipelineMode,
    frame_chrome: Option<QuadColorUniforms>,
    explicit: Option<QuadColorUniforms>,
    default_alpha_mode: u32,
    is_physical_backdrop: bool,
) -> QuadColorUniforms {
    let mut color = match explicit {
        Some(c) => c,
        None if mode == ScenePipelineMode::HdrScene && is_physical_backdrop => {
            QuadColorUniforms::linear_bt2020_passthrough()
        }
        None if mode == ScenePipelineMode::HdrScene => frame_chrome.map_or_else(
            || QuadColorUniforms::fallback_chrome(default_alpha_mode),
            |c| c.with_alpha_mode(default_alpha_mode),
        ),
        None => QuadColorUniforms::zeroed(),
    };
    if mode == ScenePipelineMode::SdrWithHdrTonemap {
        color = color
            .with_output_is_sdr(true, color.params_c[0])
            .with_target_is_srgb(target_format.is_srgb());
    }
    color
}
