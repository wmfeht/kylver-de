// SPDX-License-Identifier: MIT

//! One decoded wallpaper per output.
//!
//! Every independent output gets its own [`WallpaperRenderer`], decoded and fitted to that
//! output's own physical pixel size, and its own pair of crossfade texture slots. A single shared
//! wallpaper sized to the focused output used to re-decode (and visibly crossfade to a new
//! resolution and crop) on every focus change, and was stretched onto every other output.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;
use kylver_core::{OutputId, Rect, compute_span_bbox, compute_span_output_rect};
use kylver_gpu::{ClientBufferId, ShmPixelFormat, ShmTextureCache, VulkanHostContext};
use kylver_tokens::{ThemeSnapshot, WallpaperFit, WallpaperMode};
use tracing::warn;

use crate::{
    state::KylverState,
    wallpaper::{
        SharedSpanImage, WallpaperLayerDraw, WallpaperRenderer, WallpaperSpanJob, WallpaperSpanSpec,
    },
};

type OutputGeometryList = Vec<(OutputId, [i32; 4])>;

pub(super) const SPAN_DEBOUNCE_DURATION: Duration = Duration::from_millis(150);

/// Texture slots for one output: reserved buffer id plus the generation it currently holds.
pub(super) type WallpaperSlots = [(ClientBufferId, Option<u64>); 2];

/// Reserved [`ClientBufferId`]s for `output`'s two crossfade layers. They count down from just
/// below the software cursor's `u64::MAX`, far above any client-allocated buffer id.
#[must_use]
pub(super) fn wallpaper_buffer_ids(output: OutputId) -> [ClientBufferId; 2] {
    let base = u64::MAX - 1 - 2 * u64::from(output.0);
    [ClientBufferId(base), ClientBufferId(base - 1)]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutputSyncKey {
    revision: u64,
    width: u32,
    height: u32,
    path: Option<String>,
    fit: WallpaperFit,
    span_bits: Option<[u64; 6]>,
}

#[derive(Default)]
struct SpanGeometryDebounce {
    output_count: usize,
    applied_geometry: OutputGeometryList,
    pending_geometry: Option<(OutputGeometryList, Instant)>,
    span_gen: u64,
    last_path: Option<String>,
    last_fit: Option<WallpaperFit>,
}

impl SpanGeometryDebounce {
    fn resolve(
        &mut self,
        geometry: Vec<(OutputId, [i32; 4])>,
        path: Option<&str>,
        fit: WallpaperFit,
        now: Instant,
    ) -> (Vec<(OutputId, [i32; 4])>, u64, bool) {
        let count_changed = self.output_count != geometry.len();
        let source_changed = self.last_path.as_deref() != path || self.last_fit != Some(fit);
        if self.applied_geometry.is_empty() || count_changed || source_changed {
            self.output_count = geometry.len();
            self.last_path = path.map(str::to_owned);
            self.last_fit = Some(fit);
            self.applied_geometry.clone_from(&geometry);
            self.pending_geometry = None;
            self.span_gen = self.span_gen.saturating_add(1);
            return (geometry, self.span_gen, false);
        }
        if self.applied_geometry == geometry {
            self.pending_geometry = None;
            return (self.applied_geometry.clone(), self.span_gen, false);
        }
        match self.pending_geometry.as_mut() {
            Some((pending, since)) if *pending == geometry => {
                if now.duration_since(*since) >= SPAN_DEBOUNCE_DURATION {
                    self.applied_geometry.clone_from(&geometry);
                    self.pending_geometry = None;
                    self.span_gen = self.span_gen.saturating_add(1);
                    return (geometry, self.span_gen, false);
                }
            }
            _ => {
                self.pending_geometry = Some((geometry, now));
            }
        }
        (self.applied_geometry.clone(), self.span_gen, true)
    }

    fn deadline(&self) -> Option<Instant> {
        self.pending_geometry
            .as_ref()
            .map(|(_, since)| *since + SPAN_DEBOUNCE_DURATION)
    }

    fn reset(&mut self) {
        self.output_count = 0;
        self.applied_geometry.clear();
        self.pending_geometry = None;
        self.last_path = None;
        self.last_fit = None;
    }
}

struct SpanSyncContext {
    effective: OutputGeometryList,
    all_rects: Vec<Rect>,
    shared_cell: Option<Arc<OnceLock<Option<Arc<RgbaImage>>>>>,
    pending_debounce: bool,
}

impl SpanSyncContext {
    fn spec_for(&self, id: OutputId) -> Option<WallpaperSpanSpec> {
        let (_, [x, y, rw, rh]) = self.effective.iter().find(|(oid, _)| *oid == id)?;
        let bbox = compute_span_bbox(&self.all_rects)?;
        let out_rect = Rect::new(*x as f32, *y as f32, *rw as f32, *rh as f32);
        Some(WallpaperSpanSpec {
            output_crop: compute_span_output_rect(out_rect, bbox),
            bbox_size: (
                f64::from(bbox.width.max(1.0)),
                f64::from(bbox.height.max(1.0)),
            ),
        })
    }
}

struct OutputWallpaper {
    renderer: WallpaperRenderer,
    slots: WallpaperSlots,
    sync_key: Option<OutputSyncKey>,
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

#[derive(Default)]
pub(super) struct OutputWallpapers {
    by_output: HashMap<OutputId, OutputWallpaper>,
    shared_span: SharedSpanImage,
    span_debounce: SpanGeometryDebounce,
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

fn surface_base_rgba(snap: &ThemeSnapshot) -> [u8; 4] {
    let bg = snap.tokens.surface.base;
    [
        (bg.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (bg.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (bg.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        255,
    ]
}

fn collect_independent_targets(state: &KylverState) -> Vec<(OutputId, Rect, (u32, u32))> {
    let mut targets: Vec<(OutputId, Rect, (u32, u32))> = state
        .outputs
        .iter()
        .filter(|out| out.is_independent())
        .map(|out| {
            let sz = out.logical_size();
            let rect = Rect::new(
                out.info.x as f32,
                out.info.y as f32,
                sz.width.max(1) as f32,
                sz.height.max(1) as f32,
            );
            (out.id, rect, physical_size(sz, out.info.scale_120))
        })
        .collect();
    targets.sort_by_key(|(id, _, _)| id.0);
    targets
}

fn span_spec_bits(spec: WallpaperSpanSpec) -> [u64; 6] {
    [
        u64::from(spec.output_crop.x.to_bits()),
        u64::from(spec.output_crop.y.to_bits()),
        u64::from(spec.output_crop.width.to_bits()),
        u64::from(spec.output_crop.height.to_bits()),
        spec.bbox_size.0.to_bits(),
        spec.bbox_size.1.to_bits(),
    ]
}

impl OutputWallpapers {
    fn retire_removed_outputs(
        &mut self,
        targets: &[(OutputId, Rect, (u32, u32))],
    ) -> Vec<ClientBufferId> {
        let mut retired_buffers = Vec::new();
        self.by_output.retain(|id, wp| {
            let keep = targets.iter().any(|(t, _, _)| t == id);
            if !keep {
                retired_buffers.extend(wp.slots.iter().map(|(buf, _)| *buf));
            }
            keep
        });
        retired_buffers
    }

    fn prepare_span_context(
        &mut self,
        snap: &ThemeSnapshot,
        targets: &[(OutputId, Rect, (u32, u32))],
    ) -> Option<SpanSyncContext> {
        let is_active_span =
            snap.wallpaper_config.mode == WallpaperMode::Span && targets.len() >= 2;
        if !is_active_span {
            self.span_debounce.reset();
            self.shared_span.release();
            return None;
        }
        let geometry: OutputGeometryList = targets
            .iter()
            .map(|(id, r, _)| {
                (
                    *id,
                    [
                        r.x.round() as i32,
                        r.y.round() as i32,
                        r.width.round() as i32,
                        r.height.round() as i32,
                    ],
                )
            })
            .collect();
        let (span_path, span_fit) = kylver_core::resolve_span_source(
            &snap.wallpaper_config,
            snap.tokens.wallpaper.as_deref(),
            snap.tokens.wallpaper_fit,
        );
        let (effective, span_gen_id, pending_debounce) =
            self.span_debounce
                .resolve(geometry, span_path, span_fit, Instant::now());
        let all_rects = effective
            .iter()
            .map(|(_, [x, y, w, h])| Rect::new(*x as f32, *y as f32, *w as f32, *h as f32))
            .collect();
        let shared_cell = span_path.map(|p| self.shared_span.prepare(Path::new(p), span_gen_id));
        Some(SpanSyncContext {
            effective,
            all_rects,
            shared_cell,
            pending_debounce,
        })
    }

    fn sync_single_output(
        &mut self,
        state: &KylverState,
        snap: &ThemeSnapshot,
        (id, (w, h)): (OutputId, (u32, u32)),
        span_ctx: Option<&SpanSyncContext>,
        bg_rgba: [u8; 4],
    ) -> (bool, bool) {
        let resolved = state.resolved_output_wallpaper(id);
        let span_spec = span_ctx.and_then(|ctx| ctx.spec_for(id));
        let wp = self
            .by_output
            .entry(id)
            .or_insert_with(|| OutputWallpaper::new(id));
        let key = OutputSyncKey {
            revision: snap.revision,
            width: w,
            height: h,
            path: resolved.path.clone(),
            fit: resolved.fit,
            span_bits: span_spec.map(span_spec_bits),
        };
        if !wp.renderer.has_pending_work() && wp.sync_key.as_ref() == Some(&key) {
            return (false, false);
        }
        wp.sync_key = Some(key);
        #[cfg(test)]
        {
            self.sync_runs = self.sync_runs.saturating_add(1);
        }
        let span_job = span_spec.map(|spec| WallpaperSpanJob {
            spec,
            shared_cell: span_ctx.and_then(|ctx| ctx.shared_cell.clone()),
        });
        let changed = wp.renderer.sync_with_span(
            resolved.path.as_deref(),
            resolved.fit,
            w,
            h,
            bg_rgba,
            span_job,
        );
        let redraw = changed || wp.renderer.is_animating();
        let span_busy = span_spec.is_some() && wp.renderer.has_pending_work();
        (redraw, span_busy)
    }

    pub(super) fn sync(&mut self, state: &KylverState) -> WallpaperSyncResult {
        let snap = state.theme_store.snapshot();
        let bg_rgba = surface_base_rgba(&snap);
        let targets = collect_independent_targets(state);
        let retired_buffers = self.retire_removed_outputs(&targets);
        let span_ctx = self.prepare_span_context(&snap, &targets);

        let mut needs_redraw = false;
        let mut any_span_worker_busy = false;
        for (id, _, size) in targets {
            let (redraw, span_busy) =
                self.sync_single_output(state, &snap, (id, size), span_ctx.as_ref(), bg_rgba);
            needs_redraw |= redraw;
            any_span_worker_busy |= span_busy;
        }
        if let Some(ctx) = span_ctx.as_ref()
            && !any_span_worker_busy
            && !ctx.pending_debounce
        {
            self.shared_span.release();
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

    pub(super) fn span_debounce_deadline(&self) -> Option<Instant> {
        self.span_debounce.deadline()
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
        let result = resolve_layer_draws(wp, shm_cache, ctx);
        if let Some(settled_gen) = wp.renderer.settled_generation()
            && find_slot(&wp.slots, settled_gen).is_some()
            && wp.renderer.release_cpu_buffers() > 0
        {
            if !self
                .by_output
                .values()
                .any(|o| o.renderer.has_pending_work())
            {
                self.shared_span.release();
            }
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

fn find_slot(slots: &WallpaperSlots, target_gen: u64) -> Option<ClientBufferId> {
    slots
        .iter()
        .find(|&&(_, cached)| cached == Some(target_gen))
        .map(|&(buf, _)| buf)
}

fn resident_fallback_draws(
    renderer: &WallpaperRenderer,
    slots: &WallpaperSlots,
) -> Vec<(ClientBufferId, f32)> {
    if let Some(prev_gen) = renderer.previous_generation() {
        let alpha = renderer.previous_alpha();
        if alpha > 0.005
            && let Some(buf) = find_slot(slots, prev_gen)
        {
            return vec![(buf, alpha)];
        }
        return Vec::new();
    }
    renderer
        .current_generation()
        .and_then(|cur_gen| find_slot(slots, cur_gen))
        .map(|buf| vec![(buf, 1.0)])
        .unwrap_or_default()
}

fn resolve_layer_draws(
    wp: &mut OutputWallpaper,
    shm_cache: &mut ShmTextureCache,
    ctx: &VulkanHostContext,
) -> Vec<(ClientBufferId, f32)> {
    let layers = wp.renderer.active_layers();
    if layers.is_empty() {
        return resident_fallback_draws(&wp.renderer, &wp.slots);
    }

    let prev_gen = wp.renderer.previous_generation();
    let cur_gen = wp.renderer.current_generation();
    let active_gens = [
        layers.first().map(|l| l.generation).or(cur_gen),
        layers.get(1).map(|l| l.generation).or(prev_gen),
    ];

    let mut draws = Vec::with_capacity(2);
    if let Some(prev_gen) = prev_gen
        && layers.iter().all(|l| l.generation != prev_gen)
        && let Some(prev_buf) = find_slot(&wp.slots, prev_gen)
    {
        draws.push((prev_buf, wp.renderer.previous_alpha()));
    }
    for layer in &layers {
        if let Some(buf) = ensure_layer_slot(&mut wp.slots, shm_cache, ctx, (layer, active_gens)) {
            draws.push((buf, layer.alpha));
        }
    }
    draws
}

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

    fn write_solid_png(path: &std::path::Path, rgba: [u8; 4]) {
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba(rgba));
        img.save(path).expect("save png");
    }

    fn wait_for_decode(
        wp: &mut OutputWallpaper,
        path: &str,
        fit: kylver_tokens::WallpaperFit,
        size: u32,
    ) {
        let bg = [0, 0, 0, 255];
        let _ = wp.renderer.sync(Some(path), fit, size, size, bg);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while wp.renderer.has_in_flight_decode_for_test() && std::time::Instant::now() < deadline {
            let _ = wp.renderer.sync(Some(path), fit, size, size, bg);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!wp.renderer.has_in_flight_decode_for_test());
    }

    #[test]
    fn cpu_released_wallpaper_stays_drawn_while_decoding_and_fades_out_on_clear() {
        let _gpu = crate::backend::scene::tests::scene_gpu_guard();
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless ctx");
        let mut shm_cache = ShmTextureCache::default();
        let mut wps = OutputWallpapers::default();
        let out = OutputId(1);
        let bg = [0, 0, 0, 255];

        let dir = tempfile::tempdir().expect("tempdir");
        let img_a = dir.path().join("a.png");
        let img_b = dir.path().join("b.png");
        write_solid_png(&img_a, [0x22, 0x44, 0x66, 0xff]);
        write_solid_png(&img_b, [0xaa, 0xbb, 0xcc, 0xff]);
        let path_a = img_a.to_string_lossy().into_owned();
        let path_b = img_b.to_string_lossy().into_owned();

        let wp = wps
            .by_output
            .entry(out)
            .or_insert_with(|| OutputWallpaper::new(out));
        wait_for_decode(wp, &path_a, kylver_tokens::WallpaperFit::Cover, 32);
        let first_draws = wps.upload_layers(out, &mut shm_cache, &ctx);
        assert_eq!(first_draws.len(), 1);
        let resident_buf = first_draws[0].0;

        let wp = wps.by_output.get_mut(&out).expect("wp");
        wp.renderer
            .set_crossfade_elapsed_for_test(crate::wallpaper::WALLPAPER_CROSSFADE_DURATION);
        assert!(wp.renderer.sync(
            Some(&path_a),
            kylver_tokens::WallpaperFit::Cover,
            32,
            32,
            bg
        ));
        let settled_draws = wps.upload_layers(out, &mut shm_cache, &ctx);
        assert_eq!(settled_draws, vec![(resident_buf, 1.0)]);
        assert_eq!(
            wps.by_output
                .get(&out)
                .expect("wp")
                .renderer
                .cpu_buffer_bytes(),
            0
        );

        let wp = wps.by_output.get_mut(&out).expect("wp");
        let _ = wp.renderer.sync(
            Some(&path_b),
            kylver_tokens::WallpaperFit::Contain,
            64,
            64,
            bg,
        );
        assert_eq!(
            wps.upload_layers(out, &mut shm_cache, &ctx),
            vec![(resident_buf, 1.0)]
        );

        let wp = wps.by_output.get_mut(&out).expect("wp");
        wait_for_decode(wp, &path_b, kylver_tokens::WallpaperFit::Contain, 64);
        wp.renderer
            .set_crossfade_elapsed_for_test(std::time::Duration::ZERO);
        let frame0_draws = wps.upload_layers(out, &mut shm_cache, &ctx);
        assert!(!frame0_draws.is_empty());
        assert_eq!(frame0_draws[0], (resident_buf, 1.0));

        let wp = wps.by_output.get_mut(&out).expect("wp");
        wp.renderer
            .set_crossfade_elapsed_for_test(crate::wallpaper::WALLPAPER_CROSSFADE_DURATION);
        let _ = wp.renderer.sync(
            Some(&path_b),
            kylver_tokens::WallpaperFit::Contain,
            64,
            64,
            bg,
        );
        let settled_b = wps.upload_layers(out, &mut shm_cache, &ctx);
        assert_eq!(settled_b.len(), 1);
        let buf_b = settled_b[0].0;
        assert_eq!(
            wps.by_output
                .get(&out)
                .expect("wp")
                .renderer
                .cpu_buffer_bytes(),
            0
        );

        let wp = wps.by_output.get_mut(&out).expect("wp");
        assert!(
            wp.renderer
                .sync(None, kylver_tokens::WallpaperFit::Contain, 64, 64, bg)
        );
        assert!(wp.renderer.is_animating());
        wp.renderer
            .set_crossfade_elapsed_for_test(crate::wallpaper::WALLPAPER_CROSSFADE_DURATION / 2);
        let fade_mid = wps.upload_layers(out, &mut shm_cache, &ctx);
        assert_eq!(fade_mid.len(), 1);
        assert_eq!(fade_mid[0].0, buf_b);
        assert!(
            fade_mid[0].1 > 0.05 && fade_mid[0].1 < 0.95,
            "expected mid-fade alpha in (0.05, 0.95), got {}",
            fade_mid[0].1
        );

        let wp = wps.by_output.get_mut(&out).expect("wp");
        wp.renderer
            .set_crossfade_elapsed_for_test(crate::wallpaper::WALLPAPER_CROSSFADE_DURATION);
        assert!(
            wp.renderer
                .sync(None, kylver_tokens::WallpaperFit::Contain, 64, 64, bg)
        );
        assert!(!wp.renderer.is_animating());
        assert!(wps.upload_layers(out, &mut shm_cache, &ctx).is_empty());
    }

    #[test]
    fn span_geometry_debounce_delays_drag_updates_but_applies_output_count_immediately() {
        let mut debounce = SpanGeometryDebounce::default();
        let a = OutputId(1);
        let b = OutputId(2);
        let t0 = Instant::now();
        let initial = vec![(a, [0, 0, 1920, 1080]), (b, [1920, 0, 1920, 1080])];
        let (eff, g1, pending) = debounce.resolve(
            initial.clone(),
            Some("/wp/span.png"),
            WallpaperFit::Cover,
            t0,
        );
        assert_eq!(eff, initial);
        assert!(!pending);

        let dragged = vec![(a, [0, 0, 1920, 1080]), (b, [1920, 120, 1920, 1080])];
        let (eff_mid, g2, pending_mid) = debounce.resolve(
            dragged.clone(),
            Some("/wp/span.png"),
            WallpaperFit::Cover,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(eff_mid, initial);
        assert_eq!(g2, g1);
        assert!(pending_mid);

        let (eff_after, g3, pending_after) = debounce.resolve(
            dragged.clone(),
            Some("/wp/span.png"),
            WallpaperFit::Cover,
            t0 + SPAN_DEBOUNCE_DURATION + Duration::from_millis(60),
        );
        assert_eq!(eff_after, dragged);
        assert!(g3 > g1);
        assert!(!pending_after);

        let unplugged = vec![(a, [0, 0, 1920, 1080])];
        let (eff_unplug, g4, pending_unplug) = debounce.resolve(
            unplugged.clone(),
            Some("/wp/span.png"),
            WallpaperFit::Cover,
            t0 + Duration::from_secs(1),
        );
        assert_eq!(eff_unplug, unplugged);
        assert!(g4 > g3);
        assert!(!pending_unplug);
        assert_eq!(debounce.deadline(), None);
    }

    #[test]
    fn output_wallpapers_pending_debounce_does_not_animate_and_exposes_deadline() {
        let mut wps = OutputWallpapers::default();
        let a = OutputId(1);
        let b = OutputId(2);
        let t0 = Instant::now();
        let initial = vec![(a, [0, 0, 1920, 1080]), (b, [1920, 0, 1920, 1080])];
        let _ = wps
            .span_debounce
            .resolve(initial, Some("/wp/span.png"), WallpaperFit::Cover, t0);
        assert!(!wps.is_animating());
        assert_eq!(wps.span_debounce_deadline(), None);

        let dragged = vec![(a, [0, 0, 1920, 1080]), (b, [1920, 120, 1920, 1080])];
        let _ = wps.span_debounce.resolve(
            dragged,
            Some("/wp/span.png"),
            WallpaperFit::Cover,
            t0 + Duration::from_millis(20),
        );
        assert!(!wps.is_animating());
        assert_eq!(
            wps.span_debounce_deadline(),
            Some(t0 + Duration::from_millis(20) + SPAN_DEBOUNCE_DURATION)
        );
    }
}
