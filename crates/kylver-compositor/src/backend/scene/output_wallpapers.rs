// SPDX-License-Identifier: MIT

//! One decoded wallpaper per output.
//!
//! Every independent output gets its own [`WallpaperRenderer`], decoded and fitted to that
//! output's own physical pixel size, and its own pair of crossfade texture slots. A single shared
//! wallpaper sized to the focused output used to re-decode (and visibly crossfade to a new
//! resolution and crop) on every focus change, and was stretched onto every other output.

use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_gpu::{ClientBufferId, ShmPixelFormat, ShmTextureCache, VulkanHostContext};
use tracing::warn;

use crate::{
    state::KylverState,
    wallpaper::{WallpaperLayerDraw, WallpaperRenderer},
};

/// Texture slots for one output: reserved buffer id plus the generation it currently holds.
pub(super) type WallpaperSlots = [(ClientBufferId, Option<u64>); 2];

/// Reserved [`ClientBufferId`]s for `output`'s two crossfade layers. They count down from just
/// below the software cursor's `u64::MAX`, far above any client-allocated buffer id.
#[must_use]
pub(super) fn wallpaper_buffer_ids(output: OutputId) -> [ClientBufferId; 2] {
    let base = u64::MAX - 1 - 2 * u64::from(output.0);
    [ClientBufferId(base), ClientBufferId(base - 1)]
}

struct OutputWallpaper {
    renderer: WallpaperRenderer,
    slots: WallpaperSlots,
    /// `(theme revision, width, height)` of the last request, to skip steady-state syncs.
    sync_key: Option<(u64, u32, u32)>,
}

impl OutputWallpaper {
    fn new(output: OutputId) -> Self {
        let [a, b] = wallpaper_buffer_ids(output);
        Self {
            renderer: WallpaperRenderer::new(),
            slots: [(a, None), (b, None)],
            sync_key: None,
        }
    }
}

/// Per-output wallpaper renderers and their GPU texture slots.
#[derive(Default)]
pub(super) struct OutputWallpapers {
    by_output: HashMap<OutputId, OutputWallpaper>,
    #[cfg(test)]
    pub(super) sync_runs: u64,
}

/// What [`OutputWallpapers::sync`] changed.
pub(super) struct WallpaperSyncResult {
    /// A new frame was decoded or a crossfade is in progress: redraw.
    pub(super) needs_redraw: bool,
    /// Texture slots of outputs that went away, to evict from the texture cache.
    pub(super) retired_buffers: Vec<ClientBufferId>,
}

impl OutputWallpapers {
    /// Brings every independent output's wallpaper up to date with the active theme and the
    /// output's current physical size, creating renderers for new outputs and retiring those of
    /// outputs that were removed, disabled or now mirror another output (mirrors draw their
    /// source's scene).
    pub(super) fn sync(&mut self, state: &KylverState) -> WallpaperSyncResult {
        let snap = state.theme_store.snapshot();
        let bg = snap.tokens.surface.base;
        let bg_rgba = [
            (bg.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (bg.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (bg.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            255,
        ];
        let targets: Vec<(OutputId, (u32, u32))> = state
            .outputs
            .iter()
            .filter(|out| out.is_independent())
            .map(|out| {
                (
                    out.id,
                    physical_size(out.logical_size(), out.info.scale_120),
                )
            })
            .collect();

        let mut retired_buffers = Vec::new();
        self.by_output.retain(|id, wp| {
            let keep = targets.iter().any(|(t, _)| t == id);
            if !keep {
                retired_buffers.extend(wp.slots.iter().map(|(buf, _)| *buf));
            }
            keep
        });

        let mut needs_redraw = false;
        for (id, (w, h)) in targets {
            let wp = self
                .by_output
                .entry(id)
                .or_insert_with(|| OutputWallpaper::new(id));
            let key = (snap.revision, w, h);
            if !wp.renderer.has_pending_work() && wp.sync_key == Some(key) {
                continue;
            }
            wp.sync_key = Some(key);
            #[cfg(test)]
            {
                self.sync_runs = self.sync_runs.saturating_add(1);
            }
            let changed = wp.renderer.sync(
                snap.tokens.wallpaper.as_deref(),
                snap.tokens.wallpaper_fit,
                w,
                h,
                bg_rgba,
            );
            needs_redraw |= changed || wp.renderer.is_animating();
        }
        WallpaperSyncResult {
            needs_redraw,
            retired_buffers,
        }
    }

    /// Returns `true` while any output's wallpaper is decoding or crossfading.
    pub(super) fn is_animating(&self) -> bool {
        self.by_output.values().any(|wp| wp.renderer.is_animating())
    }

    /// `output`'s texture slots (empty when it has no wallpaper yet).
    pub(super) fn slots(&self, output: OutputId) -> &[(ClientBufferId, Option<u64>)] {
        self.by_output
            .get(&output)
            .map_or(&[][..], |wp| &wp.slots[..])
    }

    /// The generations held by `output`'s two slots, for frame damage tracking.
    pub(super) fn generations(&self, output: OutputId) -> [Option<u64>; 2] {
        self.by_output
            .get(&output)
            .map_or([None, None], |wp| [wp.slots[0].1, wp.slots[1].1])
    }

    /// Uploads `output`'s active layers (current and any crossfade predecessor) into its texture
    /// slots and returns the `(buffer, alpha)` draws, bottom first.
    pub(super) fn upload_layers(
        &mut self,
        output: OutputId,
        shm_cache: &mut ShmTextureCache,
        ctx: &VulkanHostContext,
    ) -> Vec<(ClientBufferId, f32)> {
        let Some(wp) = self.by_output.get_mut(&output) else {
            return Vec::new();
        };
        let layers = wp.renderer.active_layers();
        let prev_gen = wp.renderer.previous_generation();
        let active_gens = [
            layers.first().map(|l| l.generation),
            layers.get(1).map(|l| l.generation).or(prev_gen),
        ];
        let result: Vec<(ClientBufferId, f32)> = if layers.is_empty() {
            wp.renderer
                .settled_generation()
                .and_then(|settled_gen| {
                    wp.slots
                        .iter()
                        .find(|&&(_, cached)| cached == Some(settled_gen))
                        .map(|&(buf, _)| vec![(buf, 1.0)])
                })
                .unwrap_or_default()
        } else {
            let mut draws = Vec::with_capacity(2);
            if let Some(prev_gen) = prev_gen
                && layers.iter().all(|l| l.generation != prev_gen)
                && let Some(&(prev_buf, _)) = wp
                    .slots
                    .iter()
                    .find(|&&(_, cached)| cached == Some(prev_gen))
            {
                draws.push((prev_buf, 1.0));
            }
            for layer in &layers {
                if let Some(buf) =
                    ensure_layer_slot(&mut wp.slots, shm_cache, ctx, (layer, active_gens))
                {
                    draws.push((buf, layer.alpha));
                }
            }
            draws
        };
        if let Some(settled_gen) = wp.renderer.settled_generation()
            && wp
                .slots
                .iter()
                .any(|&(_, cached)| cached == Some(settled_gen))
            && wp.renderer.release_cpu_buffers() > 0
        {
            trim_process_heap();
        }
        result
    }

    /// Forgets which generations the GPU slots hold (their textures are gone after `GPU_LOST`).
    pub(super) fn invalidate_gpu_slots(&mut self) {
        for wp in self.by_output.values_mut() {
            for slot in &mut wp.slots {
                slot.1 = None;
            }
            wp.sync_key = None;
            wp.renderer.invalidate_for_gpu_reset();
        }
    }
}

/// `logical` at fractional `scale_120`, rounded to whole physical pixels.
fn physical_size(logical: kylver_core::Size, scale_120: u32) -> (u32, u32) {
    let scale = f64::from(scale_120.max(30)) / 120.0;
    let px = |len: i32| {
        (f64::from(len.max(1)) * scale)
            .round()
            .clamp(1.0, f64::from(u32::MAX)) as u32
    };
    (px(logical.width), px(logical.height))
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "glibc malloc_trim(0) has no safe std wrapper and returns freed heap pages after releasing large wallpaper buffers"
)]
fn trim_process_heap() {
    // SAFETY: `malloc_trim(0)` is thread-safe in glibc and takes no pointers.
    unsafe {
        let _ = libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_process_heap() {}

fn ensure_layer_slot(
    slots: &mut WallpaperSlots,
    shm_cache: &mut ShmTextureCache,
    ctx: &VulkanHostContext,
    (layer, active_gens): (&WallpaperLayerDraw<'_>, [Option<u64>; 2]),
) -> Option<ClientBufferId> {
    if let Some(idx) = slots
        .iter()
        .position(|&(_, cached)| cached == Some(layer.generation))
    {
        return Some(slots[idx].0);
    }
    let idx = slots
        .iter()
        .position(|&(_, cached)| cached.is_none_or(|g| !active_gens.contains(&Some(g))))
        .unwrap_or(0);
    let buf_id = slots[idx].0;
    if let Err(err) = shm_cache.upload_full(
        ctx,
        buf_id,
        layer.width,
        layer.height,
        layer.width.saturating_mul(4),
        ShmPixelFormat::Abgr8888,
        layer.rgba,
    ) {
        warn!(error = %err, "failed to upload decoded wallpaper RGBA8 texture");
        return None;
    }
    slots[idx].1 = Some(layer.generation);
    Some(buf_id)
}

#[cfg(test)]
mod tests {
    use kylver_core::Size;

    use super::*;

    #[test]
    fn each_output_gets_distinct_buffer_ids_clear_of_the_cursor() {
        let a = wallpaper_buffer_ids(OutputId(1));
        let b = wallpaper_buffer_ids(OutputId(2));
        let all = [a[0], a[1], b[0], b[1]];
        for (i, x) in all.iter().enumerate() {
            assert_ne!(x.0, u64::MAX, "collides with the software cursor buffer");
            assert!(all[i + 1..].iter().all(|y| y != x), "duplicate id {x:?}");
        }
    }

    #[test]
    fn physical_size_matches_each_outputs_own_mode() {
        // 4K at 1.5x is 2560x1440 logical; the wallpaper must decode at the full 3840x2160.
        assert_eq!(physical_size(Size::new(2560, 1440), 180), (3840, 2160));
        // 2560x1600 at 1.25x is 2048x1280 logical.
        assert_eq!(physical_size(Size::new(2048, 1280), 150), (2560, 1600));
        assert_eq!(physical_size(Size::new(1920, 1080), 120), (1920, 1080));
    }
}
