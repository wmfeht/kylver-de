//! In-compositor GPU host for Rune window decorations (`DecorationRenderHost`), sharing the
//! single [`VulkanHostContext`] owned by [`crate::MemfdPanelHost`].
//!
//! Supports two allocation tiers on top of [`PanelRenderTarget`] (zero-copy Vulkan DMA-BUF export
//! with transparent `Offscreen` RGBA8 fallback):
//! 1. **LRU 9-Slice Patch Cache**: renders tiny canonical patches once per content hash and shares
//!    them across all windows with identical visual state (0 GPU work during 120 Hz spring
//!    resizes/drags).
//! 2. **Bucketed Per-Window Targets**: renders aspect-dependent angled/conic/dashed borders,
//!    overview window label pills (with an incrementally synchronized CPU [`rune::text::Atlas`]),
//!    and Niri-style tab strip indicators into quantized targets so live resizes and overview
//!    panning/zooming reuse `VkImage` / DMA-BUF allocations with zero GPU redraws on cache hit.

use std::collections::{HashMap, HashSet};

use kylver_core::WindowId;
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use rune::text::{ATLAS_SIZE, Atlas};
use tracing::{debug, info};

use crate::atlas_mirror::ATLAS_START_ROWS;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{PanelRenderOutput, PanelRenderTarget};
use crate::error::GpuError;
use crate::gradient_ring::{GradientRingDraw, GradientRingPipeline};

/// Maximum number of cached 9-slice canonical decoration patches retained in VRAM.
const MAX_PATCH_CACHE_ENTRIES: usize = 64;
/// Quantization bucket size (in pixels) for full-frame per-window decoration targets.
const BUCKET_STEP_PX: u32 = 128;
/// Quantization bucket size (in pixels) for compact label pill and tab strip surfaces.
const COMPACT_BUCKET_STEP_PX: u32 = 64;
/// Minimum CPU row allocation step matching Rune's `ATLAS_CPU_START_ROWS`.
const ATLAS_CPU_START_ROWS: u32 = 128;

/// Unique key identifying a GPU backing surface managed by [`DecorationRenderHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationSurfaceId {
    /// Shared canonical 9-slice patch identified by its 64-bit content hash.
    NineSlicePatch(u64),
    /// Per-window full-frame surface (`pass_tag`: `0` = underlay, `1` = overlay).
    WindowFullFrame {
        /// Owning compositor window ID.
        window_id: WindowId,
        /// Pass discriminator (`0` = underlay, `1` = overlay).
        pass_tag: u8,
    },
    /// Per-window overview label pill surface rendered with text and vector icon glyphs.
    WindowLabel {
        /// Owning compositor window ID.
        window_id: WindowId,
    },
    /// Per-window Niri-style tabbed-column indicator strip surface.
    TabIndicator {
        /// Owning compositor window ID.
        window_id: WindowId,
    },
}

/// Internal lookup key for per-window bucketed GPU surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum WindowSurfaceKey {
    FullFrame { window_id: WindowId, pass_tag: u8 },
    Label { window_id: WindowId },
    TabIndicator { window_id: WindowId },
}

impl WindowSurfaceKey {
    const fn window_id(self) -> WindowId {
        match self {
            Self::FullFrame { window_id, .. }
            | Self::Label { window_id }
            | Self::TabIndicator { window_id } => window_id,
        }
    }

    const fn to_surface_id(self) -> DecorationSurfaceId {
        match self {
            Self::FullFrame {
                window_id,
                pass_tag,
            } => DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            },
            Self::Label { window_id } => DecorationSurfaceId::WindowLabel { window_id },
            Self::TabIndicator { window_id } => DecorationSurfaceId::TabIndicator { window_id },
        }
    }

    const fn bucket_step(self) -> u32 {
        match self {
            Self::FullFrame { .. } => BUCKET_STEP_PX,
            Self::Label { .. } | Self::TabIndicator { .. } => COMPACT_BUCKET_STEP_PX,
        }
    }
}

/// Metadata returned after syncing a single decoration pass onto the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecorationDrawOutput {
    /// Surface key to look up the [`PanelRenderOutput`] via [`DecorationRenderHost::output`].
    pub surface_id: DecorationSurfaceId,
    /// Monotonic generation counter advancing only when the underlying GPU allocation changes
    /// (enabling cached `EGLImage` / `GlesTexture` reuse in `GlesRenderer`).
    pub target_generation: u64,
    /// `true` if GPU rendering actually executed on this call; `false` on a cache hit.
    pub rendered: bool,
    /// Valid painted content width in pixels (`<= target_width`).
    pub content_width: u32,
    /// Valid painted content height in pixels (`<= target_height`).
    pub content_height: u32,
    /// Underlying allocated target width in pixels.
    pub target_width: u32,
    /// Underlying allocated target height in pixels.
    pub target_height: u32,
}

struct CachedPatch {
    _target: PanelRenderTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    width: u32,
    height: u32,
    last_used_tick: u64,
}

struct BucketedSurface {
    target: PanelRenderTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    last_cache_key: Option<u64>,
    content_width: u32,
    content_height: u32,
    target_width: u32,
    target_height: u32,
}

/// Host-side incremental mirror of an immutable [`rune::text::Atlas`] owned by `kylver-ssd`.
///
/// Tracks `rasterized()` and `resets()` counters plus GPU page-0 texture height so steady-state
/// draws perform zero byte copies and zero GPU uploads while surviving `256 -> 512 -> 1024 -> 2048`
/// texture growth and `GPU_LOST` resets cleanly.
struct LocalAtlasSync {
    atlas: Atlas,
    gpu_atlas_height: u32,
    max_seen_row: u32,
    last_rasterized: u64,
    last_resets: u64,
    last_src_ptr: usize,
    force_full_upload: bool,
}

impl LocalAtlasSync {
    fn new() -> Self {
        Self {
            atlas: Atlas::new(),
            gpu_atlas_height: ATLAS_START_ROWS,
            max_seen_row: 0,
            last_rasterized: 0,
            last_resets: 0,
            last_src_ptr: 0,
            force_full_upload: false,
        }
    }

    const fn atlas_mut(&mut self) -> &mut Atlas {
        &mut self.atlas
    }

    fn invalidate(&mut self) {
        self.atlas.invalidate();
        self.gpu_atlas_height = ATLAS_START_ROWS;
        self.force_full_upload = true;
        self.atlas.dirty = (self.max_seen_row > 0).then_some((0, self.max_seen_row));
    }

    fn sync_from(&mut self, src: &Atlas) {
        let src_ptr = std::ptr::from_ref(src) as usize;
        let rasterized = src.rasterized();
        let resets = src.resets();

        if !self.force_full_upload
            && self.last_src_ptr == src_ptr
            && self.last_rasterized == rasterized
            && self.last_resets == resets
        {
            return;
        }

        let available_rows = u32::try_from(src.data.len() / ATLAS_SIZE as usize).unwrap_or(0);
        let used_rows = src.page_rows(0).min(available_rows).min(ATLAS_SIZE);

        self.last_src_ptr = src_ptr;
        self.last_rasterized = rasterized;

        let reset_changed = self.last_resets != resets;
        self.last_resets = resets;

        if used_rows == 0 {
            if reset_changed {
                self.max_seen_row = 0;
                self.atlas.dirty = None;
            }
            self.force_full_upload = false;
            return;
        }

        let needed_rows = if reset_changed {
            used_rows
        } else {
            used_rows.max(self.max_seen_row)
        };
        self.ensure_backing_rows(needed_rows);

        let copy_bytes = (used_rows as usize) * (ATLAS_SIZE as usize);
        self.atlas.data[..copy_bytes].copy_from_slice(&src.data[..copy_bytes]);

        if reset_changed && used_rows < self.max_seen_row {
            let old_end = (self.max_seen_row as usize) * (ATLAS_SIZE as usize);
            let clear_end = old_end.min(self.atlas.data.len());
            self.atlas.data[copy_bytes..clear_end].fill(0);
            self.max_seen_row = used_rows;
        } else {
            self.max_seen_row = self.max_seen_row.max(used_rows);
        }

        let upload_end = self.max_seen_row.max(used_rows);
        if upload_end > self.gpu_atlas_height {
            self.gpu_atlas_height = upload_end
                .next_power_of_two()
                .clamp(ATLAS_START_ROWS, ATLAS_SIZE);
        }
        self.atlas.dirty = Some((0, upload_end));
        self.force_full_upload = false;
    }

    fn ensure_backing_rows(&mut self, needed_rows: u32) {
        if needed_rows == 0 {
            return;
        }
        let rows = needed_rows
            .clamp(ATLAS_CPU_START_ROWS, ATLAS_SIZE)
            .next_power_of_two()
            .min(ATLAS_SIZE);
        let bytes = (rows as usize) * (ATLAS_SIZE as usize);
        if self.atlas.data.len() < bytes {
            self.atlas.data.resize(bytes, 0);
        }
    }
}

/// Shared Rune GPU renderer and surface cache for in-compositor window decorations, overview label
/// pills, and Niri-style tab strip indicators.
pub struct DecorationRenderHost {
    renderer: Renderer,
    glyph_sync: LocalAtlasSync,
    gradient_pipeline: GradientRingPipeline,
    prefer_dmabuf: bool,
    patches: HashMap<u64, CachedPatch>,
    window_surfaces: HashMap<WindowSurfaceKey, BucketedSurface>,
    next_generation: u64,
    tick: u64,
    render_count: u64,
}

impl std::fmt::Debug for DecorationRenderHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecorationRenderHost")
            .field("prefer_dmabuf", &self.prefer_dmabuf)
            .field("patch_count", &self.patches.len())
            .field("window_surface_count", &self.window_surfaces.len())
            .field("render_count", &self.render_count)
            .finish_non_exhaustive()
    }
}

impl DecorationRenderHost {
    /// Creates a decoration host bound to the shared [`VulkanHostContext`], preferring zero-copy
    /// Vulkan DMA-BUF export when supported.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if initializing Rune's renderer or the gradient-ring
    /// pipeline fails.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_dmabuf_preference(ctx, true)
    }

    /// Creates a decoration host that always uses `Offscreen` RGBA8 pixel readback targets
    /// (useful for headless tests and software renderers).
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn new_offscreen(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_dmabuf_preference(ctx, false)
    }

    /// Creates a decoration host with explicit DMA-BUF vs. `Offscreen` target preference.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn with_dmabuf_preference(
        ctx: &VulkanHostContext,
        prefer_dmabuf: bool,
    ) -> Result<Self, GpuError> {
        let renderer =
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        let gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        Ok(Self {
            renderer,
            glyph_sync: LocalAtlasSync::new(),
            gradient_pipeline,
            prefer_dmabuf,
            patches: HashMap::new(),
            window_surfaces: HashMap::new(),
            next_generation: 1,
            tick: 0,
            render_count: 0,
        })
    }

    /// Returns whether newly allocated decoration targets prefer zero-copy DMA-BUF export.
    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        self.prefer_dmabuf
    }

    /// Returns the total number of GPU decoration draws executed so far (for diagnostics/tests).
    #[must_use]
    pub const fn render_count(&self) -> u64 {
        self.render_count
    }

    /// Returns the number of currently cached 9-slice patches.
    #[must_use]
    pub fn patch_cache_len(&self) -> usize {
        self.patches.len()
    }

    /// Returns the number of currently cached per-window GPU surfaces (full-frame, label pills,
    /// and tab strip indicators).
    #[must_use]
    pub fn window_surface_count(&self) -> usize {
        self.window_surfaces.len()
    }

    /// Advances the internal LRU clock once per compositor frame.
    pub fn begin_frame(&mut self) {
        self.tick = self.tick.saturating_add(1);
    }

    /// Drops all cached GPU surfaces (9-slice patches, full-frame passes, overview label pills,
    /// and tab strip indicators).
    pub fn clear(&mut self) {
        self.patches.clear();
        self.window_surfaces.clear();
    }

    /// Drops per-window targets (`WindowFullFrame`, `WindowLabel`, and `TabIndicator`) belonging
    /// to closed windows and returns their removed keys.
    pub fn prune_windows(&mut self, live: &HashSet<WindowId>) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        self.window_surfaces.retain(|&key, _| {
            if live.contains(&key.window_id()) {
                true
            } else {
                removed.push(key.to_surface_id());
                false
            }
        });
        removed
    }

    /// Looks up the latest rendered [`PanelRenderOutput`] for `id`.
    #[must_use]
    pub fn output(&self, id: DecorationSurfaceId) -> Option<&PanelRenderOutput> {
        match id {
            DecorationSurfaceId::NineSlicePatch(key) => {
                self.patches.get(&key).and_then(|p| p.output.as_ref())
            }
            DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            } => self
                .window_surfaces
                .get(&WindowSurfaceKey::FullFrame {
                    window_id,
                    pass_tag,
                })
                .and_then(|s| s.output.as_ref()),
            DecorationSurfaceId::WindowLabel { window_id } => self
                .window_surfaces
                .get(&WindowSurfaceKey::Label { window_id })
                .and_then(|s| s.output.as_ref()),
            DecorationSurfaceId::TabIndicator { window_id } => self
                .window_surfaces
                .get(&WindowSurfaceKey::TabIndicator { window_id })
                .and_then(|s| s.output.as_ref()),
        }
    }

    /// Ensures a canonical 9-slice patch for `cache_key` exists on the GPU, rendering it only on
    /// cache miss (performing zero GPU work on cache hit).
    ///
    /// Returns `(output_meta, evicted_patch_keys)` so callers can drop stale GLES textures.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn ensure_nine_slice_patch(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<(DecorationDrawOutput, Vec<DecorationSurfaceId>), GpuError> {
        self.ensure_nine_slice_patch_inner(
            ctx,
            cache_key,
            width,
            height,
            instances,
            gradient_effects,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper sharing 9-slice caching with optional glyph atlas sync"
    )]
    fn ensure_nine_slice_patch_inner(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
        glyph_atlas: Option<&Atlas>,
    ) -> Result<(DecorationDrawOutput, Vec<DecorationSurfaceId>), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }

        if let Some(cached) = self.patches.get_mut(&cache_key)
            && cached.width == width
            && cached.height == height
            && cached.output.is_some()
        {
            cached.last_used_tick = self.tick;
            return Ok((
                DecorationDrawOutput {
                    surface_id: DecorationSurfaceId::NineSlicePatch(cache_key),
                    target_generation: cached.target_generation,
                    rendered: false,
                    content_width: width,
                    content_height: height,
                    target_width: width,
                    target_height: height,
                },
                Vec::new(),
            ));
        }

        let mut evicted = Vec::new();
        while self.patches.len() >= MAX_PATCH_CACHE_ENTRIES {
            let Some(&oldest_key) = self
                .patches
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_tick)
                .map(|(k, _)| k)
            else {
                break;
            };
            self.patches.remove(&oldest_key);
            evicted.push(DecorationSurfaceId::NineSlicePatch(oldest_key));
        }

        let target = PanelRenderTarget::new(ctx, width, height, self.prefer_dmabuf)?;
        let generation = self.alloc_generation();
        let output =
            self.draw_into_target(ctx, &target, instances, gradient_effects, glyph_atlas, true)?;
        let rendered_output = output.expect("initial draw always produces PanelRenderOutput");

        self.patches.insert(
            cache_key,
            CachedPatch {
                _target: target,
                target_generation: generation,
                output: Some(rendered_output),
                width,
                height,
                last_used_tick: self.tick,
            },
        );
        self.render_count = self.render_count.saturating_add(1);

        debug!(
            cache_key = format_args!("{cache_key:#018x}"),
            width,
            height,
            instances = instances.len(),
            "rendered cached 9-slice Rune decoration patch"
        );

        Ok((
            DecorationDrawOutput {
                surface_id: DecorationSurfaceId::NineSlicePatch(cache_key),
                target_generation: generation,
                rendered: true,
                content_width: width,
                content_height: height,
                target_width: width,
                target_height: height,
            },
            evicted,
        ))
    }

    /// Renders a per-window full-frame decoration pass into a 128px-bucketed GPU target, skipping
    /// GPU work whenever `cache_key` matches the previously rendered frame.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors explicit VulkanHostContext + window/pass/geometry/instance inputs"
    )]
    pub fn render_window_full_frame(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        pass_tag: u8,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            },
            cache_key,
            content_width,
            content_height,
            instances,
            gradient_effects,
            None,
        )
    }

    /// Renders a per-window overview label pill into a bucketed GPU target using an immutable
    /// [`rune::text::Atlas`] owned by `kylver-ssd`, skipping all GPU work on `cache_key` hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit VulkanHostContext + window/cache/geometry/instance/atlas inputs"
    )]
    pub fn render_window_label(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
        glyph_atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::WindowLabel { window_id },
            cache_key,
            content_width,
            content_height,
            instances,
            &[],
            Some(glyph_atlas),
        )
    }

    /// Renders a per-window Niri-style tab strip indicator into a bucketed GPU target, skipping
    /// all GPU work on `cache_key` hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_tab_indicator(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::TabIndicator { window_id },
            cache_key,
            content_width,
            content_height,
            instances,
            &[],
            None,
        )
    }

    /// Renders any [`DecorationSurfaceId`] (full-frame pass, overview label pill, tab indicator,
    /// or 9-slice patch) with optional incremental synchronization from an external
    /// [`rune::text::Atlas`], skipping all GPU work whenever `cache_key` and dimensions match the
    /// last rendered frame.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit VulkanHostContext + surface/cache/geometry/instance/atlas inputs"
    )]
    pub fn render_window_surface_with_atlas(
        &mut self,
        ctx: &VulkanHostContext,
        surface_id: DecorationSurfaceId,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
        glyph_atlas: Option<&Atlas>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let key = match surface_id {
            DecorationSurfaceId::NineSlicePatch(patch_key) => {
                let (meta, _evicted) = self.ensure_nine_slice_patch_inner(
                    ctx,
                    patch_key,
                    content_width,
                    content_height,
                    instances,
                    gradient_effects,
                    glyph_atlas,
                )?;
                return Ok(meta);
            }
            DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            } => WindowSurfaceKey::FullFrame {
                window_id,
                pass_tag,
            },
            DecorationSurfaceId::WindowLabel { window_id } => WindowSurfaceKey::Label { window_id },
            DecorationSurfaceId::TabIndicator { window_id } => {
                WindowSurfaceKey::TabIndicator { window_id }
            }
        };

        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if content_width == 0 || content_height == 0 {
            return Err(GpuError::InvalidDimensions {
                width: content_width,
                height: content_height,
            });
        }

        let step = key.bucket_step();
        let desired_w = bucket_dim(content_width, step);
        let desired_h = bucket_dim(content_height, step);

        let needs_alloc = match self.window_surfaces.get(&key) {
            None => true,
            Some(existing) => {
                existing.target_width < content_width
                    || existing.target_height < content_height
                    || existing.target_width > desired_w.saturating_mul(2)
                    || existing.target_height > desired_h.saturating_mul(2)
            }
        };

        if !needs_alloc
            && let Some(existing) = self.window_surfaces.get(&key)
            && existing.last_cache_key == Some(cache_key)
            && existing.content_width == content_width
            && existing.content_height == content_height
            && existing.output.is_some()
        {
            return Ok(DecorationDrawOutput {
                surface_id,
                target_generation: existing.target_generation,
                rendered: false,
                content_width,
                content_height,
                target_width: existing.target_width,
                target_height: existing.target_height,
            });
        }

        if needs_alloc {
            let target = PanelRenderTarget::new(ctx, desired_w, desired_h, self.prefer_dmabuf)?;
            let generation = self.alloc_generation();
            let output = self
                .draw_into_target(ctx, &target, instances, gradient_effects, glyph_atlas, true)?
                .expect("fresh bucketed target always produces PanelRenderOutput");
            self.window_surfaces.insert(
                key,
                BucketedSurface {
                    target,
                    target_generation: generation,
                    output: Some(output),
                    last_cache_key: Some(cache_key),
                    content_width,
                    content_height,
                    target_width: desired_w,
                    target_height: desired_h,
                },
            );
            self.render_count = self.render_count.saturating_add(1);
            return Ok(DecorationDrawOutput {
                surface_id,
                target_generation: generation,
                rendered: true,
                content_width,
                content_height,
                target_width: desired_w,
                target_height: desired_h,
            });
        }

        // Reuse existing bucketed target in place (zero VkImage allocation / zero FD dup on
        // DMA-BUF targets!).
        let Some(mut existing) = self.window_surfaces.remove(&key) else {
            unreachable!("checked existing entry above");
        };
        let export_fresh = !existing.target.is_dmabuf() || existing.output.is_none();
        let draw_res = self.draw_into_target(
            ctx,
            &existing.target,
            instances,
            gradient_effects,
            glyph_atlas,
            export_fresh,
        );
        match draw_res {
            Ok(maybe_out) => {
                if let Some(out) = maybe_out {
                    existing.output = Some(out);
                }
                existing.last_cache_key = Some(cache_key);
                existing.content_width = content_width;
                existing.content_height = content_height;
                let meta = DecorationDrawOutput {
                    surface_id,
                    target_generation: existing.target_generation,
                    rendered: true,
                    content_width,
                    content_height,
                    target_width: existing.target_width,
                    target_height: existing.target_height,
                };
                self.window_surfaces.insert(key, existing);
                self.render_count = self.render_count.saturating_add(1);
                Ok(meta)
            }
            Err(err) => {
                self.window_surfaces.insert(key, existing);
                Err(err)
            }
        }
    }

    /// Rebuilds the internal Rune renderer and gradient-ring pipeline on a freshly recovered
    /// [`VulkanHostContext`] and drops all cached targets cleanly (`GPU_LOST` recovery).
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if rebuilding the renderer or pipeline fails.
    pub fn handle_gpu_reset(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        info!(
            patches = self.patches.len(),
            window_surfaces = self.window_surfaces.len(),
            "rebuilding DecorationRenderHost after GPU_LOST"
        );
        self.renderer =
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        self.gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        self.glyph_sync.invalidate();
        self.clear();
        Ok(())
    }

    /// Switches future allocations to `Offscreen` RGBA8 pixel readback targets and clears cached
    /// DMA-BUF surfaces (used when `GlesRenderer::import_dmabuf` rejects exported targets).
    pub fn switch_to_offscreen(&mut self) {
        self.prefer_dmabuf = false;
        self.clear();
    }

    fn alloc_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        g
    }

    fn draw_into_target(
        &mut self,
        ctx: &VulkanHostContext,
        target: &PanelRenderTarget,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
        glyph_atlas: Option<&Atlas>,
        export_output: bool,
    ) -> Result<Option<PanelRenderOutput>, GpuError> {
        let device = ctx.device();
        let queue = ctx.queue();
        let viewport = (target.width(), target.height());

        if let Some(atlas) = glyph_atlas {
            self.glyph_sync.sync_from(atlas);
        }

        if !gradient_effects.is_empty() {
            self.gradient_pipeline
                .upload(queue, viewport, gradient_effects);
        }

        let _ranges = self.renderer.prepare_lists(
            device,
            queue,
            self.glyph_sync.atlas_mut(),
            &[instances],
            viewport,
        );

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-ssd-decoration-pass"),
        });

        let clear = [0.0_f32, 0.0, 0.0, 0.0];
        if gradient_effects.is_empty() {
            self.renderer.draw(&mut encoder, target.view(), clear);
        } else {
            let pipeline = &self.gradient_pipeline;
            let mut hook = |pass: &mut wgpu::RenderPass<'_>,
                            site: &rune::render::EffectSite<'_>| {
                pipeline.draw_slot(pass, site.mark as usize);
            };
            self.renderer
                .draw_with(&mut encoder, target.view(), clear, &mut hook);
        }

        target.encode_post_draw(&mut encoder);
        let submission = self.renderer.submit(queue, encoder);

        if !export_output && target.is_dmabuf() {
            target.wait_for_submission(ctx, submission)?;
            Ok(None)
        } else {
            let output = target.finish_output(ctx, submission)?;
            Ok(Some(output))
        }
    }
}

const fn bucket_dim(dim: u32, step: u32) -> u32 {
    let d = if dim == 0 { 1 } else { dim };
    d.div_ceil(step) * step
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use kylver_core::WindowId;
    use rune::render::{Instance, KIND_RECT, NO_CLIP};
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, el, text};

    use super::{DecorationRenderHost, DecorationSurfaceId};
    use crate::device::VulkanHostContext;
    use crate::dmabuf_bridge::PanelRenderOutput;

    struct LabelTestState {
        text: String,
    }

    fn label_test_view(state: &LabelTestState, _cx: &mut Cx<LabelTestState>) -> El {
        el().w_full()
            .h_full()
            .fill(Color {
                r: 0.08,
                g: 0.10,
                b: 0.14,
                a: 1.0,
            })
            .child(
                text(state.text.clone())
                    .font(TextStyle::new(20.0, 600.0))
                    .color(Color::WHITE),
            )
    }

    fn count_bright_pixels(rgba: &[u8], width: u32, content_w: u32, content_h: u32) -> usize {
        let mut lit = 0;
        for y in 0..content_h {
            for x in 0..content_w {
                let idx = ((y * width + x) * 4) as usize;
                if rgba[idx + 3] > 200
                    && (rgba[idx] >= 180 || rgba[idx + 1] >= 180 || rgba[idx + 2] >= 180)
                {
                    lit += 1;
                }
            }
        }
        lit
    }

    #[test]
    fn decoration_host_renders_window_label_with_atlas_caches_and_prunes_tab_indicators() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

        // Build CPU-only Rune instances + populated glyph atlas (mirroring kylver-ssd).
        let label_w = 240_u32;
        let label_h = 56_u32;
        let mut rt = Runtime::new(
            LabelTestState {
                text: "KYLVER OVERVIEW".to_owned(),
            },
            label_test_view,
            (label_w as f32, label_h as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        assert!(rt.text.atlas.rasterized() > 0);

        let win1 = WindowId(10);
        let win2 = WindowId(20);

        // First render of WindowLabel executes GPU work and produces bright text pixels.
        let meta1 = host
            .render_window_label(
                &ctx,
                win1,
                0x1111,
                label_w,
                label_h,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("render label");
        assert!(meta1.rendered);
        assert_eq!(
            meta1.surface_id,
            DecorationSurfaceId::WindowLabel { window_id: win1 }
        );
        assert_eq!(host.render_count(), 1);
        let rgba1 = host
            .output(meta1.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("label offscreen pixels");
        let lit1 = count_bright_pixels(rgba1, meta1.target_width, label_w, label_h);
        assert!(
            lit1 > 30,
            "expected bright glyph pixels in label, got {lit1}"
        );

        // Identical cache_key skips GPU rendering completely (0 redraws at 120 Hz).
        let meta1_hit = host
            .render_window_label(
                &ctx,
                win1,
                0x1111,
                label_w,
                label_h,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("cache hit label");
        assert!(!meta1_hit.rendered);
        assert_eq!(meta1_hit.target_generation, meta1.target_generation);
        assert_eq!(host.render_count(), 1);

        // Render a TabIndicator for win1 and win2.
        let tab_inst = vec![Instance {
            rect: [1.0, 1.0, 4.0, 48.0],
            radii: [2.0; 4],
            fill: [0.35, 0.70, 1.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.5, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }];
        let tab1 = host
            .render_tab_indicator(&ctx, win1, 0x2222, 6, 50, &tab_inst)
            .expect("render tab1");
        assert!(tab1.rendered);
        assert_eq!(
            tab1.surface_id,
            DecorationSurfaceId::TabIndicator { window_id: win1 }
        );
        assert_eq!(host.render_count(), 2);

        // Cache hit on TabIndicator skips GPU redraw.
        let tab1_hit = host
            .render_tab_indicator(&ctx, win1, 0x2222, 6, 50, &tab_inst)
            .expect("tab1 cache hit");
        assert!(!tab1_hit.rendered);
        assert_eq!(host.render_count(), 2);

        let _ = host
            .render_window_label(
                &ctx,
                win2,
                0x3333,
                label_w,
                label_h,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("render win2 label");
        let _ = host
            .render_tab_indicator(&ctx, win2, 0x4444, 6, 50, &tab_inst)
            .expect("render win2 tab");
        assert_eq!(host.window_surface_count(), 4);

        // Prune closed win2 -> drops both WindowLabel and TabIndicator for win2 while keeping win1.
        let live: HashSet<WindowId> = [win1].into_iter().collect();
        let removed = host.prune_windows(&live);
        assert_eq!(removed.len(), 2);
        assert!(removed.contains(&DecorationSurfaceId::WindowLabel { window_id: win2 }));
        assert!(removed.contains(&DecorationSurfaceId::TabIndicator { window_id: win2 }));
        assert_eq!(host.window_surface_count(), 2);
        assert!(
            host.output(DecorationSurfaceId::WindowLabel { window_id: win2 })
                .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::TabIndicator { window_id: win2 })
                .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::WindowLabel { window_id: win1 })
                .is_some()
        );
        assert!(
            host.output(DecorationSurfaceId::TabIndicator { window_id: win1 })
                .is_some()
        );

        // GPU reset invalidates atlas sync and clears cached surfaces; subsequent label render
        // re-uploads glyphs identically without mutating the caller's `&Atlas`.
        host.handle_gpu_reset(&ctx).expect("gpu reset");
        assert_eq!(host.window_surface_count(), 0);
        let after_reset = host
            .render_window_label(
                &ctx,
                win1,
                0x1111,
                label_w,
                label_h,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("render label after gpu reset");
        assert!(after_reset.rendered);
        let rgba_after = host
            .output(after_reset.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("pixels after reset");
        let lit_after = count_bright_pixels(rgba_after, after_reset.target_width, label_w, label_h);
        assert_eq!(
            lit_after, lit1,
            "glyphs must re-upload and render identically after GPU reset"
        );

        host.clear();
        assert_eq!(host.window_surface_count(), 0);
    }
}
