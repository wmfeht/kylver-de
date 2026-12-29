// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_gpu::wgpu;
use kylver_gpu::{
    BackdropBlurPipeline, BlurColorTarget, BlurPassStats, CachedBlurredTexture, ClientBufferId,
    ExternalTextureRef, GpuError, OutputTransform, SceneCompositor, SceneFrame, SceneLoadOp,
    SceneResources, ShmTextureCache, VulkanHostContext,
};
use kylver_tokens::hdr::SdrEotfMode;
use tracing::warn;

use super::hdr_resolve::OutputHdrFrameState;
use super::output_wallpapers::WallpaperDrawLayer;
use super::render_overlays::emit_wallpaper_layer;

pub(super) const WALLPAPER_LIGHT_VIEW_ID_BASE: u64 = 1_u64 << 61;
const LIGHT_MAP_MAX_EXTENT: u32 = 256;
const LIGHT_MAP_MIN_EXTENT: u32 = 32;
const LIGHT_MAP_BLUR_PX: u32 = 10;
const MIN_VISIBLE_LIGHT_ALPHA: f32 = 0.001;

#[must_use]
pub(super) const fn wallpaper_light_view_id(output_id: OutputId) -> u64 {
    WALLPAPER_LIGHT_VIEW_ID_BASE | (output_id.0 as u64)
}

#[must_use]
pub(super) fn light_map_size(output_size: (u32, u32)) -> (u32, u32) {
    let w = output_size.0.max(1);
    let h = output_size.1.max(1);
    let max_dim = w.max(h);
    if max_dim <= LIGHT_MAP_MAX_EXTENT {
        return (w.max(LIGHT_MAP_MIN_EXTENT), h.max(LIGHT_MAP_MIN_EXTENT));
    }
    let scale = f64::from(LIGHT_MAP_MAX_EXTENT) / f64::from(max_dim);
    let lw = (f64::from(w) * scale).round() as u32;
    let lh = (f64::from(h) * scale).round() as u32;
    (
        lw.clamp(LIGHT_MAP_MIN_EXTENT, LIGHT_MAP_MAX_EXTENT),
        lh.clamp(LIGHT_MAP_MIN_EXTENT, LIGHT_MAP_MAX_EXTENT),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayerSig {
    buffer_id: ClientBufferId,
    source_gen: Option<u64>,
    alpha_q: u16,
    is_hdr: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LightColorTargetKey {
    is_hdr_linear: bool,
    white_nits_bits: u32,
    sdr_eotf_key: u8,
    custom_gamma_bits: u32,
}

impl LightColorTargetKey {
    const fn from_target(color_target: BlurColorTarget) -> Self {
        match color_target {
            BlurColorTarget::AutoFromFormat => Self {
                is_hdr_linear: false,
                white_nits_bits: 0,
                sdr_eotf_key: 0,
                custom_gamma_bits: 0,
            },
            BlurColorTarget::HdrLinearBt2020 {
                white_nits,
                sdr_eotf,
            } => {
                let (sdr_eotf_key, custom_gamma_bits) = match sdr_eotf {
                    SdrEotfMode::SrgbPiecewise => (0, 0),
                    SdrEotfMode::Gamma22 => (1, 0),
                    SdrEotfMode::Gamma24 => (2, 0),
                    SdrEotfMode::Bt1886 { min_lum, max_lum } => {
                        (4, min_lum.to_bits() ^ max_lum.to_bits().rotate_left(16))
                    }
                    SdrEotfMode::Custom { gamma } => (3, gamma.to_bits()),
                };
                Self {
                    is_hdr_linear: true,
                    white_nits_bits: white_nits.to_bits(),
                    sdr_eotf_key,
                    custom_gamma_bits,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperLightSignature {
    layers: [Option<LayerSig>; 2],
    light_size: (u32, u32),
    target_format: wgpu::TextureFormat,
    color_target: LightColorTargetKey,
    hdr_global_hash: u64,
    calibrated_sdr_active: bool,
    clear_bits: [u32; 4],
}

struct LightPrepassTarget {
    // Field order is load-bearing: `view` must drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl LightPrepassTarget {
    fn new(
        device: &wgpu::Device,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-wallpaper-light-prepass"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            _texture: texture,
            width,
            height,
            format,
        }
    }

    fn matches(&self, (width, height): (u32, u32), format: wgpu::TextureFormat) -> bool {
        self.width == width.max(1) && self.height == height.max(1) && self.format == format
    }
}

struct CachedWallpaperLight {
    texture: CachedBlurredTexture,
    signature: WallpaperLightSignature,
    content_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WallpaperLightEnv {
    pub(super) view_id: u64,
    pub(super) is_linear_bt2020: bool,
    pub(super) is_srgb_tex: bool,
}

#[derive(Default)]
pub(super) struct WallpaperLightFrameResult {
    pub(super) env: Option<WallpaperLightEnv>,
    pub(super) stats: BlurPassStats,
    pub(super) evicted_view_ids: Vec<u64>,
}

pub(super) struct WallpaperLightRequest<'a> {
    pub(super) render_output_id: OutputId,
    pub(super) needed: bool,
    pub(super) wallpaper_draws: &'a [WallpaperDrawLayer],
    pub(super) wallpaper_slots: &'a [(ClientBufferId, Option<u64>)],
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) output_size: (u32, u32),
    pub(super) color_target: BlurColorTarget,
    pub(super) clear_color: [f32; 4],
    pub(super) hdr_ctx: &'a OutputHdrFrameState,
}

pub(super) struct WallpaperLightGpu<'a> {
    pub(super) shm_cache: &'a ShmTextureCache,
    pub(super) backdrop_blur: &'a mut BackdropBlurPipeline,
    pub(super) compositor: &'a mut SceneCompositor,
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) encoder: &'a mut wgpu::CommandEncoder,
}

#[derive(Default)]
pub(super) struct OutputWallpaperLights {
    by_output: HashMap<OutputId, CachedWallpaperLight>,
    prepass_target: Option<LightPrepassTarget>,
    next_content_revision: u64,
}

impl OutputWallpaperLights {
    fn alloc_revision(&mut self) -> u64 {
        self.next_content_revision = self.next_content_revision.wrapping_add(1).max(1);
        self.next_content_revision
    }

    pub(super) fn clear(&mut self) {
        self.by_output.clear();
        self.prepass_target = None;
    }

    pub(super) fn evict_output(&mut self, output_id: OutputId) -> Option<u64> {
        self.by_output
            .remove(&output_id)
            .map(|_| wallpaper_light_view_id(output_id))
    }

    pub(super) fn retain_outputs(&mut self, keep: impl Fn(OutputId) -> bool) -> Vec<u64> {
        let mut evicted = Vec::new();
        self.by_output.retain(|&id, _| {
            if keep(id) {
                true
            } else {
                evicted.push(wallpaper_light_view_id(id));
                false
            }
        });
        evicted
    }

    pub(super) fn external_views(&self) -> impl Iterator<Item = (u64, ExternalTextureRef<'_>)> {
        self.by_output.iter().map(|(&output_id, cached)| {
            (
                wallpaper_light_view_id(output_id),
                ExternalTextureRef {
                    view: cached.texture.view(),
                    generation: cached.content_revision,
                },
            )
        })
    }

    pub(super) fn external_view_generations(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.by_output.iter().map(|(&output_id, cached)| {
            (wallpaper_light_view_id(output_id), cached.content_revision)
        })
    }

    pub(super) fn ensure_for_output(
        &mut self,
        req: &WallpaperLightRequest<'_>,
        gpu: &mut WallpaperLightGpu<'_>,
    ) -> Result<WallpaperLightFrameResult, GpuError> {
        let mut result = WallpaperLightFrameResult::default();
        if !req.needed || req.wallpaper_draws.is_empty() {
            if let Some(id) = self.evict_output(req.render_output_id) {
                result.evicted_view_ids.push(id);
            }
            return Ok(result);
        }

        let active = collect_active_layers(req.wallpaper_draws, gpu.shm_cache);
        if active.is_empty() {
            if let Some(id) = self.evict_output(req.render_output_id) {
                result.evicted_view_ids.push(id);
            }
            return Ok(result);
        }

        let light_size = light_map_size(req.output_size);
        let sig = build_signature(req, &active, light_size);
        let env = env_descriptor(req.render_output_id, req.target_format);

        if self
            .by_output
            .get(&req.render_output_id)
            .is_some_and(|cached| cached.signature == sig)
        {
            result.env = Some(env);
            return Ok(result);
        }

        self.encode_prepass(req, &active, light_size, gpu)?;
        let rev = self.alloc_revision();
        let mut cached_tex = self
            .by_output
            .remove(&req.render_output_id)
            .map(|c| c.texture);
        let had_existing = cached_tex.is_some();
        let Some(prepass) = self.prepass_target.as_ref() else {
            return Ok(result);
        };

        gpu.backdrop_blur.set_color_target(req.color_target);
        match gpu.backdrop_blur.encode_exact_texture_blur(
            gpu.ctx,
            gpu.encoder,
            &prepass.view,
            req.target_format,
            light_size,
            LIGHT_MAP_BLUR_PX,
            &mut cached_tex,
        ) {
            Ok(stats) => {
                result.stats.accumulate(stats);
                if let Some(texture) = cached_tex {
                    self.by_output.insert(
                        req.render_output_id,
                        CachedWallpaperLight {
                            texture,
                            signature: sig,
                            content_revision: rev,
                        },
                    );
                    result.env = Some(env);
                } else if had_existing {
                    result
                        .evicted_view_ids
                        .push(wallpaper_light_view_id(req.render_output_id));
                }
                Ok(result)
            }
            Err(err) => {
                warn!(
                    error = %err,
                    output_id = req.render_output_id.0,
                    "failed to prefilter wallpaper light map"
                );
                if had_existing {
                    result
                        .evicted_view_ids
                        .push(wallpaper_light_view_id(req.render_output_id));
                }
                Err(err)
            }
        }
    }

    fn encode_prepass(
        &mut self,
        req: &WallpaperLightRequest<'_>,
        active: &[WallpaperDrawLayer],
        light_size: (u32, u32),
        gpu: &mut WallpaperLightGpu<'_>,
    ) -> Result<(), GpuError> {
        if self
            .prepass_target
            .as_ref()
            .is_none_or(|t| !t.matches(light_size, req.target_format))
        {
            self.prepass_target = Some(LightPrepassTarget::new(
                gpu.ctx.device(),
                light_size,
                req.target_format,
            ));
        }
        let Some(prepass) = self.prepass_target.as_ref() else {
            return Ok(());
        };
        let logical = [light_size.0 as f32, light_size.1 as f32];
        let mut items = Vec::with_capacity(active.len());
        emit_wallpaper_layer(&mut items, active, logical, req.hdr_ctx);
        let mut resources = SceneResources {
            shm: Some(gpu.shm_cache),
            ..Default::default()
        };
        let frame = SceneFrame {
            output_width: light_size.0,
            output_height: light_size.1,
            logical_size: logical,
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: req.clear_color,
            hdr_chrome: req.hdr_ctx.frame_hdr_chrome(),
            items: &items,
        };
        gpu.compositor.encode_pass(
            gpu.ctx,
            gpu.encoder,
            &prepass.view,
            req.target_format,
            &frame,
            &mut resources,
            SceneLoadOp::Clear,
        )
    }
}

fn env_descriptor(output_id: OutputId, target_format: wgpu::TextureFormat) -> WallpaperLightEnv {
    let is_linear_bt2020 = target_format == wgpu::TextureFormat::Rgba16Float;
    let is_srgb_tex = !is_linear_bt2020 && !target_format.is_srgb();
    WallpaperLightEnv {
        view_id: wallpaper_light_view_id(output_id),
        is_linear_bt2020,
        is_srgb_tex,
    }
}

fn collect_active_layers(
    draws: &[WallpaperDrawLayer],
    shm_cache: &ShmTextureCache,
) -> Vec<WallpaperDrawLayer> {
    let mut out = Vec::with_capacity(2);
    for layer in draws {
        if !layer.alpha.is_finite() || layer.alpha <= MIN_VISIBLE_LIGHT_ALPHA {
            continue;
        }
        if shm_cache.get(layer.buffer_id).is_none() {
            continue;
        }
        let clamped = WallpaperDrawLayer {
            alpha: layer.alpha.clamp(0.0, 1.0),
            ..*layer
        };
        if out.len() < 2 {
            out.push(clamped);
        } else {
            out[0] = out[1];
            out[1] = clamped;
        }
    }
    out
}

fn build_signature(
    req: &WallpaperLightRequest<'_>,
    active: &[WallpaperDrawLayer],
    light_size: (u32, u32),
) -> WallpaperLightSignature {
    let mut layers = [None; 2];
    for (idx, layer) in active.iter().take(2).enumerate() {
        let source_gen = req
            .wallpaper_slots
            .iter()
            .find(|&&(id, _)| id == layer.buffer_id)
            .and_then(|&(_, g)| g);
        layers[idx] = Some(LayerSig {
            buffer_id: layer.buffer_id,
            source_gen,
            alpha_q: (layer.alpha.clamp(0.0, 1.0) * 1024.0).round() as u16,
            is_hdr: layer.hdr_color_desc.is_some(),
        });
    }
    WallpaperLightSignature {
        layers,
        light_size,
        target_format: req.target_format,
        color_target: LightColorTargetKey::from_target(req.color_target),
        hdr_global_hash: req.hdr_ctx.hdr_global_hash,
        calibrated_sdr_active: req.hdr_ctx.calibrated_sdr_active,
        clear_bits: req.clear_color.map(f32::to_bits),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_map_size_preserves_aspect_and_clamps_bounds() {
        assert_eq!(light_map_size((3840, 2160)), (256, 144));
        assert_eq!(light_map_size((1080, 1920)), (144, 256));
        assert_eq!(light_map_size((128, 64)), (128, 64));
        assert_eq!(light_map_size((10, 10)), (32, 32));
        assert_eq!(light_map_size((5120, 400)), (256, 32));
    }

    #[test]
    fn wallpaper_light_view_ids_stay_disjoint_from_blur_and_panel_bits() {
        let id = wallpaper_light_view_id(OutputId(7));
        assert_eq!(
            id & WALLPAPER_LIGHT_VIEW_ID_BASE,
            WALLPAPER_LIGHT_VIEW_ID_BASE
        );
        assert_eq!(id & (1_u64 << 62), 0);
        assert_eq!(id & (1_u64 << 63), 0);
    }
}
