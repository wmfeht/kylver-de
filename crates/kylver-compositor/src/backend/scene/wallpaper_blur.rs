// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_gpu::{
    BackdropBlurPipeline, BlurColorTarget, BlurPassStats, CachedBlurredTexture, ClientBufferId,
    ExternalTextureRef, GpuError, OutputTransform, SceneCompositor, SceneFrame, SceneLoadOp,
    SceneResources, ShmTextureCache, VulkanHostContext,
};
use kylver_tokens::hdr::{SdrEotfMode, ToneMapOperator};
use tracing::warn;

use crate::color_management::SurfaceColorDescription;

use super::hdr_resolve::OutputHdrFrameState;
use super::output_wallpapers::WallpaperDrawLayer;
use super::render_overlays::emit_wallpaper_layer;
use super::window_layout::OrderedVisibleWindow;

pub(super) const WALLPAPER_BLUR_VIEW_ID_BASE: u64 = 1_u64 << 62;
const MAX_BLUR_LAYERS: usize = 2;
const MIN_VISIBLE_BLUR_ALPHA: f32 = 0.001;

#[must_use]
pub(super) const fn wallpaper_blur_view_id(output_id: OutputId, slot: usize) -> u64 {
    WALLPAPER_BLUR_VIEW_ID_BASE | ((output_id.0 as u64) << 1) | ((slot & 1) as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlurColorTargetKey {
    AutoFromFormat,
    HdrLinearBt2020 {
        white_nits_bits: u32,
        sdr_eotf_key: u8,
        custom_gamma_bits: u32,
    },
}

impl BlurColorTargetKey {
    const fn from_target(color_target: BlurColorTarget) -> Self {
        match color_target {
            BlurColorTarget::AutoFromFormat => Self::AutoFromFormat,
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
                Self::HdrLinearBt2020 {
                    white_nits_bits: white_nits.to_bits(),
                    sdr_eotf_key,
                    custom_gamma_bits,
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrepassHdrKey {
    hdr_global_hash: u64,
    calibrated_sdr_active: bool,
    exposure_ev_bits: u32,
    midtone_gamma_bits: u32,
    rolloff_knee_bits: u32,
    saturation_bits: u32,
    black_level_offset_bits: u32,
    tone_map: ToneMapOperator,
    target_peak_nits_bits: Option<u32>,
    source_max_nits_override_bits: Option<u32>,
}

impl PrepassHdrKey {
    fn from_hdr_ctx(hdr_ctx: &OutputHdrFrameState) -> Self {
        let hdr = &hdr_ctx.default_hdr;
        Self {
            hdr_global_hash: hdr_ctx.hdr_global_hash,
            calibrated_sdr_active: hdr_ctx.calibrated_sdr_active,
            exposure_ev_bits: hdr.exposure_ev.to_bits(),
            midtone_gamma_bits: hdr.midtone_gamma.to_bits(),
            rolloff_knee_bits: hdr.rolloff_knee.to_bits(),
            saturation_bits: hdr.saturation.to_bits(),
            black_level_offset_bits: hdr.black_level_offset.to_bits(),
            tone_map: hdr.tone_map,
            target_peak_nits_bits: hdr.target_peak_nits.as_option().map(f32::to_bits),
            source_max_nits_override_bits: hdr
                .source_max_nits_override
                .as_option()
                .map(f32::to_bits),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperBlurSignature {
    source_buffer_id: ClientBufferId,
    source_gen: Option<u64>,
    output_size: (u32, u32),
    target_format: wgpu::TextureFormat,
    blur_px: u32,
    color_target: BlurColorTargetKey,
    prepass_key: Option<PrepassHdrKey>,
}

struct BlurPrepassTarget {
    // Field order is load-bearing: `view` must drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl BlurPrepassTarget {
    fn new(
        device: &wgpu::Device,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-wallpaper-blur-prepass"),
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

#[derive(Debug, Clone, Copy, PartialEq)]
struct ClassifiedBlurDraw {
    buffer_id: ClientBufferId,
    alpha: f32,
    hdr_color_desc: Option<SurfaceColorDescription>,
    is_linear_bt2020: bool,
    needs_prepass: bool,
}

struct CachedWallpaperBlurLayer {
    texture: CachedBlurredTexture,
    signature: WallpaperBlurSignature,
    content_revision: u64,
}

#[derive(Default)]
struct CachedOutputWallpaperBlur {
    slots: [Option<CachedWallpaperBlurLayer>; MAX_BLUR_LAYERS],
}

impl CachedOutputWallpaperBlur {
    fn view_ids(&self, output_id: OutputId) -> Vec<u64> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                slot.as_ref()
                    .map(|_| wallpaper_blur_view_id(output_id, idx))
            })
            .collect()
    }

    fn find_matching_slot(&self, sig: WallpaperBlurSignature) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|l| l.signature == sig))
    }

    fn pick_write_slot(&self, used: [bool; MAX_BLUR_LAYERS]) -> usize {
        if let Some(idx) = (0..MAX_BLUR_LAYERS).find(|&i| !used[i] && self.slots[i].is_none()) {
            return idx;
        }
        (0..MAX_BLUR_LAYERS).find(|&i| !used[i]).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct BlurredWallpaperLayer {
    pub(super) view_id: u64,
    pub(super) alpha: f32,
    pub(super) is_linear_bt2020: bool,
}

#[derive(Default)]
pub(super) struct WallpaperBlurFrameResult {
    layers: [BlurredWallpaperLayer; MAX_BLUR_LAYERS],
    layer_count: usize,
    pub(super) stats: BlurPassStats,
    pub(super) evicted_view_ids: Vec<u64>,
}

impl WallpaperBlurFrameResult {
    pub(super) fn layers(&self) -> &[BlurredWallpaperLayer] {
        &self.layers[..self.layer_count]
    }
}

pub(super) struct WallpaperBlurRequest<'a> {
    pub(super) render_output_id: OutputId,
    pub(super) ordered_windows: &'a [OrderedVisibleWindow],
    pub(super) wallpaper_draws: &'a [WallpaperDrawLayer],
    pub(super) wallpaper_slots: &'a [(ClientBufferId, Option<u64>)],
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) output_size: (u32, u32),
    pub(super) color_target: BlurColorTarget,
    pub(super) hdr_ctx: &'a OutputHdrFrameState,
}

pub(super) struct WallpaperBlurGpu<'a> {
    pub(super) shm_cache: &'a ShmTextureCache,
    pub(super) backdrop_blur: &'a mut BackdropBlurPipeline,
    pub(super) compositor: &'a mut SceneCompositor,
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) encoder: &'a mut wgpu::CommandEncoder,
}

#[derive(Default)]
pub(super) struct OutputWallpaperBlurs {
    by_output: HashMap<OutputId, CachedOutputWallpaperBlur>,
    prepass_target: Option<BlurPrepassTarget>,
    pending_evictions: Vec<u64>,
    next_content_revision: u64,
}

#[derive(Clone, Copy)]
struct LayerSlotRequest {
    sig: WallpaperBlurSignature,
    draw: ClassifiedBlurDraw,
    used_slots: [bool; MAX_BLUR_LAYERS],
    blur_px: u32,
}

impl OutputWallpaperBlurs {
    fn alloc_revision(&mut self) -> u64 {
        self.next_content_revision = self.next_content_revision.wrapping_add(1).max(1);
        self.next_content_revision
    }

    pub(super) fn clear(&mut self) {
        self.by_output.clear();
        self.prepass_target = None;
        self.pending_evictions.clear();
    }

    fn drain_pending_evictions(&mut self, evicted_view_ids: &mut Vec<u64>) {
        if !self.pending_evictions.is_empty() {
            evicted_view_ids.append(&mut self.pending_evictions);
        }
    }

    fn requeue_evictions(&mut self, mut evicted_view_ids: Vec<u64>) {
        if evicted_view_ids.is_empty() {
            return;
        }
        evicted_view_ids.retain(|id| !self.pending_evictions.contains(id));
        evicted_view_ids.append(&mut self.pending_evictions);
        self.pending_evictions = evicted_view_ids;
    }

    fn prune_empty_output(&mut self, output_id: OutputId) {
        if self
            .by_output
            .get(&output_id)
            .is_some_and(|entry| entry.slots.iter().all(Option::is_none))
        {
            self.by_output.remove(&output_id);
        }
    }

    pub(super) fn evict_output(&mut self, output_id: OutputId) -> Vec<u64> {
        self.by_output
            .remove(&output_id)
            .map_or_else(Vec::new, |entry| entry.view_ids(output_id))
    }

    pub(super) fn retain_outputs(&mut self, keep: impl Fn(OutputId) -> bool) -> Vec<u64> {
        let mut evicted = Vec::new();
        self.by_output.retain(|&id, entry| {
            if keep(id) {
                true
            } else {
                evicted.extend(entry.view_ids(id));
                false
            }
        });
        evicted
    }

    pub(super) fn external_views(&self) -> impl Iterator<Item = (u64, ExternalTextureRef<'_>)> {
        self.by_output.iter().flat_map(|(&output_id, entry)| {
            entry
                .slots
                .iter()
                .enumerate()
                .filter_map(move |(idx, slot)| {
                    let layer = slot.as_ref()?;
                    Some((
                        wallpaper_blur_view_id(output_id, idx),
                        ExternalTextureRef {
                            view: layer.texture.view(),
                            generation: layer.content_revision,
                        },
                    ))
                })
        })
    }

    pub(super) fn external_view_generations(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.by_output.iter().flat_map(|(&output_id, entry)| {
            entry
                .slots
                .iter()
                .enumerate()
                .filter_map(move |(idx, slot)| {
                    let layer = slot.as_ref()?;
                    Some((
                        wallpaper_blur_view_id(output_id, idx),
                        layer.content_revision,
                    ))
                })
        })
    }

    #[cfg(test)]
    pub(super) fn has_output(&self, output_id: OutputId) -> bool {
        self.by_output
            .get(&output_id)
            .is_some_and(|e| e.slots.iter().any(Option::is_some))
    }

    #[cfg(test)]
    pub(super) fn content_revisions(&self, output_id: OutputId) -> Vec<(u64, u64)> {
        let Some(entry) = self.by_output.get(&output_id) else {
            return Vec::new();
        };
        entry
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                slot.as_ref()
                    .map(|l| (wallpaper_blur_view_id(output_id, idx), l.content_revision))
            })
            .collect()
    }

    pub(super) fn ensure_for_output(
        &mut self,
        req: &WallpaperBlurRequest<'_>,
        gpu: &mut WallpaperBlurGpu<'_>,
    ) -> Result<WallpaperBlurFrameResult, GpuError> {
        let mut evicted_view_ids = Vec::new();
        self.drain_pending_evictions(&mut evicted_view_ids);
        let Some(blur_px) = max_tiled_blur_px(req.ordered_windows) else {
            evicted_view_ids.extend(self.evict_output(req.render_output_id));
            return Ok(WallpaperBlurFrameResult {
                evicted_view_ids,
                ..WallpaperBlurFrameResult::default()
            });
        };
        if req.wallpaper_draws.is_empty() {
            evicted_view_ids.extend(self.evict_output(req.render_output_id));
            return Ok(WallpaperBlurFrameResult {
                evicted_view_ids,
                ..WallpaperBlurFrameResult::default()
            });
        }

        let mut result = WallpaperBlurFrameResult {
            evicted_view_ids,
            ..WallpaperBlurFrameResult::default()
        };
        let used_slots = self.encode_active_blur_layers((req, blur_px), gpu, &mut result)?;
        self.evict_unused_slots(req.render_output_id, used_slots, &mut result);
        Ok(result)
    }

    fn encode_active_blur_layers(
        &mut self,
        (req, blur_px): (&WallpaperBlurRequest<'_>, u32),
        gpu: &mut WallpaperBlurGpu<'_>,
        result: &mut WallpaperBlurFrameResult,
    ) -> Result<[bool; MAX_BLUR_LAYERS], GpuError> {
        let color_key = BlurColorTargetKey::from_target(req.color_target);
        let prepass_hdr_key = PrepassHdrKey::from_hdr_ctx(req.hdr_ctx);
        let mut used_slots = [false; MAX_BLUR_LAYERS];

        for draw in active_wallpaper_draws(req.wallpaper_draws, req.target_format)
            .into_iter()
            .flatten()
        {
            if gpu.shm_cache.get(draw.buffer_id).is_none() {
                continue;
            }
            let source_gen = req
                .wallpaper_slots
                .iter()
                .find(|&&(id, _)| id == draw.buffer_id)
                .and_then(|&(_, g)| g);
            let sig = WallpaperBlurSignature {
                source_buffer_id: draw.buffer_id,
                source_gen,
                output_size: req.output_size,
                target_format: req.target_format,
                blur_px,
                color_target: color_key,
                prepass_key: draw.needs_prepass.then_some(prepass_hdr_key),
            };
            let slot_req = LayerSlotRequest {
                sig,
                draw,
                used_slots,
                blur_px,
            };
            let slot_idx = match self.ensure_layer_slot((req, slot_req), gpu, result) {
                Ok(Some(slot_idx)) => slot_idx,
                Ok(None) => continue,
                Err(err) => {
                    self.requeue_evictions(std::mem::take(&mut result.evicted_view_ids));
                    return Err(err);
                }
            };

            used_slots[slot_idx] = true;
            result.layers[result.layer_count] = BlurredWallpaperLayer {
                view_id: wallpaper_blur_view_id(req.render_output_id, slot_idx),
                alpha: draw.alpha,
                is_linear_bt2020: draw.is_linear_bt2020,
            };
            result.layer_count += 1;
        }

        Ok(used_slots)
    }

    fn encode_wallpaper_prepass(
        &mut self,
        req: &WallpaperBlurRequest<'_>,
        draw: ClassifiedBlurDraw,
        gpu: &mut WallpaperBlurGpu<'_>,
    ) -> Result<(), GpuError> {
        let half_size = (
            req.output_size.0.div_ceil(2).max(1),
            req.output_size.1.div_ceil(2).max(1),
        );
        if self
            .prepass_target
            .as_ref()
            .is_none_or(|t| !t.matches(half_size, req.target_format))
        {
            self.prepass_target = Some(BlurPrepassTarget::new(
                gpu.ctx.device(),
                half_size,
                req.target_format,
            ));
        }
        let Some(prepass) = self.prepass_target.as_ref() else {
            return Ok(());
        };
        let logical = [half_size.0 as f32, half_size.1 as f32];
        let layer = [WallpaperDrawLayer {
            buffer_id: draw.buffer_id,
            alpha: 1.0,
            hdr_color_desc: draw.hdr_color_desc,
        }];
        let mut items = Vec::with_capacity(1);
        emit_wallpaper_layer(&mut items, &layer, logical, req.hdr_ctx);
        let mut resources = SceneResources {
            shm: Some(gpu.shm_cache),
            ..Default::default()
        };
        let frame = SceneFrame {
            output_width: half_size.0,
            output_height: half_size.1,
            logical_size: logical,
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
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

    fn record_blur_encode_outcome(
        &mut self,
        (output_id, target_slot, sig, rev): (OutputId, usize, WallpaperBlurSignature, u64),
        (had_existing, cached_tex, outcome): (
            bool,
            Option<CachedBlurredTexture>,
            Result<BlurPassStats, GpuError>,
        ),
        result: &mut WallpaperBlurFrameResult,
    ) -> Result<Option<usize>, GpuError> {
        match outcome {
            Ok(stats) => {
                result.stats.accumulate(stats);
                let Some(texture) = cached_tex else {
                    if had_existing {
                        result
                            .evicted_view_ids
                            .push(wallpaper_blur_view_id(output_id, target_slot));
                    }
                    self.prune_empty_output(output_id);
                    return Ok(None);
                };
                self.by_output.entry(output_id).or_default().slots[target_slot] =
                    Some(CachedWallpaperBlurLayer {
                        texture,
                        signature: sig,
                        content_revision: rev,
                    });
                Ok(Some(target_slot))
            }
            Err(err) => {
                warn!(error = %err, output_id = output_id.0, "failed to blur cached wallpaper");
                if had_existing {
                    self.pending_evictions
                        .push(wallpaper_blur_view_id(output_id, target_slot));
                }
                self.prune_empty_output(output_id);
                Err(err)
            }
        }
    }

    fn ensure_layer_slot(
        &mut self,
        (req, slot_req): (&WallpaperBlurRequest<'_>, LayerSlotRequest),
        gpu: &mut WallpaperBlurGpu<'_>,
        result: &mut WallpaperBlurFrameResult,
    ) -> Result<Option<usize>, GpuError> {
        if let Some(hit_idx) = self
            .by_output
            .get(&req.render_output_id)
            .and_then(|entry| entry.find_matching_slot(slot_req.sig))
        {
            return Ok(Some(hit_idx));
        }
        if slot_req.draw.needs_prepass {
            self.encode_wallpaper_prepass(req, slot_req.draw, gpu)?;
        }
        let rev = self.alloc_revision();
        let entry = self.by_output.entry(req.render_output_id).or_default();
        let target_slot = entry.pick_write_slot(slot_req.used_slots);
        let mut cached_tex = entry.slots[target_slot].take().map(|l| l.texture);
        let had_existing = cached_tex.is_some();
        let source_view = if slot_req.draw.needs_prepass {
            let Some(prepass) = self.prepass_target.as_ref() else {
                return Ok(None);
            };
            &prepass.view
        } else {
            let Some(tex) = gpu.shm_cache.get(slot_req.draw.buffer_id) else {
                return Ok(None);
            };
            tex.view()
        };
        gpu.backdrop_blur.set_color_target(req.color_target);
        let outcome = gpu.backdrop_blur.encode_full_texture_blur(
            gpu.ctx,
            gpu.encoder,
            source_view,
            req.target_format,
            req.output_size,
            slot_req.blur_px,
            &mut cached_tex,
        );
        self.record_blur_encode_outcome(
            (req.render_output_id, target_slot, slot_req.sig, rev),
            (had_existing, cached_tex, outcome),
            result,
        )
    }

    fn evict_unused_slots(
        &mut self,
        output_id: OutputId,
        used_slots: [bool; MAX_BLUR_LAYERS],
        result: &mut WallpaperBlurFrameResult,
    ) {
        let Some(entry) = self.by_output.get_mut(&output_id) else {
            return;
        };
        for (idx, used) in used_slots.into_iter().enumerate() {
            if !used && entry.slots[idx].take().is_some() {
                result
                    .evicted_view_ids
                    .push(wallpaper_blur_view_id(output_id, idx));
            }
        }
        if entry.slots.iter().all(Option::is_none) {
            self.by_output.remove(&output_id);
        }
    }
}

fn classify_blur_draw(
    layer: &WallpaperDrawLayer,
    is_hdr_target: bool,
) -> Option<ClassifiedBlurDraw> {
    if !layer.alpha.is_finite() {
        return None;
    }
    let clamped = layer.alpha.clamp(0.0, 1.0);
    if clamped <= MIN_VISIBLE_BLUR_ALPHA {
        return None;
    }
    let (is_linear_bt2020, needs_prepass) = match layer.hdr_color_desc {
        None => (false, false),
        Some(_) => (is_hdr_target, true),
    };
    Some(ClassifiedBlurDraw {
        buffer_id: layer.buffer_id,
        alpha: clamped,
        hdr_color_desc: layer.hdr_color_desc,
        is_linear_bt2020,
        needs_prepass,
    })
}

fn active_wallpaper_draws(
    wallpaper_draws: &[WallpaperDrawLayer],
    target_format: wgpu::TextureFormat,
) -> [Option<ClassifiedBlurDraw>; MAX_BLUR_LAYERS] {
    let mut out = [None; MAX_BLUR_LAYERS];
    let mut count = 0;
    let is_hdr_target = target_format == wgpu::TextureFormat::Rgba16Float;
    for item in wallpaper_draws
        .iter()
        .filter_map(|layer| classify_blur_draw(layer, is_hdr_target))
    {
        if count < MAX_BLUR_LAYERS {
            out[count] = Some(item);
            count += 1;
        } else {
            out.rotate_left(1);
            out[MAX_BLUR_LAYERS - 1] = Some(item);
        }
    }
    out
}

fn max_tiled_blur_px(ordered_windows: &[OrderedVisibleWindow]) -> Option<u32> {
    ordered_windows
        .iter()
        .filter(|w| !w.floating && !w.in_overview && w.transparency.blur_enabled)
        .map(|w| w.transparency.blur_px)
        .filter(|&px| px > 0)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color_management::SurfaceTransferFunction;
    use kylver_gpu::wgpu;

    #[test]
    fn active_wallpaper_draws_skips_near_zero_and_retains_newest_layers() {
        let sdr = |id, alpha| WallpaperDrawLayer {
            buffer_id: ClientBufferId(id),
            alpha,
            hdr_color_desc: None,
        };
        let a = ClientBufferId(1);
        let b = ClientBufferId(2);
        let c = ClientBufferId(3);
        let fmt = wgpu::TextureFormat::Rgba8Unorm;
        let pick = |draws: &[WallpaperDrawLayer]| {
            active_wallpaper_draws(draws, fmt)
                .map(|d| d.map(|c| (c.buffer_id, c.alpha, c.is_linear_bt2020)))
        };

        assert_eq!(
            pick(&[sdr(1, 0.0005), sdr(2, 0.4), sdr(3, 1.2)]),
            [Some((b, 0.4, false)), Some((c, 1.0, false))]
        );
        assert_eq!(
            pick(&[sdr(1, 0.2), sdr(2, 0.5), sdr(3, 0.9)]),
            [Some((b, 0.5, false)), Some((c, 0.9, false))]
        );
        assert_eq!(
            pick(&[sdr(1, 0.2), sdr(2, 0.5), sdr(3, 0.0)]),
            [Some((a, 0.2, false)), Some((b, 0.5, false))]
        );
        assert_eq!(pick(&[sdr(1, 0.0)]), [None, None]);
        assert_eq!(
            pick(&[sdr(1, f32::NAN), sdr(2, 0.5), sdr(3, f32::NAN)]),
            [Some((b, 0.5, false)), None]
        );
    }

    #[test]
    fn classify_blur_draw_routes_hdr_on_sdr_and_hlg_on_hdr_through_prepass() {
        let ext_linear = WallpaperDrawLayer {
            buffer_id: ClientBufferId(10),
            alpha: 1.0,
            hdr_color_desc: Some(crate::wallpaper_hdr::linear_bt2020_hdr_desc(
                1000.0, 1000.0, 0.0,
            )),
        };
        let hlg = WallpaperDrawLayer {
            buffer_id: ClientBufferId(11),
            alpha: 1.0,
            hdr_color_desc: Some(SurfaceColorDescription {
                transfer: SurfaceTransferFunction::Hlg,
                ..SurfaceColorDescription::default()
            }),
        };

        let ext_on_hdr = classify_blur_draw(&ext_linear, true).expect("ext on hdr");
        assert!(ext_on_hdr.is_linear_bt2020);
        assert!(ext_on_hdr.needs_prepass);

        let ext_on_sdr = classify_blur_draw(&ext_linear, false).expect("ext on sdr");
        assert!(!ext_on_sdr.is_linear_bt2020);
        assert!(ext_on_sdr.needs_prepass);

        let hlg_on_hdr = classify_blur_draw(&hlg, true).expect("hlg on hdr");
        assert!(hlg_on_hdr.is_linear_bt2020);
        assert!(hlg_on_hdr.needs_prepass);

        let hlg_on_sdr = classify_blur_draw(&hlg, false).expect("hlg on sdr");
        assert!(!hlg_on_sdr.is_linear_bt2020);
        assert!(hlg_on_sdr.needs_prepass);
    }

    fn upload_f16_solid_test_tex(
        ctx: &VulkanHostContext,
        cache: &mut ShmTextureCache,
        id: ClientBufferId,
        rgb: [f32; 3],
    ) {
        use kylver_core::hdr::f32_to_f16_bits;
        let px = [
            f32_to_f16_bits(rgb[0]),
            f32_to_f16_bits(rgb[1]),
            f32_to_f16_bits(rgb[2]),
            f32_to_f16_bits(1.0),
        ];
        let bytes: Vec<u8> = std::iter::repeat_n(bytemuck::cast::<_, [u8; 8]>(px), 16)
            .flatten()
            .collect();
        cache
            .upload_full(
                ctx,
                id,
                4,
                4,
                32,
                kylver_gpu::ShmPixelFormat::Rgba16Float,
                &bytes,
            )
            .expect("upload f16 solid test texture");
    }

    fn test_blur_window() -> OrderedVisibleWindow {
        OrderedVisibleWindow {
            id: kylver_core::WindowId(1),
            pose: kylver_core::WindowPose {
                rect: kylver_core::Rect::new(0.0, 0.0, 16.0, 16.0),
                ..kylver_core::WindowPose::default()
            },
            committed_size: kylver_core::Size::new(16, 16),
            fullscreen: false,
            floating: false,
            in_overview: false,
            outgoing: false,
            transparency: kylver_core::rules::EffectiveWindowTransparency {
                blur_enabled: true,
                blur_px: 8,
                ..kylver_core::rules::EffectiveWindowTransparency::default()
            },
            compositor_blur_overrides_client: true,
        }
    }

    fn test_blur_ctx_pair() -> (OutputHdrFrameState, OutputHdrFrameState, OutputId) {
        let (_display, mut state) = crate::backend::scene::tests::hdr::make_hdr_test_state(16, 16);
        let out_id = state.core.focused_output();
        let sdr_ctx = OutputHdrFrameState::resolve(
            &state,
            crate::backend::scene::tests::hdr::make_output_spec(
                out_id,
                kylver_gpu::OutputTargetEncoding::SdrSrgb,
            ),
            false,
        );
        if let Some(o) = state.outputs.get_mut(out_id) {
            o.info.hdr_enabled = true;
        }
        let hdr_ctx = OutputHdrFrameState::resolve(
            &state,
            crate::backend::scene::tests::hdr::make_output_spec(
                out_id,
                kylver_gpu::OutputTargetEncoding::HdrPqScanout,
            ),
            false,
        );
        (sdr_ctx, hdr_ctx, out_id)
    }

    struct PrepassBlurCase {
        rgb: [f32; 3],
        desc: SurfaceColorDescription,
        target_format: wgpu::TextureFormat,
        use_hdr_ctx: bool,
        expect_linear_bt2020: bool,
    }

    fn assert_prepass_blur(case: PrepassBlurCase) {
        let _gpu = crate::backend::scene::tests::scene_gpu_guard();
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless ctx");
        let mut shm_cache = ShmTextureCache::default();
        let mut backdrop_blur = BackdropBlurPipeline::new();
        let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
        let mut blurs = OutputWallpaperBlurs::default();
        let id = ClientBufferId(9001);
        upload_f16_solid_test_tex(&ctx, &mut shm_cache, id, case.rgb);
        let (sdr_ctx, hdr_ctx, out_id) = test_blur_ctx_pair();
        let fctx = if case.use_hdr_ctx { &hdr_ctx } else { &sdr_ctx };
        let win = test_blur_window();
        let draw = [WallpaperDrawLayer {
            buffer_id: id,
            alpha: 1.0,
            hdr_color_desc: Some(case.desc),
        }];
        let mut encoder = ctx.device().create_command_encoder(&Default::default());
        let res = blurs
            .ensure_for_output(
                &WallpaperBlurRequest {
                    render_output_id: out_id,
                    ordered_windows: std::slice::from_ref(&win),
                    wallpaper_draws: &draw,
                    wallpaper_slots: &[(id, Some(1))],
                    target_format: case.target_format,
                    output_size: (16, 16),
                    color_target: fctx.blur_color_target(),
                    hdr_ctx: fctx,
                },
                &mut WallpaperBlurGpu {
                    shm_cache: &shm_cache,
                    backdrop_blur: &mut backdrop_blur,
                    compositor: &mut compositor,
                    ctx: &ctx,
                    encoder: &mut encoder,
                },
            )
            .expect("prepass blur");
        assert_eq!(res.layers().len(), 1);
        assert_eq!(res.layers()[0].is_linear_bt2020, case.expect_linear_bt2020);
        assert!(res.stats.blur_passes_executed >= 2);
        let sub = ctx.queue().submit([encoder.finish()]);
        let _ = ctx.device().poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        });
    }

    #[test]
    fn ensure_for_output_blurs_ext_linear_on_sdr_via_prepass() {
        assert_prepass_blur(PrepassBlurCase {
            rgb: [1000.0, 0.0, 0.0],
            desc: crate::wallpaper_hdr::linear_bt2020_hdr_desc(1000.0, 1000.0, 0.0),
            target_format: wgpu::TextureFormat::Rgba8Unorm,
            use_hdr_ctx: false,
            expect_linear_bt2020: false,
        });
    }

    #[test]
    fn ensure_for_output_blurs_hlg_on_hdr_via_prepass() {
        assert_prepass_blur(PrepassBlurCase {
            rgb: [0.75, 0.75, 0.75],
            desc: SurfaceColorDescription {
                transfer: SurfaceTransferFunction::Hlg,
                ..SurfaceColorDescription::default()
            },
            target_format: wgpu::TextureFormat::Rgba16Float,
            use_hdr_ctx: true,
            expect_linear_bt2020: true,
        });
    }

    fn make_f16_rt(device: &wgpu::Device) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-blur-test-rt"),
            size: wgpu::Extent3d {
                width: 16,
                height: 16,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    fn render_and_read_center_r(
        gpu: (&VulkanHostContext, &mut SceneCompositor),
        resources: &mut SceneResources<'_>,
        hdr_ctx: &OutputHdrFrameState,
        items: &[kylver_gpu::SceneItem<'_>],
    ) -> f32 {
        let (ctx, compositor) = gpu;
        let (tex, view) = make_f16_rt(ctx.device());
        let mut encoder = ctx.device().create_command_encoder(&Default::default());
        let frame = SceneFrame {
            output_width: 16,
            output_height: 16,
            logical_size: [16.0, 16.0],
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            hdr_chrome: hdr_ctx.frame_hdr_chrome(),
            items,
        };
        compositor
            .encode_pass(
                ctx,
                &mut encoder,
                &view,
                wgpu::TextureFormat::Rgba16Float,
                &frame,
                resources,
                SceneLoadOp::Clear,
            )
            .expect("encode test pass");
        let sub = ctx.queue().submit([encoder.finish()]);
        let _ = ctx.device().poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        });
        let crop = kylver_gpu::CaptureCropRect::full(16, 16);
        let f16 = kylver_gpu::AsyncCaptureReadback::new()
            .read_region_f16_sync(ctx, &tex, wgpu::TextureFormat::Rgba16Float, (16, 16), crop)
            .expect("read f16");
        let center_idx = (8 * 16 + 8) * 4;
        kylver_gpu::f16_to_f32(f16.rgba_f16[center_idx])
    }

    fn run_blur_pass(
        blurs: &mut OutputWallpaperBlurs,
        gpu: (
            &VulkanHostContext,
            &ShmTextureCache,
            &mut BackdropBlurPipeline,
            &mut SceneCompositor,
        ),
        req: &WallpaperBlurRequest<'_>,
    ) -> WallpaperBlurFrameResult {
        let (ctx, shm_cache, backdrop_blur, compositor) = gpu;
        let mut encoder = ctx.device().create_command_encoder(&Default::default());
        let res = blurs
            .ensure_for_output(
                req,
                &mut WallpaperBlurGpu {
                    shm_cache,
                    backdrop_blur,
                    compositor,
                    ctx,
                    encoder: &mut encoder,
                },
            )
            .expect("ensure blur");
        let sub = ctx.queue().submit([encoder.finish()]);
        let _ = ctx.device().poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        });
        res
    }

    fn read_blurred_external_r(
        ctx: &VulkanHostContext,
        compositor: &mut SceneCompositor,
        blurs: &OutputWallpaperBlurs,
        (view_id, fctx): (u64, &OutputHdrFrameState),
    ) -> f32 {
        let mut quad = kylver_gpu::SceneQuad::new(kylver_core::WindowPose {
            rect: kylver_core::Rect::new(0.0, 0.0, 16.0, 16.0),
            ..kylver_core::WindowPose::default()
        });
        quad.flags.straight_alpha = true;
        quad.color_uniforms = Some(kylver_gpu::QuadColorUniforms::linear_bt2020_passthrough());
        let items = [kylver_gpu::SceneItem::TexturedQuad {
            texture: kylver_gpu::SceneTextureKey::ExternalView(view_id),
            quad,
        }];
        let mut ext_views: Vec<(u64, ExternalTextureRef<'_>)> = blurs.external_views().collect();
        ext_views.sort_by_key(|(k, _)| *k);
        let mut ext_resources = SceneResources {
            external_views: &ext_views,
            ..Default::default()
        };
        render_and_read_center_r((ctx, compositor), &mut ext_resources, fctx, &items)
    }

    struct ExtLinearBlurCase {
        rgb: [f32; 3],
        source_peak_nits: f32,
        max_expected_r: f32,
        tolerance: f32,
        fctx: OutputHdrFrameState,
        out_id: OutputId,
    }

    fn assert_ext_linear_blur_matches_unblurred(case: ExtLinearBlurCase) {
        let _gpu = crate::backend::scene::tests::scene_gpu_guard();
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless ctx");
        let mut shm_cache = ShmTextureCache::default();
        let mut backdrop_blur = BackdropBlurPipeline::new();
        let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
        let mut blurs = OutputWallpaperBlurs::default();
        let id = ClientBufferId(9002);
        upload_f16_solid_test_tex(&ctx, &mut shm_cache, id, case.rgb);
        let win = test_blur_window();
        let desc = crate::wallpaper_hdr::linear_bt2020_hdr_desc(
            case.source_peak_nits,
            case.source_peak_nits,
            0.0,
        );
        let draw = [WallpaperDrawLayer {
            buffer_id: id,
            alpha: 1.0,
            hdr_color_desc: Some(desc),
        }];
        let req = WallpaperBlurRequest {
            render_output_id: case.out_id,
            ordered_windows: std::slice::from_ref(&win),
            wallpaper_draws: &draw,
            wallpaper_slots: &[(id, Some(1))],
            target_format: wgpu::TextureFormat::Rgba16Float,
            output_size: (16, 16),
            color_target: case.fctx.blur_color_target(),
            hdr_ctx: &case.fctx,
        };
        let res = run_blur_pass(
            &mut blurs,
            (&ctx, &shm_cache, &mut backdrop_blur, &mut compositor),
            &req,
        );
        assert_eq!(res.layers().len(), 1);
        assert!(res.layers()[0].is_linear_bt2020);
        assert!(res.stats.blur_passes_executed >= 2);

        let mut unblurred_items = Vec::new();
        emit_wallpaper_layer(&mut unblurred_items, &draw, [16.0, 16.0], &case.fctx);
        let mut shm_resources = SceneResources {
            shm: Some(&shm_cache),
            ..Default::default()
        };
        let unblurred_r = render_and_read_center_r(
            (&ctx, &mut compositor),
            &mut shm_resources,
            &case.fctx,
            &unblurred_items,
        );
        let blurred_r = read_blurred_external_r(
            &ctx,
            &mut compositor,
            &blurs,
            (res.layers()[0].view_id, &case.fctx),
        );
        assert!(
            (0.0..=case.max_expected_r).contains(&blurred_r),
            "expected blur in [0, {}], got {blurred_r} (unblurred {unblurred_r})",
            case.max_expected_r
        );
        assert!(
            (blurred_r - unblurred_r).abs() < case.tolerance,
            "blurred {blurred_r} diverged from unblurred {unblurred_r}"
        );
    }

    #[test]
    fn ensure_for_output_blurs_ext_linear_on_calibrated_sdr_f16_in_sdr_range() {
        let (_sdr_ctx, mut fctx, out_id) = test_blur_ctx_pair();
        fctx.uses_hdr_scene = true;
        fctx.calibrated_sdr_active = true;
        fctx.chrome_premul = fctx.chrome_premul.with_calibrated_sdr_linear_bt2020(true);
        fctx.hdr_global_hash ^= 0x5d12;

        assert_ext_linear_blur_matches_unblurred(ExtLinearBlurCase {
            rgb: [1000.0, 0.0, 0.0],
            source_peak_nits: 1000.0,
            max_expected_r: 1.05,
            tolerance: 0.05,
            fctx,
            out_id,
        });
    }

    #[test]
    fn ensure_for_output_blurs_ext_linear_above_peak_matches_tonemapped_wallpaper() {
        let (_sdr_ctx, mut fctx, out_id) = test_blur_ctx_pair();
        // Below BackdropBlurPipeline's 1.5x desktop_sdr_white_nits (304.5 nits) tap clamp so the
        // assertion directly distinguishes prepass Path B tone mapping from raw nit clamping.
        fctx.effective_peak_nits = 250.0;
        fctx.calibration.effective_peak_nits = 250.0;
        fctx.hdr_global_hash ^= 0x250;

        assert_ext_linear_blur_matches_unblurred(ExtLinearBlurCase {
            rgb: [2000.0, 2000.0, 2000.0],
            source_peak_nits: 2000.0,
            max_expected_r: 255.0,
            tolerance: 5.0,
            fctx,
            out_id,
        });
    }

    #[test]
    fn prepass_hdr_key_tracks_global_hash_and_default_hdr_fields() {
        use kylver_tokens::hdr::ClearableF32;

        let (_sdr_ctx, base, _) = test_blur_ctx_pair();
        let base_key = PrepassHdrKey::from_hdr_ctx(&base);

        let mutations: Vec<fn(&mut OutputHdrFrameState)> = vec![
            |c| c.hdr_global_hash ^= 1,
            |c| c.calibrated_sdr_active = !c.calibrated_sdr_active,
            |c| c.default_hdr.exposure_ev = 0.5,
            |c| c.default_hdr.midtone_gamma = 1.2,
            |c| c.default_hdr.rolloff_knee = 0.60,
            |c| c.default_hdr.saturation = 1.15,
            |c| c.default_hdr.black_level_offset = 0.01,
            |c| c.default_hdr.tone_map = ToneMapOperator::HardClip,
            |c| c.default_hdr.target_peak_nits = ClearableF32::Value(600.0),
            |c| c.default_hdr.source_max_nits_override = ClearableF32::Value(1500.0),
        ];
        for mutate in mutations {
            let mut changed = base.clone();
            mutate(&mut changed);
            assert_ne!(PrepassHdrKey::from_hdr_ctx(&changed), base_key);
        }

        let mut same = base.clone();
        same.default_hdr.color_override = kylver_tokens::hdr::SurfaceColorOverride::ForceSdr;
        assert_eq!(PrepassHdrKey::from_hdr_ctx(&same), base_key);
    }

    #[test]
    fn ensure_for_output_invalidates_prepass_cache_on_default_hdr_change() {
        let _gpu = crate::backend::scene::tests::scene_gpu_guard();
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless ctx");
        let mut shm_cache = ShmTextureCache::default();
        let mut backdrop_blur = BackdropBlurPipeline::new();
        let mut compositor = SceneCompositor::new(&ctx).expect("compositor");
        let mut blurs = OutputWallpaperBlurs::default();
        let id = ClientBufferId(9003);
        upload_f16_solid_test_tex(&ctx, &mut shm_cache, id, [1000.0, 1000.0, 1000.0]);
        let (_sdr_ctx, mut fctx, out_id) = test_blur_ctx_pair();
        let win = test_blur_window();
        let draw = [WallpaperDrawLayer {
            buffer_id: id,
            alpha: 1.0,
            hdr_color_desc: Some(crate::wallpaper_hdr::linear_bt2020_hdr_desc(
                1000.0, 1000.0, 0.0,
            )),
        }];

        let run = |blurs: &mut OutputWallpaperBlurs,
                   backdrop_blur: &mut BackdropBlurPipeline,
                   compositor: &mut SceneCompositor,
                   fctx: &OutputHdrFrameState| {
            let mut encoder = ctx.device().create_command_encoder(&Default::default());
            let res = blurs
                .ensure_for_output(
                    &WallpaperBlurRequest {
                        render_output_id: out_id,
                        ordered_windows: std::slice::from_ref(&win),
                        wallpaper_draws: &draw,
                        wallpaper_slots: &[(id, Some(1))],
                        target_format: wgpu::TextureFormat::Rgba16Float,
                        output_size: (16, 16),
                        color_target: fctx.blur_color_target(),
                        hdr_ctx: fctx,
                    },
                    &mut WallpaperBlurGpu {
                        shm_cache: &shm_cache,
                        backdrop_blur,
                        compositor,
                        ctx: &ctx,
                        encoder: &mut encoder,
                    },
                )
                .expect("blur pass");
            let sub = ctx.queue().submit([encoder.finish()]);
            let _ = ctx.device().poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            });
            res.stats.blur_passes_executed
        };

        assert!(run(&mut blurs, &mut backdrop_blur, &mut compositor, &fctx) >= 2);
        let first_rev = blurs.content_revisions(out_id);
        assert_eq!(
            run(&mut blurs, &mut backdrop_blur, &mut compositor, &fctx),
            0
        );

        fctx.default_hdr.exposure_ev = 0.75;
        assert!(run(&mut blurs, &mut backdrop_blur, &mut compositor, &fctx) >= 2);
        assert_ne!(blurs.content_revisions(out_id), first_rev);
    }

    #[test]
    fn requeue_evictions_preserves_order_and_deduplicates() {
        let mut blurs = OutputWallpaperBlurs::default();
        blurs.pending_evictions.push(10);
        let mut drained = Vec::new();
        blurs.drain_pending_evictions(&mut drained);
        drained.push(20);
        blurs.pending_evictions.push(30);
        blurs.pending_evictions.push(10);

        blurs.requeue_evictions(drained);

        assert_eq!(blurs.pending_evictions, vec![20, 30, 10]);
    }
}
