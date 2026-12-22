// SPDX-License-Identifier: MIT

//! Per-output HDR scene context and per-surface/SSD `QuadColorUniforms` resolution for Stage B.

use std::sync::Arc;

use kylver_core::{
    OutputId, WindowId,
    hdr::{
        CubeLut, Mat3, REC709_PRIMARIES, identity_mat3, night_light_bt2020_matrix,
        resolve_output_defaults, sdr_gamut_to_bt2020_matrix,
    },
};
use kylver_gpu::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, BlurColorTarget, CalibrationPatchParams,
    HdrOutputCalibration, HdrOutputEncodeParams, INPUT_KIND_EXT_LINEAR, INPUT_KIND_HLG,
    LutShaperMode, OutputTargetEncoding, OutputTransform, QuadColorUniforms,
};
use kylver_tokens::hdr::{
    DEFAULT_SDR_WHITE_NITS, EffectiveOutputCalibration, HdrContentConfig, InverseToneMapMode,
    SdrEotfMode, SdrToHdrConfig, SurfaceColorOverride,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

use crate::{
    color_management::{
        SurfaceColorDescription, SurfaceColorRange, SurfaceColorRenderIntent,
        SurfaceColorRepresentation, SurfacePrimaries, edid_calibration_from_summary,
        surface_color_description, surface_color_representation,
    },
    state::KylverState,
};

pub(super) use super::hdr_helpers::{
    HdrCalibrationHashInput, HdrGlobalHashInput, build_surface_scene_item, classify_hdr_input,
    compute_hdr_global_hash, compute_output_capture_tonemap_params, compute_scene_hdr_peak_nits,
    ext_linear_reference_scale, hash_quad_color_uniforms, is_10bit_resolved_buffer,
    is_relative_gamut_intent, map_alpha_mode, mix_backdrop_color_uniforms, primaries_matrix_for,
    resolve_hdr_source_max_nits, resolve_ime_parent_window_id, surface_desc_is_hdr,
    surface_min_lum_nits, surface_tf_to_sdr_eotf, window_is_native_hdr,
};
use super::types::OutputRenderTargetSpec;

/// Resolves effective calibration, Tier 1 output defaults, and capture SDR white level for
/// `output_id` (shared between `OutputHdrFrameState::resolve` and `capture/wgpu_readback.rs`).
#[must_use]
pub(crate) fn resolve_output_hdr_calibration(
    state: &KylverState,
    output_id: OutputId,
) -> (
    EffectiveOutputCalibration,
    SdrToHdrConfig,
    HdrContentConfig,
    f32,
) {
    let output = state.outputs.get(output_id);
    let output_name = output.map_or("", |o| o.info.name.as_str());
    let serial = output
        .map(|o| o.info.serial.as_str())
        .filter(|s| !s.trim().is_empty());
    let edid = output
        .map(|o| edid_calibration_from_summary(&o.info))
        .unwrap_or_default();
    let output_cfg = state.hdr_store.output_config_for(output_name, serial);
    let calibration = state
        .hdr_store
        .effective_calibration(output_name, serial, edid);
    let (default_sdr, default_hdr) =
        resolve_output_defaults(state.hdr_store.defaults(), output_cfg);
    let capture_sdr_white_nits = state
        .hdr_store
        .capture()
        .sdr_tonemap_white_nits
        .as_option()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(calibration.desktop_sdr_white_nits);
    (
        calibration,
        default_sdr,
        default_hdr,
        capture_sdr_white_nits,
    )
}

/// Returns `true` when rendering `spec` on `state` should route through the linear optical
/// BT.2020 `Rgba16Float` scene pipeline (`hdr_scene_target`).
#[cfg(test)]
#[must_use]
pub(super) fn output_uses_hdr_scene(state: &KylverState, spec: OutputRenderTargetSpec) -> bool {
    output_uses_hdr_scene_for_mode(state, spec, false)
}

#[must_use]
pub(super) fn output_uses_hdr_scene_for_mode(
    state: &KylverState,
    spec: OutputRenderTargetSpec,
    is_offscreen_capture: bool,
) -> bool {
    match spec.target_encoding {
        OutputTargetEncoding::SdrDirectBypass => false,
        OutputTargetEncoding::HdrPqScanout | OutputTargetEncoding::HdrLinearBt2020 => true,
        OutputTargetEncoding::SdrSrgb => {
            if output_id_is_hdr(state, spec.output_id) {
                return true;
            }
            if is_offscreen_capture {
                return false;
            }
            let cal = state.hdr_store.calibration();
            cal.has_active_lut(spec.output_id, false) || cal.has_active_patch(spec.output_id)
        }
    }
}

/// Returns `true` when `output_id` is currently operating in HDR mode (or simulated nested HDR).
#[must_use]
pub(crate) fn output_id_is_hdr(state: &KylverState, output_id: OutputId) -> bool {
    let out_hdr = state
        .outputs
        .get(output_id)
        .is_some_and(|o| o.info.hdr_enabled);
    out_hdr
        || (state.simulated_nested_hdr && state.primary_output().is_none_or(|p| p.id == output_id))
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedOutputLut {
    pub(super) generation: u64,
    pub(super) lut: Arc<CubeLut>,
    pub(super) shaper_mode: LutShaperMode,
    pub(super) tetrahedral: bool,
    pub(super) output_is_encoded: bool,
}

pub(super) fn hash_icc_digest(hash: &mut u64, digest: Option<[u8; 32]>) {
    use super::ghost_icons::fnv1a_mix_u64;
    let Some(bytes) = digest else {
        fnv1a_mix_u64(hash, 0);
        return;
    };
    fnv1a_mix_u64(hash, 1);
    for &word in bytes.as_chunks::<8>().0 {
        fnv1a_mix_u64(hash, u64::from_le_bytes(word));
    }
}

pub(super) fn mix_backdrop_icc_digest(
    h: &mut super::backdrop::BackdropFingerprintHasher,
    digest: Option<[u8; 32]>,
) {
    let Some(bytes) = digest else {
        h.mix_u64(0);
        return;
    };
    h.mix_u64(1);
    for &word in bytes.as_chunks::<8>().0 {
        h.mix_u64(u64::from_le_bytes(word));
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ResolvedSurfaceColor {
    pub(super) uniforms: Option<QuadColorUniforms>,
    pub(super) icc_digest: Option<[u8; 32]>,
}

/// Resolved per-output HDR calibration, defaults, Night Light matrix, and scene chrome uniforms.
#[derive(Debug, Clone)]
pub(super) struct OutputHdrFrameState {
    pub(super) uses_hdr_scene: bool,
    pub(super) calibrated_sdr_active: bool,
    pub(super) output_id: OutputId,
    pub(super) calibration: EffectiveOutputCalibration,
    pub(super) default_sdr: SdrToHdrConfig,
    pub(super) default_hdr: HdrContentConfig,
    pub(super) desktop_sdr_white_nits: f32,
    pub(super) default_sdr_eotf: SdrEotfMode,
    pub(super) capture_sdr_white_nits: f32,
    pub(super) effective_peak_nits: f32,
    pub(super) global_hdr_luminance_scale: f32,
    pub(super) night_light_matrix: Mat3,
    pub(super) chrome_premul: QuadColorUniforms,
    pub(super) hdr_global_hash: u64,
    pub(super) is_offscreen_capture: bool,
    pub(super) calibration_lut: Option<ResolvedOutputLut>,
    pub(super) calibration_patch: Option<CalibrationPatchParams>,
}

impl OutputHdrFrameState {
    /// Resolves HDR frame state for `spec` on `state`.
    ///
    /// When `is_offscreen_capture` is `true`, forces `global_hdr_luminance_scale = 1.0`,
    /// identity Night Light, and `None` calibration LUT/patch so screenshots, recordings, and
    /// screencopy streams stay monitor-independent.
    #[must_use]
    pub(super) fn resolve(
        state: &KylverState,
        spec: OutputRenderTargetSpec,
        is_offscreen_capture: bool,
    ) -> Self {
        let is_hdr_output = spec_is_hdr_output(state, spec);
        let uses_hdr_scene = output_uses_hdr_scene_for_mode(state, spec, is_offscreen_capture);
        let output_id = spec.output_id;
        let is_linear_target = spec.target_encoding == OutputTargetEncoding::HdrLinearBt2020;
        let bypass_output_cal = is_offscreen_capture || is_linear_target;
        let (calibration_lut, calibration_patch, patch_revision) =
            resolve_output_lut_and_patch(state, spec, is_hdr_output, bypass_output_cal);
        let calibrated_sdr_active =
            is_calibrated_sdr_active(is_hdr_output, uses_hdr_scene, calibration_lut.as_ref());

        let (calibration, default_sdr, default_hdr, capture_sdr_white_nits) =
            resolve_output_hdr_calibration(state, output_id);
        let global_hdr_luminance_scale = if bypass_output_cal {
            1.0
        } else {
            calibration.global_hdr_luminance_scale
        };
        let night_light_matrix = resolve_night_light_matrix(
            state.night_light.effective_kelvin(),
            uses_hdr_scene,
            bypass_output_cal,
        );
        let chrome_premul = build_chrome_premul(
            calibration.desktop_sdr_white_nits,
            default_sdr.eotf,
            calibrated_sdr_active,
        );
        let cal_hash = build_calibration_hash_input(
            calibration_lut.as_ref(),
            calibration_patch.as_ref(),
            patch_revision,
        );
        let hdr_global_hash = compute_hdr_global_hash(HdrGlobalHashInput {
            uses_hdr_scene,
            spec,
            calibration,
            default_sdr_eotf: default_sdr.eotf,
            global_scale: global_hdr_luminance_scale,
            night_light: night_light_matrix,
            cal_hash,
        });

        Self {
            uses_hdr_scene,
            calibrated_sdr_active,
            output_id,
            calibration,
            default_sdr,
            default_hdr,
            desktop_sdr_white_nits: calibration.desktop_sdr_white_nits,
            default_sdr_eotf: default_sdr.eotf,
            capture_sdr_white_nits,
            effective_peak_nits: calibration.effective_peak_nits,
            global_hdr_luminance_scale,
            night_light_matrix,
            chrome_premul,
            hdr_global_hash,
            is_offscreen_capture,
            calibration_lut,
            calibration_patch,
        }
    }

    #[must_use]
    pub(super) fn hdr_output_calibration(&self) -> Option<HdrOutputCalibration> {
        if self.is_offscreen_capture {
            return None;
        }
        if let Some(patch) = self.calibration_patch {
            return Some(HdrOutputCalibration {
                output_id: self.output_id.0,
                apply_lut: patch.apply_calibration_lut && self.calibration_lut.is_some(),
                patch: Some(patch),
            });
        }
        self.calibration_lut.as_ref().map(|_| HdrOutputCalibration {
            output_id: self.output_id.0,
            apply_lut: true,
            patch: None,
        })
    }

    /// Returns `Some(chrome_premul)` when rendering into an `Rgba16Float` HDR scene target.
    #[must_use]
    pub(super) const fn frame_hdr_chrome(&self) -> Option<QuadColorUniforms> {
        if self.uses_hdr_scene {
            Some(self.chrome_premul)
        } else {
            None
        }
    }

    /// Returns the `BackdropBlurPipeline` color target mode matching this output frame.
    #[must_use]
    pub(super) const fn blur_color_target(&self) -> BlurColorTarget {
        if self.uses_hdr_scene {
            BlurColorTarget::HdrLinearBt2020 {
                white_nits: self.desktop_sdr_white_nits,
                sdr_eotf: self.default_sdr_eotf,
            }
        } else {
            BlurColorTarget::AutoFromFormat
        }
    }

    /// Builds [`HdrOutputEncodeParams`] for resolving `hdr_scene_target` into `spec`.
    #[must_use]
    pub(super) fn encode_params(
        &self,
        spec: OutputRenderTargetSpec,
        mirror_letterbox: Option<[f32; 4]>,
        transform: OutputTransform,
        source_max_nits: f32,
    ) -> HdrOutputEncodeParams {
        let is_linear = spec.target_encoding == OutputTargetEncoding::HdrLinearBt2020;
        let dither_scale = self.resolve_dither_scale(spec.target_encoding);
        let effective_peak_nits = if is_linear {
            self.effective_peak_nits.max(10_000.0)
        } else {
            self.effective_peak_nits
        };
        HdrOutputEncodeParams {
            encoding: spec.target_encoding,
            output_size: spec.physical_size,
            mirror_letterbox,
            transform,
            global_hdr_luminance_scale: self.global_hdr_luminance_scale,
            effective_peak_nits,
            night_light_matrix: self.night_light_matrix,
            capture_sdr_white_nits: self.capture_sdr_white_nits,
            source_max_nits,
            sdr_oetf: self.default_sdr_eotf,
            dither_scale,
            swap_rb: spec.hdr_swap_rb && !self.is_offscreen_capture,
        }
    }

    /// Resolves `(sdr, hdr)` for `win_id` on this output, honoring transient parent lineage and
    /// falling back to Tier 1 output defaults when live A/B comparison bypass is active.
    #[must_use]
    pub(super) fn window_configs(
        &self,
        state: &KylverState,
        win_id: WindowId,
    ) -> (SdrToHdrConfig, HdrContentConfig) {
        let Some(effective) = state.resolve_window_hdr_on_output(win_id, self.output_id) else {
            return (self.default_sdr, self.default_hdr);
        };
        if effective.effective_ab_bypass {
            (self.default_sdr, self.default_hdr)
        } else {
            (effective.resolved.sdr, effective.resolved.hdr)
        }
    }

    #[must_use]
    pub(super) fn surface_color_and_icc(
        &self,
        state: &KylverState,
        owner_window_id: Option<WindowId>,
        surface: &WlSurface,
        is_10bit_buffer: bool,
    ) -> ResolvedSurfaceColor {
        let desc = surface_color_description(surface);
        let repr = surface_color_representation(surface);
        let window_cfg = owner_window_id.map(|wid| self.window_configs(state, wid));
        self.resolve_color_and_icc_from_meta(window_cfg, desc, repr, is_10bit_buffer)
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn resolve_color_uniforms_from_meta(
        &self,
        window_cfg: Option<(SdrToHdrConfig, HdrContentConfig)>,
        desc: Option<SurfaceColorDescription>,
        repr: SurfaceColorRepresentation,
        is_10bit_buffer: bool,
    ) -> Option<QuadColorUniforms> {
        self.resolve_color_and_icc_from_meta(window_cfg, desc, repr, is_10bit_buffer)
            .uniforms
    }

    #[must_use]
    pub(super) fn resolve_color_and_icc_from_meta(
        &self,
        window_cfg: Option<(SdrToHdrConfig, HdrContentConfig)>,
        desc: Option<SurfaceColorDescription>,
        repr: SurfaceColorRepresentation,
        is_10bit_buffer: bool,
    ) -> ResolvedSurfaceColor {
        let (sdr_cfg, hdr_cfg) = window_cfg.unwrap_or((self.default_sdr, self.default_hdr));
        let alpha_mode = map_alpha_mode(repr.alpha_mode);
        let limited = matches!(repr.range, SurfaceColorRange::Limited);

        if !self.uses_hdr_scene {
            return self.resolve_sdr_output_color(
                &hdr_cfg,
                desc,
                repr,
                alpha_mode,
                limited,
                is_10bit_buffer,
            );
        }

        if self.calibrated_sdr_active {
            let resolved = self.resolve_calibrated_sdr_color(SurfaceUniformInput {
                hdr_cfg: &hdr_cfg,
                desc,
                repr,
                alpha_mode,
                limited,
                is_10bit_buffer,
            });
            return ResolvedSurfaceColor {
                uniforms: Some(resolved.uniforms),
                icc_digest: resolved.icc_digest,
            };
        }

        let (uniforms, icc_digest) = self.resolve_hdr_scene_color(
            &sdr_cfg,
            &hdr_cfg,
            desc,
            alpha_mode,
            limited,
            is_10bit_buffer,
        );
        ResolvedSurfaceColor {
            uniforms: Some(uniforms),
            icc_digest,
        }
    }

    /// Resolves Rune SSD decoration uniforms matching the owning window's resolved SDR EOTF and
    /// white level (or chrome white + output default EOTF for native HDR windows).
    #[must_use]
    pub(super) fn ssd_color_uniforms(
        &self,
        state: &KylverState,
        win_id: WindowId,
        window_is_hdr: bool,
    ) -> Option<QuadColorUniforms> {
        if !self.uses_hdr_scene {
            return None;
        }
        if self.calibrated_sdr_active {
            return Some(self.chrome_premul);
        }
        if window_is_hdr {
            return Some(self.chrome_premul);
        }
        let (sdr_cfg, _) = self.window_configs(state, win_id);
        Some(QuadColorUniforms::desktop_chrome_sdr(
            sdr_cfg.sdr_white_nits,
            sdr_cfg.eotf,
            ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
        ))
    }

    fn build_path_b_uniforms(ctx: PathBContext<'_>) -> QuadColorUniforms {
        let intent = ctx
            .desc
            .map_or(SurfaceColorRenderIntent::Perceptual, |d| d.render_intent);
        let is_relative = is_relative_gamut_intent(ctx.desc);
        let bpc_enabled = intent != SurfaceColorRenderIntent::Relative;
        let ref_scale = if ctx.input_kind == INPUT_KIND_EXT_LINEAR {
            ext_linear_reference_scale(ctx.desc, ctx.desktop_sdr_white_nits, intent)
        } else {
            1.0
        };
        let mut source_max = resolve_hdr_source_max_nits(ctx.desc, ctx.hdr_cfg, ctx.target_peak);
        if ref_scale != 1.0 && ctx.hdr_cfg.source_max_nits_override.as_option().is_none() {
            source_max *= ref_scale;
        }
        let mut u = QuadColorUniforms::from_hdr_config(
            ctx.input_kind,
            ctx.hdr_cfg,
            primaries_matrix_for(ctx.primaries),
            source_max,
            ctx.target_peak,
            ctx.alpha_mode,
        );
        if ctx.input_kind == INPUT_KIND_EXT_LINEAR {
            u = u.with_ext_linear_primary_max_nits(ctx.ext_max * ref_scale);
        }
        if ctx.input_kind == INPUT_KIND_HLG {
            u = u.with_hlg_display_black(ctx.display_min_nits);
        } else if bpc_enabled {
            u = u.with_black_floor(surface_min_lum_nits(ctx.desc), ctx.display_min_nits);
        }
        u.with_relative_gamut_intent(is_relative)
            .with_limited_range(ctx.limited, ctx.is_10bit_buffer)
    }

    fn resolve_sdr_output_color(
        &self,
        hdr_cfg: &HdrContentConfig,
        desc: Option<SurfaceColorDescription>,
        repr: SurfaceColorRepresentation,
        alpha_mode: u32,
        limited: bool,
        is_10bit_buffer: bool,
    ) -> ResolvedSurfaceColor {
        let desc_needs_hdr_shader = match hdr_cfg.color_override {
            SurfaceColorOverride::ForceSdr => false,
            SurfaceColorOverride::ForceHdrPqBt2020 | SurfaceColorOverride::ForceHdrScRgb => true,
            SurfaceColorOverride::Auto => {
                desc.is_some_and(|d| d.requires_hdr_shader_on_sdr_output())
            }
        };
        if !desc_needs_hdr_shader && !repr.requires_hdr_shader_on_sdr_output() {
            return ResolvedSurfaceColor::default();
        }

        let sdr_ref_nits = self.desktop_sdr_white_nits.max(80.0);
        if let Some((input_kind, primaries, ext_max)) =
            classify_hdr_input(hdr_cfg.color_override, desc)
        {
            let u = Self::build_path_b_uniforms(PathBContext {
                hdr_cfg,
                desc,
                input_kind,
                primaries,
                ext_max,
                target_peak: sdr_ref_nits,
                display_min_nits: 0.0,
                desktop_sdr_white_nits: self.desktop_sdr_white_nits,
                alpha_mode,
                limited,
                is_10bit_buffer,
            })
            .with_output_is_sdr(true, sdr_ref_nits);
            return ResolvedSurfaceColor {
                uniforms: Some(u),
                icc_digest: None,
            };
        }

        if let Some((u, digest)) = resolve_icc_uniforms(IccUniformInput {
            desc,
            white_nits: DEFAULT_SDR_WHITE_NITS,
            alpha_mode,
            limited,
            is_10bit_buffer,
        }) {
            return ResolvedSurfaceColor {
                uniforms: Some(u.with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS)),
                icc_digest: Some(digest),
            };
        }

        ResolvedSurfaceColor {
            uniforms: Some(neutral_sdr_output_uniforms(SurfaceUniformInput {
                hdr_cfg,
                desc,
                repr,
                alpha_mode,
                limited,
                is_10bit_buffer,
            })),
            icc_digest: None,
        }
    }

    fn resolve_hdr_scene_color(
        &self,
        sdr_cfg: &SdrToHdrConfig,
        hdr_cfg: &HdrContentConfig,
        desc: Option<SurfaceColorDescription>,
        alpha_mode: u32,
        limited: bool,
        is_10bit_buffer: bool,
    ) -> (QuadColorUniforms, Option<[u8; 32]>) {
        if let Some((input_kind, primaries, ext_max)) =
            classify_hdr_input(hdr_cfg.color_override, desc)
        {
            let target_peak = hdr_cfg
                .target_peak_nits
                .as_option()
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(self.effective_peak_nits)
                .max(self.calibration.min_luminance_nits + 10.0);
            let u = Self::build_path_b_uniforms(PathBContext {
                hdr_cfg,
                desc,
                input_kind,
                primaries,
                ext_max,
                target_peak,
                display_min_nits: self.calibration.min_luminance_nits.max(0.0),
                desktop_sdr_white_nits: self.desktop_sdr_white_nits,
                alpha_mode,
                limited,
                is_10bit_buffer,
            });
            return (u, None);
        }

        if let Some((u, digest)) = resolve_icc_uniforms(IccUniformInput {
            desc,
            white_nits: sdr_cfg.sdr_white_nits,
            alpha_mode,
            limited,
            is_10bit_buffer,
        }) {
            return (u, Some(digest));
        }

        let effective_eotf = desc
            .map(|d| surface_tf_to_sdr_eotf(d, sdr_cfg.eotf))
            .unwrap_or(sdr_cfg.eotf);
        let effective_sdr = SdrToHdrConfig {
            eotf: effective_eotf,
            ..*sdr_cfg
        };
        let primaries_mat = match desc.map(|d| d.primaries) {
            None | Some(SurfacePrimaries::Rec709) => sdr_gamut_to_bt2020_matrix(
                REC709_PRIMARIES,
                sdr_cfg.gamut_mapping,
                sdr_cfg.gamut_expansion,
            ),
            Some(other) => primaries_matrix_for(other),
        };
        let u = QuadColorUniforms::from_sdr_config(&effective_sdr, primaries_mat, alpha_mode)
            .with_relative_gamut_intent(is_relative_gamut_intent(desc))
            .with_limited_range(limited, is_10bit_buffer);
        (u, None)
    }

    fn resolve_dither_scale(&self, encoding: OutputTargetEncoding) -> f32 {
        if self.is_offscreen_capture {
            return 0.0;
        }
        match encoding {
            OutputTargetEncoding::HdrPqScanout => 1.0 / 1023.0,
            OutputTargetEncoding::SdrSrgb if self.calibrated_sdr_active => 1.0 / 255.0,
            _ => 0.0,
        }
    }

    fn resolve_calibrated_sdr_color(&self, input: SurfaceUniformInput<'_>) -> CalibratedSdrColor {
        let sdr = self.resolve_sdr_output_color(
            input.hdr_cfg,
            input.desc,
            input.repr,
            input.alpha_mode,
            input.limited,
            input.is_10bit_buffer,
        );
        if let Some(u) = sdr.uniforms {
            return CalibratedSdrColor {
                uniforms: u.with_calibrated_sdr_linear_bt2020(true),
                icc_digest: sdr.icc_digest,
            };
        }
        let eotf = input
            .desc
            .map(|d| surface_tf_to_sdr_eotf(d, self.default_sdr_eotf))
            .unwrap_or(self.default_sdr_eotf);
        let primaries = input.desc.map_or(SurfacePrimaries::Rec709, |d| d.primaries);
        let neutral = SdrToHdrConfig {
            sdr_white_nits: self.desktop_sdr_white_nits,
            eotf,
            black_level_offset: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            inverse_tone_map: InverseToneMapMode::Off,
            ..SdrToHdrConfig::default()
        };
        CalibratedSdrColor {
            uniforms: QuadColorUniforms::from_sdr_config(
                &neutral,
                primaries_matrix_for(primaries),
                input.alpha_mode,
            )
            .with_relative_gamut_intent(is_relative_gamut_intent(input.desc))
            .with_limited_range(input.limited, input.is_10bit_buffer)
            .with_output_is_sdr(true, self.desktop_sdr_white_nits)
            .with_calibrated_sdr_linear_bt2020(true),
            icc_digest: None,
        }
    }
}

struct CalibratedSdrColor {
    uniforms: QuadColorUniforms,
    icc_digest: Option<[u8; 32]>,
}

struct SurfaceUniformInput<'a> {
    hdr_cfg: &'a HdrContentConfig,
    desc: Option<SurfaceColorDescription>,
    repr: SurfaceColorRepresentation,
    alpha_mode: u32,
    limited: bool,
    is_10bit_buffer: bool,
}

fn neutral_sdr_output_uniforms(input: SurfaceUniformInput<'_>) -> QuadColorUniforms {
    let eotf = input
        .desc
        .map(|d| surface_tf_to_sdr_eotf(d, SdrEotfMode::SrgbPiecewise))
        .unwrap_or(SdrEotfMode::SrgbPiecewise);
    let primaries = input.desc.map_or(SurfacePrimaries::Rec709, |d| d.primaries);
    let neutral = SdrToHdrConfig {
        sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
        eotf,
        black_level_offset: 0.0,
        contrast: 1.0,
        saturation: 1.0,
        inverse_tone_map: InverseToneMapMode::Off,
        ..SdrToHdrConfig::default()
    };
    QuadColorUniforms::from_sdr_config(&neutral, primaries_matrix_for(primaries), input.alpha_mode)
        .with_relative_gamut_intent(is_relative_gamut_intent(input.desc))
        .with_limited_range(input.limited, input.is_10bit_buffer)
        .with_output_is_sdr(true, DEFAULT_SDR_WHITE_NITS)
}

struct IccUniformInput {
    desc: Option<SurfaceColorDescription>,
    white_nits: f32,
    alpha_mode: u32,
    limited: bool,
    is_10bit_buffer: bool,
}

fn resolve_icc_uniforms(input: IccUniformInput) -> Option<(QuadColorUniforms, [u8; 32])> {
    let meta = input.desc?.icc?;
    let u = if meta.is_lut3d {
        QuadColorUniforms::from_icc_lut_3d(input.white_nits, input.alpha_mode)
    } else {
        QuadColorUniforms::from_icc_matrix_trc(
            meta.rgb_to_bt2020,
            input.white_nits,
            input.alpha_mode,
        )
    };
    Some((
        u.with_relative_gamut_intent(is_relative_gamut_intent(input.desc))
            .with_limited_range(input.limited, input.is_10bit_buffer),
        meta.digest,
    ))
}

#[cfg(test)]
pub(crate) struct IccUniformProbe {
    pub(crate) matrix_trc_input_kind: u32,
    pub(crate) lut_3d_input_kind: u32,
    pub(crate) quad_hashes_differ: bool,
    pub(crate) backdrop_hashes_differ: bool,
}

#[cfg(test)]
pub(crate) struct IccProbeInputs {
    pub(crate) mt_desc: SurfaceColorDescription,
    pub(crate) lut_desc: SurfaceColorDescription,
    pub(crate) alt_mt_desc: SurfaceColorDescription,
}

#[cfg(test)]
pub(crate) fn probe_icc_uniforms_and_hashes(
    state: &KylverState,
    output_id: OutputId,
    inputs: IccProbeInputs,
) -> IccUniformProbe {
    let spec = OutputRenderTargetSpec {
        output_id,
        logical_rect: kylver_core::Rect::new(0.0, 0.0, 1920.0, 1080.0),
        physical_size: (1920, 1080),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: OutputTargetEncoding::HdrPqScanout,
        hdr_swap_rb: false,
    };
    let hdr_ctx = OutputHdrFrameState::resolve(state, spec, false);
    let repr = SurfaceColorRepresentation::default();
    let c_mt = hdr_ctx.resolve_color_and_icc_from_meta(None, Some(inputs.mt_desc), repr, false);
    let c_lut = hdr_ctx.resolve_color_and_icc_from_meta(None, Some(inputs.lut_desc), repr, false);
    let c_alt =
        hdr_ctx.resolve_color_and_icc_from_meta(None, Some(inputs.alt_mt_desc), repr, false);

    let mut quad_hash_a = 0xcbf2_9ce4_8422_2325;
    let mut quad_hash_b = 0xcbf2_9ce4_8422_2325;
    hash_quad_color_uniforms(&mut quad_hash_a, c_mt.uniforms);
    hash_icc_digest(&mut quad_hash_a, c_mt.icc_digest);
    hash_quad_color_uniforms(&mut quad_hash_b, c_alt.uniforms);
    hash_icc_digest(&mut quad_hash_b, c_alt.icc_digest);

    let mut b1 = super::backdrop::BackdropFingerprintHasher::new();
    let mut b2 = super::backdrop::BackdropFingerprintHasher::new();
    mix_backdrop_color_uniforms(&mut b1, c_mt.uniforms);
    mix_backdrop_icc_digest(&mut b1, c_mt.icc_digest);
    mix_backdrop_color_uniforms(&mut b2, c_alt.uniforms);
    mix_backdrop_icc_digest(&mut b2, c_alt.icc_digest);

    IccUniformProbe {
        matrix_trc_input_kind: c_mt.uniforms.expect("mt uniforms").input_kind,
        lut_3d_input_kind: c_lut.uniforms.expect("lut uniforms").input_kind,
        quad_hashes_differ: quad_hash_a != quad_hash_b,
        backdrop_hashes_differ: b1.finish() != b2.finish(),
    }
}

fn spec_is_hdr_output(state: &KylverState, spec: OutputRenderTargetSpec) -> bool {
    output_id_is_hdr(state, spec.output_id)
        || matches!(
            spec.target_encoding,
            OutputTargetEncoding::HdrPqScanout | OutputTargetEncoding::HdrLinearBt2020
        )
}

fn is_calibrated_sdr_active(
    is_hdr_output: bool,
    uses_hdr_scene: bool,
    lut: Option<&ResolvedOutputLut>,
) -> bool {
    !is_hdr_output
        && uses_hdr_scene
        && lut.is_some_and(|l| l.shaper_mode == LutShaperMode::SdrElectrical)
}

fn resolve_night_light_matrix(kelvin: u32, uses_hdr_scene: bool, bypass_output_cal: bool) -> Mat3 {
    if !uses_hdr_scene || bypass_output_cal {
        return identity_mat3();
    }
    if kelvin >= 6500 {
        return identity_mat3();
    }
    night_light_bt2020_matrix(kelvin)
}

fn build_chrome_premul(
    desktop_sdr_white_nits: f32,
    default_sdr_eotf: SdrEotfMode,
    calibrated_sdr_active: bool,
) -> QuadColorUniforms {
    let chrome = QuadColorUniforms::desktop_chrome_sdr(
        desktop_sdr_white_nits,
        default_sdr_eotf,
        ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
    );
    if calibrated_sdr_active {
        chrome
            .with_output_is_sdr(true, desktop_sdr_white_nits)
            .with_calibrated_sdr_linear_bt2020(true)
    } else {
        chrome
    }
}

#[cfg(test)]
pub(crate) struct CalibrationFrameProbe {
    pub(crate) uses_hdr_scene: bool,
    pub(crate) calibrated_sdr_active: bool,
    pub(crate) shaper_mode: Option<LutShaperMode>,
    pub(crate) has_calibration: bool,
    pub(crate) hdr_global_hash: u64,
    pub(crate) chrome_color_flags: u32,
    pub(crate) surface_color_flags: u32,
    pub(crate) dither_scale: f32,
}

#[cfg(test)]
pub(crate) fn probe_calibration_frame_state(
    state: &KylverState,
    output_id: OutputId,
    is_offscreen_capture: bool,
) -> CalibrationFrameProbe {
    let spec = OutputRenderTargetSpec {
        output_id,
        logical_rect: kylver_core::Rect::new(0.0, 0.0, 1920.0, 1080.0),
        physical_size: (1920, 1080),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    };
    let resolved = OutputHdrFrameState::resolve(state, spec, is_offscreen_capture);
    let surface_color_flags = resolved
        .resolve_color_uniforms_from_meta(None, None, SurfaceColorRepresentation::default(), false)
        .map_or(0, |u| u.color_flags);
    let enc = resolved.encode_params(spec, None, OutputTransform::Normal, 203.0);
    CalibrationFrameProbe {
        uses_hdr_scene: resolved.uses_hdr_scene,
        calibrated_sdr_active: resolved.calibrated_sdr_active,
        shaper_mode: resolved.calibration_lut.as_ref().map(|l| l.shaper_mode),
        has_calibration: resolved.hdr_output_calibration().is_some(),
        hdr_global_hash: resolved.hdr_global_hash,
        chrome_color_flags: resolved.chrome_premul.color_flags,
        surface_color_flags,
        dither_scale: enc.dither_scale,
    }
}

fn resolve_output_lut_and_patch(
    state: &KylverState,
    spec: OutputRenderTargetSpec,
    is_hdr_output: bool,
    bypass_output_cal: bool,
) -> (
    Option<ResolvedOutputLut>,
    Option<CalibrationPatchParams>,
    u64,
) {
    if bypass_output_cal {
        return (None, None, 0);
    }
    let cal_state = state.hdr_store.calibration();
    let lut = cal_state
        .active_lut(spec.output_id, is_hdr_output)
        .map(|entry| ResolvedOutputLut {
            generation: entry.generation,
            lut: Arc::clone(&entry.lut),
            shaper_mode: entry.shaper_mode,
            tetrahedral: entry.tetrahedral,
            output_is_encoded: entry.output_is_encoded,
        });
    let (patch, patch_rev) = cal_state
        .active_patch(spec.output_id)
        .map_or((None, 0), |lease| {
            (
                Some(lease.to_gpu_params(spec.physical_size)),
                lease.revision,
            )
        });
    (lut, patch, patch_rev)
}

fn build_calibration_hash_input(
    lut: Option<&ResolvedOutputLut>,
    patch: Option<&CalibrationPatchParams>,
    patch_revision: u64,
) -> HdrCalibrationHashInput {
    let (lut_active, lut_generation, lut_tetrahedral, lut_shaper_mode) = lut
        .map_or((false, 0, false, 0), |l| {
            (true, l.generation, l.tetrahedral, l.shaper_mode as u32)
        });
    let (raw_patch_active, patch_rect_px, patch_rgb, patch_surround) =
        patch.map_or((false, [0.0; 4], [0.0; 4], [0.0; 4]), |p| {
            let enc = match p.encoding {
                kylver_protocol::ipc::CalibrationPatchEncoding::PqBt2020 => 0.0,
                kylver_protocol::ipc::CalibrationPatchEncoding::LinearBt2020Nits => 1.0,
                kylver_protocol::ipc::CalibrationPatchEncoding::SdrRgb => 2.0,
            };
            (
                true,
                p.rect_px,
                [p.rgb[0], p.rgb[1], p.rgb[2], p.surround_rgb[0]],
                [p.surround_rgb[1], p.surround_rgb[2], enc, 0.0],
            )
        });
    HdrCalibrationHashInput {
        lut_active,
        lut_generation,
        lut_tetrahedral,
        lut_shaper_mode,
        raw_patch_active,
        patch_revision,
        patch_rect_px,
        patch_rgb,
        patch_surround,
    }
}

struct PathBContext<'a> {
    hdr_cfg: &'a HdrContentConfig,
    desc: Option<SurfaceColorDescription>,
    input_kind: u32,
    primaries: SurfacePrimaries,
    ext_max: f32,
    target_peak: f32,
    display_min_nits: f32,
    desktop_sdr_white_nits: f32,
    alpha_mode: u32,
    limited: bool,
    is_10bit_buffer: bool,
}
