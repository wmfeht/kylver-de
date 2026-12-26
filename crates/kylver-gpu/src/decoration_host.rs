// SPDX-License-Identifier: MIT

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
use rune::text::Atlas;
use tracing::{debug, info};

use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{PanelRenderOutput, PanelRenderTarget};
use crate::error::GpuError;
use crate::gradient_ring::{GradientRingDraw, GradientRingPipeline};
use crate::panel_host::PanelTargetMode;

mod atlas;
mod cache;

use atlas::LocalAtlasSync;
use cache::{Draw, SurfaceKey, WindowSurfaceKey};

/// Maximum number of cached 9-slice canonical decoration patches retained in VRAM.
const MAX_PATCH_CACHE_ENTRIES: usize = 64;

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
    /// Singleton in-compositor overview off-screen target strip HUD pill surface.
    OverviewTargetStrip,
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

/// Borrowed payload for rendering an overview HUD text surface on the shared glyph atlas.
pub struct OverviewTextSurface<'a> {
    pub cache_key: u64,
    pub size: (u32, u32),
    pub instances: &'a [Instance],
    pub atlas: &'a Atlas,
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
            WindowSurfaceKey::OverviewTargetStrip,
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
        match SurfaceKey::from(id) {
            SurfaceKey::Patch(key) => self.patches.get(&key)?.output.as_ref(),
            SurfaceKey::Window(key) => self.window_surfaces.get(&key)?.output.as_ref(),
        }
    }

    /// Looks up a directly sampleable `wgpu::TextureView` for `id` on the shared
    /// [`VulkanHostContext`] device (available in [`PanelTargetMode::InternalTexture`] and
    /// DMA-BUF target modes for zero-copy [`crate::SceneCompositor`] compositing).
    #[must_use]
    pub fn sampleable_view(&self, id: DecorationSurfaceId) -> Option<&wgpu::TextureView> {
        let target = match SurfaceKey::from(id) {
            SurfaceKey::Patch(key) => &self.patches.get(&key)?.target,
            SurfaceKey::Window(key) => &self.window_surfaces.get(&key)?.target,
        };
        target.sampleable_view()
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
        self.ensure_patch(
            cache_key,
            &Draw::shapes(ctx, (width, height), instances, gradient_effects),
        )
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
        let draw = Draw::shapes(
            ctx,
            (patch_width, patch_height),
            instances,
            gradient_effects,
        );
        self.render_bucket(
            WindowSurfaceKey::NineSlice {
                window_id,
                pass_tag,
            },
            cache_key,
            &draw,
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
        let draw = Draw::shapes(
            ctx,
            (content_width, content_height),
            instances,
            gradient_effects,
        );
        self.render_bucket(
            WindowSurfaceKey::FullFrame {
                window_id,
                pass_tag,
            },
            cache_key,
            &draw,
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
        let draw = Draw::text(ctx, (content_width, content_height), instances, glyph_atlas);
        self.render_bucket(WindowSurfaceKey::Label { window_id }, cache_key, &draw)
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
        let draw = Draw::shapes(ctx, (content_width, content_height), instances, &[]);
        self.render_bucket(
            WindowSurfaceKey::TabIndicator { window_id },
            cache_key,
            &draw,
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
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(WindowSurfaceKey::OverviewFilterBar, cache_key, &draw)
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
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(WindowSurfaceKey::OverviewEmptyState, cache_key, &draw)
    }

    /// Renders a singleton overview text HUD surface using the shared [`rune::text::Atlas`],
    /// skipping GPU work on `cache_key` hits.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn render_overview_target_strip(
        &mut self,
        ctx: &VulkanHostContext,
        draw: OverviewTextSurface<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let payload = Draw::text(ctx, draw.size, draw.instances, draw.atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewTargetStrip,
            draw.cache_key,
            &payload,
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
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewSectionHeader(cache_key),
            cache_key,
            &draw,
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
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewCardFrame(cache_key),
            cache_key,
            &draw,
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
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewGhostCard(cache_key),
            cache_key,
            &draw,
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
        let draw = Draw {
            ctx,
            width: content_width,
            height: content_height,
            instances,
            gradient_effects,
            glyph_atlas,
        };
        match SurfaceKey::from(surface_id) {
            SurfaceKey::Patch(key) => self.ensure_patch(key, &draw).map(|(meta, _)| meta),
            SurfaceKey::Window(key) => self.render_bucket(key, cache_key, &draw),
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

    fn make_patch_space(&mut self) -> Vec<DecorationSurfaceId> {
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
        evicted
    }

    fn ensure_patch(
        &mut self,
        cache_key: u64,
        draw: &Draw<'_>,
    ) -> Result<(DecorationDrawOutput, Vec<DecorationSurfaceId>), GpuError> {
        draw.validate()?;
        let Draw {
            ctx,
            width,
            height,
            instances,
            ..
        } = *draw;
        if let Some(cached) = self.patches.get_mut(&cache_key).filter(|p| p.matches(draw)) {
            cached.last_used_tick = self.tick;
            return Ok((
                draw.patch_metadata(cache_key, cached.target_generation, false),
                Vec::new(),
            ));
        }

        let evicted = self.make_patch_space();
        let target = DecorationBackingTarget::new(ctx, width, height, self.target_mode)?;
        let generation = self.alloc_generation();
        let output = self.draw_into_target(&target, draw, true)?;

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

        Ok((draw.patch_metadata(cache_key, generation, true), evicted))
    }

    fn render_bucket(
        &mut self,
        key: WindowSurfaceKey,
        cache_key: u64,
        draw: &Draw<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        draw.validate()?;
        let desired = key.target_size(draw);
        if let Some(existing) = self
            .window_surfaces
            .get(&key)
            .filter(|s| !s.needs_resize(draw, desired))
        {
            if existing.matches(cache_key, draw) {
                return Ok(existing.metadata(key, false));
            }
            return self.redraw_bucket(key, cache_key, draw);
        }

        let (desired_w, desired_h) = desired;
        let Draw {
            ctx,
            width: content_width,
            height: content_height,
            ..
        } = *draw;
        let target = DecorationBackingTarget::new(ctx, desired_w, desired_h, self.target_mode)?;
        let generation = self.alloc_generation();
        let output = self.draw_into_target(&target, draw, true)?;
        let surface = BucketedSurface {
            target,
            target_generation: generation,
            output,
            has_rendered: true,
            last_cache_key: Some(cache_key),
            content_width,
            content_height,
            target_width: desired_w,
            target_height: desired_h,
        };
        let meta = surface.metadata(key, true);
        self.window_surfaces.insert(key, surface);
        self.render_count = self.render_count.saturating_add(1);
        Ok(meta)
    }

    fn redraw_bucket(
        &mut self,
        key: WindowSurfaceKey,
        cache_key: u64,
        draw: &Draw<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        // Reuse existing bucketed target in place (zero VkImage allocation / zero FD dup on
        // DMA-BUF or InternalTexture targets!).
        let Some(mut existing) = self.window_surfaces.remove(&key) else {
            unreachable!("checked existing entry above");
        };
        let export_fresh = !existing.target.is_dmabuf() || existing.output.is_none();
        let draw_res = self.draw_into_target(&existing.target, draw, export_fresh);
        match draw_res {
            Ok(maybe_out) => {
                if let Some(out) = maybe_out {
                    existing.output = Some(out);
                }
                existing.has_rendered = true;
                existing.last_cache_key = Some(cache_key);
                existing.content_width = draw.width;
                existing.content_height = draw.height;
                let meta = existing.metadata(key, true);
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
    fn draw_into_target(
        &mut self,
        target: &DecorationBackingTarget,
        draw: &Draw<'_>,
        export_output: bool,
    ) -> Result<Option<PanelRenderOutput>, GpuError> {
        let Draw {
            ctx,
            instances,
            gradient_effects,
            glyph_atlas,
            ..
        } = *draw;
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

#[cfg(test)]
mod tests;
