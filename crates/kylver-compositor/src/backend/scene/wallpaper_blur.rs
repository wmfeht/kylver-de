// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_gpu::{
    BackdropBlurPipeline, BlurColorTarget, BlurPassStats, CachedBlurredTexture, ClientBufferId,
    ExternalTextureRef, GpuError, ShmTextureCache, VulkanHostContext,
};
use kylver_tokens::hdr::SdrEotfMode;
use tracing::warn;

use crate::color_management::SurfaceTransferFunction;

use super::output_wallpapers::WallpaperDrawLayer;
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
struct WallpaperBlurSignature {
    source_buffer_id: ClientBufferId,
    source_gen: Option<u64>,
    output_size: (u32, u32),
    target_format: wgpu::TextureFormat,
    blur_px: u32,
    color_target: BlurColorTargetKey,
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
}

#[derive(Default)]
pub(super) struct OutputWallpaperBlurs {
    by_output: HashMap<OutputId, CachedOutputWallpaperBlur>,
    pending_evictions: Vec<u64>,
    next_content_revision: u64,
}

impl OutputWallpaperBlurs {
    fn alloc_revision(&mut self) -> u64 {
        self.next_content_revision = self.next_content_revision.wrapping_add(1).max(1);
        self.next_content_revision
    }

    pub(super) fn clear(&mut self) {
        self.by_output.clear();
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
        shm_cache: &ShmTextureCache,
        backdrop_blur: &mut BackdropBlurPipeline,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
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
        let used_slots = self.encode_active_blur_layers(
            (req, blur_px),
            (shm_cache, backdrop_blur, ctx, encoder),
            &mut result,
        )?;
        self.evict_unused_slots(req.render_output_id, used_slots, &mut result);
        Ok(result)
    }

    fn encode_active_blur_layers(
        &mut self,
        (req, blur_px): (&WallpaperBlurRequest<'_>, u32),
        gpu: (
            &ShmTextureCache,
            &mut BackdropBlurPipeline,
            &VulkanHostContext,
            &mut wgpu::CommandEncoder,
        ),
        result: &mut WallpaperBlurFrameResult,
    ) -> Result<[bool; MAX_BLUR_LAYERS], GpuError> {
        let (shm_cache, backdrop_blur, ctx, encoder) = gpu;
        let color_key = BlurColorTargetKey::from_target(req.color_target);
        let mut used_slots = [false; MAX_BLUR_LAYERS];

        for (source_buffer_id, clamped_alpha, is_linear_bt2020) in
            active_wallpaper_draws(req.wallpaper_draws, req.target_format)
                .into_iter()
                .flatten()
        {
            let Some(source_tex) = shm_cache.get(source_buffer_id) else {
                continue;
            };
            let source_gen = req
                .wallpaper_slots
                .iter()
                .find(|&&(id, _)| id == source_buffer_id)
                .and_then(|&(_, g)| g);
            let sig = WallpaperBlurSignature {
                source_buffer_id,
                source_gen,
                output_size: req.output_size,
                target_format: req.target_format,
                blur_px,
                color_target: color_key,
            };

            let slot_idx = match self.ensure_layer_slot(
                req,
                sig,
                used_slots,
                (source_tex.view(), blur_px),
                (backdrop_blur, ctx, encoder),
                result,
            ) {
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
                alpha: clamped_alpha,
                is_linear_bt2020,
            };
            result.layer_count += 1;
        }

        Ok(used_slots)
    }

    fn ensure_layer_slot(
        &mut self,
        req: &WallpaperBlurRequest<'_>,
        sig: WallpaperBlurSignature,
        used_slots: [bool; MAX_BLUR_LAYERS],
        src_and_blur: (&wgpu::TextureView, u32),
        gpu: (
            &mut BackdropBlurPipeline,
            &VulkanHostContext,
            &mut wgpu::CommandEncoder,
        ),
        result: &mut WallpaperBlurFrameResult,
    ) -> Result<Option<usize>, GpuError> {
        if let Some(hit_idx) = self
            .by_output
            .get(&req.render_output_id)
            .and_then(|entry| entry.find_matching_slot(sig))
        {
            return Ok(Some(hit_idx));
        }

        let (source_view, blur_px) = src_and_blur;
        let (backdrop_blur, ctx, encoder) = gpu;
        let rev = self.alloc_revision();
        let entry = self.by_output.entry(req.render_output_id).or_default();
        let target_slot = entry.pick_write_slot(used_slots);
        let mut cached_tex = entry.slots[target_slot].take().map(|l| l.texture);
        let had_existing = cached_tex.is_some();
        backdrop_blur.set_color_target(req.color_target);
        match backdrop_blur.encode_full_texture_blur(
            ctx,
            encoder,
            source_view,
            req.target_format,
            req.output_size,
            blur_px,
            &mut cached_tex,
        ) {
            Ok(stats) => {
                result.stats.accumulate(stats);
                let Some(texture) = cached_tex else {
                    if had_existing {
                        result
                            .evicted_view_ids
                            .push(wallpaper_blur_view_id(req.render_output_id, target_slot));
                    }
                    self.prune_empty_output(req.render_output_id);
                    return Ok(None);
                };
                entry.slots[target_slot] = Some(CachedWallpaperBlurLayer {
                    texture,
                    signature: sig,
                    content_revision: rev,
                });
                Ok(Some(target_slot))
            }
            Err(err) => {
                warn!(
                    error = %err,
                    output_id = req.render_output_id.0,
                    "failed to blur cached wallpaper"
                );
                if had_existing {
                    self.pending_evictions
                        .push(wallpaper_blur_view_id(req.render_output_id, target_slot));
                }
                self.prune_empty_output(req.render_output_id);
                Err(err)
            }
        }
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
) -> Option<(ClientBufferId, f32, bool)> {
    if !layer.alpha.is_finite() {
        return None;
    }
    let clamped = layer.alpha.clamp(0.0, 1.0);
    if clamped <= MIN_VISIBLE_BLUR_ALPHA {
        return None;
    }
    let is_linear_bt2020 = match layer.hdr_color_desc {
        None => false,
        Some(desc) if is_hdr_target && desc.transfer == SurfaceTransferFunction::ExtLinear => true,
        Some(_) => return None,
    };
    Some((layer.buffer_id, clamped, is_linear_bt2020))
}

fn active_wallpaper_draws(
    wallpaper_draws: &[WallpaperDrawLayer],
    target_format: wgpu::TextureFormat,
) -> [Option<(ClientBufferId, f32, bool)>; MAX_BLUR_LAYERS] {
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

        assert_eq!(
            active_wallpaper_draws(&[sdr(1, 0.0005), sdr(2, 0.4), sdr(3, 1.2)], fmt),
            [Some((b, 0.4, false)), Some((c, 1.0, false))]
        );
        assert_eq!(
            active_wallpaper_draws(&[sdr(1, 0.2), sdr(2, 0.5), sdr(3, 0.9)], fmt),
            [Some((b, 0.5, false)), Some((c, 0.9, false))]
        );
        assert_eq!(
            active_wallpaper_draws(&[sdr(1, 0.2), sdr(2, 0.5), sdr(3, 0.0)], fmt),
            [Some((a, 0.2, false)), Some((b, 0.5, false))]
        );
        assert_eq!(active_wallpaper_draws(&[sdr(1, 0.0)], fmt), [None, None]);
        assert_eq!(
            active_wallpaper_draws(&[sdr(1, f32::NAN), sdr(2, 0.5), sdr(3, f32::NAN)], fmt),
            [Some((b, 0.5, false)), None]
        );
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
