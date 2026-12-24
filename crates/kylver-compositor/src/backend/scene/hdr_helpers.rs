// SPDX-License-Identifier: MIT

//! Peak-luminance estimation, surface classification, HDR single-pixel bypass, and color-uniform
//! hashing helpers for Stage B HDR rendering and capture.

use kylver_core::{
    OutputId, WindowId, WindowPose,
    hdr::{
        ChromaticityXy, ColorPrimaries, DISPLAY_P3_PRIMARIES, Mat3, REC709_PRIMARIES,
        identity_mat3, primaries_to_bt2020_matrix,
    },
};
use kylver_gpu::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_PREMULTIPLIED_OPTICAL, ALPHA_MODE_STRAIGHT,
    DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS, HdrCaptureTonemapParams, INPUT_KIND_EXT_LINEAR,
    INPUT_KIND_HLG, INPUT_KIND_PQ, QuadColorUniforms, RoundedClipRect, SceneItem, SceneQuad,
};
use kylver_tokens::hdr::{
    EffectiveOutputCalibration, HdrContentConfig, InverseToneMapMode, SdrEotfMode,
    SurfaceColorOverride, ToneMapOperator,
};
use smithay::{
    desktop::PopupManager,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        compositor::{TraversalAction, with_surface_tree_downward},
        input_method::PopupSurface,
    },
};

use crate::{
    color_management::{
        SurfaceAlphaMode, SurfaceColorDescription, SurfaceColorRenderIntent, SurfacePrimaries,
        SurfaceTransferFunction, surface_color_description, surface_color_description_from_states,
    },
    state::KylverState,
    xwayland::ManagedWindow,
};

use super::{
    backdrop::BackdropFingerprintHasher,
    ghost_icons::fnv1a_mix_u64,
    hdr_resolve::{OutputHdrFrameState, output_id_is_hdr},
    types::{OutputRenderTargetSpec, ResolvedSurfaceBuffer},
};

/// Default ST 2084 PQ source peak fallback when a surface carries no `MaxCLL` or target max lum.
const DEFAULT_PQ_SOURCE_MAX_NITS: f32 = 1000.0;

/// Computes `HdrCaptureTonemapParams` for GPU capture tone-mapping of `output_id` on `state`.
#[must_use]
pub(crate) fn compute_output_capture_tonemap_params(
    state: &KylverState,
    output_id: OutputId,
    only_window: Option<WindowId>,
) -> Option<HdrCaptureTonemapParams> {
    if !output_id_is_hdr(state, output_id) {
        return None;
    }
    let spec = state.outputs.get(output_id).map_or_else(
        || OutputRenderTargetSpec::unscaled(output_id, (1, 1)),
        crate::capture::output_render_target_spec,
    );
    let hdr_ctx = OutputHdrFrameState::resolve(state, spec, true);
    let source_max_nits = compute_scene_hdr_peak_nits(state, &hdr_ctx, only_window);
    Some(HdrCaptureTonemapParams::from_eotf(
        hdr_ctx.capture_sdr_white_nits,
        source_max_nits,
        hdr_ctx.default_sdr_eotf,
    ))
}

/// Computes the deterministic CPU `scene_hdr_peak_nits` estimate for visible contributing surfaces.
///
/// Returns `capture_sdr_white_nits` on pure-SDR scenes (enabling 1:1 BT.2390 auto-bypass), or
/// `max_visible_surface_peak_nits.min(effective_peak_nits)` when any visible surface emits above
/// `capture_sdr_white_nits`.
#[must_use]
pub(super) fn compute_scene_hdr_peak_nits(
    state: &KylverState,
    hdr_ctx: &OutputHdrFrameState,
    only_window: Option<WindowId>,
) -> f32 {
    let base_white = hdr_ctx.capture_sdr_white_nits.max(1.0);
    let ceiling = hdr_ctx.effective_peak_nits.max(base_white);
    let mut peak = base_white;

    let output_logical = state.outputs.get(hdr_ctx.output_id).map_or_else(
        || {
            let sz = state.core.output_size();
            kylver_core::Rect::new(0.0, 0.0, sz.width.max(1) as f32, sz.height.max(1) as f32)
        },
        |o| o.logical_rect,
    );
    let target_ws = state
        .core
        .output(hdr_ctx.output_id)
        .map_or_else(|| state.core.active_workspace(), |o| o.active_workspace);
    let mut visible = Vec::new();
    let mut seen = std::collections::HashSet::new();
    super::window_layout::collect_visible_windows_for_output_into(
        state,
        super::window_layout::VisibleWindowQuery {
            output_id: hdr_ctx.output_id,
            target_workspace: target_ws,
            logical_origin: (output_logical.x, output_logical.y),
            only_window,
        },
        &mut visible,
        &mut seen,
    );
    for vis in &visible {
        let win_id = vis.id;
        let Some(managed) = state.windows.get(&win_id) else {
            continue;
        };
        let (sdr_cfg, hdr_cfg) = hdr_ctx.window_configs(state, win_id);
        peak = peak.max(sdr_cfg.sdr_white_nits.min(ceiling));
        if sdr_cfg.inverse_tone_map != InverseToneMapMode::Off {
            peak = peak.max(sdr_cfg.itm_peak_nits.min(ceiling));
        }
        let Some(root_wl) = managed.wl_surface() else {
            continue;
        };
        accumulate_surface_tree_peak(&root_wl, &hdr_cfg, ceiling, &mut peak);
        if let ManagedWindow::Wayland(toplevel) = managed {
            for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                accumulate_surface_tree_peak(popup.wl_surface(), &hdr_cfg, ceiling, &mut peak);
            }
        }
    }
    if only_window.is_none() {
        for or_win in &state.override_redirect_windows {
            let geo = or_win.geometry();
            let or_rect = kylver_core::Rect::new(
                geo.loc.x as f32,
                geo.loc.y as f32,
                geo.size.w.max(0) as f32,
                geo.size.h.max(0) as f32,
            );
            let intersects = or_rect.x < output_logical.x + output_logical.width
                && or_rect.x + or_rect.width > output_logical.x
                && or_rect.y < output_logical.y + output_logical.height
                && or_rect.y + or_rect.height > output_logical.y;
            if !intersects {
                continue;
            }
            let Some(wl) = or_win.wl_surface() else {
                continue;
            };
            let (_, hdr_cfg) = state
                .resolve_override_redirect_parent_window(or_win)
                .map_or((hdr_ctx.default_sdr, hdr_ctx.default_hdr), |pid| {
                    hdr_ctx.window_configs(state, pid)
                });
            accumulate_surface_tree_peak(&wl, &hdr_cfg, ceiling, &mut peak);
        }
    }

    peak.min(ceiling)
}

fn accumulate_surface_tree_peak(
    root: &WlSurface,
    hdr_cfg: &HdrContentConfig,
    ceiling: f32,
    peak: &mut f32,
) {
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |_surf, states, ()| {
            let desc = surface_color_description_from_states(states);
            if classify_hdr_input(hdr_cfg.color_override, desc).is_some() {
                let target_peak = hdr_cfg
                    .target_peak_nits
                    .as_option()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(ceiling);
                let src_max = resolve_hdr_source_max_nits(desc, hdr_cfg, target_peak);
                let effective = match hdr_cfg.tone_map {
                    ToneMapOperator::Passthrough => src_max,
                    ToneMapOperator::Bt2390Eetf
                    | ToneMapOperator::SplineRolloff
                    | ToneMapOperator::HardClip => src_max.min(target_peak),
                };
                *peak = peak.max(effective.min(ceiling));
            }
        },
        |_, _, ()| true,
    );
}

/// Returns `true` when `window_id`'s root surface is effectively native HDR under its profile.
#[must_use]
pub(crate) fn window_is_native_hdr(
    state: &KylverState,
    window_id: WindowId,
    output_id: OutputId,
) -> bool {
    let Some(managed) = state.windows.get(&window_id) else {
        return false;
    };
    let color_override = match state.resolve_window_hdr_on_output(window_id, output_id) {
        Some(r) if r.effective_ab_bypass => {
            let (_, _, default_hdr, _) =
                super::hdr_resolve::resolve_output_hdr_calibration(state, output_id);
            default_hdr.color_override
        }
        Some(r) => r.resolved.hdr.color_override,
        None => SurfaceColorOverride::Auto,
    };
    let desc = managed
        .wl_surface()
        .as_ref()
        .and_then(surface_color_description);
    classify_hdr_input(color_override, desc).is_some()
}

/// Resolves the owning managed window ID for an IME candidate popup's parent surface, walking
/// `wl_subsurface` and `xdg_popup` chains before falling back to `None` (`DesktopChromeSdr`).
#[must_use]
pub(super) fn resolve_ime_parent_window_id(
    state: &KylverState,
    popup: &PopupSurface,
) -> Option<WindowId> {
    let parent = popup.get_parent()?;
    if let Some(wid) = state.window_id_for_surface(&parent.surface) {
        return Some(wid);
    }
    let root = state.resolve_surface_root(&parent.surface)?;
    if state
        .shell
        .panels()
        .any(|panel| panel.surface.id() == root.id())
    {
        return None;
    }
    state.window_id_for_surface(&root)
}

/// Returns `true` when a surface carries a native HDR color description (`PQ` / `HLG` / `scRGB`).
#[must_use]
pub(super) fn surface_desc_is_hdr(surface: &WlSurface) -> bool {
    surface_color_description(surface).is_some_and(|d| d.is_hdr())
}

/// Builds a full-precision `SceneItem::SolidRect` for an HDR `wp_single_pixel_buffer_v1` surface.
#[must_use]
pub(super) fn hdr_single_pixel_solid_item(
    pose: WindowPose,
    raw_u32: [u32; 4],
    clip_rect: Option<RoundedClipRect>,
    color_uniforms: QuadColorUniforms,
) -> SceneItem<'static> {
    let denom = f64::from(u32::MAX);
    let color = [
        (f64::from(raw_u32[0]) / denom) as f32,
        (f64::from(raw_u32[1]) / denom) as f32,
        (f64::from(raw_u32[2]) / denom) as f32,
        (f64::from(raw_u32[3]) / denom) as f32,
    ];
    SceneItem::SolidRect {
        pose,
        corner_radius_px: 0.0,
        color,
        clip_rect,
        color_uniforms: Some(color_uniforms),
    }
}

/// Returns `true` when `resolved` is a 10-bit integer DRM DMA-BUF format (`AR30`/`AB30`/`XR30`/`XB30`).
#[must_use]
pub(super) const fn is_10bit_resolved_buffer(resolved: &ResolvedSurfaceBuffer) -> bool {
    let Some((fourcc, _)) = resolved.dmabuf_format else {
        return false;
    };
    matches!(
        fourcc,
        kylver_gpu::DRM_FORMAT_ARGB2101010
            | kylver_gpu::DRM_FORMAT_ABGR2101010
            | kylver_gpu::DRM_FORMAT_XRGB2101010
            | kylver_gpu::DRM_FORMAT_XBGR2101010
    )
}

/// Mixes an optional [`QuadColorUniforms`] block into an FNV-1a damage hash.
pub(super) fn hash_quad_color_uniforms(hash: &mut u64, uniforms: Option<QuadColorUniforms>) {
    let Some(c) = uniforms else {
        fnv1a_mix_u64(hash, 0);
        return;
    };
    fnv1a_mix_u64(hash, 1);
    for word in [
        c.input_kind,
        c.sdr_eotf_mode,
        c.tone_map_mode,
        c.color_flags,
    ] {
        fnv1a_mix_u64(hash, u64::from(word));
    }
    for vec in [
        c.params_a,
        c.params_b,
        c.primaries_row0,
        c.primaries_row1,
        c.primaries_row2,
        c.params_c,
        c.black_params,
    ] {
        for v in vec {
            fnv1a_mix_u64(hash, u64::from(v.to_bits()));
        }
    }
}

/// Mixes an optional [`QuadColorUniforms`] block into a `BackdropFingerprintHasher`.
pub(super) fn mix_backdrop_color_uniforms(
    h: &mut BackdropFingerprintHasher,
    uniforms: Option<QuadColorUniforms>,
) {
    let Some(c) = uniforms else {
        h.mix_u64(0);
        return;
    };
    h.mix_u64(1);
    h.mix_u32(c.input_kind);
    h.mix_u32(c.sdr_eotf_mode);
    h.mix_u32(c.tone_map_mode);
    h.mix_u32(c.color_flags);
    h.mix_f32_slice(&c.params_a);
    h.mix_f32_slice(&c.params_b);
    h.mix_f32_slice(&c.primaries_row0);
    h.mix_f32_slice(&c.primaries_row1);
    h.mix_f32_slice(&c.primaries_row2);
    h.mix_f32_slice(&c.params_c);
    h.mix_f32_slice(&c.black_params);
}

/// Builds a `SceneItem` for a resolved surface buffer, bypassing the 8-bit `SinglePixelTextureCache`
/// whenever an HDR single-pixel buffer is routed through `scene_hdr.wgsl`.
#[must_use]
pub(super) fn build_surface_scene_item(
    resolved: &ResolvedSurfaceBuffer,
    quad: SceneQuad,
    surface_is_hdr: bool,
) -> SceneItem<'static> {
    if surface_is_hdr && let Some(raw_u32) = resolved.single_pixel_u32 {
        if let Some(color_uniforms) = quad.color_uniforms {
            return hdr_single_pixel_solid_item(quad.pose, raw_u32, quad.clip_rect, color_uniforms);
        }
        // Fallback if `ForceSdr` ever renders an HDR single-pixel buffer whose 8-bit cache slot
        // was intentionally skipped: un-premultiply straight alpha for `scene.wgsl`.
        let denom = f64::from(u32::MAX);
        let a = (f64::from(raw_u32[3]) / denom) as f32;
        let straight = if a > 1e-5 {
            [
                ((f64::from(raw_u32[0]) / denom) as f32 / a).clamp(0.0, 1.0),
                ((f64::from(raw_u32[1]) / denom) as f32 / a).clamp(0.0, 1.0),
                ((f64::from(raw_u32[2]) / denom) as f32 / a).clamp(0.0, 1.0),
                a.clamp(0.0, 1.0),
            ]
        } else {
            [0.0; 4]
        };
        return SceneItem::SolidRect {
            pose: quad.pose,
            corner_radius_px: 0.0,
            color: straight,
            clip_rect: quad.clip_rect,
            color_uniforms: None,
        };
    }
    SceneItem::TexturedQuad {
        texture: resolved.texture_key,
        quad,
    }
}

/// Maps `surface_color_description` + `SurfaceColorOverride` to Path B `(input_kind, primaries, ext_linear_max_nits)`.
pub(super) fn classify_hdr_input(
    color_override: SurfaceColorOverride,
    desc: Option<SurfaceColorDescription>,
) -> Option<(u32, SurfacePrimaries, f32)> {
    match color_override {
        SurfaceColorOverride::ForceSdr => None,
        SurfaceColorOverride::ForceHdrPqBt2020 => Some((
            INPUT_KIND_PQ,
            SurfacePrimaries::Bt2020,
            DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS,
        )),
        SurfaceColorOverride::ForceHdrScRgb => Some((
            INPUT_KIND_EXT_LINEAR,
            SurfacePrimaries::Rec709,
            desc.filter(|d| d.max_lum_nits.is_finite() && d.max_lum_nits > 0.0)
                .map_or(DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS, |d| d.max_lum_nits),
        )),
        SurfaceColorOverride::Auto => {
            let d = desc?;
            let kind = match d.transfer {
                SurfaceTransferFunction::St2084Pq => INPUT_KIND_PQ,
                SurfaceTransferFunction::Hlg => INPUT_KIND_HLG,
                SurfaceTransferFunction::ExtLinear => INPUT_KIND_EXT_LINEAR,
                _ => return None,
            };
            let ext_max = if d.max_lum_nits.is_finite() && d.max_lum_nits > 0.0 {
                d.max_lum_nits
            } else {
                DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS
            };
            Some((kind, d.primaries, ext_max))
        }
    }
}

pub(super) fn resolve_hdr_source_max_nits(
    desc: Option<SurfaceColorDescription>,
    hdr_cfg: &HdrContentConfig,
    fallback_peak: f32,
) -> f32 {
    if let Some(ov) = hdr_cfg
        .source_max_nits_override
        .as_option()
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return ov;
    }
    desc.and_then(|d| {
        d.max_cll_nits.map(|c| c as f32).or_else(|| {
            (d.target_max_lum_nits.is_finite() && d.target_max_lum_nits > 0.0)
                .then_some(d.target_max_lum_nits)
        })
    })
    .unwrap_or_else(|| fallback_peak.max(DEFAULT_PQ_SOURCE_MAX_NITS))
}

pub(super) const fn map_alpha_mode(mode: SurfaceAlphaMode) -> u32 {
    match mode {
        SurfaceAlphaMode::PremultipliedElectrical => ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
        SurfaceAlphaMode::PremultipliedOptical => ALPHA_MODE_PREMULTIPLIED_OPTICAL,
        SurfaceAlphaMode::Straight => ALPHA_MODE_STRAIGHT,
    }
}

fn bt1886_eotf_for_desc(desc: SurfaceColorDescription) -> SdrEotfMode {
    let min_lum = if desc.min_lum_nits.is_finite() {
        desc.min_lum_nits.max(0.0)
    } else {
        0.0
    };
    let max_lum = if desc.max_lum_nits.is_finite() && desc.max_lum_nits > min_lum + 1e-4 {
        desc.max_lum_nits
    } else if desc.reference_lum_nits.is_finite() && desc.reference_lum_nits > min_lum + 1e-4 {
        desc.reference_lum_nits
    } else {
        100.0
    };
    if max_lum <= min_lum + 1e-4 {
        return SdrEotfMode::Gamma24;
    }
    SdrEotfMode::Bt1886 { min_lum, max_lum }
}

pub(super) fn surface_tf_to_sdr_eotf(
    desc: SurfaceColorDescription,
    default_eotf: SdrEotfMode,
) -> SdrEotfMode {
    match desc.transfer {
        SurfaceTransferFunction::SrgbPiecewise | SurfaceTransferFunction::CompoundPower24 => {
            SdrEotfMode::SrgbPiecewise
        }
        SurfaceTransferFunction::Gamma22 => SdrEotfMode::Gamma22,
        SurfaceTransferFunction::Bt1886 => bt1886_eotf_for_desc(desc),
        SurfaceTransferFunction::Power(g) => SdrEotfMode::Custom { gamma: g },
        SurfaceTransferFunction::ExtLinear
        | SurfaceTransferFunction::St2084Pq
        | SurfaceTransferFunction::Hlg => default_eotf,
    }
}

pub(super) fn surface_min_lum_nits(desc: Option<SurfaceColorDescription>) -> f32 {
    let Some(d) = desc else {
        return 0.0;
    };
    if d.target_min_lum_nits.is_finite() && d.target_min_lum_nits > 0.0 {
        d.target_min_lum_nits
    } else if d.min_lum_nits.is_finite() {
        d.min_lum_nits.max(0.0)
    } else {
        0.0
    }
}

pub(super) fn ext_linear_reference_scale(
    desc: Option<SurfaceColorDescription>,
    desktop_sdr_white_nits: f32,
    intent: SurfaceColorRenderIntent,
) -> f32 {
    if intent != SurfaceColorRenderIntent::Perceptual {
        return 1.0;
    }
    let Some(d) = desc else {
        return 1.0;
    };
    let ref_lum = d.reference_lum_nits;
    if !ref_lum.is_finite() || ref_lum <= 1.0 {
        return 1.0;
    }
    if !desktop_sdr_white_nits.is_finite() || desktop_sdr_white_nits <= 0.0 {
        return 1.0;
    }
    desktop_sdr_white_nits / ref_lum
}

pub(super) fn is_relative_gamut_intent(desc: Option<SurfaceColorDescription>) -> bool {
    desc.is_some_and(|d| {
        matches!(
            d.render_intent,
            SurfaceColorRenderIntent::Relative | SurfaceColorRenderIntent::RelativeBpc
        )
    })
}

pub(super) fn primaries_matrix_for(primaries: SurfacePrimaries) -> Mat3 {
    match primaries {
        SurfacePrimaries::Rec709 => primaries_to_bt2020_matrix(REC709_PRIMARIES),
        SurfacePrimaries::DisplayP3 => primaries_to_bt2020_matrix(DISPLAY_P3_PRIMARIES),
        SurfacePrimaries::Bt2020 => identity_mat3(),
        SurfacePrimaries::Custom([r, g, b, w]) => primaries_to_bt2020_matrix(ColorPrimaries {
            red: ChromaticityXy { x: r[0], y: r[1] },
            green: ChromaticityXy { x: g[0], y: g[1] },
            blue: ChromaticityXy { x: b[0], y: b[1] },
            white: ChromaticityXy { x: w[0], y: w[1] },
        }),
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct HdrCalibrationHashInput {
    pub(super) lut_active: bool,
    pub(super) lut_generation: u64,
    pub(super) lut_tetrahedral: bool,
    pub(super) lut_shaper_mode: u32,
    pub(super) raw_patch_active: bool,
    pub(super) patch_revision: u64,
    pub(super) patch_rect_px: [f32; 4],
    pub(super) patch_rgb: [f32; 4],
    pub(super) patch_surround: [f32; 4],
}

pub(super) struct HdrGlobalHashInput {
    pub(super) uses_hdr_scene: bool,
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) calibration: EffectiveOutputCalibration,
    pub(super) default_sdr_eotf: SdrEotfMode,
    pub(super) global_scale: f32,
    pub(super) night_light: Mat3,
    pub(super) cal_hash: HdrCalibrationHashInput,
}

pub(super) fn compute_hdr_global_hash(input: HdrGlobalHashInput) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix_u64(&mut h, u64::from(input.uses_hdr_scene));
    fnv1a_mix_u64(&mut h, input.spec.target_encoding as u64);
    fnv1a_mix_u64(&mut h, u64::from(input.spec.hdr_swap_rb));
    for v in [
        input.calibration.peak_luminance_nits,
        input.calibration.effective_peak_nits,
        input.calibration.max_frame_avg_luminance_nits,
        input.calibration.min_luminance_nits,
        input.global_scale,
        input.calibration.desktop_sdr_white_nits,
    ] {
        fnv1a_mix_u64(&mut h, u64::from(v.to_bits()));
    }
    let (eotf_tag, eotf_gamma) = QuadColorUniforms::sdr_eotf_params(input.default_sdr_eotf);
    fnv1a_mix_u64(&mut h, u64::from(eotf_tag));
    fnv1a_mix_u64(&mut h, u64::from(eotf_gamma.to_bits()));
    for row in input.night_light {
        for v in row {
            fnv1a_mix_u64(&mut h, u64::from(v.to_bits()));
        }
    }
    mix_calibration_hash(&mut h, input.cal_hash);
    h
}

fn mix_calibration_hash(h: &mut u64, cal: HdrCalibrationHashInput) {
    fnv1a_mix_u64(h, u64::from(cal.lut_active));
    fnv1a_mix_u64(h, cal.lut_generation);
    fnv1a_mix_u64(h, u64::from(cal.lut_tetrahedral));
    fnv1a_mix_u64(h, u64::from(cal.lut_shaper_mode));
    fnv1a_mix_u64(h, u64::from(cal.raw_patch_active));
    fnv1a_mix_u64(h, cal.patch_revision);
    for v in cal
        .patch_rect_px
        .into_iter()
        .chain(cal.patch_rgb)
        .chain(cal.patch_surround)
    {
        fnv1a_mix_u64(h, u64::from(v.to_bits()));
    }
}
