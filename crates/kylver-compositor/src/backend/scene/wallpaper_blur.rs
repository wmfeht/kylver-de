// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_gpu::{
    BackdropBlurPipeline, BlurColorTarget, BlurPassStats, CachedBlurredTexture, ClientBufferId,
    ExternalTextureRef, GpuError, ShmTextureCache, VulkanHostContext,
};
use tracing::warn;

use super::window_layout::OrderedVisibleWindow;

pub(super) const WALLPAPER_BLUR_VIEW_ID_BASE: u64 = 1_u64 << 62;

#[must_use]
pub(super) const fn wallpaper_blur_view_id(output_id: OutputId) -> u64 {
    WALLPAPER_BLUR_VIEW_ID_BASE | (output_id.0 as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperBlurSignature {
    wallpaper_gens: [Option<u64>; 2],
    source_buffer_id: ClientBufferId,
    output_size: (u32, u32),
    target_format: wgpu::TextureFormat,
    blur_px: u32,
    hdr_mode_key: u32,
}

struct CachedOutputWallpaperBlur {
    texture: Option<CachedBlurredTexture>,
    signature: WallpaperBlurSignature,
}

#[derive(Default)]
pub(super) struct OutputWallpaperBlurs {
    by_output: HashMap<OutputId, CachedOutputWallpaperBlur>,
}

impl OutputWallpaperBlurs {
    pub(super) fn clear(&mut self) {
        self.by_output.clear();
    }

    pub(super) fn retain_outputs(&mut self, keep: impl Fn(OutputId) -> bool) -> Vec<OutputId> {
        let mut evicted = Vec::new();
        self.by_output.retain(|&id, _| {
            if keep(id) {
                true
            } else {
                evicted.push(id);
                false
            }
        });
        evicted
    }

    pub(super) fn external_views(&self) -> impl Iterator<Item = (u64, ExternalTextureRef<'_>)> {
        self.by_output.iter().filter_map(|(&output_id, entry)| {
            let tex = entry.texture.as_ref()?;
            Some((
                wallpaper_blur_view_id(output_id),
                ExternalTextureRef {
                    view: tex.view(),
                    generation: tex.generation(),
                },
            ))
        })
    }

    #[cfg(test)]
    pub(super) fn has_output(&self, output_id: OutputId) -> bool {
        self.by_output
            .get(&output_id)
            .is_some_and(|e| e.texture.is_some())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "coordinates cached per-output Tier-1 blurred wallpaper generation directly into Stage 2 CommandEncoder"
    )]
    pub(super) fn ensure_for_output(
        &mut self,
        output_id: OutputId,
        ordered_windows: &[OrderedVisibleWindow],
        wallpaper_draws: &[(ClientBufferId, f32)],
        wallpaper_gens: [Option<u64>; 2],
        shm_cache: &ShmTextureCache,
        backdrop_blur: &mut BackdropBlurPipeline,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        color_target: BlurColorTarget,
    ) -> Result<(Option<u64>, BlurPassStats), GpuError> {
        let Some(blur_px) = max_tiled_blur_px(ordered_windows) else {
            return Ok((None, BlurPassStats::default()));
        };
        let Some(&(source_buffer_id, _)) = wallpaper_draws.last() else {
            return Ok((None, BlurPassStats::default()));
        };
        let Some(source_tex) = shm_cache.get(source_buffer_id) else {
            return Ok((None, BlurPassStats::default()));
        };

        let hdr_mode_key = match color_target {
            BlurColorTarget::AutoFromFormat => 0,
            BlurColorTarget::HdrLinearBt2020 { white_nits, .. } => white_nits.to_bits().max(1),
        };
        let sig = WallpaperBlurSignature {
            wallpaper_gens,
            source_buffer_id,
            output_size,
            target_format,
            blur_px,
            hdr_mode_key,
        };
        let view_id = wallpaper_blur_view_id(output_id);
        if let Some(entry) = self.by_output.get(&output_id)
            && entry.signature == sig
            && entry.texture.is_some()
        {
            return Ok((Some(view_id), BlurPassStats::default()));
        }

        let entry = self
            .by_output
            .entry(output_id)
            .or_insert_with(|| CachedOutputWallpaperBlur {
                texture: None,
                signature: sig,
            });
        backdrop_blur.set_color_target(color_target);
        match backdrop_blur.encode_full_texture_blur(
            ctx,
            encoder,
            source_tex.view(),
            target_format,
            output_size,
            blur_px,
            &mut entry.texture,
        ) {
            Ok(stats) => {
                entry.signature = sig;
                Ok((entry.texture.as_ref().map(|_| view_id), stats))
            }
            Err(err) => {
                warn!(error = %err, output_id = output_id.0, "failed to blur cached wallpaper");
                Err(err)
            }
        }
    }
}

fn max_tiled_blur_px(ordered_windows: &[OrderedVisibleWindow]) -> Option<u32> {
    ordered_windows
        .iter()
        .filter(|w| !w.floating && !w.in_overview && w.transparency.blur_enabled)
        .map(|w| w.transparency.blur_px)
        .filter(|&px| px > 0)
        .max()
}
