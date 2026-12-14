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
use crate::panel_host::PanelTargetMode;

/// Maximum number of cached 9-slice canonical decoration patches retained in VRAM.
const MAX_PATCH_CACHE_ENTRIES: usize = 64;
/// Quantization bucket size (in pixels) for full-frame per-window decoration targets.
const BUCKET_STEP_PX: u32 = 128;
/// Quantization bucket size (in pixels) for compact label pill, tab strip, and per-window
/// transient 9-slice surfaces.
const COMPACT_BUCKET_STEP_PX: u32 = 64;
/// Minimum CPU row allocation step matching Rune's `ATLAS_CPU_START_ROWS`.
const ATLAS_CPU_START_ROWS: u32 = 128;

/// Unique key identifying a GPU backing surface managed by [`DecorationRenderHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationSurfaceId {
    /// Shared canonical 9-slice patch identified by its 64-bit content hash.
    NineSlicePatch(u64),
    /// Reusable per-window 9-slice patch target used while a window's decoration is actively
    /// transitioning or running a continuous animation (avoids thrashing the shared steady-state
    /// 9-slice LRU cache and avoids per-frame Vulkan/DMA-BUF/EGL allocations).
    WindowNineSlice {
        /// Owning compositor window ID.
        window_id: WindowId,
        /// Pass discriminator (`0` = underlay, `1` = overlay).
        pass_tag: u8,
    },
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
    /// Singleton in-compositor overview live-filter HUD pill surface.
    OverviewFilterBar,
    /// Singleton in-compositor overview empty-state HUD pill surface.
    OverviewEmptyState,
    /// Cached in-compositor overview section divider header (or inline empty-workspace hint)
    /// keyed by its deterministic 64-bit content cache key.
    OverviewSectionHeader(u64),
    /// Cached in-compositor uniform-square overview card frame backdrop keyed by its
    /// deterministic 64-bit variant cache key so all cards with identical state reuse one GPU
    /// texture.
    OverviewCardFrame(u64),
    /// Cached in-compositor overview ghost launcher card (or ghost card label) keyed by its
    /// deterministic 64-bit cache key.
    OverviewGhostCard(u64),
}

/// Internal lookup key for bucketed per-window and singleton overview HUD GPU surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum WindowSurfaceKey {
    NineSlice { window_id: WindowId, pass_tag: u8 },
    FullFrame { window_id: WindowId, pass_tag: u8 },
    Label { window_id: WindowId },
    TabIndicator { window_id: WindowId },
    OverviewFilterBar,
    OverviewEmptyState,
    OverviewSectionHeader(u64),
    OverviewCardFrame(u64),
    OverviewGhostCard(u64),
}

impl WindowSurfaceKey {
    const fn window_id(self) -> Option<WindowId> {
        match self {
            Self::NineSlice { window_id, .. }
            | Self::FullFrame { window_id, .. }
            | Self::Label { window_id }
            | Self::TabIndicator { window_id } => Some(window_id),
            Self::OverviewFilterBar
            | Self::OverviewEmptyState
            | Self::OverviewSectionHeader(_)
            | Self::OverviewCardFrame(_)
            | Self::OverviewGhostCard(_) => None,
        }
    }

    const fn to_surface_id(self) -> DecorationSurfaceId {
        match self {
            Self::NineSlice {
                window_id,
                pass_tag,
            } => DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            },
            Self::FullFrame {
                window_id,
                pass_tag,
            } => DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            },
            Self::Label { window_id } => DecorationSurfaceId::WindowLabel { window_id },
            Self::TabIndicator { window_id } => DecorationSurfaceId::TabIndicator { window_id },
            Self::OverviewFilterBar => DecorationSurfaceId::OverviewFilterBar,
            Self::OverviewEmptyState => DecorationSurfaceId::OverviewEmptyState,
            Self::OverviewSectionHeader(key) => DecorationSurfaceId::OverviewSectionHeader(key),
            Self::OverviewCardFrame(key) => DecorationSurfaceId::OverviewCardFrame(key),
            Self::OverviewGhostCard(key) => DecorationSurfaceId::OverviewGhostCard(key),
        }
    }

    const fn bucket_step(self) -> u32 {
        match self {
            Self::FullFrame { .. } => BUCKET_STEP_PX,
            Self::NineSlice { .. }
            | Self::Label { .. }
            | Self::TabIndicator { .. }
            | Self::OverviewFilterBar
            | Self::OverviewEmptyState
            | Self::OverviewSectionHeader(_)
            | Self::OverviewCardFrame(_)
            | Self::OverviewGhostCard(_) => COMPACT_BUCKET_STEP_PX,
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

enum DecorationBackingTarget {
    Legacy(PanelRenderTarget),
    InternalTexture {
        // Keep `view` before `_texture` so views drop before their parent texture.
        view: wgpu::TextureView,
        _texture: wgpu::Texture,
        width: u32,
        height: u32,
    },
}

impl DecorationBackingTarget {
    fn new(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        mode: PanelTargetMode,
    ) -> Result<Self, GpuError> {
        match mode {
            PanelTargetMode::DmabufOrPixels => Ok(Self::Legacy(PanelRenderTarget::new(
                ctx, width, height, true,
            )?)),
            PanelTargetMode::OffscreenPixels => Ok(Self::Legacy(PanelRenderTarget::new(
                ctx, width, height, false,
            )?)),
            PanelTargetMode::InternalTexture => {
                if width == 0 || height == 0 {
                    return Err(GpuError::InvalidDimensions { width, height });
                }
                let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some("kylver-decoration-internal-tex"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: OFFSCREEN_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                Ok(Self::InternalTexture {
                    view,
                    _texture: texture,
                    width,
                    height,
                })
            }
        }
    }

    const fn width(&self) -> u32 {
        match self {
            Self::Legacy(target) => target.width(),
            Self::InternalTexture { width, .. } => *width,
        }
    }

    const fn height(&self) -> u32 {
        match self {
            Self::Legacy(target) => target.height(),
            Self::InternalTexture { height, .. } => *height,
        }
    }

    const fn render_view(&self) -> &wgpu::TextureView {
        match self {
            Self::Legacy(target) => target.view(),
            Self::InternalTexture { view, .. } => view,
        }
    }

    const fn sampleable_view(&self) -> Option<&wgpu::TextureView> {
        match self {
            Self::InternalTexture { view, .. } => Some(view),
            Self::Legacy(PanelRenderTarget::Dmabuf(target)) => Some(target.view()),
            Self::Legacy(PanelRenderTarget::Offscreen(_)) => None,
        }
    }

    const fn is_dmabuf(&self) -> bool {
        match self {
            Self::Legacy(target) => target.is_dmabuf(),
            Self::InternalTexture { .. } => false,
        }
    }
}

struct CachedPatch {
    target: DecorationBackingTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    has_rendered: bool,
    width: u32,
    height: u32,
    last_used_tick: u64,
}

struct BucketedSurface {
    target: DecorationBackingTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    has_rendered: bool,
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
    last_page_rows: u32,
    last_src_dirty: Option<(u32, u32)>,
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
            last_page_rows: 0,
            last_src_dirty: None,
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
        let page_rows = src.page_rows(0);
        let src_dirty = src.dirty;
        let src_changed = self.last_src_ptr != 0 && self.last_src_ptr != src_ptr;

        if !self.force_full_upload
            && !src_changed
            && self.last_src_ptr == src_ptr
            && self.last_rasterized == rasterized
            && self.last_resets == resets
            && self.last_page_rows == page_rows
            && self.last_src_dirty == src_dirty
        {
            return;
        }

        let reset_changed = src_changed || self.last_resets != resets;
        self.last_src_ptr = src_ptr;
        self.last_rasterized = rasterized;
        self.last_resets = resets;
        self.last_page_rows = page_rows;
        self.last_src_dirty = src_dirty;

        let available_rows = u32::try_from(src.data.len() / ATLAS_SIZE as usize).unwrap_or(0);
        let used_rows = page_rows.min(available_rows).min(ATLAS_SIZE);

        if used_rows == 0 {
            if reset_changed {
                if self.max_seen_row > 0 {
                    let old_end = ((self.max_seen_row as usize) * (ATLAS_SIZE as usize))
                        .min(self.atlas.data.len());
                    self.atlas.data[..old_end].fill(0);
                }
                self.max_seen_row = 0;
                self.atlas.dirty = None;
            }
            self.force_full_upload = false;
            return;
        }

        let next_max_seen = if reset_changed {
            used_rows
        } else {
            self.max_seen_row.max(used_rows)
        };
        self.ensure_backing_rows(next_max_seen);

        let grows_gpu_texture = next_max_seen > self.gpu_atlas_height;
        let full_upload = reset_changed || self.force_full_upload || grows_gpu_texture;

        if full_upload {
            let copy_bytes = (used_rows as usize) * (ATLAS_SIZE as usize);
            self.atlas.data[..copy_bytes].copy_from_slice(&src.data[..copy_bytes]);

            if reset_changed && used_rows < self.max_seen_row {
                let old_end = ((self.max_seen_row as usize) * (ATLAS_SIZE as usize))
                    .min(self.atlas.data.len());
                self.atlas.data[copy_bytes..old_end].fill(0);
            }

            self.max_seen_row = next_max_seen;
            if grows_gpu_texture {
                self.gpu_atlas_height = self
                    .max_seen_row
                    .next_power_of_two()
                    .clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            }
            let upload_end = self.max_seen_row.max(used_rows);
            self.atlas.dirty = Some((0, upload_end));
            self.force_full_upload = false;
            return;
        }

        // Incremental steady-state update: diff rows `0..used_rows` and only copy/mark the minimal
        // changed row span dirty.
        let stride = ATLAS_SIZE as usize;
        let mut first_changed: Option<u32> = None;
        let mut last_changed: u32 = 0;
        for row in 0..used_rows {
            let start = (row as usize) * stride;
            let end = start + stride;
            let src_row = &src.data[start..end];
            let dst_row = &mut self.atlas.data[start..end];
            if dst_row != src_row {
                dst_row.copy_from_slice(src_row);
                if first_changed.is_none() {
                    first_changed = Some(row);
                }
                last_changed = row + 1;
            }
        }
        self.max_seen_row = next_max_seen;
        if let Some(y0) = first_changed {
            self.atlas.dirty = Some(match self.atlas.dirty {
                Some((prev0, prev1)) => (prev0.min(y0), prev1.max(last_changed)),
                None => (y0, last_changed),
            });
        }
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
    target_mode: PanelTargetMode,
    patches: HashMap<u64, CachedPatch>,
    window_surfaces: HashMap<WindowSurfaceKey, BucketedSurface>,
    next_generation: u64,
    tick: u64,
    render_count: u64,
}

impl std::fmt::Debug for DecorationRenderHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecorationRenderHost")
            .field("target_mode", &self.target_mode)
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
        Self::with_target_mode(ctx, PanelTargetMode::DmabufOrPixels)
    }

    /// Creates a decoration host that always uses `Offscreen` RGBA8 pixel readback targets
    /// (useful for headless tests and software renderers).
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn new_offscreen(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_target_mode(ctx, PanelTargetMode::OffscreenPixels)
    }

    /// Creates a decoration host in Stage B [`PanelTargetMode::InternalTexture`] mode, rendering
    /// decoration passes directly into sampleable `wgpu::Texture` targets on the shared
    /// [`VulkanHostContext`] with zero DMA-BUF export or CPU readback.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn new_internal_texture(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_target_mode(ctx, PanelTargetMode::InternalTexture)
    }

    /// Creates a decoration host with explicit DMA-BUF vs. `Offscreen` target preference.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn with_dmabuf_preference(
        ctx: &VulkanHostContext,
        prefer_dmabuf: bool,
    ) -> Result<Self, GpuError> {
        let mode = if prefer_dmabuf {
            PanelTargetMode::DmabufOrPixels
        } else {
            PanelTargetMode::OffscreenPixels
        };
        Self::with_target_mode(ctx, mode)
    }

    /// Creates a decoration host with the specified [`PanelTargetMode`].
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn with_target_mode(
        ctx: &VulkanHostContext,
        target_mode: PanelTargetMode,
    ) -> Result<Self, GpuError> {
        let renderer =
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        let gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        Ok(Self {
            renderer,
            glyph_sync: LocalAtlasSync::new(),
            gradient_pipeline,
            target_mode,
            patches: HashMap::new(),
            window_surfaces: HashMap::new(),
            next_generation: 1,
            tick: 0,
            render_count: 0,
        })
    }

    /// Returns the active [`PanelTargetMode`] used for decoration surface allocations.
    #[must_use]
    pub const fn target_mode(&self) -> PanelTargetMode {
        self.target_mode
    }

    /// Returns whether newly allocated decoration targets prefer zero-copy DMA-BUF export.
    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        matches!(self.target_mode, PanelTargetMode::DmabufOrPixels)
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

    /// Returns the number of currently cached per-window GPU surfaces (transient 9-slice,
    /// full-frame, label pills, tab strip indicators, and overview HUDs).
    #[must_use]
    pub fn window_surface_count(&self) -> usize {
        self.window_surfaces.len()
    }

    /// Advances the internal LRU clock once per compositor frame.
    pub fn begin_frame(&mut self) {
        self.tick = self.tick.saturating_add(1);
    }

    /// Drops all cached GPU surfaces (shared 9-slice patches, per-window 9-slice targets,
    /// full-frame passes, overview label pills, tab strip indicators, and overview HUDs).
    pub fn clear(&mut self) {
        self.patches.clear();
        self.window_surfaces.clear();
    }

    /// Drops per-window targets (`WindowNineSlice`, `WindowFullFrame`, `WindowLabel`, and
    /// `TabIndicator`) belonging to closed windows and returns their removed keys.
    ///
    /// Singleton overview HUD surfaces (`OverviewFilterBar` and `OverviewEmptyState`) are
    /// preserved across window pruning; call [`Self::clear_overview_huds`] when overview closes.
    pub fn prune_windows(&mut self, live: &HashSet<WindowId>) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        self.window_surfaces.retain(|&key, _| {
            let Some(window_id) = key.window_id() else {
                return true;
            };
            if live.contains(&window_id) {
                true
            } else {
                removed.push(key.to_surface_id());
                false
            }
        });
        removed
    }

    /// Drops any allocated overview GPU surfaces ([`DecorationSurfaceId::OverviewFilterBar`],
    /// [`DecorationSurfaceId::OverviewEmptyState`], [`DecorationSurfaceId::OverviewSectionHeader`],
    /// [`DecorationSurfaceId::OverviewCardFrame`], and [`DecorationSurfaceId::OverviewGhostCard`])
    /// and returns their removed IDs so the compositor scene can release their GPU backings
    /// cleanly when overview closes with zero VRAM leaks.
    pub fn clear_overview_huds(&mut self) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        for key in [
            WindowSurfaceKey::OverviewFilterBar,
            WindowSurfaceKey::OverviewEmptyState,
        ] {
            if self.window_surfaces.remove(&key).is_some() {
                removed.push(key.to_surface_id());
            }
        }
        self.window_surfaces.retain(|&key, _| match key {
            WindowSurfaceKey::OverviewSectionHeader(_)
            | WindowSurfaceKey::OverviewCardFrame(_)
            | WindowSurfaceKey::OverviewGhostCard(_) => {
                removed.push(key.to_surface_id());
                false
            }
            _ => true,
        });
        removed
    }

    /// Prunes cached [`DecorationSurfaceId::OverviewSectionHeader`],
    /// [`DecorationSurfaceId::OverviewCardFrame`], and [`DecorationSurfaceId::OverviewGhostCard`]
    /// GPU surfaces whose keys are not in `keep_headers` / `keep_cards` / `keep_ghosts`, returning
    /// their removed IDs so stale overview variants never accumulate in VRAM while overview
    /// remains open.
    pub fn prune_overview_surfaces(
        &mut self,
        keep_headers: &HashSet<u64>,
        keep_cards: &HashSet<u64>,
        keep_ghosts: &HashSet<u64>,
    ) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        self.window_surfaces.retain(|&key, _| match key {
            WindowSurfaceKey::OverviewSectionHeader(k) => {
                if keep_headers.contains(&k) {
                    true
                } else {
                    removed.push(key.to_surface_id());
                    false
                }
            }
            WindowSurfaceKey::OverviewCardFrame(k) => {
                if keep_cards.contains(&k) {
                    true
                } else {
                    removed.push(key.to_surface_id());
                    false
                }
            }
            WindowSurfaceKey::OverviewGhostCard(k) => {
                if keep_ghosts.contains(&k) {
                    true
                } else {
                    removed.push(key.to_surface_id());
                    false
                }
            }
            _ => true,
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
            DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            } => self
                .window_surfaces
                .get(&WindowSurfaceKey::NineSlice {
                    window_id,
                    pass_tag,
                })
                .and_then(|s| s.output.as_ref()),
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
            DecorationSurfaceId::OverviewFilterBar => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewFilterBar)
                .and_then(|s| s.output.as_ref()),
            DecorationSurfaceId::OverviewEmptyState => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewEmptyState)
                .and_then(|s| s.output.as_ref()),
            DecorationSurfaceId::OverviewSectionHeader(key) => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewSectionHeader(key))
                .and_then(|s| s.output.as_ref()),
            DecorationSurfaceId::OverviewCardFrame(key) => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewCardFrame(key))
                .and_then(|s| s.output.as_ref()),
            DecorationSurfaceId::OverviewGhostCard(key) => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewGhostCard(key))
                .and_then(|s| s.output.as_ref()),
        }
    }

    /// Looks up a directly sampleable `wgpu::TextureView` for `id` on the shared
    /// [`VulkanHostContext`] device (available in [`PanelTargetMode::InternalTexture`] and
    /// DMA-BUF target modes for zero-copy [`crate::SceneCompositor`] compositing).
    #[must_use]
    pub fn sampleable_view(&self, id: DecorationSurfaceId) -> Option<&wgpu::TextureView> {
        match id {
            DecorationSurfaceId::NineSlicePatch(key) => self
                .patches
                .get(&key)
                .and_then(|p| p.target.sampleable_view()),
            DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            } => self
                .window_surfaces
                .get(&WindowSurfaceKey::NineSlice {
                    window_id,
                    pass_tag,
                })
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            } => self
                .window_surfaces
                .get(&WindowSurfaceKey::FullFrame {
                    window_id,
                    pass_tag,
                })
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::WindowLabel { window_id } => self
                .window_surfaces
                .get(&WindowSurfaceKey::Label { window_id })
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::TabIndicator { window_id } => self
                .window_surfaces
                .get(&WindowSurfaceKey::TabIndicator { window_id })
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::OverviewFilterBar => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewFilterBar)
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::OverviewEmptyState => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewEmptyState)
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::OverviewSectionHeader(key) => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewSectionHeader(key))
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::OverviewCardFrame(key) => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewCardFrame(key))
                .and_then(|s| s.target.sampleable_view()),
            DecorationSurfaceId::OverviewGhostCard(key) => self
                .window_surfaces
                .get(&WindowSurfaceKey::OverviewGhostCard(key))
                .and_then(|s| s.target.sampleable_view()),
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
            && cached.has_rendered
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

        let target = DecorationBackingTarget::new(ctx, width, height, self.target_mode)?;
        let generation = self.alloc_generation();
        let output =
            self.draw_into_target(ctx, &target, instances, gradient_effects, glyph_atlas, true)?;

        self.patches.insert(
            cache_key,
            CachedPatch {
                target,
                target_generation: generation,
                output,
                has_rendered: true,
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

    /// Renders a transitioning/animated per-window 9-slice decoration patch into a reusable
    /// 64px-bucketed GPU target, avoiding per-frame Vulkan/DMA-BUF allocation and shared LRU
    /// patch-cache thrashing during focus/glow spring transitions.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors explicit VulkanHostContext + window/pass/geometry/instance inputs"
    )]
    pub fn render_window_nine_slice(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        pass_tag: u8,
        cache_key: u64,
        patch_width: u32,
        patch_height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            },
            cache_key,
            patch_width,
            patch_height,
            instances,
            gradient_effects,
            None,
        )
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

    /// Renders the singleton overview live-filter bar HUD pill into a bucketed GPU target using
    /// the shared [`rune::text::Atlas`] owned by `kylver-ssd`, skipping all GPU work on
    /// `cache_key` hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_overview_filter_bar(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::OverviewFilterBar,
            cache_key,
            width,
            height,
            instances,
            &[],
            Some(atlas),
        )
    }

    /// Renders the singleton overview empty-state HUD pill into a bucketed GPU target using the
    /// shared [`rune::text::Atlas`] owned by `kylver-ssd`, skipping all GPU work on `cache_key`
    /// hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_overview_empty_state(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::OverviewEmptyState,
            cache_key,
            width,
            height,
            instances,
            &[],
            Some(atlas),
        )
    }

    /// Renders a cached overview section divider header (or inline empty-workspace hint) into a
    /// bucketed GPU target keyed by `cache_key` using the shared [`rune::text::Atlas`] owned by
    /// `kylver-ssd`, skipping all GPU work on cache hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_overview_section_header(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::OverviewSectionHeader(cache_key),
            cache_key,
            width,
            height,
            instances,
            &[],
            Some(atlas),
        )
    }

    /// Renders a cached uniform-square overview card frame variant into a bucketed GPU target
    /// keyed by `cache_key` using the shared [`rune::text::Atlas`] owned by `kylver-ssd`, skipping
    /// all GPU work on cache hits so all cards with identical state share a single GPU texture.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_overview_card_frame(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::OverviewCardFrame(cache_key),
            cache_key,
            width,
            height,
            instances,
            &[],
            Some(atlas),
        )
    }

    /// Renders a cached overview ghost launcher card (or ghost card label pill) into a bucketed
    /// GPU target keyed by `cache_key` using the shared [`rune::text::Atlas`] owned by
    /// `kylver-ssd`, skipping all GPU work on cache hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_overview_ghost_card(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_surface_with_atlas(
            ctx,
            DecorationSurfaceId::OverviewGhostCard(cache_key),
            cache_key,
            width,
            height,
            instances,
            &[],
            Some(atlas),
        )
    }

    /// Renders any [`DecorationSurfaceId`] (per-window transient 9-slice patch, full-frame pass,
    /// overview label pill, tab indicator, overview HUD pill, section header, square card frame,
    /// or shared 9-slice patch) with optional incremental synchronization from an external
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
            DecorationSurfaceId::WindowNineSlice {
                window_id,
                pass_tag,
            } => WindowSurfaceKey::NineSlice {
                window_id,
                pass_tag,
            },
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
            DecorationSurfaceId::OverviewFilterBar => WindowSurfaceKey::OverviewFilterBar,
            DecorationSurfaceId::OverviewEmptyState => WindowSurfaceKey::OverviewEmptyState,
            DecorationSurfaceId::OverviewSectionHeader(hdr_key) => {
                WindowSurfaceKey::OverviewSectionHeader(hdr_key)
            }
            DecorationSurfaceId::OverviewCardFrame(card_key) => {
                WindowSurfaceKey::OverviewCardFrame(card_key)
            }
            DecorationSurfaceId::OverviewGhostCard(ghost_key) => {
                WindowSurfaceKey::OverviewGhostCard(ghost_key)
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
            && existing.has_rendered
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
            let target = DecorationBackingTarget::new(ctx, desired_w, desired_h, self.target_mode)?;
            let generation = self.alloc_generation();
            let output = self.draw_into_target(
                ctx,
                &target,
                instances,
                gradient_effects,
                glyph_atlas,
                true,
            )?;
            self.window_surfaces.insert(
                key,
                BucketedSurface {
                    target,
                    target_generation: generation,
                    output,
                    has_rendered: true,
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
        // DMA-BUF or InternalTexture targets!).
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
                existing.has_rendered = true;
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
    /// If `ctx.gpu_lost()` is `true` or rebuilding either GPU pipeline fails, `self` is left
    /// untouched so cached targets never mix old and new `wgpu::Device` handles.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`, or
    /// [`GpuError::RendererInit`] if rebuilding the renderer or pipeline fails.
    pub fn handle_gpu_reset(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        info!(
            patches = self.patches.len(),
            window_surfaces = self.window_surfaces.len(),
            "rebuilding DecorationRenderHost after GPU_LOST"
        );
        let next_renderer =
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        let next_gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        self.clear();
        self.renderer = next_renderer;
        self.gradient_pipeline = next_gradient_pipeline;
        self.glyph_sync.invalidate();
        Ok(())
    }

    /// Switches future allocations to `Offscreen` RGBA8 pixel readback targets and clears cached
    /// surfaces.
    pub fn switch_to_offscreen(&mut self) {
        self.target_mode = PanelTargetMode::OffscreenPixels;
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
        target: &DecorationBackingTarget,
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
            self.renderer
                .draw(&mut encoder, target.render_view(), clear);
        } else {
            let pipeline = &self.gradient_pipeline;
            let mut hook = |pass: &mut wgpu::RenderPass<'_>,
                            site: &rune::render::EffectSite<'_>| {
                pipeline.draw_slot(pass, site.mark as usize);
            };
            self.renderer
                .draw_with(&mut encoder, target.render_view(), clear, &mut hook);
        }

        match target {
            DecorationBackingTarget::Legacy(legacy) => {
                legacy.encode_post_draw(&mut encoder);
                let submission = self.renderer.submit(queue, encoder);

                if !export_output && legacy.is_dmabuf() {
                    legacy.wait_for_submission(ctx, submission)?;
                    Ok(None)
                } else {
                    let output = legacy.finish_output(ctx, submission)?;
                    Ok(Some(output))
                }
            }
            DecorationBackingTarget::InternalTexture { .. } => {
                let _submission = self.renderer.submit(queue, encoder);
                Ok(None)
            }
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

    #[derive(Clone)]
    struct AtlasGrowthState {
        phase: u8,
    }

    fn atlas_growth_view(state: &AtlasGrowthState, _cx: &mut Cx<AtlasGrowthState>) -> El {
        use rune::col;

        let mut root = col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.06,
                g: 0.08,
                b: 0.12,
                a: 1.0,
            })
            .child(
                el().w_full().h(40.0).child(
                    text("ALPHA KYLVER 12:34")
                        .font(TextStyle::new(22.0, 500.0))
                        .color(Color::WHITE),
                ),
            );

        let sample =
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()_+-=[]{}";

        if state.phase >= 1 {
            for &sz in &[18.0_f32, 24.0, 28.0] {
                root = root.child(
                    el().w_full().h(10.0).child(
                        text(sample)
                            .font(TextStyle::new(sz, 400.0))
                            .color(Color::WHITE),
                    ),
                );
            }
        }

        if state.phase >= 2 {
            for &sz in &[36.0_f32, 42.0, 48.0, 54.0, 60.0, 66.0, 72.0] {
                root = root.child(
                    el().w_full().h(10.0).child(
                        text(sample)
                            .font(TextStyle::new(sz, 400.0))
                            .color(Color::WHITE),
                    ),
                );
            }
            root =
                root.child(
                    el().w_full().h(48.0).child(
                        text("OMEGA")
                            .font(TextStyle::new(38.0, 600.0))
                            .color(Color {
                                r: 1.0,
                                g: 0.85,
                                b: 0.20,
                                a: 1.0,
                            }),
                    ),
                );
        }

        root
    }

    fn count_bright_pixels_band(
        rgba: &[u8],
        stride_w: u32,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
    ) -> usize {
        let mut lit = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y * stride_w + x) * 4) as usize;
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
    fn local_atlas_sync_handles_incremental_diff_source_swap_growth_past_256_and_offscreen_switch()
    {
        use rune::text::{ATLAS_SIZE, Atlas};

        use super::{ATLAS_START_ROWS, LocalAtlasSync};

        // 1. Unit-level check: incremental diffing & source-pointer swap reset.
        let mut sync = LocalAtlasSync::new();
        let mut src_a = Atlas::new();
        src_a.data.resize((128 * ATLAS_SIZE) as usize, 0);
        src_a.data[(4 * ATLAS_SIZE) as usize..(12 * ATLAS_SIZE) as usize].fill(0xAA);
        src_a.dirty = Some((4, 12));
        sync.sync_from(&src_a);
        assert_eq!(sync.atlas.dirty, Some((4, 12)));
        sync.atlas.dirty = None;

        // Second incremental write to rows 20..28 only marks 20..28 dirty (not 0..28).
        src_a.data[(20 * ATLAS_SIZE) as usize..(28 * ATLAS_SIZE) as usize].fill(0xBB);
        src_a.dirty = Some((20, 28));
        sync.sync_from(&src_a);
        assert_eq!(sync.atlas.dirty, Some((20, 28)));
        sync.atlas.dirty = None;

        // Swapping to a distinct shorter source Atlas clears stale tail rows and triggers reset upload.
        let mut src_b = Atlas::new();
        src_b.data.resize((128 * ATLAS_SIZE) as usize, 0);
        src_b.data[(2 * ATLAS_SIZE) as usize..(8 * ATLAS_SIZE) as usize].fill(0xCC);
        src_b.dirty = Some((2, 8));
        sync.sync_from(&src_b);
        assert_eq!(sync.atlas.dirty, Some((0, 8)));
        assert_eq!(sync.max_seen_row, 8);
        assert_eq!(sync.atlas.data[(2 * ATLAS_SIZE) as usize], 0xCC);
        assert_eq!(
            sync.atlas.data[(20 * ATLAS_SIZE) as usize],
            0,
            "stale tail rows from previous source Atlas must be zeroed on source swap"
        );

        // 2. End-to-end GPU test: growth past ATLAS_START_ROWS (256 -> 512+) preserves earlier
        //    glyphs while rendering new glyphs, and switch_to_offscreen clears label/tab surfaces.
        let width = 384_u32;
        let height = 280_u32;
        let mut rt = Runtime::new(
            AtlasGrowthState { phase: 0 },
            atlas_growth_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        assert!(rt.text.atlas.page_rows(0) <= ATLAS_START_ROWS);

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
        let win = WindowId(77);

        let meta1 = host
            .render_window_label(
                &ctx,
                win,
                0xA001,
                width,
                height,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("render phase 0");
        assert!(meta1.rendered);
        let alpha_lit_1 = {
            let rgba = host
                .output(meta1.surface_id)
                .and_then(PanelRenderOutput::as_pixels)
                .expect("phase 0 pixels");
            count_bright_pixels_band(rgba, meta1.target_width, 0, 0, width, 40)
        };
        assert!(
            alpha_lit_1 > 40,
            "expected ALPHA glyphs in upper band, got {alpha_lit_1}"
        );

        // Phase 1 fills shelves below 256 rows.
        let _ = rt.update_if(|s, tx| {
            s.phase = 1;
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);
        assert!(rt.text.atlas.page_rows(0) <= ATLAS_START_ROWS);
        let _ = host
            .render_window_label(
                &ctx,
                win,
                0xA002,
                width,
                height,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("render phase 1");

        // Phase 2 grows the CPU atlas past 256 rows into 512+ rows.
        let _ = rt.update_if(|s, tx| {
            s.phase = 2;
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);
        assert!(
            rt.text.atlas.page_rows(0) > ATLAS_START_ROWS,
            "phase 2 must push atlas rows past 256, got {}",
            rt.text.atlas.page_rows(0)
        );

        let meta3 = host
            .render_window_label(
                &ctx,
                win,
                0xA003,
                width,
                height,
                &rt.instances,
                &rt.text.atlas,
            )
            .expect("render grown atlas phase 2");
        assert!(meta3.rendered);
        assert!(
            host.glyph_sync.gpu_atlas_height >= 512,
            "GPU atlas height must grow to >= 512, got {}",
            host.glyph_sync.gpu_atlas_height
        );
        let rgba3 = host
            .output(meta3.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("phase 2 pixels");
        let alpha_lit_3 = count_bright_pixels_band(rgba3, meta3.target_width, 0, 0, width, 40);
        assert_eq!(
            alpha_lit_3, alpha_lit_1,
            "earlier ALPHA glyphs from rows < 256 must survive 256 -> 512+ growth identically"
        );
        let lower_lit_3 = count_bright_pixels_band(rgba3, meta3.target_width, 0, 40, width, height);
        assert!(
            lower_lit_3 > 100,
            "expected newly rasterized glyphs in lower region after atlas growth, got {lower_lit_3}"
        );

        // Also register a TabIndicator, then verify switch_to_offscreen() clears both surfaces.
        let tab_inst = vec![Instance {
            rect: [1.0, 1.0, 4.0, 40.0],
            radii: [2.0; 4],
            fill: [0.35, 0.70, 1.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.5, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }];
        let _ = host
            .render_tab_indicator(&ctx, win, 0xB001, 6, 42, &tab_inst)
            .expect("render tab");
        assert_eq!(host.window_surface_count(), 2);

        host.switch_to_offscreen();
        assert!(!host.prefers_dmabuf());
        assert_eq!(host.window_surface_count(), 0);
        assert!(
            host.output(DecorationSurfaceId::WindowLabel { window_id: win })
                .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::TabIndicator { window_id: win })
                .is_none()
        );
    }

    #[test]
    fn decoration_host_renders_overview_huds_caches_preserves_on_prune_clears_and_handles_offscreen_reset()
     {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

        // Build CPU-only Rune instances + shared glyph atlas.
        let filter_w = 384_u32;
        let filter_h = 40_u32;
        let empty_w = 344_u32;
        let empty_h = 64_u32;

        let mut rt = Runtime::new(
            LabelTestState {
                text: "FILTER: FIREFOX 2 / 7".to_owned(),
            },
            label_test_view,
            (filter_w as f32, filter_h as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        let filter_instances = rt.instances.clone();

        rt.set_viewport((empty_w as f32, empty_h as f32), 1.0);
        let _ = rt.update_if(|s, tx| {
            s.text = "WORKSPACE 2 — EMPTY".to_owned();
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);
        let empty_instances = rt.instances.clone();
        assert!(rt.text.atlas.rasterized() > 0);

        // 1. Render OverviewFilterBar and verify bright text pixels + cache hit.
        let filter_meta = host
            .render_overview_filter_bar(
                &ctx,
                0xF001,
                filter_w,
                filter_h,
                &filter_instances,
                &rt.text.atlas,
            )
            .expect("render overview filter bar");
        assert!(filter_meta.rendered);
        assert_eq!(
            filter_meta.surface_id,
            DecorationSurfaceId::OverviewFilterBar
        );
        assert_eq!(filter_meta.content_width, filter_w);
        assert_eq!(filter_meta.content_height, filter_h);
        assert_eq!(host.render_count(), 1);
        let filter_rgba = host
            .output(DecorationSurfaceId::OverviewFilterBar)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("filter bar offscreen pixels");
        let filter_lit =
            count_bright_pixels(filter_rgba, filter_meta.target_width, filter_w, filter_h);
        assert!(
            filter_lit > 30,
            "expected bright glyph pixels in overview filter bar, got {filter_lit}"
        );

        let filter_hit = host
            .render_overview_filter_bar(
                &ctx,
                0xF001,
                filter_w,
                filter_h,
                &filter_instances,
                &rt.text.atlas,
            )
            .expect("filter bar cache hit");
        assert!(!filter_hit.rendered);
        assert_eq!(filter_hit.target_generation, filter_meta.target_generation);
        assert_eq!(host.render_count(), 1);

        // 2. Render OverviewEmptyState and verify bright text pixels + cache hit.
        let empty_meta = host
            .render_overview_empty_state(
                &ctx,
                0xE001,
                empty_w,
                empty_h,
                &empty_instances,
                &rt.text.atlas,
            )
            .expect("render overview empty state");
        assert!(empty_meta.rendered);
        assert_eq!(
            empty_meta.surface_id,
            DecorationSurfaceId::OverviewEmptyState
        );
        assert_eq!(host.render_count(), 2);
        let empty_rgba = host
            .output(DecorationSurfaceId::OverviewEmptyState)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("empty state offscreen pixels");
        let empty_lit = count_bright_pixels(empty_rgba, empty_meta.target_width, empty_w, empty_h);
        assert!(
            empty_lit > 30,
            "expected bright glyph pixels in overview empty state, got {empty_lit}"
        );

        let empty_hit = host
            .render_overview_empty_state(
                &ctx,
                0xE001,
                empty_w,
                empty_h,
                &empty_instances,
                &rt.text.atlas,
            )
            .expect("empty state cache hit");
        assert!(!empty_hit.rendered);
        assert_eq!(empty_hit.target_generation, empty_meta.target_generation);
        assert_eq!(host.render_count(), 2);

        // 3. Also render a WindowLabel, then call prune_windows with an EMPTY live set:
        //    WindowLabel must be evicted, while BOTH singleton overview HUDs are preserved!
        let win = WindowId(55);
        let _ = host
            .render_window_label(
                &ctx,
                win,
                0x5555,
                filter_w,
                filter_h,
                &filter_instances,
                &rt.text.atlas,
            )
            .expect("render window label");
        assert_eq!(host.window_surface_count(), 3);

        let empty_live: HashSet<WindowId> = HashSet::new();
        let pruned = host.prune_windows(&empty_live);
        assert_eq!(
            pruned,
            vec![DecorationSurfaceId::WindowLabel { window_id: win }]
        );
        assert_eq!(host.window_surface_count(), 2);
        assert!(
            host.output(DecorationSurfaceId::OverviewFilterBar)
                .is_some()
        );
        assert!(
            host.output(DecorationSurfaceId::OverviewEmptyState)
                .is_some()
        );

        // 4. Re-add WindowLabel, then call clear_overview_huds: removes only the two HUDs and
        //    preserves per-window surfaces; a second call is an empty no-op.
        let _ = host
            .render_window_label(
                &ctx,
                win,
                0x5555,
                filter_w,
                filter_h,
                &filter_instances,
                &rt.text.atlas,
            )
            .expect("re-render window label");
        let cleared_huds = host.clear_overview_huds();
        assert_eq!(
            cleared_huds,
            vec![
                DecorationSurfaceId::OverviewFilterBar,
                DecorationSurfaceId::OverviewEmptyState,
            ]
        );
        assert!(
            host.output(DecorationSurfaceId::OverviewFilterBar)
                .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::OverviewEmptyState)
                .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::WindowLabel { window_id: win })
                .is_some()
        );
        assert!(host.clear_overview_huds().is_empty());

        // 5. Re-render overview HUDs, then verify handle_gpu_reset and switch_to_offscreen drop
        //    them and subsequent offscreen renders re-upload glyphs identically.
        let _ = host
            .render_overview_filter_bar(
                &ctx,
                0xF001,
                filter_w,
                filter_h,
                &filter_instances,
                &rt.text.atlas,
            )
            .expect("re-render filter bar");
        host.handle_gpu_reset(&ctx).expect("gpu reset");
        assert!(
            host.output(DecorationSurfaceId::OverviewFilterBar)
                .is_none()
        );

        let after_reset = host
            .render_overview_filter_bar(
                &ctx,
                0xF001,
                filter_w,
                filter_h,
                &filter_instances,
                &rt.text.atlas,
            )
            .expect("render filter bar after reset");
        assert!(after_reset.rendered);
        let rgba_after_reset = host
            .output(DecorationSurfaceId::OverviewFilterBar)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("pixels after reset");
        assert_eq!(
            count_bright_pixels(
                rgba_after_reset,
                after_reset.target_width,
                filter_w,
                filter_h
            ),
            filter_lit,
            "overview filter bar glyphs must render identically after GPU reset"
        );

        host.switch_to_offscreen();
        assert!(!host.prefers_dmabuf());
        assert!(
            host.output(DecorationSurfaceId::OverviewFilterBar)
                .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::OverviewEmptyState)
                .is_none()
        );

        let after_offscreen = host
            .render_overview_empty_state(
                &ctx,
                0xE001,
                empty_w,
                empty_h,
                &empty_instances,
                &rt.text.atlas,
            )
            .expect("render empty state after switch_to_offscreen");
        assert!(after_offscreen.rendered);
        let rgba_after_offscreen = host
            .output(DecorationSurfaceId::OverviewEmptyState)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("empty state offscreen pixels after switch");
        assert_eq!(
            count_bright_pixels(
                rgba_after_offscreen,
                after_offscreen.target_width,
                empty_w,
                empty_h
            ),
            empty_lit,
            "overview empty state glyphs must render identically after switch_to_offscreen"
        );
    }

    #[test]
    fn window_nine_slice_reuses_target_without_reallocation_or_lru_eviction_and_prunes_cleanly() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

        let make_border_instance = |w: f32, h: f32, blue: f32| {
            vec![Instance {
                rect: [4.0, 4.0, w - 8.0, h - 8.0],
                radii: [8.0; 4],
                fill: [0.0; 4],
                border: [0.25, 0.55, blue, 1.0],
                params: [2.0, KIND_RECT, 0.5, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            }]
        };

        // 1. Seed shared steady-state 9-slice LRU cache so we can verify zero eviction/churn.
        let steady_keys = [0xCAFE_0001_u64, 0xCAFE_0002, 0xCAFE_0003, 0xCAFE_0004];
        for (idx, &key) in steady_keys.iter().enumerate() {
            host.begin_frame();
            let inst = make_border_instance(96.0, 96.0, 0.2 + (idx as f32) * 0.2);
            let (meta, evicted) = host
                .ensure_nine_slice_patch(&ctx, key, 96, 96, &inst, &[])
                .expect("seed steady patch");
            assert!(meta.rendered);
            assert!(evicted.is_empty());
        }
        assert_eq!(host.patch_cache_len(), steady_keys.len());
        let renders_after_seed = host.render_count();

        // 2. Simulate a 40-frame focus spring transition across 40 unique cache_keys with slight
        //    patch-size variation inside the 64px bucket (96..=128px): target_generation must stay
        //    strictly identical (zero VkImage/DMA-BUF reallocation) and shared LRU patches untouched.
        let win1 = WindowId(101);
        let win2 = WindowId(202);
        let mut underlay_gen = None;
        let mut overlay_gen = None;
        let mut last_key = 0_u64;
        let mut last_dim = 0_u32;

        for frame in 0..40_u64 {
            host.begin_frame();
            let dim = 96 + ((frame % 5) as u32) * 8; // 96, 104, 112, 120, 128 -> all bucket to 128
            let blue = (frame as f32) / 39.0;
            let inst = make_border_instance(dim as f32, dim as f32, blue);
            let key_underlay = 0x5000_0000 + frame;
            let key_overlay = 0x6000_0000 + frame;

            let out_u = host
                .render_window_nine_slice(&ctx, win1, 0, key_underlay, dim, dim, &inst, &[])
                .expect("render transient underlay 9-slice");
            assert!(out_u.rendered);
            assert_eq!(
                out_u.surface_id,
                DecorationSurfaceId::WindowNineSlice {
                    window_id: win1,
                    pass_tag: 0,
                }
            );
            assert_eq!(out_u.content_width, dim);
            assert_eq!(out_u.content_height, dim);
            assert_eq!(out_u.target_width, 128);
            assert_eq!(out_u.target_height, 128);
            if let Some(expected) = underlay_gen {
                assert_eq!(
                    out_u.target_generation, expected,
                    "transient underlay 9-slice must reuse the exact same target_generation across frames"
                );
            } else {
                underlay_gen = Some(out_u.target_generation);
            }

            let out_o = host
                .render_window_nine_slice(&ctx, win1, 1, key_overlay, dim, dim, &inst, &[])
                .expect("render transient overlay 9-slice");
            assert!(out_o.rendered);
            assert_eq!(
                out_o.surface_id,
                DecorationSurfaceId::WindowNineSlice {
                    window_id: win1,
                    pass_tag: 1,
                }
            );
            if let Some(expected) = overlay_gen {
                assert_eq!(
                    out_o.target_generation, expected,
                    "transient overlay 9-slice must reuse the exact same target_generation across frames"
                );
            } else {
                overlay_gen = Some(out_o.target_generation);
            }

            last_key = key_underlay;
            last_dim = dim;
        }

        assert_eq!(host.render_count(), renders_after_seed + 80);
        assert_eq!(host.window_surface_count(), 2);
        // Steady-state 9-slice LRU cache must be completely untouched.
        assert_eq!(host.patch_cache_len(), steady_keys.len());
        for &key in &steady_keys {
            assert!(
                host.output(DecorationSurfaceId::NineSlicePatch(key))
                    .is_some(),
                "steady-state 9-slice patch {key:#x} must not be evicted by transient transitions"
            );
        }

        // 3. Repeating the same cache_key & dimensions hits cache with zero GPU draw.
        let count_before_hit = host.render_count();
        let hit_inst = make_border_instance(last_dim as f32, last_dim as f32, 1.0);
        let hit = host
            .render_window_nine_slice(&ctx, win1, 0, last_key, last_dim, last_dim, &hit_inst, &[])
            .expect("cache hit on repeat cache_key");
        assert!(!hit.rendered);
        assert_eq!(hit.target_generation, underlay_gen.expect("underlay gen"));
        assert_eq!(host.render_count(), count_before_hit);
        assert!(
            host.output(DecorationSurfaceId::WindowNineSlice {
                window_id: win1,
                pass_tag: 0,
            })
            .is_some()
        );

        // Same cache_key with different dimensions in the same 64px bucket must re-render in
        // place with updated content_width/content_height and unchanged target_generation.
        let alt_dim = if last_dim == 96 { 128 } else { 96 };
        let alt_inst = make_border_instance(alt_dim as f32, alt_dim as f32, 1.0);
        let resized_same_key = host
            .render_window_nine_slice(&ctx, win1, 0, last_key, alt_dim, alt_dim, &alt_inst, &[])
            .expect("same cache_key with different dimensions inside bucket");
        assert!(resized_same_key.rendered);
        assert_eq!(resized_same_key.content_width, alt_dim);
        assert_eq!(resized_same_key.content_height, alt_dim);
        assert_eq!(resized_same_key.target_width, 128);
        assert_eq!(resized_same_key.target_height, 128);
        assert_eq!(
            resized_same_key.target_generation,
            underlay_gen.expect("underlay gen")
        );
        assert_eq!(host.render_count(), count_before_hit + 1);

        // 4. Add a transient 9-slice surface for win2 and verify prune_windows cleans it up
        //    while keeping win1's surfaces intact.
        let win2_out = host
            .render_window_nine_slice(&ctx, win2, 0, 0x7000_0001, 96, 96, &hit_inst, &[])
            .expect("render win2 transient 9-slice");
        assert!(win2_out.rendered);
        assert_eq!(host.window_surface_count(), 3);

        let live: HashSet<WindowId> = [win1].into_iter().collect();
        let removed = host.prune_windows(&live);
        assert_eq!(
            removed,
            vec![DecorationSurfaceId::WindowNineSlice {
                window_id: win2,
                pass_tag: 0,
            }]
        );
        assert_eq!(host.window_surface_count(), 2);
        assert!(
            host.output(DecorationSurfaceId::WindowNineSlice {
                window_id: win2,
                pass_tag: 0,
            })
            .is_none()
        );
        assert!(
            host.output(DecorationSurfaceId::WindowNineSlice {
                window_id: win1,
                pass_tag: 0,
            })
            .is_some()
        );
        assert!(
            host.output(DecorationSurfaceId::WindowNineSlice {
                window_id: win1,
                pass_tag: 1,
            })
            .is_some()
        );

        // 5. GPU reset, switch_to_offscreen, and clear all drop WindowNineSlice surfaces cleanly.
        host.handle_gpu_reset(&ctx).expect("gpu reset");
        assert_eq!(host.window_surface_count(), 0);
        assert!(
            host.output(DecorationSurfaceId::WindowNineSlice {
                window_id: win1,
                pass_tag: 0,
            })
            .is_none()
        );

        let _ = host
            .render_window_nine_slice(&ctx, win1, 0, 0x8000_0001, 96, 96, &hit_inst, &[])
            .expect("re-render after gpu reset");
        assert_eq!(host.window_surface_count(), 1);
        host.switch_to_offscreen();
        assert_eq!(host.window_surface_count(), 0);
        assert!(
            host.output(DecorationSurfaceId::WindowNineSlice {
                window_id: win1,
                pass_tag: 0,
            })
            .is_none()
        );
    }

    #[test]
    fn decoration_host_internal_texture_mode_renders_caches_and_exposes_sampleable_view() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host =
            DecorationRenderHost::new_internal_texture(&ctx).expect("internal texture deco host");
        assert_eq!(host.target_mode(), crate::PanelTargetMode::InternalTexture);
        assert!(!host.prefers_dmabuf());
        host.begin_frame();

        let instances = vec![Instance {
            rect: [8.0, 8.0, 64.0, 64.0],
            radii: [8.0; 4],
            fill: [0.0; 4],
            border: [0.3, 0.7, 1.0, 1.0],
            params: [2.0, KIND_RECT, 0.5, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }];

        let (meta1, evicted) = host
            .ensure_nine_slice_patch(&ctx, 0xCAFE, 80, 80, &instances, &[])
            .expect("render internal texture patch");
        assert!(meta1.rendered);
        assert!(evicted.is_empty());
        assert_eq!(host.render_count(), 1);
        assert!(
            host.output(meta1.surface_id).is_none(),
            "InternalTexture mode must not perform CPU readback or DMA-BUF export"
        );
        assert!(
            host.sampleable_view(meta1.surface_id).is_some(),
            "InternalTexture mode must expose a directly sampleable wgpu::TextureView"
        );

        // Cache hit must skip GPU rendering completely.
        let (meta2, _) = host
            .ensure_nine_slice_patch(&ctx, 0xCAFE, 80, 80, &instances, &[])
            .expect("cache hit");
        assert!(!meta2.rendered);
        assert_eq!(host.render_count(), 1);

        // Bucketed per-window transient 9-slice also renders, exposes sampleable_view, and caches.
        let win = WindowId(77);
        let wmeta1 = host
            .render_window_nine_slice(&ctx, win, 1, 0xBEEF, 80, 80, &instances, &[])
            .expect("render window 9-slice");
        assert!(wmeta1.rendered);
        assert!(host.sampleable_view(wmeta1.surface_id).is_some());
        let wmeta2 = host
            .render_window_nine_slice(&ctx, win, 1, 0xBEEF, 80, 80, &instances, &[])
            .expect("window 9-slice cache hit");
        assert!(!wmeta2.rendered);

        // GPU_LOST recovery must reject a still-lost context without disturbing cached state,
        // then atomically rebuild and render cleanly on a fresh VulkanHostContext.
        ctx.mark_lost();
        assert!(matches!(
            host.handle_gpu_reset(&ctx),
            Err(crate::GpuError::DeviceLost)
        ));
        assert_eq!(host.patch_cache_len(), 1);
        assert_eq!(host.window_surface_count(), 1);

        let fresh_ctx = VulkanHostContext::new().expect("init fresh VulkanHostContext");
        host.clear();
        host.handle_gpu_reset(&fresh_ctx)
            .expect("rebuild InternalTexture DecorationRenderHost on fresh context");
        assert_eq!(host.patch_cache_len(), 0);
        assert_eq!(host.window_surface_count(), 0);
        assert!(host.sampleable_view(meta1.surface_id).is_none());

        let (rebuilt_meta, _) = host
            .ensure_nine_slice_patch(&fresh_ctx, 0xCAFE, 80, 80, &instances, &[])
            .expect("re-render patch after GPU reset");
        assert!(rebuilt_meta.rendered);
        assert!(host.sampleable_view(rebuilt_meta.surface_id).is_some());
    }

    #[test]
    fn decoration_host_renders_caches_prunes_and_clears_overview_sections_and_card_frames() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

        let hdr_w = 480_u32;
        let hdr_h = 28_u32;
        let card_s = 260_u32;

        let mut rt = Runtime::new(
            LabelTestState {
                text: "WORKSPACE 1".to_owned(),
            },
            label_test_view,
            (hdr_w as f32, hdr_h as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        let hdr_instances = rt.instances.clone();

        rt.set_viewport((card_s as f32, card_s as f32), 1.0);
        let _ = rt.update_if(|s, tx| {
            s.text = "FROZEN".to_owned();
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);
        let card_instances = rt.instances.clone();

        // 1. Render section header + cache hit.
        let hdr1 = host
            .render_overview_section_header(
                &ctx,
                0x5EC1,
                hdr_w,
                hdr_h,
                &hdr_instances,
                &rt.text.atlas,
            )
            .expect("render section header");
        assert!(hdr1.rendered);
        assert_eq!(
            hdr1.surface_id,
            DecorationSurfaceId::OverviewSectionHeader(0x5EC1)
        );
        let hdr1_hit = host
            .render_overview_section_header(
                &ctx,
                0x5EC1,
                hdr_w,
                hdr_h,
                &hdr_instances,
                &rt.text.atlas,
            )
            .expect("section header cache hit");
        assert!(!hdr1_hit.rendered);
        assert_eq!(host.render_count(), 1);

        let _ = host
            .render_overview_section_header(
                &ctx,
                0x5EC2,
                hdr_w,
                hdr_h,
                &hdr_instances,
                &rt.text.atlas,
            )
            .expect("render second section header");

        // 2. Render uniform card frame + reuse same GPU surface across identical cards.
        let card1 = host
            .render_overview_card_frame(
                &ctx,
                0xCA01,
                card_s,
                card_s,
                &card_instances,
                &rt.text.atlas,
            )
            .expect("render card frame");
        assert!(card1.rendered);
        assert_eq!(
            card1.surface_id,
            DecorationSurfaceId::OverviewCardFrame(0xCA01)
        );
        let card1_reuse = host
            .render_overview_card_frame(
                &ctx,
                0xCA01,
                card_s,
                card_s,
                &card_instances,
                &rt.text.atlas,
            )
            .expect("reuse card frame");
        assert!(!card1_reuse.rendered);
        assert_eq!(card1_reuse.target_generation, card1.target_generation);

        let _ = host
            .render_overview_card_frame(
                &ctx,
                0xCA02,
                card_s,
                card_s,
                &card_instances,
                &rt.text.atlas,
            )
            .expect("render second card frame");

        // 2b. Render ghost launcher cards + verify cache hit and second variant.
        let ghost1 = host
            .render_overview_ghost_card(
                &ctx,
                0x6057_0001,
                card_s,
                card_s,
                &card_instances,
                &rt.text.atlas,
            )
            .expect("render ghost card");
        assert!(ghost1.rendered);
        assert_eq!(
            ghost1.surface_id,
            DecorationSurfaceId::OverviewGhostCard(0x6057_0001)
        );
        let ghost1_hit = host
            .render_overview_ghost_card(
                &ctx,
                0x6057_0001,
                card_s,
                card_s,
                &card_instances,
                &rt.text.atlas,
            )
            .expect("reuse ghost card");
        assert!(!ghost1_hit.rendered);
        assert_eq!(ghost1_hit.target_generation, ghost1.target_generation);

        let _ = host
            .render_overview_ghost_card(
                &ctx,
                0x6057_0002,
                card_s,
                card_s,
                &card_instances,
                &rt.text.atlas,
            )
            .expect("render second ghost card");
        assert_eq!(host.window_surface_count(), 6);

        // 3. prune_overview_surfaces drops only unreferenced section headers, card frames, and
        //    ghost cards.
        let keep_headers: HashSet<u64> = [0x5EC1].into_iter().collect();
        let keep_cards: HashSet<u64> = [0xCA01].into_iter().collect();
        let keep_ghosts: HashSet<u64> = [0x6057_0001].into_iter().collect();
        let pruned = host.prune_overview_surfaces(&keep_headers, &keep_cards, &keep_ghosts);
        assert_eq!(pruned.len(), 3);
        assert!(pruned.contains(&DecorationSurfaceId::OverviewSectionHeader(0x5EC2)));
        assert!(pruned.contains(&DecorationSurfaceId::OverviewCardFrame(0xCA02)));
        assert!(pruned.contains(&DecorationSurfaceId::OverviewGhostCard(0x6057_0002)));
        assert_eq!(host.window_surface_count(), 3);
        assert!(
            host.output(DecorationSurfaceId::OverviewSectionHeader(0x5EC1))
                .is_some()
        );
        assert!(
            host.output(DecorationSurfaceId::OverviewCardFrame(0xCA01))
                .is_some()
        );
        assert!(
            host.output(DecorationSurfaceId::OverviewGhostCard(0x6057_0001))
                .is_some()
        );

        // 4. clear_overview_huds drops ALL overview surfaces (headers, card frames, ghost cards,
        //    filter/empty) so closing overview leaks zero VRAM while preserving normal per-window
        //    surfaces.
        let win = WindowId(99);
        let _ = host
            .render_window_label(
                &ctx,
                win,
                0x9999,
                hdr_w,
                hdr_h,
                &hdr_instances,
                &rt.text.atlas,
            )
            .expect("render normal window label");
        let cleared = host.clear_overview_huds();
        assert_eq!(cleared.len(), 3);
        assert!(cleared.contains(&DecorationSurfaceId::OverviewSectionHeader(0x5EC1)));
        assert!(cleared.contains(&DecorationSurfaceId::OverviewCardFrame(0xCA01)));
        assert!(cleared.contains(&DecorationSurfaceId::OverviewGhostCard(0x6057_0001)));
        assert_eq!(host.window_surface_count(), 1);
        assert!(
            host.output(DecorationSurfaceId::WindowLabel { window_id: win })
                .is_some()
        );
    }
}
