//! Unified Stage B single-pass Vulkan/`wgpu` scene host, buffer synchronization, frosted-glass
//! backdrop blur scheduling, in-compositor Rune SSD integration, and Direct Scanout evaluation.
//!
//! [`StageBSceneHost`] owns all per-output Stage B GPU caches and pipelines ([`SceneCompositor`],
//! [`BackdropBlurPipeline`], [`DmabufImportCache`], [`ShmTextureCache`],
//! [`SinglePixelTextureCache`], [`AsyncCaptureReadback`], [`SsdSceneBuilder`],
//! [`SsdHoverState`], and [`DirectScanoutStats`]) and encodes an entire compositor frame (dirty
//! `kylver-shell` panels, in-compositor `kylver-ssd` chrome, client surfaces, resize crossfades,
//! scissor-clipped frosted-glass backdrop blur, drop shadows, overlays, and cursor) into a single
//! `wgpu::Queue::submit` batch.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    fs::File,
    io::{Cursor, Read as _},
    os::fd::OwnedFd,
    path::Path,
    time::{Duration, Instant},
};

use kylver_core::{
    Anchor, DecorationStyle, EMPTY_SECTION_PLACEHOLDER_HEIGHT, GradientKind,
    OVERVIEW_FILTER_HUD_INSET, OutputId, OverviewItemId, OverviewSectionKind, Rect,
    SECTION_HEADER_GAP, SECTION_HEADER_HEIGHT, Size, StashSuspendState, TabStripSpec,
    WindowDecorationContext, WindowId, WindowPose,
};
use kylver_gpu::{
    AcquireSyncHandle, AsyncCaptureReadback, BackdropBlurPipeline, BackdropBlurRegion,
    BackdropCacheKey, BackdropContentFingerprint, BlurPassStats, CachedBackdropQuad,
    CaptureBlitReport, CaptureCropRect, CapturePixelFormat, CaptureReadbackResult,
    CaptureSlotTicket, ClientBufferId, ClientDmabufDesc, DecorationDrawOutput,
    DecorationRenderHost, DecorationSurfaceId, DirectScanoutDecision, DirectScanoutFallbackReason,
    DirectScanoutStats, DmabufCaptureBlitter, DmabufImportCache, DmabufPlaneDesc, ExplicitSyncPool,
    ExternalTextureRef, GpuError, GradientRingDraw, ImportedClientTexture, MAX_DMABUF_PLANES,
    MAX_SHADOW_RADIUS_PX, MemfdPanelHost, OutputScanoutCaps, OutputTransform, OverlayBlocker,
    OverlayBlockerKind, PanelId, PhysicalRect, ReleaseSyncHandle, RoundedClipRect,
    ScanoutCandidateSurface, ScanoutDmabufDesc, ScanoutSlot, SceneCompositor, SceneCompositorStats,
    SceneFrame, SceneItem, SceneLoadOp, SceneQuad, SceneQuadFlags, SceneResources, SceneTextureKey,
    ShmPixelFormat, ShmTextureCache, SinglePixelTextureCache, SsdDrawItem, VulkanHostContext,
    backdrop_blur_halo_px, encode_composited_acquire_barriers, encode_composited_release_barriers,
    encode_foreign_queue_acquire, encode_foreign_queue_release, evaluate_direct_scanout,
    fourcc_to_client_format, is_identity_color_matrix, logical_rect_to_physical_transformed,
    select_capture_blit_plan,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole};
use kylver_ssd::{
    CompiledOverviewCardFrame, CompiledOverviewGhostCard, CompiledOverviewHud,
    CompiledOverviewSectionHeader, CompiledPass, CompiledTabIndicator, CompiledWindowLabel,
    DEFAULT_LABEL_HEIGHT, DecorationPass, OverviewCardFrameSpec, OverviewEmptyStateSpec,
    OverviewFilterBarSpec, OverviewGhostCardSpec, OverviewSectionHeaderSpec, RenderMode, SsdEngine,
    SsdMetrics, SsdNegotiationPolicy, SsdSceneBuilder, SsdWindowSpec, WindowLabelSpec,
};
use kylver_tokens::{Rgba, SemanticTokens};
use rune::render::Instance;
use smithay::{
    backend::{
        allocator::Buffer as AllocatorBuffer,
        renderer::utils::{
            Buffer as RendererBuffer, CommitCounter, RendererSurfaceStateUserData,
            with_renderer_surface_state,
        },
    },
    desktop::PopupManager,
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::{
        Resource,
        backend::ObjectId,
        protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
    },
    utils::{IsAlive, Logical, Physical, Point, Rectangle, Transform},
    wayland::{
        compositor::{
            BufferAssignment, RectangleKind, SubsurfaceCachedState, SurfaceAttributes, SurfaceData,
            TraversalAction, with_states, with_surface_tree_downward, with_surface_tree_upward,
        },
        dmabuf::get_dmabuf,
        shm::{BufferData, with_buffer_contents},
        single_pixel_buffer::get_single_pixel_buffer,
    },
};
use tracing::{debug, trace, warn};

use crate::{
    backend::damage::{
        DamageElementKey, OutputDamageTracker, OutputFrameDamagePlan, OutputSceneGlobalState,
        OutputSceneSnapshot, TrackedDamageElement, project_buffer_damage_to_logical,
        project_logical_rect_to_physical,
    },
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    cursor_theme::{CursorThemeCache, ssd_cursor_to_cursor_icon},
    rune_surface::MAX_RUNE_SURFACE_DIMENSION,
    shell_protocol::ShellPanelRecord,
    ssd_input::{SsdCursorIcon, SsdHoverState, build_ssd_window_spec_with_policy},
    state::{
        ContentResizeAnchor, KylverState, compute_resize_anchor_offset, managed_window_metadata,
        resolve_committed_surface_size, surface_content_commit_seq, window_geometry_offset,
    },
    wallpaper::WallpaperRenderer,
    xwayland::ManagedWindow,
};

/// Duration of the Niri-style ease-out crossfade when a client commits a newly resized frame.
pub const RESIZE_CROSSFADE_DURATION: Duration = Duration::from_millis(120);

/// Software pointer cursor sprite width in pixels.
pub const CURSOR_WIDTH: i32 = 16;
/// Software pointer cursor sprite height in pixels.
pub const CURSOR_HEIGHT: i32 = 22;

/// Reserved [`ClientBufferId`] for the software pointer arrow uploaded once into
/// [`ShmTextureCache`]. Client buffer IDs wrap before `u64::MAX - 16`.
const SOFTWARE_CURSOR_BUFFER_ID: ClientBufferId = ClientBufferId(u64::MAX);

/// Two reserved [`ClientBufferId`] slots for Layer 0 decoded wallpaper crossfade textures.
const WALLPAPER_BUFFER_IDS: [ClientBufferId; 2] =
    [ClientBufferId(u64::MAX - 1), ClientBufferId(u64::MAX - 2)];

/// External texture ID reserved for the intermediate backdrop-blur render target when the output
/// target texture lacks [`wgpu::TextureUsages::TEXTURE_BINDING`].
const INTERMEDIATE_SCENE_VIEW_ID: u64 = 1;

/// External texture ID reserved for the frozen-frame screenshot backdrop texture displayed beneath
/// `capture-overlay` while screenshot capture is active.
const FROZEN_CAPTURE_VIEW_ID: u64 = 2;

/// Reserved [`BackdropBlurPipeline`] source ID for `StageBSceneHost`'s internal pooled
/// intermediate blur target. Caller-supplied [`StageBRenderOptions::target_source_key`] values
/// with `source_id == BLUR_INTERMEDIATE_SOURCE_ID` (`u64::MAX`) are filtered out to prevent any
/// bind-group namespace collision.
const BLUR_INTERMEDIATE_SOURCE_ID: u64 = u64::MAX;

/// Semi-transparent backdrop scrim rendered behind managed windows while overview mode is active.
const OVERVIEW_SCRIM_COLOR: [f32; 4] = [0.03, 0.04, 0.06, 0.38];

/// Subtle dim scrim rendered over a parent window that currently has an active `xdg_dialog_v1`
/// modal child raised above it.
const MODAL_PARENT_SCRIM_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 0.25];

/// Peak alpha for the brief compositor visual bell flash overlay.
const VISUAL_BELL_FLASH_MAX_ALPHA: f32 = 0.08;

/// Vertical top margin (px) below the top bar for the overview live-filter bar pill.
const OVERVIEW_FILTER_BAR_TOP_MARGIN: i32 = 16;

/// Alpha for scroll-drag drop-zone preview highlights.
const DROP_PREVIEW_ALPHA: f32 = 0.22;

/// Filtering options controlling which elements are rendered in a Stage B frame pass (live display
/// presentation vs capture-filtered screenshot/recording/screencopy passes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageBRenderOptions {
    /// Whether the pointer cursor (client cursor surface or software arrow sprite) should be drawn.
    pub include_cursor: bool,
    /// When `true`, omits `capture-overlay` and `capture-hud` shell panels so screenshots and
    /// recordings never capture their own chrome.
    pub exclude_capture_ui: bool,
    /// When `Some(id)`, isolates rendering to the specified window (and its popups) without shell
    /// panels or other overlapping windows.
    pub only_window: Option<WindowId>,
    /// Optional stable `(source_id, generation)` key identifying the caller's `target_view` when
    /// it supports `TEXTURE_BINDING` (e.g. a DRM [`kylver_gpu::ScanoutSlot`]), enabling
    /// [`BackdropBlurPipeline::encode_region_backdrop_cached`] to reuse its source `BindGroup`
    /// across steady-state frames with zero allocations.
    ///
    /// Note: `source_id == u64::MAX` is reserved for `StageBSceneHost`'s internal intermediate
    /// blur target and falls back cleanly to an uncached bind group if supplied by a caller.
    pub target_source_key: Option<(u64, u64)>,
}

impl StageBRenderOptions {
    /// Default options for live display presentation (`include_cursor = true`, no filtering).
    #[must_use]
    pub const fn display() -> Self {
        Self {
            include_cursor: true,
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: None,
        }
    }
}

impl Default for StageBRenderOptions {
    fn default() -> Self {
        Self::display()
    }
}

/// Per-output physical/logical geometry, orientation, mirroring, and optional software CTM color
/// matrix passed to [`StageBSceneHost::render_output_frame_into_view`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputRenderTargetSpec {
    /// Stable monotonic output identifier in [`kylver_core::CompositorState`].
    pub output_id: OutputId,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` of this output.
    pub logical_rect: Rect,
    /// Native physical render target dimensions `(width, height)` in pixels.
    pub physical_size: (u32, u32),
    /// Fractional or integer output scale factor (`scale_120 / 120.0`, e.g. `1.0`, `1.25`, `1.5`,
    /// `2.0`).
    pub scale: f32,
    /// Active physical output orientation transform.
    pub transform: OutputTransform,
    /// Optional source output being mirrored onto this output (`None` for independent outputs).
    pub mirror_source: Option<OutputId>,
    /// Optional 3×3 row-major RGB color transformation matrix (Night Light shader fallback when
    /// hardware CRTC `CTM` is unavailable). `None` or identity executes zero extra passes.
    pub color_matrix: Option<[f32; 9]>,
}

impl OutputRenderTargetSpec {
    /// Builds a default unscaled, unrotated `1.0×` target spec for `output_id` at global origin
    /// `(0, 0)` with logical dimensions equal to `physical_size`.
    #[must_use]
    pub const fn unscaled(output_id: OutputId, physical_size: (u32, u32)) -> Self {
        Self {
            output_id,
            logical_rect: Rect::new(0.0, 0.0, physical_size.0 as f32, physical_size.1 as f32),
            physical_size,
            scale: 1.0,
            transform: OutputTransform::Normal,
            mirror_source: None,
            color_matrix: None,
        }
    }

    /// Returns the sanitized fractional output scale clamped to `0.5..=4.0` (falling back to
    /// `1.0` when non-positive or non-finite).
    #[must_use]
    pub fn effective_scale(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale.clamp(0.5, 4.0)
        } else {
            1.0
        }
    }

    /// Returns sanitized output-local logical dimensions `[width, height]`, deriving from
    /// [`Self::physical_size`], [`Self::scale`], and [`Self::transform`] when [`Self::logical_rect`]
    /// has non-positive or non-finite dimensions.
    #[must_use]
    pub fn effective_logical_size(&self) -> [f32; 2] {
        if self.logical_rect.width.is_finite()
            && self.logical_rect.width > 0.0
            && self.logical_rect.height.is_finite()
            && self.logical_rect.height > 0.0
        {
            return [self.logical_rect.width, self.logical_rect.height];
        }
        let scale = self.effective_scale();
        let pw = (self.physical_size.0.max(1) as f32) / scale;
        let ph = (self.physical_size.1.max(1) as f32) / scale;
        if self.transform.swaps_axes() {
            [ph.max(1.0), pw.max(1.0)]
        } else {
            [pw.max(1.0), ph.max(1.0)]
        }
    }
}

/// Aspect-preserving destination viewport inside a mirror target's output-local logical space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MirrorLetterboxTransform {
    /// Uniform scale factor mapping source logical coordinates into target logical coordinates.
    pub scale: f32,
    /// Horizontal centering offset in target logical pixels (`> 0` when pillarboxing).
    pub offset_x: f32,
    /// Vertical centering offset in target logical pixels (`> 0` when letterboxing).
    pub offset_y: f32,
    /// Destination logical rectangle `(offset_x, offset_y, src_w * scale, src_h * scale)` inside
    /// the mirror target.
    pub dst_rect: Rect,
}

/// Computes an aspect-preserving letterbox/pillarbox destination viewport mapping a source output
/// of logical dimensions `source_logical` onto a mirror target of logical dimensions
/// `target_logical`.
#[must_use]
pub fn compute_mirror_letterbox_viewport(
    source_logical: [f32; 2],
    target_logical: [f32; 2],
) -> MirrorLetterboxTransform {
    let sw = if source_logical[0].is_finite() && source_logical[0] > 0.0 {
        source_logical[0]
    } else {
        1.0
    };
    let sh = if source_logical[1].is_finite() && source_logical[1] > 0.0 {
        source_logical[1]
    } else {
        1.0
    };
    let tw = if target_logical[0].is_finite() && target_logical[0] > 0.0 {
        target_logical[0]
    } else {
        sw
    };
    let th = if target_logical[1].is_finite() && target_logical[1] > 0.0 {
        target_logical[1]
    } else {
        sh
    };

    let scale = (tw / sw).min(th / sh);
    let dst_w = sw * scale;
    let dst_h = sh * scale;
    let offset_x = ((tw - dst_w) * 0.5).max(0.0);
    let offset_y = ((th - dst_h) * 0.5).max(0.0);

    MirrorLetterboxTransform {
        scale,
        offset_x,
        offset_y,
        dst_rect: Rect::new(offset_x, offset_y, dst_w, dst_h),
    }
}

/// Per-frame telemetry returned by [`StageBSceneHost::render_frame_into_view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageBFrameReport {
    /// Number of dirty out-of-process `kylver-shell` panels rasterized in this frame.
    pub dirty_panels_encoded: usize,
    /// Number of [`SceneCompositor::encode_pass`] render passes encoded into the command encoder.
    pub scene_passes_encoded: usize,
    /// Cumulative frosted-glass backdrop blur and drop-shadow statistics for this frame.
    pub blur_stats: BlurPassStats,
    /// Scene compositor draw and cache statistics for this frame.
    pub compositor_stats: SceneCompositorStats,
    /// Number of active client DMA-BUF textures bracketed by foreign-queue barriers.
    pub active_dmabuf_count: usize,
    /// Whether an intermediate texture was used because the output target lacked
    /// [`wgpu::TextureUsages::TEXTURE_BINDING`].
    pub used_intermediate_blur_target: bool,
    /// Number of `wgpu::CommandBuffer`s submitted in the frame's `wgpu::Queue::submit` batch
    /// (`1..=3` on the merged scanout/DMA-BUF path: `[pre_barriers?, scene, post_barriers?]`).
    pub submitted_command_buffers: usize,
}

/// Outcome of explicit-sync semaphore signaling recorded on [`StageBExplicitSyncBatch`].
#[derive(Debug, Default)]
pub enum StageBExplicitSyncOutcome {
    /// No release signal semaphore was requested (or explicit sync was inactive).
    #[default]
    NotSignaled,
    /// The staged release semaphore was signaled on the frame submission and exported as a live
    /// Linux `SYNC_FD`.
    SyncFd(OwnedFd),
    /// The staged release semaphore was signaled and Vulkan reported `fd == -1` (already signaled).
    AlreadySignaled,
}

/// Explicit-sync wait/signal semaphore batch attached directly to [`StageBSceneHost`]'s single
/// `wgpu::Queue::submit` call via [`ExplicitSyncPool::submit_wgpu_with_sync`].
///
/// Any unsubmitted handles are automatically cancelled back into `pool` on [`Drop`] so early
/// errors inside frame encoding can never leak pooled `VkSemaphore`s.
pub struct StageBExplicitSyncBatch<'a> {
    /// Pool owning the acquire/release semaphore handles.
    pub pool: &'a mut ExplicitSyncPool,
    /// Client acquire wait semaphores to stage before `wgpu::Queue::submit`.
    pub waits: Vec<AcquireSyncHandle>,
    /// Optional compositor release signal semaphore to stage on `wgpu::Queue::submit`.
    pub signal: Option<ReleaseSyncHandle>,
    /// Output slot populated with the release signaling outcome after submission.
    pub outcome: &'a mut StageBExplicitSyncOutcome,
}

impl StageBExplicitSyncBatch<'_> {
    /// Cancels any unsubmitted acquire/release handles back into `self.pool`.
    pub fn cancel_unsubmitted(&mut self) {
        for handle in self.waits.drain(..) {
            self.pool.cancel_acquire(handle);
        }
        if let Some(handle) = self.signal.take() {
            self.pool.cancel_release(handle);
        }
    }
}

impl Drop for StageBExplicitSyncBatch<'_> {
    fn drop(&mut self) {
        self.cancel_unsubmitted();
    }
}

/// Optional per-output damage tracking hook enabling atomic KMS `FB_DAMAGE_CLIPS` and GPU
/// scissor-clipped partial compositing on scanout swapchain slots.
pub struct StageBDamageHook<'a> {
    /// Per-output damage tracker consulted (read-only during frame encoding) to diff the current
    /// scene snapshot and compute `scanout_damage_clips` + `render_damage_rects`.
    pub tracker: &'a OutputDamageTracker,
    /// Stable swapchain buffer slot key whose tracked `buffer_age` determines GPU render damage.
    pub slot_key: u64,
    /// Output slot populated with the computed [`OutputFrameDamagePlan`] so the caller can attach
    /// `scanout_damage_clips` to KMS and call [`OutputDamageTracker::commit`] only after KMS
    /// submission succeeds.
    pub plan_out: &'a mut Option<OutputFrameDamagePlan>,
}

/// Optional scanout barrier slots, explicit-sync attachments, and per-output damage tracking hook
/// merged into a single [`StageBSceneHost`] frame submission (at most `3` `CommandEncoder`s and
/// `1` `vkQueueSubmit`).
#[derive(Default)]
pub struct StageBScanoutSubmission<'a> {
    /// Scanout slot whose acquire barrier is merged into the single pre-scene barrier
    /// `CommandEncoder` alongside any active client DMA-BUF acquire barriers.
    pub acquire_slot: Option<&'a ScanoutSlot>,
    /// Scanout slot whose release barrier is merged into the single post-scene barrier
    /// `CommandEncoder` alongside any active client DMA-BUF release barriers.
    pub release_slot: Option<&'a ScanoutSlot>,
    /// Optional explicit-sync wait/signal semaphores staged onto `wgpu_hal::vulkan::Queue`.
    pub explicit_sync: Option<StageBExplicitSyncBatch<'a>>,
    /// Optional per-output damage tracking hook for `FB_DAMAGE_CLIPS` and partial scissor
    /// compositing.
    pub damage: Option<StageBDamageHook<'a>>,
}

/// Internal submission hook differentiating legacy pre/post command buffers from merged scanout
/// barrier + explicit-sync submission.
enum StageBSubmitHooks<'a> {
    CommandBuffers {
        pre: Option<wgpu::CommandBuffer>,
        post: Option<wgpu::CommandBuffer>,
    },
    Scanout(StageBScanoutSubmission<'a>),
}

/// Resolved GPU texture metadata for a single committed Wayland surface after
/// [`StageBSceneHost::sync_surface_buffers`].
#[derive(Debug, Clone)]
pub struct ResolvedSurfaceBuffer {
    /// Texture lookup key in [`SceneCompositor`]'s caches.
    pub texture_key: SceneTextureKey,
    /// Stable compositor buffer ID for DMA-BUF / `wl_shm` buffers (`None` for transient
    /// `wp_single_pixel_buffer_v1` buffers cached by color value).
    pub buffer_id: Option<ClientBufferId>,
    /// Backing buffer dimensions in buffer pixels.
    pub buffer_size: (u32, u32),
    /// Logical surface destination dimensions (`wp_viewport` or `buffer_size / buffer_scale`).
    pub surface_size: (i32, i32),
    /// Normalized `[0.0, 1.0]` UV source rectangle (honoring `wp_viewport::set_source`).
    pub src_uv: Rect,
    /// Surface commit counter captured when inspecting `RendererSurfaceState` (`None` on fallback
    /// `SurfaceAttributes` path).
    pub commit: Option<CommitCounter>,
    /// Whether this surface is backed by a zero-copy imported Linux DMA-BUF.
    pub is_dmabuf: bool,
    /// DRM `(fourcc, modifier)` format pair when `is_dmabuf` is `true`.
    pub dmabuf_format: Option<(u32, u64)>,
    /// Buffer orientation transform reported by the Wayland surface.
    pub buffer_transform: OutputTransform,
    /// Whether the surface is fully opaque (opaque pixel format or full-surface opaque region).
    pub is_opaque: bool,
    /// Retained Smithay `Buffer` (`Arc<InnerBuffer>`) handle for zero-copy DMA-BUF surfaces so
    /// resize crossfades keep the previous DMA-BUF alive (delaying `wl_buffer::release`) until the
    /// fade expires.
    held_buffer: Option<RendererBuffer>,
}

/// Snapshot of synchronized client surface textures produced by
/// [`StageBSceneHost::sync_surface_buffers`].
#[derive(Debug, Default)]
pub struct SyncedSurfaceBuffers {
    /// Map from `wl_surface` [`ObjectId`] to its resolved GPU texture metadata.
    pub surfaces: HashMap<ObjectId, ResolvedSurfaceBuffer>,
    /// Deduplicated list of active DMA-BUF [`ClientBufferId`]s referenced this frame for
    /// foreign-queue acquire/release barriers.
    pub active_dmabuf_ids: Vec<ClientBufferId>,
}

impl SyncedSurfaceBuffers {
    /// Looks up the resolved buffer metadata for `surface`, if synchronized.
    #[must_use]
    pub fn get(&self, surface: &WlSurface) -> Option<&ResolvedSurfaceBuffer> {
        self.surfaces.get(&surface.id())
    }
}

struct PooledRenderTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    generation: u64,
}

impl PooledRenderTarget {
    fn new(
        device: &wgpu::Device,
        label: &'static str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        generation: u64,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            texture,
            width,
            height,
            format,
            generation,
        }
    }

    fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

struct FrozenOutputFrame {
    /// Frozen output snapshot without cursor (used as display backdrop beneath `capture-overlay`
    /// and for screenshots with `include_cursor == false`).
    base: PooledRenderTarget,
    /// Optional frozen output snapshot with the freeze-time cursor baked in (used when the user
    /// toggles cursor inclusion ON while in frozen screenshot mode).
    with_cursor: Option<PooledRenderTarget>,
    /// Output scale factor used when rasterizing `base` / `with_cursor`.
    scale: f32,
}

#[derive(Debug, Clone)]
struct StageBWindowSnapshot {
    commit: Option<CommitCounter>,
    committed_size: Size,
    texture_key: SceneTextureKey,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
    held_buffer: Option<RendererBuffer>,
}

#[derive(Debug, Clone)]
struct StageBResizeCrossfade {
    old_texture_key: SceneTextureKey,
    old_surface_size: (i32, i32),
    old_src_uv: Rect,
    old_geo_offset: Point<i32, Logical>,
    _held_buffer: Option<RendererBuffer>,
    started_at: Instant,
    duration: Duration,
}

#[derive(Debug, Clone, Copy)]
struct ActiveCrossfadeDraw {
    texture_key: SceneTextureKey,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
    alpha: f32,
}

#[derive(Debug, Clone)]
struct PendingSsdDraw {
    window_id: WindowId,
    start: usize,
    end: usize,
    content_revision: u64,
}

#[derive(Debug, Clone, Copy)]
struct WindowDecorationPlan {
    client_radii: [f32; 4],
    underlay: Option<(DecorationSurfaceId, RenderMode, u32, u32)>,
    overlay: Option<(DecorationSurfaceId, RenderMode, u32, u32)>,
    label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    tab_indicator: Option<(DecorationSurfaceId, i32, i32, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
struct OverviewSectionRenderPlan {
    header: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    empty_hint: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
}

/// Maximum number of decoded `.desktop` PNG icons retained in the bounded overview ghost icon LRU
/// texture cache.
const MAX_GHOST_ICON_CACHE_ENTRIES: usize = 16;
/// Maximum file size in bytes accepted when decoding a `.desktop` PNG icon file (2 MiB).
const MAX_GHOST_ICON_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum decoded PNG dimension in pixels accepted for a ghost card icon texture.
const MAX_GHOST_ICON_DIMENSION: u32 = 2048;
/// Maximum pixel allocation budget (16 MiB) enforced before decoding a ghost icon PNG.
const MAX_GHOST_ICON_DECODE_ALLOC_BYTES: u64 = 16 * 1024 * 1024;
/// Domain salt mixed into ghost-card underneath label cache keys when hosted alongside ghost card
/// frames in [`DecorationSurfaceId::OverviewGhostCard`].
const GHOST_LABEL_KEY_SALT: u64 = 0x686f_7374_6c61_626c;

enum GhostIconCacheEntry {
    Loaded {
        _texture: wgpu::Texture,
        view: wgpu::TextureView,
        view_id: u64,
        generation: u64,
        width: u32,
        height: u32,
        last_used: u64,
    },
    Unavailable {
        last_used: u64,
    },
}

impl GhostIconCacheEntry {
    fn touch(&mut self, tick: u64) {
        match self {
            Self::Loaded { last_used, .. } | Self::Unavailable { last_used } => *last_used = tick,
        }
    }

    const fn last_used(&self) -> u64 {
        match self {
            Self::Loaded { last_used, .. } | Self::Unavailable { last_used } => *last_used,
        }
    }

    const fn view_id(&self) -> Option<u64> {
        match self {
            Self::Loaded { view_id, .. } => Some(*view_id),
            Self::Unavailable { .. } => None,
        }
    }
}

/// Bounded LRU cache (max 16 entries, `<= 2 MiB` file size cap) decoding `.desktop` PNG icon files
/// into `wgpu::Texture`s for overview ghost launcher cards, silently falling back to vector icons
/// for SVG, missing, oversized, or unreadable files.
#[derive(Default)]
struct GhostIconCache {
    entries: HashMap<String, GhostIconCacheEntry>,
    access_counter: u64,
    next_generation: u64,
}

impl GhostIconCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            access_counter: 0,
            next_generation: 1,
        }
    }

    fn clear(&mut self) -> Vec<u64> {
        let evicted: Vec<u64> = self
            .entries
            .values()
            .filter_map(GhostIconCacheEntry::view_id)
            .collect();
        self.entries.clear();
        evicted
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn loaded_count(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| matches!(entry, GhostIconCacheEntry::Loaded { .. }))
            .count()
    }

    fn external_views(&self) -> impl Iterator<Item = (u64, ExternalTextureRef<'_>)> {
        self.entries.values().filter_map(|entry| match entry {
            GhostIconCacheEntry::Loaded {
                view,
                view_id,
                generation,
                ..
            } => Some((
                *view_id,
                ExternalTextureRef {
                    view,
                    generation: *generation,
                },
            )),
            GhostIconCacheEntry::Unavailable { .. } => None,
        })
    }

    fn external_view_generations(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.entries.values().filter_map(|entry| match entry {
            GhostIconCacheEntry::Loaded {
                view_id,
                generation,
                ..
            } => Some((*view_id, *generation)),
            GhostIconCacheEntry::Unavailable { .. } => None,
        })
    }

    fn get_or_load(
        &mut self,
        ctx: &VulkanHostContext,
        path_str: &str,
        next_view_id: &mut u64,
    ) -> (Option<(u64, u32, u32)>, Vec<u64>) {
        let key = path_str.trim();
        if key.is_empty() {
            return (None, Vec::new());
        }

        self.access_counter = self.access_counter.wrapping_add(1);
        let tick = self.access_counter;

        if let Some(entry) = self.entries.get_mut(key) {
            entry.touch(tick);
            return match entry {
                GhostIconCacheEntry::Loaded {
                    view_id,
                    width,
                    height,
                    ..
                } => (Some((*view_id, *width, *height)), Vec::new()),
                GhostIconCacheEntry::Unavailable { .. } => (None, Vec::new()),
            };
        }

        let evicted = self.evict_if_full();
        let decoded = decode_png_icon_file(Path::new(key));
        match decoded {
            Some((width, height, rgba)) => {
                let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some("kylver-overview-ghost-icon"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                ctx.queue().write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(width.saturating_mul(4)),
                        rows_per_image: Some(height),
                    },
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let view_id = *next_view_id;
                *next_view_id = next_view_id.wrapping_add(1).max(FROZEN_CAPTURE_VIEW_ID + 1);
                let generation = self.next_generation;
                self.next_generation = self.next_generation.wrapping_add(1).max(1);

                self.entries.insert(
                    key.to_owned(),
                    GhostIconCacheEntry::Loaded {
                        _texture: texture,
                        view,
                        view_id,
                        generation,
                        width,
                        height,
                        last_used: tick,
                    },
                );
                (Some((view_id, width, height)), evicted)
            }
            None => {
                self.entries.insert(
                    key.to_owned(),
                    GhostIconCacheEntry::Unavailable { last_used: tick },
                );
                (None, evicted)
            }
        }
    }

    fn evict_if_full(&mut self) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.entries.len() >= MAX_GHOST_ICON_CACHE_ENTRIES {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used())
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key)
                && let Some(view_id) = removed.view_id()
            {
                evicted.push(view_id);
            }
        }
        evicted
    }
}

fn decode_png_icon_file(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("png") {
        return None;
    }
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_GHOST_ICON_FILE_BYTES {
        return None;
    }
    let mut bytes =
        Vec::with_capacity(usize::try_from(meta.len().min(MAX_GHOST_ICON_FILE_BYTES)).unwrap_or(0));
    file.take(MAX_GHOST_ICON_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || (bytes.len() as u64) > MAX_GHOST_ICON_FILE_BYTES {
        return None;
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_GHOST_ICON_DIMENSION);
    limits.max_image_height = Some(MAX_GHOST_ICON_DIMENSION);
    limits.max_alloc = Some(MAX_GHOST_ICON_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 || w > MAX_GHOST_ICON_DIMENSION || h > MAX_GHOST_ICON_DIMENSION {
        return None;
    }
    Some((w, h, rgba.into_raw()))
}

#[derive(Debug, Clone, Copy)]
struct OverviewCardRenderPlan {
    frame: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    ghost_icon_view: Option<(u64, u32, u32)>,
    label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DecorationSyncKey {
    ctx_gen: u64,
    ssd_revision: u64,
    geometry_revision: u64,
    metadata_revision: u64,
    theme_rev: u64,
    animations_enabled: bool,
    out_w: u32,
    out_h: u32,
    outputs_hash: u64,
    live_window_count: usize,
    overview_active: bool,
    overview_selected_hash: u64,
    overview_hovered_hash: u64,
    overview_workspace: u32,
    overview_origin_workspace: u32,
    overview_filter_hash: u64,
    overview_matched_count: usize,
    overview_ghost_count: usize,
    overview_total_count: usize,
    overview_sections_hash: u64,
    overview_cards_hash: u64,
    overview_scroll_x_bits: u32,
    overview_scroll_y_bits: u32,
}

fn fnv1a_mix_u64(hash: &mut u64, value: u64) {
    *hash ^= value;
    *hash = hash.wrapping_mul(0x0100_0000_01b3);
}

fn fnv1a_mix_str(hash: &mut u64, s: &str) {
    fnv1a_mix_u64(hash, s.len() as u64);
    for byte in s.as_bytes() {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn hash_overview_item(item: Option<&OverviewItemId>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    match item {
        None => fnv1a_mix_u64(&mut hash, 0),
        Some(OverviewItemId::Window(id)) => {
            fnv1a_mix_u64(&mut hash, 1);
            fnv1a_mix_u64(&mut hash, id.0);
        }
        Some(OverviewItemId::GhostApp(id)) => {
            fnv1a_mix_u64(&mut hash, 2);
            fnv1a_mix_str(&mut hash, id);
        }
    }
    hash
}

fn fnv1a_hash_str(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in s.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UploadedSoftwareCursor {
    icon: CursorIcon,
    scale_120: u32,
    logical_width: u32,
    logical_height: u32,
    logical_hotspot_x: i32,
    logical_hotspot_y: i32,
}

fn scale_to_scale_120(scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return 120;
    }
    (f64::from(scale) * 120.0).round().clamp(60.0, 480.0) as u32
}

/// Unified Stage B GPU scene host owning all per-output compositing, blur, client import, SSD,
/// Luau decoration rendering, wallpaper crossfading, capture readback, and Direct Scanout state.
pub struct StageBSceneHost {
    /// Single-pass `wgpu` scene compositor with dynamic uniform slab and bind-group cache.
    pub compositor: SceneCompositor,
    /// Lazily allocated scissor-clipped frosted-glass backdrop blur & analytical drop shadow pass.
    pub backdrop_blur: BackdropBlurPipeline,
    /// In-compositor GPU host for Luau decorations (9-slice borders/shadows, gradient rings,
    /// overview label pills, Niri tab strip indicators, and overview filter/empty-state HUDs).
    pub decoration_host: DecorationRenderHost,
    /// Compositor-native async still-image wallpaper decoder and crossfade state machine.
    pub wallpaper: WallpaperRenderer,
    /// Zero-copy imported client DMA-BUF texture cache.
    pub dmabuf_cache: DmabufImportCache,
    /// Uploaded `wl_shm` CPU-backed client texture cache (plus software pointer cursor & wallpaper).
    pub shm_cache: ShmTextureCache,
    /// Bounded 1×1 texture cache for `wp_single_pixel_buffer_v1` surfaces.
    pub single_pixel_cache: SinglePixelTextureCache,
    /// Pooled double-buffered async/sync offscreen capture readback ring.
    pub capture_readback: AsyncCaptureReadback,
    /// Zero-copy GPU-to-DMA-BUF capture blitter (direct copy + WGSL crop/swizzle/opaque shader).
    pub dmabuf_capture_blitter: DmabufCaptureBlitter,
    /// CPU-only Rune Server-Side Decoration (SSD) layout engine & per-window instance cache.
    pub ssd_builder: SsdSceneBuilder,
    /// Pointer hover state over SSD chrome zones (drives hover highlights and cursor feedback).
    pub ssd_hover: SsdHoverState,
    /// Per-output Direct Scanout decision telemetry.
    pub scanout_stats: DirectScanoutStats,

    ssd_negotiation: SsdNegotiationPolicy,
    retired_surface_buffers: HashMap<ObjectId, (ObjectId, ClientBufferId)>,
    shm_commits: HashMap<(ObjectId, ClientBufferId), CommitCounter>,
    surface_commit_revs:
        HashMap<ObjectId, (Option<CommitCounter>, Option<ClientBufferId>, u64, u64)>,
    buffer_commit_revs: HashMap<ClientBufferId, u64>,
    next_surface_content_rev: u64,
    fallback_surfaces: HashMap<ObjectId, ResolvedSurfaceBuffer>,
    window_snapshots: HashMap<WindowId, StageBWindowSnapshot>,
    crossfades: HashMap<WindowId, StageBResizeCrossfade>,
    cursor_theme: CursorThemeCache,
    cursor_generation: u64,
    uploaded_cursor: Option<UploadedSoftwareCursor>,
    wallpaper_slots: [(ClientBufferId, Option<u64>); 2],
    window_decorations: HashMap<WindowId, WindowDecorationPlan>,
    overview_section_plans: Vec<OverviewSectionRenderPlan>,
    overview_card_plans: Vec<OverviewCardRenderPlan>,
    overview_filter_bar: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    overview_empty_state: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    deco_view_ids: HashMap<DecorationSurfaceId, (u64, u64)>,
    deco_content_revs: HashMap<u64, u64>,
    next_deco_content_rev: u64,
    ghost_icon_cache: GhostIconCache,
    next_deco_view_id: u64,
    deco_ctx_generation: u64,
    last_deco_sync_key: Option<DecorationSyncKey>,
    last_wallpaper_sync_key: Option<(u64, u32, u32)>,
    #[cfg(test)]
    pub(crate) deco_sync_full_runs: u64,
    #[cfg(test)]
    pub(crate) wallpaper_sync_runs: u64,
    intermediate_target: Option<PooledRenderTarget>,
    capture_target: Option<PooledRenderTarget>,
    frozen_outputs: HashMap<OutputId, FrozenOutputFrame>,
    next_target_generation: u64,
    cached_theme: Option<(u64, SemanticTokens, SsdMetrics)>,
    ssd_instance_scratch: Vec<Instance>,
    live_ids_scratch: HashSet<WindowId>,
    active_dmabuf_set_scratch: HashSet<ClientBufferId>,
    visited_surfaces_scratch: HashSet<ObjectId>,
    root_surfaces_scratch: Vec<WlSurface>,
    all_surfaces_scratch: Vec<WlSurface>,
    pruned_retired_scratch: Vec<ClientBufferId>,
    scanout_candidates_scratch: Vec<ScanoutCandidateSurface>,
    scanout_blockers_scratch: Vec<OverlayBlocker>,
    scanout_ordered_scratch: Vec<(WindowId, WindowPose)>,
    ordered_windows_scratch: Vec<OrderedVisibleWindow>,
    seen_windows_scratch: HashSet<WindowId>,
    window_ssd_specs_scratch: HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    active_fades_scratch: HashMap<WindowId, ActiveCrossfadeDraw>,
}

impl StageBSceneHost {
    /// Creates a new [`StageBSceneHost`] backed by the shared [`VulkanHostContext`] device.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`, or
    /// [`GpuError::RendererInit`] if initializing [`DecorationRenderHost`] fails.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        let compositor = SceneCompositor::new(ctx)?;
        let decoration_host = DecorationRenderHost::new_internal_texture(ctx)?;
        Ok(Self {
            compositor,
            backdrop_blur: BackdropBlurPipeline::new(),
            decoration_host,
            wallpaper: WallpaperRenderer::new(),
            dmabuf_cache: DmabufImportCache::new(),
            shm_cache: ShmTextureCache::new(),
            single_pixel_cache: SinglePixelTextureCache::new(),
            capture_readback: AsyncCaptureReadback::new(),
            dmabuf_capture_blitter: DmabufCaptureBlitter::new(),
            ssd_builder: SsdSceneBuilder::new(),
            ssd_hover: SsdHoverState::new(),
            scanout_stats: DirectScanoutStats::new(),
            ssd_negotiation: SsdNegotiationPolicy::default(),
            retired_surface_buffers: HashMap::new(),
            shm_commits: HashMap::new(),
            surface_commit_revs: HashMap::new(),
            buffer_commit_revs: HashMap::new(),
            next_surface_content_rev: 1,
            fallback_surfaces: HashMap::new(),
            window_snapshots: HashMap::new(),
            crossfades: HashMap::new(),
            cursor_theme: CursorThemeCache::from_env(),
            cursor_generation: u64::MAX,
            uploaded_cursor: None,
            wallpaper_slots: [
                (WALLPAPER_BUFFER_IDS[0], None),
                (WALLPAPER_BUFFER_IDS[1], None),
            ],
            window_decorations: HashMap::new(),
            overview_section_plans: Vec::new(),
            overview_card_plans: Vec::new(),
            overview_filter_bar: None,
            overview_empty_state: None,
            deco_view_ids: HashMap::new(),
            deco_content_revs: HashMap::new(),
            next_deco_content_rev: 1,
            ghost_icon_cache: GhostIconCache::new(),
            next_deco_view_id: FROZEN_CAPTURE_VIEW_ID + 1,
            deco_ctx_generation: 0,
            last_deco_sync_key: None,
            last_wallpaper_sync_key: None,
            #[cfg(test)]
            deco_sync_full_runs: 0,
            #[cfg(test)]
            wallpaper_sync_runs: 0,
            intermediate_target: None,
            capture_target: None,
            frozen_outputs: HashMap::new(),
            next_target_generation: 1,
            cached_theme: None,
            ssd_instance_scratch: Vec::new(),
            live_ids_scratch: HashSet::new(),
            active_dmabuf_set_scratch: HashSet::new(),
            visited_surfaces_scratch: HashSet::new(),
            root_surfaces_scratch: Vec::new(),
            all_surfaces_scratch: Vec::new(),
            pruned_retired_scratch: Vec::new(),
            scanout_candidates_scratch: Vec::new(),
            scanout_blockers_scratch: Vec::new(),
            scanout_ordered_scratch: Vec::new(),
            ordered_windows_scratch: Vec::new(),
            seen_windows_scratch: HashSet::new(),
            window_ssd_specs_scratch: HashMap::new(),
            active_fades_scratch: HashMap::new(),
        })
    }

    /// Returns the active [`SsdNegotiationPolicy`] used for CSD/SSD decoration resolution.
    #[must_use]
    pub const fn ssd_negotiation(&self) -> SsdNegotiationPolicy {
        self.ssd_negotiation
    }

    /// Updates the [`SsdNegotiationPolicy`] used when building window decorations.
    pub fn set_ssd_negotiation(&mut self, policy: SsdNegotiationPolicy) {
        self.ssd_negotiation = policy;
    }

    /// Returns `true` while any window has an in-flight zero-copy resize texture crossfade.
    #[must_use]
    pub fn has_active_crossfades(&self) -> bool {
        !self.crossfades.is_empty()
    }

    /// Polls and synchronizes the compositor-native desktop wallpaper decoder and crossfade state
    /// against `state`'s active theme tokens and output size.
    ///
    /// Returns `true` if a newly decoded wallpaper or crossfade step requires a redraw.
    pub fn sync_wallpaper(&mut self, state: &KylverState) -> bool {
        let out = state.core.output_size();
        let out_w = u32::try_from(out.width.max(1)).unwrap_or(1);
        let out_h = u32::try_from(out.height.max(1)).unwrap_or(1);
        let snap = state.theme_store.snapshot();
        let sync_key = (snap.revision, out_w, out_h);
        if !self.wallpaper.has_pending_work() && self.last_wallpaper_sync_key == Some(sync_key) {
            return false;
        }
        self.last_wallpaper_sync_key = Some(sync_key);
        #[cfg(test)]
        {
            self.wallpaper_sync_runs = self.wallpaper_sync_runs.saturating_add(1);
        }
        let bg = snap.tokens.surface.base;
        let bg_rgba = [
            (bg.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (bg.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (bg.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            255,
        ];
        let changed = self.wallpaper.sync(
            snap.tokens.wallpaper.as_deref(),
            snap.tokens.wallpaper_fit,
            out_w,
            out_h,
            bg_rgba,
        );
        changed || self.wallpaper.is_animating()
    }

    /// Returns `true` while a wallpaper background decode or crossfade transition is active.
    #[must_use]
    pub fn has_active_wallpaper_animation(&self) -> bool {
        self.wallpaper.is_animating()
    }

    /// Clears all cached Luau decoration plans and external-view bindings (used on `GPU_LOST`).
    pub fn clear_decorations(&mut self) {
        self.window_decorations.clear();
        self.overview_section_plans.clear();
        self.overview_card_plans.clear();
        self.overview_filter_bar = None;
        self.overview_empty_state = None;
        for &(view_id, _) in self.deco_view_ids.values() {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
        self.deco_view_ids.clear();
        self.deco_content_revs.clear();
        for view_id in self.ghost_icon_cache.clear() {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
        self.last_deco_sync_key = None;
    }

    /// Returns the currently planned `(underlay, overlay)` [`DecorationSurfaceId`]s for `win_id`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn window_decoration_surface_ids(
        &self,
        win_id: WindowId,
    ) -> (Option<DecorationSurfaceId>, Option<DecorationSurfaceId>) {
        self.window_decorations
            .get(&win_id)
            .map_or((None, None), |p| {
                (
                    p.underlay.map(|(id, _, _, _)| id),
                    p.overlay.map(|(id, _, _, _)| id),
                )
            })
    }

    /// Returns `true` if `decoration_host` currently retains a live GPU surface for `id`.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn has_decoration_backing(&self, id: DecorationSurfaceId) -> bool {
        self.deco_view_ids.contains_key(&id) && self.decoration_host.sampleable_view(id).is_some()
    }

    /// Synchronizes Luau window decorations (`SsdEngine` -> `DecorationRenderHost`), overview
    /// window label pills, Niri-style tab strip indicators, and overview filter/empty-state HUDs
    /// into Stage B `InternalTexture` surfaces on the shared `VkDevice`.
    ///
    /// Uses an O(1) `DecorationSyncKey` fast-path skip so idle/cursor-only frames execute zero
    /// compilation and zero GPU work. Returns `true` if any GPU decoration surface was newly
    /// rendered or updated.
    pub fn sync_window_decorations(
        &mut self,
        ctx: &VulkanHostContext,
        ctx_gen: u64,
        state: &mut KylverState,
    ) -> bool {
        if ctx.gpu_lost() {
            return false;
        }

        if self.deco_ctx_generation != 0 && self.deco_ctx_generation != ctx_gen {
            if let Err(err) = self.decoration_host.handle_gpu_reset(ctx) {
                warn!(error = %err, "failed to rebuild DecorationRenderHost after GPU reset");
                return false;
            }
            self.clear_decorations();
        }
        self.deco_ctx_generation = ctx_gen;

        let snap = state.theme_store.snapshot();
        let theme_rev = snap.revision ^ state.decoration_registry.revision().rotate_left(32);
        let animations_enabled = snap.tokens.motion.animations_enabled;
        let overview_active = state.core.is_overview_active();
        let overview = state.core.overview();
        let overview_selected = overview.selected;
        let overview_hovered = overview.hovered;
        let overview_workspace = overview.workspace;
        let overview_origin_workspace = overview.origin_workspace.max(1);
        let overview_matched_count = overview.items.len();
        let overview_ghost_count = overview
            .filtered_items
            .iter()
            .filter(|item| item.ghost_app_id().is_some())
            .count();
        let overview_filtered_total = overview.filtered_items.len();
        let overview_total_count = overview.all_items.len();
        let overview_output_id = state.core.focused_output();
        let (out_w, out_h, overview_top_inset, ov_origin_y) = state
            .core
            .output(overview_output_id)
            .map(|out| {
                (
                    out.logical_rect.width.round().max(1.0) as u32,
                    out.logical_rect.height.round().max(1.0) as u32,
                    out.insets.top.max(0),
                    out.logical_rect.y,
                )
            })
            .unwrap_or_else(|| {
                let sz = state.core.output_size();
                (
                    u32::try_from(sz.width.max(1)).unwrap_or(1),
                    u32::try_from(sz.height.max(1)).unwrap_or(1),
                    state.core.top_inset().max(0),
                    0.0,
                )
            });
        let (overview_scroll_x, overview_scroll_y) = if overview_active {
            state.reconciler.overview_scroll_offset()
        } else {
            (0.0, 0.0)
        };

        let mut overview_sections_hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut overview_cards_hash: u64 = 0xcbf2_9ce4_8422_2325;
        if overview_active {
            for sec in &overview.sections {
                fnv1a_mix_str(&mut overview_sections_hash, &sec.label);
                if let Some(ref b) = sec.badge {
                    fnv1a_mix_u64(&mut overview_sections_hash, 1);
                    fnv1a_mix_str(&mut overview_sections_hash, b);
                } else {
                    fnv1a_mix_u64(&mut overview_sections_hash, 0);
                }
                let is_active = matches!(
                    sec.kind,
                    OverviewSectionKind::Workspace {
                        is_active: true,
                        ..
                    }
                );
                fnv1a_mix_u64(
                    &mut overview_sections_hash,
                    u64::from(is_active) | (u64::from(sec.is_empty_placeholder) << 1),
                );
                fnv1a_mix_u64(
                    &mut overview_sections_hash,
                    u64::from(sec.rect.width.to_bits()),
                );
                fnv1a_mix_u64(&mut overview_sections_hash, u64::from(sec.rect.y.to_bits()));
            }
            for card in &overview.cards {
                fnv1a_mix_u64(
                    &mut overview_cards_hash,
                    hash_overview_item(Some(&card.item)),
                );
                fnv1a_mix_u64(
                    &mut overview_cards_hash,
                    u64::from(card.cell_rect.width.to_bits()),
                );
                fnv1a_mix_u64(
                    &mut overview_cards_hash,
                    u64::from(card.cell_rect.x.to_bits()),
                );
                fnv1a_mix_u64(
                    &mut overview_cards_hash,
                    u64::from(card.cell_rect.y.to_bits()),
                );
                let suspend_bits: u64 = match card.suspend_state {
                    StashSuspendState::Active => 0,
                    StashSuspendState::StashedExempt => 1,
                    StashSuspendState::WaylandSuspended => 2,
                    StashSuspendState::ProcessFrozen => 3,
                };
                let flags = u64::from(card.selected)
                    | (u64::from(card.hovered) << 1)
                    | (u64::from(card.stashed) << 2)
                    | (suspend_bits << 3);
                fnv1a_mix_u64(&mut overview_cards_hash, flags);
                if let Some(ref origin) = card.origin_badge {
                    fnv1a_mix_u64(&mut overview_cards_hash, 1);
                    fnv1a_mix_str(&mut overview_cards_hash, origin);
                } else {
                    fnv1a_mix_u64(&mut overview_cards_hash, 0);
                }
            }
        }

        let mut outputs_hash: u64 = 0xcbf2_9ce4_8422_2325;
        for out in state.core.outputs().values() {
            if !out.is_independent() {
                continue;
            }
            fnv1a_mix_u64(&mut outputs_hash, u64::from(out.id.0));
            fnv1a_mix_u64(&mut outputs_hash, u64::from(out.active_workspace));
            fnv1a_mix_u64(
                &mut outputs_hash,
                u64::from(out.logical_rect.width.to_bits()),
            );
            fnv1a_mix_u64(
                &mut outputs_hash,
                state.core.windows_back_to_front_on_output(out.id).len() as u64,
            );
        }

        let mut sync_key = DecorationSyncKey {
            ctx_gen,
            ssd_revision: state.ssd_engine.revision(),
            geometry_revision: state.reconciler.geometry_revision(),
            metadata_revision: state.metadata_revision(),
            theme_rev,
            animations_enabled,
            out_w,
            out_h,
            outputs_hash,
            live_window_count: state.windows.len(),
            overview_active,
            overview_selected_hash: hash_overview_item(overview.selected_item.as_ref()),
            overview_hovered_hash: hash_overview_item(overview.hovered_item.as_ref()),
            overview_workspace,
            overview_origin_workspace,
            overview_filter_hash: fnv1a_hash_str(&overview.filter_query),
            overview_matched_count,
            overview_ghost_count,
            overview_total_count,
            overview_sections_hash,
            overview_cards_hash,
            overview_scroll_x_bits: overview_scroll_x.to_bits(),
            overview_scroll_y_bits: overview_scroll_y.to_bits(),
        };

        if !state.decorations_dirty && self.last_deco_sync_key == Some(sync_key) {
            return false;
        }

        #[cfg(test)]
        {
            self.deco_sync_full_runs += 1;
        }

        let overview_filter_query = overview.filter_query.clone();
        let overview_sections_snapshot = if overview_active {
            overview.sections.clone()
        } else {
            Vec::new()
        };
        let overview_cards_snapshot = if overview_active {
            overview.cards.clone()
        } else {
            Vec::new()
        };
        let overview_card_by_win: HashMap<WindowId, usize> = overview_cards_snapshot
            .iter()
            .enumerate()
            .filter_map(|(idx, card)| card.window_id().map(|id| (id, idx)))
            .collect();

        self.decoration_host.begin_frame();
        let live_ids: HashSet<WindowId> = state
            .windows
            .keys()
            .copied()
            .chain(state.core.window_order().iter().copied())
            .chain(state.core.stashed_window_order().iter().copied())
            .collect();
        for removed in self.decoration_host.prune_windows(&live_ids) {
            self.evict_decoration_view_id(removed);
        }

        struct SyncWindowEntry {
            id: WindowId,
            vis_w: u32,
            vis_h: u32,
            in_overview: bool,
            outgoing: bool,
            title: String,
            app_id: String,
            badge: Option<String>,
            tab_strip: Option<TabStripSpec>,
        }

        let mut seen_ids = HashSet::new();
        let mut entries: Vec<SyncWindowEntry> = state
            .reconciler
            .visible_windows(&state.core)
            .into_iter()
            .filter_map(|entry| {
                let is_active_overview_card = overview_active
                    && entry.in_overview
                    && state.core.overview().items.contains(&entry.id);
                if entry.pose.hidden || (!is_active_overview_card && entry.pose.opacity <= 0.01) {
                    return None;
                }
                let win = state.core.window(entry.id)?;
                seen_ids.insert(entry.id);
                let vis_w = (entry.pose.rect.width * entry.pose.scale).round().max(1.0) as u32;
                let vis_h = (entry.pose.rect.height * entry.pose.scale).round().max(1.0) as u32;
                let (app_id, title) = if overview_active && entry.in_overview {
                    state
                        .windows
                        .get(&entry.id)
                        .map(managed_window_metadata)
                        .unwrap_or_else(|| (win.app_id.clone(), win.title.clone()))
                } else {
                    (String::new(), String::new())
                };
                let badge = if overview_active && entry.in_overview {
                    state.overview_badge_for_window(entry.id)
                } else {
                    None
                };
                let tab_strip = if entry.in_overview {
                    None
                } else {
                    entry.pose.tab_strip.clone()
                };
                Some(SyncWindowEntry {
                    id: entry.id,
                    vis_w,
                    vis_h,
                    in_overview: entry.in_overview,
                    outgoing: entry.outgoing,
                    title,
                    app_id,
                    badge,
                    tab_strip,
                })
            })
            .collect();

        // Also include active windows on all independent secondary outputs so secondary monitors
        // render Luau borders, shadows, labels, and tab strips even though
        // `reconciler.visible_windows` only tracks the focused output's workspace.
        let multi_output = state.core.outputs().len() > 1;
        if multi_output {
            let focused_output = state.core.focused_output();
            let sliding = state.reconciler.is_workspace_sliding();
            let focused_id = state.core.focused_window();
            let grabbed_id = state.core.grabbed_window();
            let drop_target_id = state.core.active_drop_target();

            let independent_outputs: Vec<(OutputId, u32)> = state
                .core
                .outputs()
                .values()
                .filter(|out| out.is_independent())
                .map(|out| (out.id, out.active_workspace))
                .collect();

            for (output_id, active_ws) in independent_outputs {
                if sliding && output_id == focused_output {
                    continue;
                }
                let output_in_overview = overview_active && output_id == focused_output;
                let _ = active_ws;
                let output_wins: Vec<(WindowId, u32, bool, bool, String, String, WindowPose)> =
                    state
                        .core
                        .windows_back_to_front_on_output(output_id)
                        .into_iter()
                        .filter(|win| !seen_ids.contains(&win.id))
                        .map(|win| {
                            let pose = if overview_active && !output_in_overview {
                                state
                                    .core
                                    .pre_overview_pose(win.id)
                                    .cloned()
                                    .unwrap_or_else(|| win.desired_pose.clone())
                            } else {
                                state
                                    .visual_pose(win.id)
                                    .unwrap_or_else(|| win.desired_pose.clone())
                            };
                            (
                                win.id,
                                win.workspace,
                                win.floating,
                                win.fullscreen,
                                win.app_id.clone(),
                                win.title.clone(),
                                pose,
                            )
                        })
                        .collect();
                let window_count = state.core.windows_back_to_front_on_output(output_id).len();

                for (win_id, workspace, floating, fullscreen, win_app_id, win_title, pose) in
                    output_wins
                {
                    if pose.hidden || pose.opacity <= 0.01 {
                        continue;
                    }
                    seen_ids.insert(win_id);

                    let layout_id = state.core.workspace_layout_id(workspace);
                    let xwayland =
                        matches!(state.windows.get(&win_id), Some(ManagedWindow::X11(_)));
                    let deco_ctx = WindowDecorationContext {
                        window_id: win_id,
                        focused: focused_id == Some(win_id),
                        grabbed: grabbed_id == Some(win_id),
                        drop_target: drop_target_id == Some(win_id),
                        floating,
                        fullscreen,
                        urgent: false,
                        xwayland,
                        is_light: snap.tokens.is_light,
                        decoration_style: pose.decorations,
                        layout_id,
                        workspace,
                        window_count,
                        app_id: &win_app_id,
                        title: &win_title,
                        in_overview: output_in_overview,
                        overview_selected: output_in_overview && overview_selected == Some(win_id),
                        overview_hovered: output_in_overview && overview_hovered == Some(win_id),
                        scale: pose.scale,
                        tab_strip: pose.tab_strip.as_ref(),
                    };
                    state.ssd_engine.update_window(
                        &mut state.decoration_registry,
                        &deco_ctx,
                        &snap.tokens,
                        theme_rev,
                    );

                    let vis_w = (pose.rect.width * pose.scale).round().max(1.0) as u32;
                    let vis_h = (pose.rect.height * pose.scale).round().max(1.0) as u32;
                    let (app_id, title) = if output_in_overview {
                        state
                            .windows
                            .get(&win_id)
                            .map(managed_window_metadata)
                            .unwrap_or_else(|| (win_app_id, win_title))
                    } else {
                        (String::new(), String::new())
                    };
                    let badge = if output_in_overview {
                        state.overview_badge_for_window(win_id)
                    } else {
                        None
                    };
                    let tab_strip = if output_in_overview {
                        None
                    } else {
                        pose.tab_strip.clone()
                    };
                    entries.push(SyncWindowEntry {
                        id: win_id,
                        vis_w,
                        vis_h,
                        in_overview: output_in_overview,
                        outgoing: false,
                        title,
                        app_id,
                        badge,
                        tab_strip,
                    });
                }
            }
        }

        let overview_has_filter_bar = overview_active && !overview_filter_query.is_empty();
        let overview_top_hud_inset = if overview_has_filter_bar {
            OVERVIEW_FILTER_HUD_INSET
        } else {
            0.0
        };
        let overview_avail_top = overview_top_inset as f32 + overview_top_hud_inset;
        let out_h_f = out_h as f32;

        let mut updated = false;
        let mut next_plans = HashMap::new();

        for entry in entries {
            let is_transitioning = state
                .ssd_engine
                .is_window_transitioning(entry.id, animations_enabled);
            let compiled = state.ssd_engine.compile_window(
                entry.id,
                entry.vis_w,
                entry.vis_h,
                animations_enabled,
            );

            let underlay = compiled.underlay.as_ref().and_then(|pass| {
                self.sync_single_decoration_pass(
                    ctx,
                    entry.id,
                    pass,
                    is_transitioning,
                    &mut updated,
                )
                .map(|meta| {
                    (
                        meta.surface_id,
                        pass.mode,
                        meta.target_width,
                        meta.target_height,
                    )
                })
            });

            let overlay = compiled.overlay.as_ref().and_then(|pass| {
                self.sync_single_decoration_pass(
                    ctx,
                    entry.id,
                    pass,
                    is_transitioning,
                    &mut updated,
                )
                .map(|meta| {
                    (
                        meta.surface_id,
                        pass.mode,
                        meta.target_width,
                        meta.target_height,
                    )
                })
            });

            let label = if overview_active && entry.in_overview {
                let card_opt = overview_card_by_win
                    .get(&entry.id)
                    .and_then(|&idx| overview_cards_snapshot.get(idx));
                let label_in_viewport = card_opt.is_none_or(|card| {
                    let ly = card.label_rect.y - ov_origin_y - overview_scroll_y;
                    let lh = card.label_rect.height;
                    ly + lh > overview_avail_top && ly < out_h_f
                });
                if label_in_viewport {
                    let label_max_w = card_opt
                        .map(|card| card.cell_rect.width.round().max(1.0) as u32)
                        .unwrap_or(entry.vis_w)
                        .min(out_w)
                        .max(1);
                    let origin_badge = card_opt.and_then(|card| card.origin_badge.clone());
                    let stash_status = card_opt
                        .filter(|card| card.stashed)
                        .map(|card| card.suspend_state);
                    let spec = WindowLabelSpec {
                        window_id: entry.id,
                        title: entry.title,
                        app_id: entry.app_id,
                        badge: entry.badge,
                        origin_badge,
                        stash_status,
                        max_width: label_max_w,
                        height: DEFAULT_LABEL_HEIGHT,
                        selected: !entry.outgoing && overview_selected == Some(entry.id),
                        hovered: !entry.outgoing && overview_hovered == Some(entry.id),
                    };
                    let compiled_label =
                        state
                            .ssd_engine
                            .compile_window_label(&spec, &snap.tokens, theme_rev);
                    self.sync_window_label_pass(
                        ctx,
                        entry.id,
                        &compiled_label,
                        &state.ssd_engine,
                        &mut updated,
                    )
                    .map(|meta| {
                        (
                            meta.surface_id,
                            compiled_label.width,
                            compiled_label.height,
                            meta.target_width,
                            meta.target_height,
                        )
                    })
                } else {
                    None
                }
            } else {
                None
            };

            let tab_indicator = if !entry.in_overview
                && let Some(ref tab_spec) = entry.tab_strip
                && let Some(compiled_tab) = state.ssd_engine.compile_tab_indicator(
                    tab_spec,
                    entry.vis_w,
                    entry.vis_h,
                    &snap.tokens,
                    theme_rev,
                ) {
                self.sync_tab_indicator_pass(ctx, entry.id, &compiled_tab, &mut updated)
                    .map(|meta| {
                        (
                            meta.surface_id,
                            compiled_tab.offset_x,
                            compiled_tab.offset_y,
                            compiled_tab.width,
                            compiled_tab.height,
                            meta.target_width,
                            meta.target_height,
                        )
                    })
            } else {
                None
            };

            next_plans.insert(
                entry.id,
                WindowDecorationPlan {
                    client_radii: compiled.client_radii,
                    underlay,
                    overlay,
                    label,
                    tab_indicator,
                },
            );
        }

        let mut keep_section_keys = HashSet::new();
        let mut keep_card_keys = HashSet::new();
        let mut keep_ghost_keys = HashSet::new();

        if overview_active {
            // Sync visible overview section divider headers and empty-workspace inline hints.
            let mut next_section_plans = Vec::with_capacity(overview_sections_snapshot.len());
            for sec in &overview_sections_snapshot {
                let hy = sec.rect.y - ov_origin_y - overview_scroll_y;
                let hh = sec.rect.height;
                let width_px = sec.rect.width.round().max(1.0) as u32;
                let header = if hy + hh > overview_avail_top && hy < out_h_f {
                    let accent = matches!(
                        sec.kind,
                        OverviewSectionKind::Workspace {
                            is_active: true,
                            ..
                        }
                    );
                    let spec = OverviewSectionHeaderSpec {
                        label: sec.label.clone(),
                        badge: sec.badge.clone(),
                        width: width_px,
                        accent,
                        is_empty_placeholder: sec.is_empty_placeholder,
                    };
                    let compiled_hdr = state.ssd_engine.compile_overview_section_header(
                        &spec,
                        &snap.tokens,
                        theme_rev,
                    );
                    keep_section_keys.insert(compiled_hdr.cache_key);
                    self.sync_overview_section_header_pass(
                        ctx,
                        &compiled_hdr,
                        &state.ssd_engine,
                        &mut updated,
                    )
                    .map(|meta| {
                        (
                            meta.surface_id,
                            compiled_hdr.width,
                            compiled_hdr.height,
                            meta.target_width,
                            meta.target_height,
                        )
                    })
                } else {
                    None
                };

                let empty_hint = if sec.is_empty_placeholder {
                    let hint_y = hy + SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP;
                    if hint_y + EMPTY_SECTION_PLACEHOLDER_HEIGHT > overview_avail_top
                        && hint_y < out_h_f
                    {
                        let compiled_hint = state.ssd_engine.compile_overview_empty_workspace_hint(
                            width_px,
                            &snap.tokens,
                            theme_rev,
                        );
                        keep_section_keys.insert(compiled_hint.cache_key);
                        self.sync_overview_section_header_pass(
                            ctx,
                            &compiled_hint,
                            &state.ssd_engine,
                            &mut updated,
                        )
                        .map(|meta| {
                            (
                                meta.surface_id,
                                compiled_hint.width,
                                compiled_hint.height,
                                meta.target_width,
                                meta.target_height,
                            )
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };

                next_section_plans.push(OverviewSectionRenderPlan { header, empty_hint });
            }
            self.overview_section_plans = next_section_plans;

            // Sync visible uniform square card frames (windows) and ghost launcher cards (desktop
            // apps). Identical card variants reuse a single GPU surface keyed by cache_key.
            let mut next_card_plans = Vec::with_capacity(overview_cards_snapshot.len());
            for card in &overview_cards_snapshot {
                let cy = card.cell_rect.y - ov_origin_y - overview_scroll_y;
                let ch = card.cell_rect.height;
                let visible = cy + ch > overview_avail_top && cy < out_h_f;

                match &card.item {
                    OverviewItemId::Window(win_id) => {
                        let frame = if visible {
                            let spec = OverviewCardFrameSpec {
                                cell_size: card.cell_rect.width.round().max(1.0) as u32,
                                selected: card.selected,
                                hovered: card.hovered,
                                stashed: card.stashed,
                                suspend_state: card.suspend_state,
                            };
                            let compiled_frame = state.ssd_engine.compile_overview_card_frame(
                                &spec,
                                &snap.tokens,
                                theme_rev,
                            );
                            keep_card_keys.insert(compiled_frame.cache_key);
                            self.sync_overview_card_frame_pass(
                                ctx,
                                &compiled_frame,
                                &state.ssd_engine,
                                &mut updated,
                            )
                            .map(|meta| {
                                (
                                    meta.surface_id,
                                    compiled_frame.width,
                                    compiled_frame.height,
                                    meta.target_width,
                                    meta.target_height,
                                )
                            })
                        } else {
                            None
                        };

                        let label = next_plans.get(win_id).and_then(|p| p.label);
                        next_card_plans.push(OverviewCardRenderPlan {
                            frame,
                            ghost_icon_view: None,
                            label,
                        });
                    }
                    OverviewItemId::GhostApp(desktop_id) => {
                        let (frame, ghost_icon_view, label) = if visible {
                            let meta = state.ghost_app_meta(desktop_id);
                            let name = meta
                                .as_ref()
                                .map_or_else(|| desktop_id.clone(), |m| m.name.clone());
                            let app_id = meta
                                .as_ref()
                                .map_or_else(|| desktop_id.clone(), |m| m.app_id.clone());
                            let icon_name = meta
                                .as_ref()
                                .map_or_else(String::new, |m| m.icon_name.clone());
                            let icon_path = meta.as_ref().and_then(|m| m.icon_path.as_deref());

                            let ghost_icon_view = if let Some(path) = icon_path {
                                let (loaded, evicted) = self.ghost_icon_cache.get_or_load(
                                    ctx,
                                    path,
                                    &mut self.next_deco_view_id,
                                );
                                for evicted_view_id in evicted {
                                    let _ = self.compositor.evict_texture(
                                        SceneTextureKey::ExternalView(evicted_view_id),
                                    );
                                }
                                loaded
                            } else {
                                None
                            };

                            let ghost_spec = OverviewGhostCardSpec {
                                cell_size: card.cell_rect.width.round().max(1.0) as u32,
                                app_id,
                                icon_name,
                                name: name.clone(),
                                selected: card.selected,
                                hovered: card.hovered,
                                has_external_icon_texture: ghost_icon_view.is_some(),
                            };
                            let compiled_ghost = state.ssd_engine.compile_overview_ghost_card(
                                &ghost_spec,
                                &snap.tokens,
                                theme_rev,
                            );
                            keep_ghost_keys.insert(compiled_ghost.cache_key);
                            let frame = self
                                .sync_overview_ghost_card_pass(
                                    ctx,
                                    &compiled_ghost,
                                    &state.ssd_engine,
                                    &mut updated,
                                )
                                .map(|meta| {
                                    (
                                        meta.surface_id,
                                        compiled_ghost.width,
                                        compiled_ghost.height,
                                        meta.target_width,
                                        meta.target_height,
                                    )
                                });

                            let label_spec = WindowLabelSpec {
                                window_id: WindowId(0),
                                title: name,
                                app_id: String::new(),
                                badge: None,
                                origin_badge: Some(format!(
                                    "Launch on Workspace {overview_origin_workspace}"
                                )),
                                stash_status: None,
                                max_width: card.label_rect.width.round().max(1.0) as u32,
                                height: card
                                    .label_rect
                                    .height
                                    .round()
                                    .max(DEFAULT_LABEL_HEIGHT as f32)
                                    as u32,
                                selected: card.selected,
                                hovered: card.hovered,
                            };
                            let compiled_label = state.ssd_engine.compile_window_label(
                                &label_spec,
                                &snap.tokens,
                                theme_rev,
                            );
                            let label_surface_key = compiled_label.cache_key ^ GHOST_LABEL_KEY_SALT;
                            keep_ghost_keys.insert(label_surface_key);
                            let label = self
                                .sync_overview_ghost_label_pass(
                                    ctx,
                                    label_surface_key,
                                    &compiled_label,
                                    &state.ssd_engine,
                                    &mut updated,
                                )
                                .map(|meta| {
                                    (
                                        meta.surface_id,
                                        compiled_label.width,
                                        compiled_label.height,
                                        meta.target_width,
                                        meta.target_height,
                                    )
                                });

                            (frame, ghost_icon_view, label)
                        } else {
                            (None, None, None)
                        };

                        next_card_plans.push(OverviewCardRenderPlan {
                            frame,
                            ghost_icon_view,
                            label,
                        });
                    }
                }
            }
            self.overview_card_plans = next_card_plans;

            for removed in self.decoration_host.prune_overview_surfaces(
                &keep_section_keys,
                &keep_card_keys,
                &keep_ghost_keys,
            ) {
                self.evict_decoration_view_id(removed);
            }

            let max_hud_width = out_w.saturating_sub(48).max(1);
            if overview_has_filter_bar {
                let spec = OverviewFilterBarSpec {
                    query: overview_filter_query.clone(),
                    matched_count: overview_matched_count,
                    total_count: overview_total_count,
                    ghost_count: overview_ghost_count,
                    workspace: overview_workspace,
                    max_width: max_hud_width,
                };
                let compiled_bar =
                    state
                        .ssd_engine
                        .compile_overview_filter_bar(&spec, &snap.tokens, theme_rev);
                self.overview_filter_bar = self
                    .sync_overview_hud_pass(
                        ctx,
                        true,
                        &compiled_bar,
                        &state.ssd_engine,
                        &mut updated,
                    )
                    .map(|meta| {
                        (
                            meta.surface_id,
                            compiled_bar.width,
                            compiled_bar.height,
                            meta.target_width,
                            meta.target_height,
                        )
                    });
            } else {
                self.overview_filter_bar = None;
            }

            if overview_has_filter_bar && overview_filtered_total == 0 {
                let spec = OverviewEmptyStateSpec {
                    query: overview_filter_query,
                    workspace: overview_workspace,
                    max_width: max_hud_width,
                };
                let compiled_empty =
                    state
                        .ssd_engine
                        .compile_overview_empty_state(&spec, &snap.tokens, theme_rev);
                self.overview_empty_state = self
                    .sync_overview_hud_pass(
                        ctx,
                        false,
                        &compiled_empty,
                        &state.ssd_engine,
                        &mut updated,
                    )
                    .map(|meta| {
                        (
                            meta.surface_id,
                            compiled_empty.width,
                            compiled_empty.height,
                            meta.target_width,
                            meta.target_height,
                        )
                    });
            } else {
                self.overview_empty_state = None;
            }
        } else {
            for removed in self.decoration_host.clear_overview_huds() {
                self.evict_decoration_view_id(removed);
            }
            self.overview_section_plans.clear();
            self.overview_card_plans.clear();
            self.overview_filter_bar = None;
            self.overview_empty_state = None;
        }

        let stale_ids: Vec<DecorationSurfaceId> = self
            .deco_view_ids
            .keys()
            .copied()
            .filter(|surf_id| match surf_id {
                DecorationSurfaceId::WindowLabel { window_id } => !next_plans
                    .get(window_id)
                    .and_then(|plan| plan.label)
                    .is_some_and(|(id, _, _, _, _)| id == *surf_id),
                DecorationSurfaceId::TabIndicator { window_id } => !next_plans
                    .get(window_id)
                    .and_then(|plan| plan.tab_indicator)
                    .is_some_and(|(id, _, _, _, _, _, _)| id == *surf_id),
                DecorationSurfaceId::OverviewFilterBar => !self
                    .overview_filter_bar
                    .is_some_and(|(id, _, _, _, _)| id == *surf_id),
                DecorationSurfaceId::OverviewEmptyState => !self
                    .overview_empty_state
                    .is_some_and(|(id, _, _, _, _)| id == *surf_id),
                DecorationSurfaceId::OverviewSectionHeader(key) => {
                    !overview_active || !keep_section_keys.contains(key)
                }
                DecorationSurfaceId::OverviewCardFrame(key) => {
                    !overview_active || !keep_card_keys.contains(key)
                }
                DecorationSurfaceId::OverviewGhostCard(key) => {
                    !overview_active || !keep_ghost_keys.contains(key)
                }
                DecorationSurfaceId::NineSlicePatch(_)
                | DecorationSurfaceId::WindowNineSlice { .. }
                | DecorationSurfaceId::WindowFullFrame { .. } => {
                    self.decoration_host.sampleable_view(*surf_id).is_none()
                }
            })
            .collect();
        for stale in stale_ids {
            self.evict_decoration_view_id(stale);
        }

        self.window_decorations = next_plans;
        sync_key.ssd_revision = state.ssd_engine.revision();
        self.last_deco_sync_key = (!state.decorations_dirty).then_some(sync_key);
        updated
    }

    fn register_decoration_output(&mut self, meta: DecorationDrawOutput, updated: &mut bool) {
        if meta.rendered {
            *updated = true;
        }
        let next_id = &mut self.next_deco_view_id;
        let mut inserted_new = false;
        let entry = self
            .deco_view_ids
            .entry(meta.surface_id)
            .or_insert_with(|| {
                inserted_new = true;
                let id = *next_id;
                *next_id = next_id.wrapping_add(1).max(FROZEN_CAPTURE_VIEW_ID + 1);
                (id, meta.target_generation)
            });
        let view_id = entry.0;
        let gen_changed = entry.1 != meta.target_generation;
        entry.1 = meta.target_generation;
        if inserted_new || meta.rendered || gen_changed {
            let rev = self.next_deco_content_rev;
            self.next_deco_content_rev = self.next_deco_content_rev.wrapping_add(1).max(1);
            self.deco_content_revs.insert(view_id, rev);
        }
    }

    fn evict_decoration_view_id(&mut self, id: DecorationSurfaceId) {
        if let Some((view_id, _)) = self.deco_view_ids.remove(&id) {
            self.deco_content_revs.remove(&view_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
    }

    fn sync_single_decoration_pass(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        pass: &CompiledPass,
        is_transitioning: bool,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let gradient_draws: Vec<GradientRingDraw> = pass
            .gradient_effects
            .iter()
            .map(|eff| GradientRingDraw {
                rect: eff.rect,
                radii: eff.radii,
                widths: eff.widths,
                is_conic: eff.kind == GradientKind::Conic,
                angle_rad: eff.angle_rad,
                stop_count: eff.stop_count,
                stops: eff.stops,
            })
            .collect();

        let pass_tag = match pass.pass {
            DecorationPass::Underlay => 0_u8,
            DecorationPass::Overlay => 1_u8,
        };

        let meta = match pass.mode {
            RenderMode::NineSlice {
                patch_width,
                patch_height,
                cache_key,
                ..
            } if is_transitioning => match self.decoration_host.render_window_nine_slice(
                ctx,
                window_id,
                pass_tag,
                cache_key,
                patch_width,
                patch_height,
                &pass.instances,
                &gradient_draws,
            ) {
                Ok(meta) => meta,
                Err(err) => {
                    warn!(error = %err, "failed to render transient per-window 9-slice Rune decoration");
                    return None;
                }
            },
            RenderMode::NineSlice {
                patch_width,
                patch_height,
                cache_key,
                ..
            } => match self.decoration_host.ensure_nine_slice_patch(
                ctx,
                cache_key,
                patch_width,
                patch_height,
                &pass.instances,
                &gradient_draws,
            ) {
                Ok((meta, evicted)) => {
                    for id in evicted {
                        self.evict_decoration_view_id(id);
                    }
                    meta
                }
                Err(err) => {
                    warn!(error = %err, "failed to render 9-slice Rune decoration patch");
                    return None;
                }
            },
            RenderMode::FullFrame {
                width,
                height,
                cache_key,
                ..
            } => match self.decoration_host.render_window_full_frame(
                ctx,
                window_id,
                pass_tag,
                cache_key,
                width,
                height,
                &pass.instances,
                &gradient_draws,
            ) {
                Ok(meta) => meta,
                Err(err) => {
                    warn!(error = %err, "failed to render full-frame Rune window decoration");
                    return None;
                }
            },
        };

        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_window_label_pass(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        compiled: &CompiledWindowLabel,
        ssd_engine: &SsdEngine,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match self.decoration_host.render_window_label(
            ctx,
            window_id,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render overview Rune window label pill");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_tab_indicator_pass(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        compiled: &CompiledTabIndicator,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match self.decoration_host.render_tab_indicator(
            ctx,
            window_id,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render Rune tab strip indicator");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_overview_hud_pass(
        &mut self,
        ctx: &VulkanHostContext,
        is_filter_bar: bool,
        compiled: &CompiledOverviewHud,
        ssd_engine: &SsdEngine,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let res = if is_filter_bar {
            self.decoration_host.render_overview_filter_bar(
                ctx,
                compiled.cache_key,
                compiled.width,
                compiled.height,
                &compiled.instances,
                ssd_engine.glyph_atlas(),
            )
        } else {
            self.decoration_host.render_overview_empty_state(
                ctx,
                compiled.cache_key,
                compiled.width,
                compiled.height,
                &compiled.instances,
                ssd_engine.glyph_atlas(),
            )
        };
        let meta = match res {
            Ok(meta) => meta,
            Err(err) => {
                let kind = if is_filter_bar {
                    "overview filter bar"
                } else {
                    "overview empty-state"
                };
                warn!(error = %err, "failed to render {kind} Rune HUD pill");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_overview_section_header_pass(
        &mut self,
        ctx: &VulkanHostContext,
        compiled: &CompiledOverviewSectionHeader,
        ssd_engine: &SsdEngine,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match self.decoration_host.render_overview_section_header(
            ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render overview section header Rune surface");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_overview_card_frame_pass(
        &mut self,
        ctx: &VulkanHostContext,
        compiled: &CompiledOverviewCardFrame,
        ssd_engine: &SsdEngine,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match self.decoration_host.render_overview_card_frame(
            ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render overview card frame Rune surface");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_overview_ghost_card_pass(
        &mut self,
        ctx: &VulkanHostContext,
        compiled: &CompiledOverviewGhostCard,
        ssd_engine: &SsdEngine,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match self.decoration_host.render_overview_ghost_card(
            ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render overview ghost card Rune surface");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_overview_ghost_label_pass(
        &mut self,
        ctx: &VulkanHostContext,
        surface_key: u64,
        compiled: &CompiledWindowLabel,
        ssd_engine: &SsdEngine,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match self.decoration_host.render_overview_ghost_card(
            ctx,
            surface_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render overview ghost card label Rune surface");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn upload_active_wallpaper_layers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
    ) -> Vec<(ClientBufferId, f32)> {
        let _ = self.sync_wallpaper(state);
        let layers = self.wallpaper.active_layers();
        if layers.is_empty() {
            return Vec::new();
        }
        let active_gens: [Option<u64>; 2] = [
            layers.first().map(|l| l.generation),
            layers.get(1).map(|l| l.generation),
        ];
        let mut draws = Vec::with_capacity(layers.len());
        for layer in &layers {
            let slot_idx = if let Some(idx) = self
                .wallpaper_slots
                .iter()
                .position(|&(_, cached)| cached == Some(layer.generation))
            {
                idx
            } else {
                // Pick an unused slot (or one whose generation is no longer active).
                let idx = self
                    .wallpaper_slots
                    .iter()
                    .position(|&(_, cached)| cached.is_none_or(|g| !active_gens.contains(&Some(g))))
                    .unwrap_or(0);
                let buf_id = self.wallpaper_slots[idx].0;
                if let Err(err) = self.shm_cache.upload_full(
                    ctx,
                    buf_id,
                    layer.width,
                    layer.height,
                    layer.width.saturating_mul(4),
                    ShmPixelFormat::Abgr8888,
                    layer.rgba,
                ) {
                    warn!(error = %err, "failed to upload decoded wallpaper RGBA8 texture");
                    continue;
                }
                self.wallpaper_slots[idx].1 = Some(layer.generation);
                idx
            };
            draws.push((self.wallpaper_slots[slot_idx].0, layer.alpha));
        }
        draws
    }

    /// Records a runtime Direct Scanout fallback (e.g. KMS framebuffer export failure, atomic
    /// `IN_FENCE_FD` export failure, or DRM pageflip rejection) so [`Self::scanout_stats`]
    /// accurately reflects that the current frame fell back to GPU compositing.
    ///
    /// If the most recently recorded decision from [`Self::evaluate_output_scanout`] was
    /// [`DirectScanoutDecision::DirectScanout`], this reclassifies that frame in-place without
    /// double-counting `total_frames`; otherwise it appends a new `Composite { reason }` entry.
    pub fn record_direct_scanout_fallback(&mut self, reason: DirectScanoutFallbackReason) {
        if self.scanout_stats.is_currently_scanning_out() {
            self.scanout_stats.scanout_frames = self.scanout_stats.scanout_frames.saturating_sub(1);
            self.scanout_stats.composite_frames =
                self.scanout_stats.composite_frames.saturating_add(1);
            self.scanout_stats.last_decision = Some(DirectScanoutDecision::Composite { reason });
        } else {
            self.scanout_stats
                .record(DirectScanoutDecision::Composite { reason });
        }
    }

    /// Evicts the specified [`ClientBufferId`]s from [`DmabufImportCache`], [`ShmTextureCache`],
    /// and [`SceneCompositor`]'s bind-group cache, dropping any crossfade referencing them.
    pub fn evict_client_buffers(&mut self, ids: &[ClientBufferId]) {
        if ids.is_empty() {
            return;
        }
        let id_set: HashSet<ClientBufferId> = ids.iter().copied().collect();
        for &id in ids {
            let _ = self.dmabuf_cache.evict(id);
            let _ = self.shm_cache.evict(id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ClientBuffer(id));
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShmBuffer(id));
        }
        self.retired_surface_buffers
            .retain(|_, (_, cid)| !id_set.contains(cid));
        self.shm_commits.retain(|(_, cid), _| !id_set.contains(cid));
        self.buffer_commit_revs
            .retain(|cid, _| !id_set.contains(cid));
        self.fallback_surfaces
            .retain(|_, res| res.buffer_id.is_none_or(|cid| !id_set.contains(&cid)));
        self.crossfades
            .retain(|_, fade| match fade.old_texture_key {
                SceneTextureKey::ClientBuffer(id) | SceneTextureKey::ShmBuffer(id) => {
                    !id_set.contains(&id)
                }
                _ => true,
            });
        self.window_snapshots
            .retain(|_, snap| match snap.texture_key {
                SceneTextureKey::ClientBuffer(id) | SceneTextureKey::ShmBuffer(id) => {
                    !id_set.contains(&id)
                }
                _ => true,
            });
    }

    /// Synchronizes committed Wayland client buffers (DMA-BUF, `wl_shm`, and
    /// `wp_single_pixel_buffer_v1`) across all live managed windows, subsurfaces, `xdg_popup`s,
    /// XWayland override-redirect windows, drag-and-drop icons, and client cursor surfaces.
    ///
    /// Uses [`KylverState`]'s unified [`ClientBufferId`] namespace so destroyed `wl_buffer` IDs
    /// drained from [`KylverState::take_evicted_client_buffers`] can be passed directly into
    /// [`Self::evict_client_buffers`].
    ///
    /// Returns a [`SyncedSurfaceBuffers`] map of resolved [`SceneTextureKey`]s plus the
    /// deduplicated list of active DMA-BUF [`ClientBufferId`]s requiring Vulkan foreign-queue
    /// acquire/release barriers around the scene pass.
    pub fn sync_surface_buffers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
    ) -> SyncedSurfaceBuffers {
        self.sync_surface_buffers_with_extra(ctx, state, None)
    }

    fn sync_surface_buffers_with_extra(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        extra_window: Option<WindowId>,
    ) -> SyncedSurfaceBuffers {
        let mut synced = SyncedSurfaceBuffers::default();
        let mut active_dmabuf_set = std::mem::take(&mut self.active_dmabuf_set_scratch);
        let mut visited_surfaces = std::mem::take(&mut self.visited_surfaces_scratch);
        let mut root_surfaces = std::mem::take(&mut self.root_surfaces_scratch);
        let mut all_surfaces = std::mem::take(&mut self.all_surfaces_scratch);
        let mut pruned_retired_ids = std::mem::take(&mut self.pruned_retired_scratch);

        active_dmabuf_set.clear();
        visited_surfaces.clear();
        root_surfaces.clear();
        all_surfaces.clear();
        pruned_retired_ids.clear();

        // Sync ALL live managed windows (including off-workspace and stashed windows) so last-
        // committed DMA-BUF / SHM GPU textures are never evicted merely because a window moved
        // off-workspace or entered Stash, and remain ready on frame 0 when global `Mod+O` opens.
        for managed in state.windows.values() {
            if let Some(surface) = managed.wl_surface() {
                root_surfaces.push(surface);
            }
            if let ManagedWindow::Wayland(toplevel) = managed {
                for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                    root_surfaces.push(popup.wl_surface().clone());
                }
            }
        }

        if let Some(extra_id) = extra_window
            && let Some(managed) = state.windows.get(&extra_id)
        {
            if let Some(surface) = managed.wl_surface() {
                root_surfaces.push(surface);
            }
            if let ManagedWindow::Wayland(toplevel) = managed {
                for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                    root_surfaces.push(popup.wl_surface().clone());
                }
            }
        }

        for or_win in &state.override_redirect_windows {
            if or_win.alive()
                && let Some(surface) = or_win.wl_surface()
            {
                root_surfaces.push(surface);
            }
        }

        if let Some(ref dnd_icon) = state.dnd_icon
            && dnd_icon.surface.alive()
        {
            root_surfaces.push(dnd_icon.surface.clone());
        }

        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && cursor_surface.alive()
        {
            root_surfaces.push(cursor_surface.clone());
        }

        // Expand every root surface into its full subsurface tree and sync each unique surface.
        for root in root_surfaces.drain(..) {
            with_surface_tree_downward(
                &root,
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |surf, _, ()| {
                    if visited_surfaces.insert(surf.id()) {
                        all_surfaces.push(surf.clone());
                    }
                },
                |_, _, ()| true,
            );
        }

        for surface in &all_surfaces {
            if let Some(resolved) = self.sync_single_surface(ctx, state, surface) {
                if resolved.is_dmabuf
                    && let Some(buf_id) = resolved.buffer_id
                    && active_dmabuf_set.insert(buf_id)
                {
                    synced.active_dmabuf_ids.push(buf_id);
                }
                synced.surfaces.insert(surface.id(), resolved);
            }
        }
        all_surfaces.clear();

        self.sync_ime_popup_surfaces(
            ctx,
            state,
            &mut synced,
            &mut visited_surfaces,
            &mut active_dmabuf_set,
            &mut all_surfaces,
        );

        // Prune retired commit-then-destroy buffers, SHM commits, and fallback tracking for
        // surfaces that are no longer live, evicting their GPU textures cleanly.
        self.retired_surface_buffers.retain(|surf_id, (_, cid)| {
            if visited_surfaces.contains(surf_id) {
                true
            } else {
                pruned_retired_ids.push(*cid);
                false
            }
        });
        if !pruned_retired_ids.is_empty() {
            self.evict_client_buffers(&pruned_retired_ids);
            pruned_retired_ids.clear();
        }
        self.shm_commits
            .retain(|(surf_id, _), _| visited_surfaces.contains(surf_id));
        self.surface_commit_revs
            .retain(|surf_id, _| visited_surfaces.contains(surf_id));
        self.fallback_surfaces
            .retain(|surf_id, _| visited_surfaces.contains(surf_id));

        visited_surfaces.clear();
        active_dmabuf_set.clear();
        self.active_dmabuf_set_scratch = active_dmabuf_set;
        self.visited_surfaces_scratch = visited_surfaces;
        self.root_surfaces_scratch = root_surfaces;
        self.all_surfaces_scratch = all_surfaces;
        self.pruned_retired_scratch = pruned_retired_ids;

        synced
    }

    /// Uploads active `zwp_input_method_v2` candidate popup surfaces (and their subsurface trees)
    /// into [`Self::shm_cache`], [`Self::dmabuf_cache`], or [`Self::single_pixel_cache`].
    ///
    /// Strictly skipped while `state.core.is_locked()` is `true` so pre-lock IME candidate buffers
    /// are never uploaded or exposed on locked frames.
    fn sync_ime_popup_surfaces(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        synced: &mut SyncedSurfaceBuffers,
        visited_surfaces: &mut HashSet<ObjectId>,
        active_dmabuf_set: &mut HashSet<ClientBufferId>,
        ime_surfaces_scratch: &mut Vec<WlSurface>,
    ) {
        if state.core.is_locked() {
            return;
        }
        ime_surfaces_scratch.clear();
        for popup in state.ime.visible_popups() {
            with_surface_tree_downward(
                popup.surface.wl_surface(),
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |surf, _, ()| {
                    if visited_surfaces.insert(surf.id()) {
                        ime_surfaces_scratch.push(surf.clone());
                    }
                },
                |_, _, ()| true,
            );
        }
        for surface in ime_surfaces_scratch.iter() {
            if let Some(resolved) = self.sync_single_surface(ctx, state, surface) {
                if resolved.is_dmabuf
                    && let Some(buf_id) = resolved.buffer_id
                    && active_dmabuf_set.insert(buf_id)
                {
                    synced.active_dmabuf_ids.push(buf_id);
                }
                synced.surfaces.insert(surface.id(), resolved);
            }
        }
        ime_surfaces_scratch.clear();
    }

    /// Evaluates whether the active output can engage zero-copy Direct Scanout on this frame,
    /// updating [`Self::scanout_stats`] with the resulting [`DirectScanoutDecision`].
    pub fn evaluate_output_scanout(
        &mut self,
        state: &KylverState,
        caps: &OutputScanoutCaps,
    ) -> DirectScanoutDecision {
        let output_id = state.core.focused_output();
        let logical_rect = state
            .core
            .output(output_id)
            .map(|o| o.logical_rect)
            .unwrap_or_else(|| {
                let scale = if caps.scale.is_finite() && caps.scale > 0.0 {
                    caps.scale
                } else {
                    1.0
                };
                let w = (caps.output_size.width.max(1) as f32) / scale;
                let h = (caps.output_size.height.max(1) as f32) / scale;
                if caps.transform.swaps_axes() {
                    Rect::new(0.0, 0.0, h, w)
                } else {
                    Rect::new(0.0, 0.0, w, h)
                }
            });
        self.evaluate_output_scanout_for_output(state, output_id, logical_rect, caps)
    }

    /// Evaluates whether output `output_id` (occupying global logical rectangle `logical_rect`)
    /// can engage zero-copy Direct Scanout on this frame, mapping output-local candidates and
    /// overlay blockers through `caps.scale` and `caps.transform` and honoring
    /// `caps.has_ctm_color_override`.
    pub fn evaluate_output_scanout_for_output(
        &mut self,
        state: &KylverState,
        output_id: OutputId,
        logical_rect: Rect,
        caps: &OutputScanoutCaps,
    ) -> DirectScanoutDecision {
        if state.core.is_locked() {
            let decision = DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::SessionLocked,
            };
            self.scanout_stats.record(decision);
            return decision;
        }

        self.scanout_candidates_scratch.clear();
        self.scanout_blockers_scratch.clear();
        self.scanout_ordered_scratch.clear();

        let core_output = state.core.output(output_id);
        let multi_output = state.core.outputs().len() > 1;
        let has_fullscreen = if core_output.is_some() {
            state.core.has_fullscreen_on_output(output_id)
        } else {
            state.core.has_active_fullscreen()
        };
        let origin_x = logical_rect.x;
        let origin_y = logical_rect.y;

        // 1. Capture & global interactive drag/crossfade blockers.
        if state.capture.has_work_due()
            || state.capture.is_frozen()
            || self.has_frozen_frames()
            || state.capture.is_recording()
            || state.has_active_image_copy_captures()
            || state.image_capture.has_in_flight_frames()
        {
            self.scanout_blockers_scratch.push(OverlayBlocker {
                kind: OverlayBlockerKind::CaptureInProgress,
                rect: caps.output_rect(),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        if state.core.active_grab().is_some()
            || self.has_active_crossfades()
            || state.core.is_overview_active()
            || state.reconciler.is_workspace_sliding()
        {
            self.scanout_blockers_scratch.push(OverlayBlocker {
                kind: OverlayBlockerKind::ActiveDragOrCrossfade,
                rect: Rect::default(),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        // 2. Obstructing visible shell panels (layers above managed windows), transformed into
        //    physical output coordinates to match `caps.output_size`, `caps.scale`, and
        //    `caps.transform`.
        for panel in state.shell.visible_panels_front_to_back() {
            if !panel_belongs_to_output(panel, state, output_id, core_output, multi_output) {
                continue;
            }
            let hidden_by_fullscreen =
                has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
            let behind_windows = matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom);
            if hidden_by_fullscreen || behind_windows {
                continue;
            }
            let kind = match panel.panel_key.as_str() {
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY => {
                    OverlayBlockerKind::CaptureOverlay
                }
                _ => match panel.role {
                    PanelRole::Notification => OverlayBlockerKind::NotificationToast,
                    PanelRole::Hud => OverlayBlockerKind::HudOrOsd,
                    PanelRole::Modal => OverlayBlockerKind::BackdropScrim,
                    _ => OverlayBlockerKind::ShellPanel,
                },
            };
            // Visible Rune shell panels composite at full quad alpha (1.0) so foreground
            // text/icons/scrim stay rendered even when glass metadata reports `opacity_u8 == 0`
            // and `blur_px == 0`. Clamp blocker opacity to at least 1 so direct scanout never
            // bypasses a visible panel (e.g. an exclusive-keyboard Start Menu at 0% panel fill).
            let blocker_opacity = if panel.visible {
                panel.last_glass.opacity_u8.max(1)
            } else {
                panel.last_glass.opacity_u8
            };
            self.scanout_blockers_scratch.push(OverlayBlocker {
                kind,
                rect: logical_to_physical_scanout_rect(panel_geometry_rect(panel), caps),
                visible: panel.visible,
                blur_px: panel.last_glass.blur_px,
                opacity_u8: blocker_opacity,
            });
        }

        // 3. Alive X11 override-redirect windows (menus/tooltips above fullscreen windows).
        for or_win in &state.override_redirect_windows {
            if !or_win.alive() {
                continue;
            }
            let geo = state.x11_surface_logical_rect(or_win);
            if geo.width > 0.0 && geo.height > 0.0 {
                let local_rect =
                    Rect::new(geo.x - origin_x, geo.y - origin_y, geo.width, geo.height);
                self.scanout_blockers_scratch.push(OverlayBlocker {
                    kind: OverlayBlockerKind::ShellPanel,
                    rect: logical_to_physical_scanout_rect(local_rect, caps),
                    visible: true,
                    blur_px: 0,
                    opacity_u8: u8::MAX,
                });
            }
        }

        // 3b. Active `zwp_input_method_v2` candidate popups (always drop out of Direct Scanout).
        if !state.core.is_locked() {
            let ime_popups = if multi_output {
                state.ime.visible_popups_for_output(output_id)
            } else {
                state.ime.visible_popups()
            };
            for popup in ime_popups {
                let popup_size = resolve_committed_surface_size(
                    popup.surface.wl_surface(),
                    state.track_renderer_buffers,
                    None,
                );
                let (w, h) = popup_size.map_or((1, 1), |sz| (sz.width.max(1), sz.height.max(1)));
                let local_rect = Rect::new(
                    popup.origin.x as f32,
                    popup.origin.y as f32,
                    w as f32,
                    h as f32,
                );
                self.scanout_blockers_scratch.push(OverlayBlocker {
                    kind: OverlayBlockerKind::ShellPanel,
                    rect: logical_to_physical_scanout_rect(local_rect, caps),
                    visible: true,
                    blur_px: 0,
                    opacity_u8: u8::MAX,
                });
            }
        }

        // 4. Software cursor blocker when no hardware cursor plane is available.
        let force_default_cursor = state.shell.has_visible_overlay_or_launcher();
        let cursor_hidden = !force_default_cursor
            && (state.is_pointer_locked()
                || matches!(state.cursor_status, CursorImageStatus::Hidden));
        if !cursor_hidden {
            let local_cursor = Rect::new(
                state.pointer_location.x as f32 - origin_x,
                state.pointer_location.y as f32 - origin_y,
                CURSOR_WIDTH as f32,
                CURSOR_HEIGHT as f32,
            );
            self.scanout_blockers_scratch.push(OverlayBlocker {
                kind: OverlayBlockerKind::SoftwareCursor,
                rect: logical_to_physical_scanout_rect(local_cursor, caps),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        if state.last_visual_bell().is_some() && state.visual_bell_alpha(Instant::now()) > 0.0 {
            self.scanout_blockers_scratch.push(OverlayBlocker {
                kind: OverlayBlockerKind::BackdropScrim,
                rect: caps.output_rect(),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }

        // 5. Managed client window candidates on `output_id`'s active workspace in back-to-front
        //    stacking order.
        let output_windows = if core_output.is_some() {
            state.core.windows_back_to_front_on_output(output_id)
        } else {
            state.core.windows_back_to_front()
        };
        self.scanout_ordered_scratch
            .extend(output_windows.into_iter().map(|win| {
                let pose = state
                    .visual_pose(win.id)
                    .unwrap_or_else(|| win.desired_pose.clone());
                (win.id, pose)
            }));
        self.scanout_ordered_scratch
            .sort_by_key(|(id, pose)| (state.effective_modal_z_index(*id, pose.z_index), *id));

        let mut pushed_modal_blocker = false;
        for &(win_id, ref pose) in &self.scanout_ordered_scratch {
            if !pushed_modal_blocker
                && (state.has_active_modal_child(win_id) || state.modal_windows.contains(&win_id))
            {
                self.scanout_blockers_scratch.push(OverlayBlocker {
                    kind: OverlayBlockerKind::BackdropScrim,
                    rect: caps.output_rect(),
                    visible: true,
                    blur_px: 0,
                    opacity_u8: u8::MAX,
                });
                pushed_modal_blocker = true;
            }
            let Some(managed) = state.windows.get(&win_id) else {
                continue;
            };
            let Some(wl_surface) = managed.wl_surface() else {
                continue;
            };

            let Some(info) = inspect_surface_scanout_info(&wl_surface) else {
                continue;
            };

            let Some(buffer_id) = state.lookup_client_buffer_id(&info.wl_buffer).or_else(|| {
                self.retired_surface_buffers
                    .get(&wl_surface.id())
                    .and_then(|(buf_obj, cid)| (*buf_obj == info.wl_buffer.id()).then_some(*cid))
            }) else {
                continue;
            };
            let ssd_spec =
                build_ssd_window_spec_with_policy(state, win_id, None, self.ssd_negotiation);
            let has_ssd = ssd_spec.is_some_and(|spec| spec.style != DecorationStyle::None);

            let has_popups = match managed {
                ManagedWindow::Wayland(toplevel) => {
                    PopupManager::popups_for_surface(toplevel.wl_surface())
                        .next()
                        .is_some()
                }
                ManagedWindow::X11(_) => false,
            };
            let has_subsurfaces = surface_has_subsurfaces(&wl_surface);

            let has_animation = self.crossfades.contains_key(&win_id)
                || state.core.grabbed_window() == Some(win_id)
                || state.core.window(win_id).is_some_and(|w| {
                    let dp = &w.desired_pose;
                    (dp.rect.x - pose.rect.x).abs() > 0.5
                        || (dp.rect.y - pose.rect.y).abs() > 0.5
                        || (dp.rect.width - pose.rect.width).abs() > 0.5
                        || (dp.rect.height - pose.rect.height).abs() > 0.5
                });

            let local_rect = Rect::new(
                pose.rect.x - origin_x,
                pose.rect.y - origin_y,
                pose.rect.width,
                pose.rect.height,
            );
            let phys_rect = logical_to_physical_scanout_rect(local_rect, caps);
            let requires_explicit_sync = crate::syncobj::surface_sync_points(&wl_surface)
                .acquire_point
                .is_some();

            self.scanout_candidates_scratch
                .push(ScanoutCandidateSurface {
                    window_id: win_id,
                    buffer_id: buffer_id.0,
                    rect: phys_rect,
                    scale: pose.scale,
                    rotation: pose.rotation,
                    opacity: pose.opacity,
                    is_opaque: info.is_opaque,
                    fourcc: info.fourcc,
                    modifier: info.modifier,
                    buffer_transform: info.buffer_transform,
                    has_ssd,
                    has_subsurfaces_or_popups: has_popups || has_subsurfaces,
                    has_active_animation_or_crossfade: has_animation,
                    requires_explicit_sync,
                    wants_async_flip: crate::presentation::surface_wants_async_flip(&wl_surface),
                });
        }

        let decision = evaluate_direct_scanout(
            caps,
            &self.scanout_candidates_scratch,
            &self.scanout_blockers_scratch,
        );
        self.scanout_stats.record(decision);
        decision
    }

    /// Encodes and submits a complete Stage B compositor frame into `target_view` in **one**
    /// `wgpu::Queue::submit` batch (`[acquire_cmd?, scene_and_blur_cmd, release_cmd?]`).
    ///
    /// Includes:
    /// 1. Synchronizing queued `kylver-shell` panel commits and encoding dirty Rune panel passes
    ///    into the shared `CommandEncoder`.
    /// 2. Base scene composite (theme `surface.base` clear, back-to-front windows with full 2D
    ///    [`WindowPose`], concentric SDF corner clipping, grow-pad strips, zero-copy resize
    ///    crossfades, in-compositor `kylver-ssd` chrome, popups, and X11 override-redirect
    ///    windows).
    /// 3. Scissor-clipped frosted-glass backdrop blur and drop shadows for visible shell panels
    ///    (automatically routing through a pooled intermediate texture when `target_texture` lacks
    ///    [`wgpu::TextureUsages::TEXTURE_BINDING`], such as a `wgpu::SurfaceTexture`).
    /// 4. Software/client pointer cursor and foreign-queue DMA-BUF acquire/release barriers.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the Stage B single-pass presentation contract threading state, panel host, target view/texture/format, size, and options"
    )]
    pub fn render_frame_into_view(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        options: StageBRenderOptions,
    ) -> Result<StageBFrameReport, GpuError> {
        self.render_frame_into_view_with_cmds(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            output_size,
            options,
            None,
            None,
        )
    }

    /// Encodes and submits a complete Stage B compositor frame into `target_view` along with
    /// optional caller-provided `pre_submit_cmd` / `post_submit_cmd` command buffers (e.g. DRM
    /// scanout foreign-queue acquire and release barriers) in **one** `wgpu::Queue::submit` call:
    /// `[pre_submit_cmd?, dmabuf_acquire?, scene_and_blur, dmabuf_release?, post_submit_cmd?]`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the Stage B single-submit presentation contract threading state, panel host, target, options, and optional pre/post barrier commands"
    )]
    pub fn render_frame_into_view_with_cmds(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        options: StageBRenderOptions,
        pre_submit_cmd: Option<wgpu::CommandBuffer>,
        post_submit_cmd: Option<wgpu::CommandBuffer>,
    ) -> Result<StageBFrameReport, GpuError> {
        let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), output_size);
        self.render_output_frame_into_view_with_cmds(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            spec,
            options,
            pre_submit_cmd,
            post_submit_cmd,
        )
    }

    /// Encodes and submits a complete per-output Stage B compositor frame into `target_view` in
    /// **one** `wgpu::Queue::submit` batch according to `spec` (output workspace filtering,
    /// global-to-local logical origin subtraction, fractional scaling, all 8 `OutputTransform`
    /// orientations, aspect-preserving `mirror_source` letterboxing/pillarboxing, HiDPI SSD
    /// rasterization, rotated/scaled backdrop blur, and optional post-composite CTM color
    /// correction).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the per-output Stage B presentation contract threading state, panel host, target view/texture/format, output target spec, and options"
    )]
    pub fn render_output_frame_into_view(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
    ) -> Result<StageBFrameReport, GpuError> {
        self.render_output_frame_into_view_with_scanout(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            spec,
            options,
            StageBScanoutSubmission::default(),
        )
    }

    /// Encodes and submits a complete per-output Stage B compositor frame into `target_view` along
    /// with optional caller-provided `pre_submit_cmd` / `post_submit_cmd` command buffers in
    /// **one** `wgpu::Queue::submit` call.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or any encoding/renderer
    /// initialization error from [`MemfdPanelHost`], [`SceneCompositor`], or
    /// [`BackdropBlurPipeline`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the per-output Stage B single-submit presentation contract with optional pre/post barrier command buffers"
    )]
    pub fn render_output_frame_into_view_with_cmds(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        pre_submit_cmd: Option<wgpu::CommandBuffer>,
        post_submit_cmd: Option<wgpu::CommandBuffer>,
    ) -> Result<StageBFrameReport, GpuError> {
        self.render_output_frame_into_view_inner(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            spec,
            options,
            StageBSubmitHooks::CommandBuffers {
                pre: pre_submit_cmd,
                post: post_submit_cmd,
            },
        )
    }

    /// Encodes and submits a complete per-output Stage B compositor frame into `target_view` with
    /// merged pre-scene/post-scene scanout + client DMA-BUF barrier encoders (`5 -> 3`
    /// `CommandEncoder`s) and optional staged explicit-sync wait/signal semaphores (`3 -> 1`
    /// `vkQueueSubmit`).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], [`GpuError::SyncObj`],
    /// or any encoding/renderer initialization error from [`MemfdPanelHost`], [`SceneCompositor`],
    /// or [`BackdropBlurPipeline`].
    #[expect(
        clippy::too_many_arguments,
        reason = "matches the per-output Stage B single-submit presentation contract with merged scanout barriers and explicit sync"
    )]
    pub fn render_output_frame_into_view_with_scanout(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        scanout: StageBScanoutSubmission<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        self.render_output_frame_into_view_inner(
            state,
            panel_host,
            target_view,
            target_texture,
            target_format,
            spec,
            options,
            StageBSubmitHooks::Scanout(scanout),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared Stage B frame encoding core parameterized by submission hooks"
    )]
    fn render_output_frame_into_view_inner(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_texture: Option<&wgpu::Texture>,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        mut hooks: StageBSubmitHooks<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        if panel_host.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = spec.physical_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            self.clear_frozen_frames();
            return self.render_locked_output_frame_into_view_inner(
                state,
                panel_host,
                target_view,
                target_format,
                spec,
                options,
                hooks,
            );
        }

        if !state.capture.is_frozen() && !self.frozen_outputs.is_empty() {
            self.clear_frozen_frames();
        }
        let scene_output_id_for_freeze = spec.mirror_source.unwrap_or(spec.output_id);
        if !options.exclude_capture_ui
            && options.only_window.is_none()
            && state.capture.is_frozen()
            && self
                .frozen_outputs
                .contains_key(&scene_output_id_for_freeze)
        {
            return self.render_frozen_output_frame_into_view_inner(
                state,
                panel_host,
                target_view,
                target_format,
                spec,
                options,
                hooks,
            );
        }

        let effective_scale = spec.effective_scale();
        let target_logical = spec.effective_logical_size();
        let scene_output_id = spec.mirror_source.unwrap_or(spec.output_id);
        let core_output_snap = state.core.output(scene_output_id).cloned();
        let multi_output = state.core.outputs().len() > 1;

        let source_logical_rect = if spec.mirror_source.is_some() {
            core_output_snap
                .as_ref()
                .map(|o| o.logical_rect)
                .unwrap_or(Rect::new(
                    spec.logical_rect.x,
                    spec.logical_rect.y,
                    target_logical[0],
                    target_logical[1],
                ))
        } else {
            Rect::new(
                spec.logical_rect.x,
                spec.logical_rect.y,
                target_logical[0],
                target_logical[1],
            )
        };
        let src_origin_x = source_logical_rect.x;
        let src_origin_y = source_logical_rect.y;
        let src_logical_w = source_logical_rect.width.max(1.0);
        let src_logical_h = source_logical_rect.height.max(1.0);
        let src_logical_size = [src_logical_w, src_logical_h];

        let mirror_letterbox = spec
            .mirror_source
            .map(|_| compute_mirror_letterbox_viewport(src_logical_size, target_logical));
        let active_color_matrix = spec
            .color_matrix
            .filter(|&matrix| !is_identity_color_matrix(matrix));

        let now = Instant::now();
        let theme_snapshot = state.theme_store.snapshot();
        let theme_revision = theme_snapshot.revision;
        let needs_theme_refresh = self
            .cached_theme
            .as_ref()
            .is_none_or(|(rev, _, _)| *rev != theme_revision);
        if needs_theme_refresh {
            let normalized = theme_snapshot.tokens.clone().normalized();
            let metrics = SsdMetrics::from_tokens(&normalized);
            self.cached_theme = Some((theme_revision, normalized, metrics));
        }

        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();

        // Prune closed windows from snapshots, crossfades, SSD builder, decoration host, and
        // compositor SSD cache using reusable scratch set (0 steady-state heap allocations).
        let mut live_ids = std::mem::take(&mut self.live_ids_scratch);
        live_ids.clear();
        live_ids.extend(
            state
                .windows
                .keys()
                .copied()
                .chain(state.core.window_order().iter().copied())
                .chain(state.core.stashed_window_order().iter().copied()),
        );
        self.prune_closed_windows(&live_ids);
        live_ids.clear();
        self.live_ids_scratch = live_ids;

        // 1. Sync pending `kylver-shell` panels and unprivileged `kylver_rune_surface_v1` windows
        //    (registrations, resizes, rings, and commits) and encode each dirty Rune surface
        //    directly into the shared CommandEncoder before borrowing `panel_host` immutably.
        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-frame-encoder"),
                });
        let dirty_panels_encoded =
            self.sync_and_encode_shell_panels(state, panel_host, &mut encoder)?;

        // From here onward `panel_host` is strictly immutable, allowing simultaneous borrows of
        // `ctx = panel_host.context()` and `panels: Some(&*panel_host)`.
        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();

        let max_tex_dim = ctx.device().limits().max_texture_dimension_2d.max(1);
        let (scene_phys_size, scene_scale, scene_transform) =
            if let Some(letterbox) = mirror_letterbox {
                let mir_w = (letterbox.dst_rect.width * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_h = (letterbox.dst_rect.height * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_scale = ((mir_w as f32) / src_logical_w).clamp(0.5, 4.0);
                ((mir_w, mir_h), mir_scale, OutputTransform::Normal)
            } else {
                ((out_w, out_h), effective_scale, spec.transform)
            };

        // Ensure the active named software cursor sprite is uploaded into `ShmTextureCache` at
        // `scene_scale` so mirrored intermediate rasterization matches the active scene DPI.
        let software_cursor_metrics = if options.include_cursor {
            let force_default =
                state.shell.has_visible_overlay_or_launcher() || state.core.is_overview_active();
            let ssd_icon = self.ssd_hover.cursor_icon();
            let icon = if force_default {
                CursorIcon::Default
            } else if ssd_icon != SsdCursorIcon::Default {
                ssd_cursor_to_cursor_icon(ssd_icon)
            } else if let CursorImageStatus::Named(named) = state.cursor_status {
                named
            } else {
                CursorIcon::Default
            };
            let scale_120 = scale_to_scale_120(scene_scale);
            Some(self.ensure_software_cursor_uploaded(ctx, state, icon, scale_120)?)
        } else {
            None
        };

        // Render `kylver-ssd` floating titlebars / tab strips at HiDPI `ceil(logical * scale)`
        // physical resolution matching `SceneCompositor`'s offscreen SSD surface dimensions.
        self.ssd_builder.set_scale(scene_scale);

        // 1b. Sync Luau window decorations, overview window labels, Niri tab strips, and overview
        //     filter/empty-state HUDs into Stage B `InternalTexture` surfaces on `ctx`.
        let _ = self.sync_window_decorations(ctx, panel_host_ref.context_generation(), state);

        // 1c. Sync & upload Layer 0 decoded wallpaper crossfade layers into `ShmTextureCache`.
        let isolating_window = options.only_window.is_some();
        let wallpaper_draws = if !isolating_window {
            self.upload_active_wallpaper_layers(ctx, state)
        } else {
            Vec::new()
        };

        // 2. Sync live client buffers (DMA-BUF, wl_shm, single-pixel).
        let synced = self.sync_surface_buffers_with_extra(ctx, state, options.only_window);

        // Update zero-copy resize crossfade snapshots for all active-workspace windows, then prune
        // any expired crossfades across all workspaces (including windows not visible on this
        // output/workspace) so `_held_buffer` drops promptly and `has_active_crossfades()` never
        // stays stuck `true` after switching workspaces mid-crossfade.
        self.update_window_snapshots(state, &synced, now);
        self.prune_expired_crossfades(now);

        // 3. Collect ordered visible windows for `scene_output_id`'s active workspace back-to-front
        //    (subtracting global logical origin `(src_origin_x, src_origin_y)` into output-local
        //    logical coordinates) and pre-sync Stage B `SsdSceneBuilder` chrome.
        let target_workspace = core_output_snap
            .as_ref()
            .map(|o| o.active_workspace)
            .unwrap_or_else(|| state.core.active_workspace());
        collect_visible_windows_for_output_into(
            state,
            scene_output_id,
            target_workspace,
            (src_origin_x, src_origin_y),
            options.only_window,
            &mut self.ordered_windows_scratch,
            &mut self.seen_windows_scratch,
        );
        let ordered_windows = std::mem::take(&mut self.ordered_windows_scratch);

        self.ssd_instance_scratch.clear();
        let mut window_ssd_specs = std::mem::take(&mut self.window_ssd_specs_scratch);
        window_ssd_specs.clear();

        let has_fullscreen = if core_output_snap.is_some() {
            state.core.has_fullscreen_on_output(scene_output_id)
        } else {
            state.core.has_active_fullscreen()
        };
        let overview_active =
            state.core.is_overview_active() && scene_output_id == state.core.focused_output();

        let (clear_color, drop_preview_color, pad_color, ssd_metrics, panel_specs) = {
            let Some((_, ref tokens, ssd_metrics)) = self.cached_theme else {
                unreachable!("cached_theme was populated immediately above");
            };
            for item in &ordered_windows {
                let win_id = item.id;
                let hovered = self.ssd_hover.hovered_zone_for(win_id);
                let Some(spec) =
                    build_ssd_window_spec_with_policy(state, win_id, hovered, self.ssd_negotiation)
                else {
                    continue;
                };
                let has_luau_overlay = self
                    .window_decorations
                    .get(&win_id)
                    .and_then(|p| p.overlay)
                    .is_some();
                // FloatingTitlebar and TabStrip always render interactive Stage B `SsdSceneBuilder`
                // chrome; TilingBorder defers to Luau `DecorationRenderHost` when active so windows
                // never draw double borders.
                let use_ssd_builder = match spec.style {
                    DecorationStyle::FloatingTitlebar | DecorationStyle::TabStrip => {
                        !item.in_overview
                    }
                    DecorationStyle::TilingBorder => !has_luau_overlay && !item.in_overview,
                    DecorationStyle::None => false,
                };
                let pending_draw = if use_ssd_builder {
                    let (instances, content_revision) =
                        self.ssd_builder
                            .sync_window_with_revision(&spec, tokens, theme_revision);
                    if instances.is_empty() {
                        None
                    } else {
                        let start = self.ssd_instance_scratch.len();
                        self.ssd_instance_scratch.extend_from_slice(instances);
                        let end = self.ssd_instance_scratch.len();
                        Some(PendingSsdDraw {
                            window_id: win_id,
                            start,
                            end,
                            content_revision,
                        })
                    }
                } else {
                    None
                };
                window_ssd_specs.insert(win_id, (spec, pending_draw));
            }

            // 4. Inspect visible shell panels belonging to `scene_output_id` per layer
            //    (back-to-front) and check if any panel needs frosted-glass backdrop blur.
            let logical_panel_bounds = (
                src_logical_w.round().max(1.0) as u32,
                src_logical_h.round().max(1.0) as u32,
            );
            let panel_specs = collect_visible_panel_draws_for_output(
                state,
                panel_host_ref,
                tokens,
                logical_panel_bounds,
                scene_output_id,
                core_output_snap.as_ref(),
                multi_output,
                isolating_window,
                has_fullscreen,
                options.exclude_capture_ui,
            );
            let clear_color = [
                tokens.surface.base.r,
                tokens.surface.base.g,
                tokens.surface.base.b,
                1.0,
            ];
            let drop_preview_color = [
                tokens.border.accent.r,
                tokens.border.accent.g,
                tokens.border.accent.b,
                DROP_PREVIEW_ALPHA,
            ];
            let pad_color = [
                tokens.surface.base.r,
                tokens.surface.base.g,
                tokens.surface.base.b,
                tokens.surface.base.a,
            ];
            (
                clear_color,
                drop_preview_color,
                pad_color,
                ssd_metrics,
                panel_specs,
            )
        };

        // Prune cached backdrop textures for panels that are no longer visible (or no longer use
        // backdrop blur/shadow) on `spec.output_id` on live display frames so GPU VRAM never leaks
        // when popups or launchers close. Skip pruning during capture-filtered or isolated-window
        // passes so screenshots never evict live desktop panel caches.
        if !isolating_window && !options.exclude_capture_ui {
            let active_backdrop_keys: HashSet<BackdropCacheKey> = panel_specs
                .iter()
                .filter(|p| panel_needs_backdrop(&p.blur_region))
                .map(|p| BackdropCacheKey::new(spec.output_id.0, p.panel_id.0))
                .collect();
            let evicted_keys = self.backdrop_blur.retain_cached_panels(|key| {
                key.output_id != spec.output_id.0 || active_backdrop_keys.contains(&key)
            });
            for key in evicted_keys {
                let _ = self
                    .compositor
                    .evict_texture(SceneTextureKey::CachedBackdrop(key));
            }
        }

        let mut pending_items: Vec<SceneItem<'_>> =
            Vec::with_capacity(ordered_windows.len() * 8 + 24);
        let mut planned_backdrops: Vec<PlannedPanelBackdrop> =
            Vec::with_capacity(panel_specs.len());

        // Pre-resolve active crossfades so we don't need `&mut self` while `pending_items`
        // borrows `&self.ssd_instance_scratch` and `&self.decoration_host`.
        let mut active_fades = std::mem::take(&mut self.active_fades_scratch);
        active_fades.clear();
        if !self.crossfades.is_empty() {
            for item in &ordered_windows {
                if let Some(fade) = self.active_crossfade(item.id, now) {
                    active_fades.insert(item.id, fade);
                }
            }
        }

        // Snapshot `(view_id, generation)` pairs (without borrowing `self.decoration_host`) for
        // Stage 1 dirty-region fingerprinting so `self.take_or_create_intermediate_target` can
        // borrow `&mut self` cleanly in Stage 2.
        let deco_external_gens: Vec<(u64, u64)> = self
            .deco_view_ids
            .values()
            .copied()
            .chain(self.ghost_icon_cache.external_view_generations())
            .collect();

        // Helper to plan all visible panels belonging to `layer` in back-to-front draw order,
        // computing each frosted/shadowed panel's airtight halo fingerprint and cache hit status
        // BEFORE deciding whether an intermediate blur target or split SceneCompositor pass is
        // needed.
        macro_rules! emit_panel_layer {
            ($layer:expr) => {{
                for panel in panel_specs.iter().filter(|p| p.layer == $layer) {
                    if panel_needs_backdrop(&panel.blur_region) {
                        let cache_key = BackdropCacheKey::new(spec.output_id.0, panel.panel_id.0);
                        let phys_region = panel.blur_region.to_physical_transformed(
                            src_logical_size,
                            scene_phys_size,
                            scene_scale,
                            scene_transform,
                        );
                        let logical_halo_rect = compute_panel_logical_halo_rect(
                            &panel.blur_region,
                            phys_region.blur_px,
                            scene_phys_size,
                            src_logical_size,
                            scene_transform,
                        );
                        let fingerprint = compute_panel_backdrop_fingerprint(
                            scene_phys_size,
                            src_logical_size,
                            scene_scale,
                            scene_transform,
                            target_format,
                            clear_color,
                            &phys_region,
                            logical_halo_rect,
                            &pending_items,
                            &planned_backdrops,
                            &self.dmabuf_cache,
                            &self.shm_cache,
                            &self.buffer_commit_revs,
                            &self.wallpaper_slots,
                            self.cursor_generation,
                            panel_host_ref,
                            &deco_external_gens,
                            &self.deco_content_revs,
                        );
                        let cached_hit = self.backdrop_blur.lookup_cached_backdrop(
                            cache_key,
                            target_format,
                            scene_phys_size,
                            &phys_region,
                            fingerprint,
                        );
                        planned_backdrops.push(PlannedPanelBackdrop {
                            insert_before_item: pending_items.len(),
                            cache_key,
                            phys_region,
                            logical_output_bounds: panel_backdrop_logical_bounds(
                                &panel.blur_region,
                            ),
                            fingerprint,
                            cached_hit,
                        });
                    }
                    // Rune shell panels author per-element premultiplied alpha inside their
                    // offscreen texture (background fills track user transparency while foreground
                    // text and icons remain fully opaque). Keep the textured quad at `1.0` so
                    // lowering panel transparency never double-attenuates background alpha or
                    // fades foreground text; `panel.blur_region` carries `effective_glass` for
                    // compositor backdrop blur, glass tint, and drop shadows.
                    let mut quad = SceneQuad::new(screen_pose(panel.rect, 1.0));
                    quad.corner_radius_px = panel.blur_region.corner_radius_px;
                    pending_items.push(SceneItem::TexturedQuad {
                        texture: SceneTextureKey::ShellPanel(panel.panel_id),
                        quad,
                    });
                }
            }};
        }

        // Layer 0: Compositor-native desktop wallpaper + crossfade behind everything.
        for &(buf_id, alpha) in &wallpaper_draws {
            let mut quad = SceneQuad::new(screen_pose(
                Rect::new(0.0, 0.0, src_logical_w, src_logical_h),
                alpha,
            ));
            quad.flags.straight_alpha = true;
            pending_items.push(SceneItem::TexturedQuad {
                texture: SceneTextureKey::ShmBuffer(buf_id),
                quad,
            });
        }

        // Layer 1 & 2: Background & Bottom shell panels behind managed windows.
        emit_panel_layer!(PanelLayer::Background);
        emit_panel_layer!(PanelLayer::Bottom);

        // Layer 2b: Overview backdrop scrim behind all managed windows and above wallpaper /
        // Background / Bottom shell panels.
        if overview_active && !isolating_window {
            pending_items.push(SceneItem::SolidRect {
                pose: screen_pose(Rect::new(0.0, 0.0, src_logical_w, src_logical_h), 1.0),
                corner_radius_px: 0.0,
                color: OVERVIEW_SCRIM_COLOR,
            });
        }

        // Optional scroll-drag drop-zone preview (translated into output-local logical space).
        let drop_preview_rect = if !isolating_window && !overview_active {
            state.core.drop_preview().and_then(|r| {
                let local = Rect::new(r.x - src_origin_x, r.y - src_origin_y, r.width, r.height);
                let intersects = local.x < src_logical_w
                    && local.x + local.width > 0.0
                    && local.y < src_logical_h
                    && local.y + local.height > 0.0;
                intersects.then_some(local)
            })
        } else {
            None
        };
        let grabbed_id = state.core.grabbed_window();
        let mut drop_preview_emitted = false;

        let top_inset = core_output_snap
            .as_ref()
            .map_or_else(|| state.core.top_inset(), |o| o.insets.top)
            .max(0);
        let is_workspace_sliding = state.reconciler.is_workspace_sliding();
        let overview_has_filter_bar =
            overview_active && !state.core.overview().filter_query.is_empty();
        let overview_top_hud_inset = if overview_has_filter_bar {
            OVERVIEW_FILTER_HUD_INSET
        } else {
            0.0
        };
        let overview_avail_top = top_inset as f32 + overview_top_hud_inset;
        let (overview_scroll_x, overview_scroll_y) = if overview_active {
            state.reconciler.overview_scroll_offset()
        } else {
            (0.0, 0.0)
        };
        let viewport_clip = if overview_active && !isolating_window {
            Some(Rect::new(
                0.0,
                overview_avail_top,
                src_logical_w,
                (src_logical_h - overview_avail_top).max(1.0),
            ))
        } else if is_workspace_sliding && top_inset > 0 && !has_fullscreen && !isolating_window {
            Some(Rect::new(
                0.0,
                top_inset as f32,
                src_logical_w,
                (src_logical_h - top_inset as f32).max(1.0),
            ))
        } else {
            None
        };

        // Layer 2c & 2d (Clipped scrollable overview stage):
        //   2c. Section divider headers (`OverviewSectionHeader`) and inline empty-workspace hint.
        //   2d. Uniform square card frame backdrops (`OverviewCardFrame`, unselected then selected).
        if overview_active && !isolating_window {
            let ov = state.core.overview();

            for (sec, plan) in ov.sections.iter().zip(self.overview_section_plans.iter()) {
                let hdr_x = sec.rect.x - src_origin_x - overview_scroll_x;
                let hdr_y = sec.rect.y - src_origin_y - overview_scroll_y;
                if let Some((surf_id, cw, ch, tw, th)) = plan.header
                    && let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id)
                {
                    let cw_f = cw.max(1) as f32;
                    let ch_f = ch.max(1) as f32;
                    if hdr_y + ch_f > overview_avail_top && hdr_y < src_logical_h {
                        let dst_rect = Rect::new(hdr_x, hdr_y, cw_f.min(sec.rect.width), ch_f);
                        let src_uv =
                            Rect::new(0.0, 0.0, cw_f / tw.max(1) as f32, ch_f / th.max(1) as f32);
                        push_decoration_subquad_item(
                            &mut pending_items,
                            ext_id,
                            src_uv,
                            dst_rect,
                            1.0,
                            viewport_clip,
                        );
                    }
                }

                if sec.is_empty_placeholder
                    && let Some((surf_id, cw, ch, tw, th)) = plan.empty_hint
                    && let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id)
                {
                    let cw_f = cw.max(1) as f32;
                    let ch_f = ch.max(1) as f32;
                    let hint_y = hdr_y + SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP;
                    if hint_y + ch_f > overview_avail_top && hint_y < src_logical_h {
                        let dst_rect = Rect::new(hdr_x, hint_y, cw_f.min(sec.rect.width), ch_f);
                        let src_uv =
                            Rect::new(0.0, 0.0, cw_f / tw.max(1) as f32, ch_f / th.max(1) as f32);
                        push_decoration_subquad_item(
                            &mut pending_items,
                            ext_id,
                            src_uv,
                            dst_rect,
                            1.0,
                            viewport_clip,
                        );
                    }
                }
            }

            for pass_selected in [false, true] {
                for (card, plan) in ov.cards.iter().zip(self.overview_card_plans.iter()) {
                    if card.selected != pass_selected {
                        continue;
                    }
                    let Some((surf_id, cw, ch, tw, th)) = plan.frame else {
                        continue;
                    };
                    let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id) else {
                        continue;
                    };
                    let cell_rect = Rect::new(
                        card.cell_rect.x - src_origin_x - overview_scroll_x,
                        card.cell_rect.y - src_origin_y - overview_scroll_y,
                        card.cell_rect.width,
                        card.cell_rect.height,
                    );
                    if cell_rect.y + cell_rect.height <= overview_avail_top
                        || cell_rect.y >= src_logical_h
                    {
                        continue;
                    }
                    let cw_f = cw.max(1) as f32;
                    let ch_f = ch.max(1) as f32;
                    let src_uv =
                        Rect::new(0.0, 0.0, cw_f / tw.max(1) as f32, ch_f / th.max(1) as f32);
                    push_decoration_subquad_item(
                        &mut pending_items,
                        ext_id,
                        src_uv,
                        cell_rect,
                        1.0,
                        viewport_clip,
                    );

                    // Composite decoded `.desktop` PNG icon quad centered inside the ghost frame
                    // (aspect-preserving fit inside `card.visual_rect`, straight-alpha blended).
                    if let Some((icon_view_id, iw, ih)) = plan.ghost_icon_view {
                        let slot_w = card.visual_rect.width.max(1.0);
                        let slot_h = card.visual_rect.height.max(1.0);
                        let src_w = iw.max(1) as f32;
                        let src_h = ih.max(1) as f32;
                        let fit_scale = (slot_w / src_w).min(slot_h / src_h);
                        let draw_w = (src_w * fit_scale).max(1.0);
                        let draw_h = (src_h * fit_scale).max(1.0);
                        let slot_x = card.visual_rect.x - src_origin_x - overview_scroll_x;
                        let slot_y = card.visual_rect.y - src_origin_y - overview_scroll_y;
                        let icon_rect = Rect::new(
                            slot_x + (slot_w - draw_w) * 0.5,
                            slot_y + (slot_h - draw_h) * 0.5,
                            draw_w,
                            draw_h,
                        );
                        let full_uv = Rect::new(0.0, 0.0, 1.0, 1.0);
                        if let Some((final_rect, final_uv)) = match viewport_clip {
                            Some(vp) => clip_rect_with_uv(icon_rect, full_uv, vp),
                            None => Some((icon_rect, full_uv)),
                        } {
                            let mut quad = SceneQuad::new(screen_pose(final_rect, 1.0));
                            quad.uv_rect = final_uv;
                            quad.flags.straight_alpha = true;
                            pending_items.push(SceneItem::TexturedQuad {
                                texture: SceneTextureKey::ExternalView(icon_view_id),
                                quad,
                            });
                        }
                    }
                }
            }
        }

        // Layer 3: Managed windows back-to-front (outgoing workspace slots behind active slots).
        let cull_top = if overview_active && !isolating_window {
            overview_avail_top
        } else {
            0.0
        };
        let px_per_logical =
            physical_pixels_per_logical(scene_phys_size, src_logical_size, scene_transform);
        let sliding_this_output = is_workspace_sliding
            && (!multi_output || state.core.focused_output() == scene_output_id);
        for item in &ordered_windows {
            let win_id = item.id;
            let raw_pose = &item.pose;
            let committed_size = item.committed_size;
            let is_fullscreen = item.fullscreen;

            let deco_plan = self.window_decorations.get(&win_id).copied();
            let (insets, ssd_radius_px, pending_ssd) =
                if let Some((spec, pending)) = window_ssd_specs.get(&win_id) {
                    let use_insets = pending.is_some();
                    let insets = if use_insets {
                        ssd_metrics.insets(spec.style, spec.state)
                    } else {
                        kylver_ssd::SsdInsets::ZERO
                    };
                    let radius = if is_fullscreen {
                        0.0
                    } else {
                        ssd_metrics.content_radius(spec.style, spec.state)
                    };
                    (insets, radius, pending.as_ref())
                } else {
                    (kylver_ssd::SsdInsets::ZERO, 0.0, None)
                };

            let snap_pixel_grid = should_snap_window_to_pixel_grid(
                raw_pose,
                item.in_overview,
                item.outgoing,
                overview_active,
                sliding_this_output,
                state.reconciler.is_window_geometry_animating(win_id),
            );
            let (effective_pose, content_rect) = if snap_pixel_grid {
                snap_window_pose_and_content_rect(raw_pose, insets, px_per_logical)
            } else {
                (raw_pose.clone(), insets.content_rect(raw_pose.rect))
            };
            let pose = &effective_pose;

            let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
            let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
            let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
            let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;
            if vis_y_f + vis_h_f <= cull_top || vis_y_f >= src_logical_h {
                continue;
            }
            let visual_rect = Rect::new(vis_x_f, vis_y_f, vis_w_f, vis_h_f);

            // Emit scroll-drag drop-zone preview immediately behind the grabbed window.
            if !drop_preview_emitted
                && !item.outgoing
                && grabbed_id == Some(win_id)
                && let Some(preview_rect) = drop_preview_rect
            {
                pending_items.push(SceneItem::SolidRect {
                    pose: screen_pose(preview_rect, 1.0),
                    corner_radius_px: 0.0,
                    color: drop_preview_color,
                });
                drop_preview_emitted = true;
            }

            let deco_radius_px = if is_fullscreen {
                0.0
            } else {
                let raw_max = deco_plan.map_or(0.0_f32, |p| {
                    p.client_radii.into_iter().fold(0.0_f32, f32::max)
                });
                if pose.scale < 0.999 {
                    raw_max * pose.scale.clamp(0.35, 1.0)
                } else {
                    raw_max
                }
            };
            let content_radius_px = ssd_radius_px.max(deco_radius_px);

            // 3a-0. Underlay Luau decoration pass (analytic drop shadows + outer glow) cleanly
            //       behind this window's surface and above lower-z windows.
            if let Some(plan) = deco_plan
                && let Some((surf_id, mode, tw, th)) = plan.underlay
                && let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id)
            {
                push_decoration_pass_items(
                    &mut pending_items,
                    ext_id,
                    mode,
                    tw,
                    th,
                    visual_rect,
                    pose.opacity,
                    viewport_clip,
                );
            }

            // Transform screen-space `viewport_clip` into `pose`'s unscaled coordinate space
            // around its scaling pivot so grow pads and client surfaces clip in lockstep with
            // scaled `visual_rect` and Luau decorations during scaled overview workspace slides.
            let content_viewport_clip = viewport_clip.map(|vp| unscale_clip_for_pose(vp, pose));

            let resize_anchor = state.content_resize_anchor(win_id);
            let anchor_offset =
                compute_resize_anchor_offset(content_rect, committed_size, resize_anchor);

            // 3a. Exposed growing backdrop pad strips (`surface.base`) behind client surfaces.
            for strip in compute_logical_pad_strips(content_rect, committed_size, resize_anchor)
                .into_iter()
                .flatten()
            {
                let clipped_strip = match content_viewport_clip {
                    Some(vp) => {
                        let Some((r, _)) =
                            clip_rect_with_uv(strip, Rect::new(0.0, 0.0, 1.0, 1.0), vp)
                        else {
                            continue;
                        };
                        r
                    }
                    None => strip,
                };
                pending_items.push(SceneItem::SolidRect {
                    pose: child_pose_sharing_pivot(pose, clipped_strip),
                    corner_radius_px: 0.0,
                    color: pad_color,
                });
            }

            // 3b. Live client surface (or unprivileged `kylver_rune_surface_v1` memfd window, plus
            //     any attached subsurfaces) clipped 1:1 to content_rect (and workspace slide clip).
            let effective_content_clip = match content_viewport_clip {
                Some(vp) => clip_rect_with_uv(content_rect, Rect::new(0.0, 0.0, 1.0, 1.0), vp)
                    .map(|(r, _)| r),
                None => Some(content_rect),
            };
            if let Some(clipped_content_rect) = effective_content_clip
                && let Some(window) = state.windows.get(&win_id)
                && let Some(wl_surface) = window.wl_surface()
            {
                let geo_offset = match window {
                    ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
                    ManagedWindow::X11(_) => (0, 0).into(),
                };

                if let ManagedWindow::Wayland(_) = window
                    && let Some(rune_surf) = state.rune_surfaces.surface(&wl_surface.id())
                {
                    if let Some(panel_surf) = panel_host_ref.panel(rune_surf.id) {
                        // Rune surfaces author per-element premultiplied alpha inside their
                        // offscreen texture (background fills track user transparency while
                        // foreground text and icons remain fully opaque). Keep the quad at
                        // `pose.opacity` so translucent glass metadata never fades foreground
                        // content or double-attenuates background alpha.
                        let rune_size = (
                            i32::try_from(panel_surf.width().max(1)).unwrap_or(1),
                            i32::try_from(panel_surf.height().max(1)).unwrap_or(1),
                        );
                        if let Some((draw_rect, uv_rect)) = compute_native_cropped_quad_f32(
                            content_rect,
                            (rune_size.0 as f32, rune_size.1 as f32),
                            Rect::new(0.0, 0.0, 1.0, 1.0),
                            (geo_offset.x as f32, geo_offset.y as f32),
                            anchor_offset,
                        ) && let Some((final_rect, final_uv)) =
                            clip_rect_with_uv(draw_rect, uv_rect, clipped_content_rect)
                        {
                            let mut quad =
                                SceneQuad::new(child_pose_sharing_pivot(pose, final_rect));
                            if content_radius_px > 0.0 {
                                quad.clip_rect =
                                    Some(RoundedClipRect::new(content_rect, content_radius_px));
                            }
                            quad.uv_rect = final_uv;
                            pending_items.push(SceneItem::TexturedQuad {
                                texture: SceneTextureKey::ShellPanel(rune_surf.id),
                                quad,
                            });
                        }
                    }
                } else {
                    // Render the root surface and its entire subsurface tree in exact Wayland
                    // back-to-front stacking order (`with_surface_tree_upward`), honoring both
                    // `wl_subsurface::place_below` and `place_above` and each subsurface's own
                    // `SubsurfaceCachedState.location`.
                    let root_id = wl_surface.id();
                    for (surf, sub_offset) in
                        collect_surface_tree_back_to_front(&wl_surface, (0, 0))
                    {
                        let Some(resolved) = synced.get(&surf) else {
                            continue;
                        };
                        let quad = if surf.id() == root_id {
                            build_root_surface_quad(
                                pose,
                                content_rect,
                                clipped_content_rect,
                                content_radius_px,
                                resolved,
                                geo_offset,
                                anchor_offset,
                                px_per_logical,
                                snap_pixel_grid,
                            )
                        } else {
                            build_subsurface_quad(
                                pose,
                                content_rect,
                                clipped_content_rect,
                                content_radius_px,
                                resolved,
                                sub_offset,
                                geo_offset,
                                anchor_offset,
                                px_per_logical,
                                snap_pixel_grid,
                            )
                        };
                        if let Some(quad) = quad {
                            pending_items.push(SceneItem::TexturedQuad {
                                texture: resolved.texture_key,
                                quad,
                            });
                        }
                    }
                }
            }

            // 3c. Optional zero-copy ease-out resize crossfade over the live resized frame.
            if let Some(clipped_content_rect) = effective_content_clip
                && let Some(&fade) = active_fades.get(&win_id)
                && let Some((draw_rect, uv_rect)) = compute_native_cropped_quad(
                    content_rect,
                    fade.surface_size,
                    fade.src_uv,
                    fade.geo_offset,
                )
                && let Some((final_rect, final_uv)) =
                    clip_rect_with_uv(draw_rect, uv_rect, clipped_content_rect)
            {
                let mut quad = SceneQuad::new(child_pose_sharing_pivot(pose, final_rect));
                if content_radius_px > 0.0 {
                    quad.clip_rect = Some(RoundedClipRect::new(content_rect, content_radius_px));
                }
                quad.uv_rect = final_uv;
                quad.opacity_override = Some(fade.alpha * pose.opacity);
                pending_items.push(SceneItem::TexturedQuad {
                    texture: fade.texture_key,
                    quad,
                });
            }

            // 3d. In-compositor Rune SSD chrome (`SsdSceneBuilder` for interactive floating
            //     titlebars / tab strips) OR Luau overlay decoration pass (borders + inner glow).
            if let Some(ssd) = pending_ssd {
                pending_items.push(SceneItem::SsdOverlay(SsdDrawItem {
                    window_id: ssd.window_id,
                    pose: pose.clone(),
                    instances: &self.ssd_instance_scratch[ssd.start..ssd.end],
                    content_revision: Some(ssd.content_revision),
                }));
            } else if let Some(plan) = deco_plan
                && let Some((surf_id, mode, tw, th)) = plan.overlay
                && let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id)
            {
                push_decoration_pass_items(
                    &mut pending_items,
                    ext_id,
                    mode,
                    tw,
                    th,
                    visual_rect,
                    pose.opacity,
                    viewport_clip,
                );
            }

            // 3e. Niri-style tab strip indicator above the border (overview label pills are
            //     emitted in Layer 3e-1 aligned to each card's uniform square `card.label_rect`).
            if !item.in_overview
                && let Some(plan) = deco_plan
                && let Some((tab_surf_id, off_x, off_y, cw, ch, tw, th)) = plan.tab_indicator
                && let Some(&(ext_id, _)) = self.deco_view_ids.get(&tab_surf_id)
            {
                let cw_f = cw.max(1) as f32;
                let ch_f = ch.max(1) as f32;
                let tab_rect =
                    Rect::new(vis_x_f + off_x as f32, vis_y_f + off_y as f32, cw_f, ch_f);
                let src_uv = Rect::new(0.0, 0.0, cw_f / tw.max(1) as f32, ch_f / th.max(1) as f32);
                push_decoration_subquad_item(
                    &mut pending_items,
                    ext_id,
                    src_uv,
                    tab_rect,
                    pose.opacity,
                    viewport_clip,
                );
            }

            // 3e-2. Subtle modal dim scrim directly over any parent window blocked by an active
            //       `xdg_dialog_v1` modal child (drawn strictly below the modal dialog itself).
            if !item.outgoing
                && !item.in_overview
                && !isolating_window
                && state.has_active_modal_child(win_id)
                && let Some(scrim_rect) = match content_viewport_clip {
                    Some(vp) => clip_rect_with_uv(pose.rect, Rect::new(0.0, 0.0, 1.0, 1.0), vp)
                        .map(|(r, _)| r),
                    None => Some(pose.rect),
                }
            {
                pending_items.push(SceneItem::SolidRect {
                    pose: child_pose_sharing_pivot(pose, scrim_rect),
                    corner_radius_px: content_radius_px,
                    color: MODAL_PARENT_SCRIM_COLOR,
                });
            }
        }

        // Layer 3e-1 (Clipped scrollable overview stage): Underneath overview label pills aligned
        // beneath `card.cell_rect.bottom()` via `card.label_rect` (unselected first, selected last).
        if overview_active && !isolating_window {
            let ov = state.core.overview();
            for pass_selected in [false, true] {
                for (card, plan) in ov.cards.iter().zip(self.overview_card_plans.iter()) {
                    if card.selected != pass_selected {
                        continue;
                    }
                    let Some((label_surf_id, lw, lh, tw, th)) = plan.label else {
                        continue;
                    };
                    let Some(&(ext_id, _)) = self.deco_view_ids.get(&label_surf_id) else {
                        continue;
                    };
                    let card_label_x = card.label_rect.x - src_origin_x - overview_scroll_x;
                    let card_label_y = card.label_rect.y - src_origin_y - overview_scroll_y;
                    let lw_f = lw.max(1) as f32;
                    let lh_f = lh.max(1) as f32;
                    if card_label_y + lh_f <= overview_avail_top || card_label_y >= src_logical_h {
                        continue;
                    }
                    let label_rect = Rect::new(
                        card_label_x + (card.label_rect.width - lw_f) * 0.5,
                        card_label_y,
                        lw_f,
                        lh_f,
                    );
                    let alpha = match card.window_id() {
                        Some(wid) => ordered_windows
                            .iter()
                            .find(|w| w.id == wid)
                            .map_or(0.0, |w| w.pose.opacity),
                        None => 1.0,
                    };
                    let src_uv =
                        Rect::new(0.0, 0.0, lw_f / tw.max(1) as f32, lh_f / th.max(1) as f32);
                    push_decoration_subquad_item(
                        &mut pending_items,
                        ext_id,
                        src_uv,
                        label_rect,
                        alpha,
                        viewport_clip,
                    );
                }
            }
        }

        if !drop_preview_emitted && let Some(preview_rect) = drop_preview_rect {
            pending_items.push(SceneItem::SolidRect {
                pose: screen_pose(preview_rect, 1.0),
                corner_radius_px: 0.0,
                color: drop_preview_color,
            });
        }

        // Layer 3e-3: Subtle visual bell pulse flash above managed windows when active.
        if !isolating_window && !state.core.is_locked() && state.last_visual_bell().is_some() {
            let bell_alpha = state.visual_bell_alpha(Instant::now());
            if bell_alpha > 0.0 {
                pending_items.push(SceneItem::SolidRect {
                    pose: screen_pose(Rect::new(0.0, 0.0, src_logical_w, src_logical_h), 1.0),
                    corner_radius_px: 0.0,
                    color: [1.0, 1.0, 1.0, bell_alpha * VISUAL_BELL_FLASH_MAX_ALPHA],
                });
            }
        }

        // Layer 3f: Unclipped top-layer overview HUD (`OverviewFilterBar` top-center, and
        // `OverviewEmptyState` when filtered with 0 windows & 0 ghost apps) rendered above the
        // clipped scrollable overview stage and below Bar / Top / Overlay shell layers.
        if overview_active && !isolating_window {
            let ov = state.core.overview();

            if overview_has_filter_bar
                && let Some((surf_id, bar_w, bar_h, tw, th)) = self.overview_filter_bar
                && let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id)
            {
                let bw = bar_w.max(1) as f32;
                let bh = bar_h.max(1) as f32;
                let bar_rect = Rect::new(
                    (src_logical_w - bw) * 0.5,
                    (top_inset + OVERVIEW_FILTER_BAR_TOP_MARGIN) as f32,
                    bw,
                    bh,
                );
                let src_uv = Rect::new(0.0, 0.0, bw / tw.max(1) as f32, bh / th.max(1) as f32);
                push_decoration_subquad_item(
                    &mut pending_items,
                    ext_id,
                    src_uv,
                    bar_rect,
                    1.0,
                    None,
                );
            }

            if overview_has_filter_bar
                && ov.filtered_items.is_empty()
                && let Some((surf_id, empty_w, empty_h, tw, th)) = self.overview_empty_state
                && let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id)
            {
                let ew = empty_w.max(1) as f32;
                let eh = empty_h.max(1) as f32;
                let stage_top = overview_avail_top;
                let stage_h = (src_logical_h - stage_top).max(eh);
                let empty_rect = Rect::new(
                    (src_logical_w - ew) * 0.5,
                    stage_top + (stage_h - eh) * 0.5,
                    ew,
                    eh,
                );
                let src_uv = Rect::new(0.0, 0.0, ew / tw.max(1) as f32, eh / th.max(1) as f32);
                push_decoration_subquad_item(
                    &mut pending_items,
                    ext_id,
                    src_uv,
                    empty_rect,
                    1.0,
                    None,
                );
            }
        }

        // Layer 4: Docked status bar panels (above windows, hidden during fullscreen).
        emit_panel_layer!(PanelLayer::Bar);

        // Layer 5: Active `xdg_popup` trees anchored to each window's SSD client content origin
        // (unclipped by parent window bounds; suppressed in overview and for outgoing slots).
        if !overview_active {
            for item in &ordered_windows {
                if item.outgoing {
                    continue;
                }
                let win_id = item.id;
                let pose = &item.pose;
                let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
                    continue;
                };
                let insets = window_ssd_specs
                    .get(&win_id)
                    .filter(|(_, pending)| pending.is_some())
                    .map(|(spec, _)| ssd_metrics.insets(spec.style, spec.state))
                    .unwrap_or(kylver_ssd::SsdInsets::ZERO);
                let content_rect = insets.content_rect(pose.rect);
                let win_x = content_rect.x.round() as i32;
                let win_y = content_rect.y.round() as i32;
                for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                    let popup_geo_loc = popup.geometry().loc;
                    let px = win_x + popup_loc.x - popup_geo_loc.x;
                    let py = win_y + popup_loc.y - popup_geo_loc.y;
                    push_surface_tree_items(
                        &mut pending_items,
                        popup.wl_surface(),
                        (px, py),
                        pose.opacity,
                        &synced,
                    );
                }
            }
        }

        // Layer 6: XWayland override-redirect windows (menus, tooltips, dropdowns; translated into
        // output-local logical coordinates, snapped to physical pixels, and suppressed in overview).
        if !isolating_window && !overview_active {
            for or_win in &state.override_redirect_windows {
                if !or_win.alive() {
                    continue;
                }
                let Some(wl_surface) = or_win.wl_surface() else {
                    continue;
                };
                let geo = state.x11_surface_logical_rect(or_win);
                let local_x = snap_coord_to_physical_grid(geo.x - src_origin_x, px_per_logical.0);
                let local_y = snap_coord_to_physical_grid(geo.y - src_origin_y, px_per_logical.1);
                if multi_output {
                    let or_rect =
                        Rect::new(local_x, local_y, geo.width.max(1.0), geo.height.max(1.0));
                    if or_rect.x >= src_logical_w
                        || or_rect.x + or_rect.width <= 0.0
                        || or_rect.y >= src_logical_h
                        || or_rect.y + or_rect.height <= 0.0
                    {
                        continue;
                    }
                }
                for (surf, sub_offset) in collect_surface_tree_back_to_front(&wl_surface, (0, 0)) {
                    let Some(resolved) = synced.get(&surf) else {
                        continue;
                    };
                    let (eff_w, eff_h, _, _) =
                        resolve_surface_logical_draw_size(resolved, px_per_logical, true);
                    let mut quad = SceneQuad::new(screen_pose(
                        Rect::new(
                            local_x + sub_offset.x as f32,
                            local_y + sub_offset.y as f32,
                            eff_w,
                            eff_h,
                        ),
                        1.0,
                    ));
                    quad.uv_rect = resolved.src_uv;
                    pending_items.push(SceneItem::TexturedQuad {
                        texture: resolved.texture_key,
                        quad,
                    });
                }
            }
        }

        // Layer 7 & 8: Top & Overlay shell panels (popovers, Start Menu, modals, HUDs).
        emit_panel_layer!(PanelLayer::Top);
        emit_panel_layer!(PanelLayer::Overlay);

        // Layer 8.5: Active `zwp_input_method_v2` candidate popups above Overlay panels and
        // beneath drag-and-drop preview icons and the pointer cursor. Strictly suppressed while
        // locked or during single-window isolated capture (`only_window.is_some()`).
        if !state.core.is_locked() && !isolating_window {
            let ime_popups = if multi_output {
                state.ime.visible_popups_for_output(scene_output_id)
            } else {
                state.ime.visible_popups()
            };
            for popup in ime_popups {
                push_surface_tree_items(
                    &mut pending_items,
                    popup.surface.wl_surface(),
                    (popup.origin.x, popup.origin.y),
                    1.0,
                    &synced,
                );
            }
        }

        let local_pointer = Point::<f64, Logical>::from((
            state.pointer_location.x - f64::from(src_origin_x),
            state.pointer_location.y - f64::from(src_origin_y),
        ));
        let pointer_on_output = !multi_output
            || (local_pointer.x >= -64.0
                && local_pointer.y >= -64.0
                && local_pointer.x <= f64::from(src_logical_w) + 64.0
                && local_pointer.y <= f64::from(src_logical_h) + 64.0);

        // Layer 9: Drag-and-drop preview icon beneath pointer cursor.
        if !isolating_window
            && pointer_on_output
            && let Some(ref dnd_icon) = state.dnd_icon
            && dnd_icon.surface.alive()
        {
            let icon_x = local_pointer.x.round() as i32 + dnd_icon.offset.x;
            let icon_y = local_pointer.y.round() as i32 + dnd_icon.offset.y;
            push_surface_tree_items(
                &mut pending_items,
                &dnd_icon.surface,
                (icon_x, icon_y),
                1.0,
                &synced,
            );
        }

        // Layer 10: Pointer cursor on top.
        if pointer_on_output
            && let Some((cursor_w, cursor_h, cursor_hx, cursor_hy)) = software_cursor_metrics
        {
            let force_default_cursor =
                state.shell.has_visible_overlay_or_launcher() || overview_active;
            let ssd_override =
                !force_default_cursor && self.ssd_hover.cursor_icon() != SsdCursorIcon::Default;
            let locked_hidden = !force_default_cursor && state.is_pointer_locked();
            match &state.cursor_status {
                _ if locked_hidden => {}
                CursorImageStatus::Hidden if !force_default_cursor => {}
                CursorImageStatus::Surface(cursor_surface)
                    if !force_default_cursor && !ssd_override =>
                {
                    let hotspot = with_states(cursor_surface, |states| {
                        states
                            .data_map
                            .get::<CursorImageSurfaceData>()
                            .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
                            .unwrap_or_default()
                    });
                    let cx = local_pointer.x.round() as i32 - hotspot.x;
                    let cy = local_pointer.y.round() as i32 - hotspot.y;
                    let before = pending_items.len();
                    push_surface_tree_items(
                        &mut pending_items,
                        cursor_surface,
                        (cx, cy),
                        1.0,
                        &synced,
                    );
                    if pending_items.len() == before {
                        push_software_cursor_item(
                            &mut pending_items,
                            local_pointer,
                            (cursor_w, cursor_h),
                            (cursor_hx, cursor_hy),
                        );
                    }
                }
                _ => {
                    push_software_cursor_item(
                        &mut pending_items,
                        local_pointer,
                        (cursor_w, cursor_h),
                        (cursor_hx, cursor_hy),
                    );
                }
            }
        }

        // Stage 2: Now that every Layer 0..10 item and every frosted panel's cache hit/miss state
        // is known, decide whether an intermediate blur target is needed (skipping it completely
        // when all frosted panels hit cache!) and encode into the minimum number of render passes
        // (1 single `SceneCompositor` pass with 0 blur passes when all panels are clean!).
        let any_dirty_blur_panel = planned_backdrops
            .iter()
            .any(|b| b.phys_region.blur_px > 0 && b.cached_hit.is_none());
        let target_supports_sampling = target_texture
            .is_some_and(|tex| tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING));
        let use_intermediate = mirror_letterbox.is_some()
            || active_color_matrix.is_some()
            || (any_dirty_blur_panel && !target_supports_sampling);

        // Move the pooled intermediate target out of `self` temporarily so `&mut self` calls
        // (`compositor.encode_pass`, `backdrop_blur.update_cached_backdrop`) never conflict with
        // `&active_view`.
        let taken_intermediate = if use_intermediate {
            Some(take_or_create_intermediate_target_fields(
                &mut self.intermediate_target,
                &mut self.next_target_generation,
                ctx,
                scene_phys_size.0,
                scene_phys_size.1,
                target_format,
            ))
        } else {
            None
        };

        // Snapshot all live `DecorationRenderHost` texture views and decoded ghost PNG icon views
        // once for `SceneResources` now that `taken_intermediate` is out of `self`.
        let deco_external_views: Vec<(u64, ExternalTextureRef<'_>)> = self
            .deco_view_ids
            .iter()
            .filter_map(|(&surf_id, &(view_id, generation))| {
                let view = self.decoration_host.sampleable_view(surf_id)?;
                Some((view_id, ExternalTextureRef { view, generation }))
            })
            .chain(self.ghost_icon_cache.external_views())
            .collect();

        let active_view = taken_intermediate.as_ref().map_or(target_view, |t| &t.view);
        let blur_source_key = taken_intermediate.as_ref().map_or_else(
            || {
                options
                    .target_source_key
                    .filter(|&(source_id, _)| source_id != BLUR_INTERMEDIATE_SOURCE_ID)
            },
            |inter| Some((BLUR_INTERMEDIATE_SOURCE_ID, inter.generation)),
        );

        let mut scene_passes_encoded = 0_usize;
        let mut total_blur_stats = BlurPassStats {
            output_pixels: u64::from(scene_phys_size.0) * u64::from(scene_phys_size.1),
            ..BlurPassStats::default()
        };
        let mut has_cleared_target = false;

        // Track only DMA-BUF IDs actually referenced by draw items in this frame pass so hidden
        // off-workspace/stashed windows retain their cached GPU textures without incurring
        // unnecessary foreign-queue barriers on normal frames.
        let mut drawn_dmabuf_set = std::mem::take(&mut self.active_dmabuf_set_scratch);
        drawn_dmabuf_set.clear();
        let mut drawn_dmabuf_ids: Vec<ClientBufferId> = Vec::new();

        // Compute per-output damage plan (scanout `FB_DAMAGE_CLIPS` + GPU scissor-clipped partial
        // compositing) before encoding Stage 2 passes when the caller supplies a `StageBDamageHook`.
        let any_dirty_backdrop = planned_backdrops.iter().any(|b| b.cached_hit.is_none());
        let partial_render_damage: Option<Vec<PhysicalRect>> =
            if let StageBSubmitHooks::Scanout(ref mut scanout) = hooks
                && let Some(ref mut damage_hook) = scanout.damage
            {
                let has_visual_bell = !isolating_window
                    && !state.core.is_locked()
                    && state.last_visual_bell().is_some()
                    && state.visual_bell_alpha(now) > 0.0;
                let has_drop_preview =
                    !isolating_window && !overview_active && state.core.drop_preview().is_some();
                let is_workspace_sliding_snap = state.reconciler.is_workspace_sliding();
                let force_full_frame = mirror_letterbox.is_some()
                    || isolating_window
                    || overview_active
                    || is_workspace_sliding_snap
                    || state.reconciler.is_animating()
                    || !active_fades.is_empty()
                    || self.has_active_wallpaper_animation()
                    || has_drop_preview
                    || has_visual_bell;
                let px_per_logical_snap =
                    physical_pixels_per_logical(scene_phys_size, src_logical_size, scene_transform);
                let snapshot = build_output_damage_snapshot(
                    damage_hook.tracker,
                    state,
                    panel_host_ref,
                    &synced,
                    &ordered_windows,
                    &window_ssd_specs,
                    &self.window_decorations,
                    &self.deco_view_ids,
                    &panel_specs,
                    &ssd_metrics,
                    spec,
                    (src_origin_x, src_origin_y),
                    src_logical_size,
                    scene_phys_size,
                    scene_scale,
                    scene_transform,
                    px_per_logical_snap,
                    multi_output,
                    scene_output_id,
                    target_workspace,
                    theme_revision ^ state.decoration_registry.revision().rotate_left(32),
                    [self.wallpaper_slots[0].1, self.wallpaper_slots[1].1],
                    has_fullscreen,
                    active_color_matrix,
                    force_full_frame,
                    software_cursor_metrics,
                    self.ssd_hover.cursor_icon(),
                    overview_active,
                    isolating_window,
                    is_workspace_sliding_snap,
                );
                let plan = damage_hook
                    .tracker
                    .plan_frame(damage_hook.slot_key, snapshot);
                let render_rects = (!use_intermediate && !any_dirty_backdrop)
                    .then(|| plan.render_damage_rects.clone())
                    .flatten();
                *damage_hook.plan_out = Some(plan);
                render_rects
            } else {
                None
            };

        let mut pass_items: Vec<SceneItem<'_>> =
            Vec::with_capacity(pending_items.len() + planned_backdrops.len());

        // Helper to flush `pass_items` to `active_view` via `SceneCompositor::encode_pass_with_damage`.
        macro_rules! flush_pass_items {
            ($force_clear_if_uninitialized:expr) => {{
                let must_run = !pass_items.is_empty()
                    || ($force_clear_if_uninitialized && !has_cleared_target);
                if must_run {
                    let skip_dmabuf_barriers =
                        partial_render_damage.as_ref().is_some_and(Vec::is_empty);
                    if !skip_dmabuf_barriers {
                        for item in &pass_items {
                            if let SceneItem::TexturedQuad {
                                texture: SceneTextureKey::ClientBuffer(buf_id),
                                ..
                            } = item
                                && drawn_dmabuf_set.insert(*buf_id)
                            {
                                drawn_dmabuf_ids.push(*buf_id);
                            }
                        }
                    }
                    let load_op = if has_cleared_target {
                        SceneLoadOp::Load
                    } else {
                        has_cleared_target = true;
                        SceneLoadOp::Clear
                    };
                    let frame = SceneFrame {
                        output_width: scene_phys_size.0,
                        output_height: scene_phys_size.1,
                        logical_size: src_logical_size,
                        output_scale: scene_scale,
                        output_transform: scene_transform,
                        // Color matrix runs ONCE as a post-composite pass at the end of the frame
                        // so both windows and blurred backdrops are corrected without double-apply.
                        color_matrix: None,
                        clear_color,
                        items: &pass_items,
                    };
                    let mut resources = SceneResources {
                        dmabufs: Some(&self.dmabuf_cache),
                        shm: Some(&self.shm_cache),
                        single_pixel: Some(&self.single_pixel_cache),
                        panels: Some(panel_host_ref),
                        external_views: &deco_external_views,
                        backdrop_blur: Some(&self.backdrop_blur),
                        ssd_atlas: Some(self.ssd_builder.atlas_mut()),
                    };
                    let res = self.compositor.encode_pass_with_damage(
                        ctx,
                        &mut encoder,
                        active_view,
                        target_format,
                        &frame,
                        &mut resources,
                        load_op,
                        partial_render_damage.as_deref(),
                    );
                    if let Err(err) = res {
                        if let Some(inter) = taken_intermediate {
                            self.intermediate_target = Some(inter);
                        }
                        drawn_dmabuf_set.clear();
                        self.active_dmabuf_set_scratch = drawn_dmabuf_set;
                        self.ordered_windows_scratch = ordered_windows;
                        self.window_ssd_specs_scratch = window_ssd_specs;
                        self.active_fades_scratch = active_fades;
                        return Err(err);
                    }
                    scene_passes_encoded += 1;
                    pass_items.clear();
                }
            }};
        }

        let mut planned_iter = pending_items.into_iter();
        let mut cursor = 0_usize;
        for backdrop in planned_backdrops {
            while cursor < backdrop.insert_before_item {
                if let Some(item) = planned_iter.next() {
                    pass_items.push(item);
                }
                cursor += 1;
            }
            if let Some(hit_quad) = backdrop.cached_hit {
                total_blur_stats.backdrop_cache_hits =
                    total_blur_stats.backdrop_cache_hits.saturating_add(1);
                pass_items.push(SceneItem::PhysicalTexturedQuad {
                    texture: SceneTextureKey::CachedBackdrop(hit_quad.key),
                    phys_rect: hit_quad.phys_rect,
                });
            } else {
                // Only split the SceneCompositor pass when this dirty panel actually samples the
                // framebuffer below it (`blur_px > 0`); shadow-only panels render purely into
                // their own cached texture without reading `active_view`.
                if backdrop.phys_region.blur_px > 0 {
                    flush_pass_items!(true);
                }
                match self.backdrop_blur.update_cached_backdrop(
                    ctx,
                    &mut encoder,
                    backdrop.cache_key,
                    active_view,
                    blur_source_key,
                    target_format,
                    scene_phys_size,
                    &backdrop.phys_region,
                    backdrop.fingerprint,
                ) {
                    Ok((maybe_quad, stats)) => {
                        total_blur_stats.accumulate(stats);
                        if let Some(quad) = maybe_quad {
                            pass_items.push(SceneItem::PhysicalTexturedQuad {
                                texture: SceneTextureKey::CachedBackdrop(quad.key),
                                phys_rect: quad.phys_rect,
                            });
                        } else {
                            let _ = self
                                .compositor
                                .evict_texture(SceneTextureKey::CachedBackdrop(backdrop.cache_key));
                        }
                    }
                    Err(err) => {
                        if let Some(inter) = taken_intermediate {
                            self.intermediate_target = Some(inter);
                        }
                        drawn_dmabuf_set.clear();
                        self.active_dmabuf_set_scratch = drawn_dmabuf_set;
                        self.ordered_windows_scratch = ordered_windows;
                        self.window_ssd_specs_scratch = window_ssd_specs;
                        self.active_fades_scratch = active_fades;
                        return Err(err);
                    }
                }
            }
        }
        pass_items.extend(planned_iter);

        // Flush remaining items (and guarantee at least one Clear pass even for an empty scene).
        flush_pass_items!(true);
        let _ = has_cleared_target;

        // Return reusable scratch buffers to `self` before the optional intermediate blit / CTM
        // pass so every error exit path leaves scratch buffers restored consistently.
        drawn_dmabuf_set.clear();
        self.active_dmabuf_set_scratch = drawn_dmabuf_set;
        self.ordered_windows_scratch = ordered_windows;
        self.window_ssd_specs_scratch = window_ssd_specs;
        self.active_fades_scratch = active_fades;

        // Finalize intermediate target onto `target_view` inside the exact same `CommandEncoder`
        // (still 1 queue submit!):
        // - Mirror target: aspect-preserving letterbox/pillarbox blit with target transform + CTM.
        // - Non-mirror with active CTM: single fullscreen `ColorMatrixPass` (blits & grades both
        //   windows and blurred backdrops identically to hardware CRTC `CTM`).
        // - Non-mirror blur intermediate without CTM: 1:1 physical blit onto `target_view`.
        if let Some(inter) = taken_intermediate {
            let final_res = if let Some(letterbox) = mirror_letterbox {
                let blit_item = [SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                    quad: SceneQuad::new(screen_pose(letterbox.dst_rect, 1.0)),
                }];
                let blit_frame = SceneFrame {
                    output_width: out_w,
                    output_height: out_h,
                    logical_size: target_logical,
                    output_scale: effective_scale,
                    output_transform: spec.transform,
                    color_matrix: active_color_matrix,
                    clear_color: [0.0, 0.0, 0.0, 1.0],
                    items: &blit_item,
                };
                let external = [(
                    INTERMEDIATE_SCENE_VIEW_ID,
                    ExternalTextureRef {
                        view: &inter.view,
                        generation: inter.generation,
                    },
                )];
                let mut resources = SceneResources {
                    external_views: &external,
                    ..SceneResources::default()
                };
                self.compositor.encode_pass(
                    ctx,
                    &mut encoder,
                    target_view,
                    target_format,
                    &blit_frame,
                    &mut resources,
                    SceneLoadOp::Clear,
                )
            } else if let Some(ctm) = active_color_matrix {
                self.compositor
                    .encode_color_matrix_pass(
                        ctx,
                        &mut encoder,
                        &inter.view,
                        target_view,
                        target_format,
                        ctm,
                    )
                    .map(|_| ())
            } else {
                let blit_item = [SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                    quad: SceneQuad::new(screen_pose(
                        Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
                        1.0,
                    )),
                }];
                let blit_frame = SceneFrame::new(out_w, out_h, clear_color, &blit_item);
                let external = [(
                    INTERMEDIATE_SCENE_VIEW_ID,
                    ExternalTextureRef {
                        view: &inter.view,
                        generation: inter.generation,
                    },
                )];
                let mut resources = SceneResources {
                    external_views: &external,
                    ..SceneResources::default()
                };
                self.compositor.encode_pass(
                    ctx,
                    &mut encoder,
                    target_view,
                    target_format,
                    &blit_frame,
                    &mut resources,
                    SceneLoadOp::Clear,
                )
            };
            self.intermediate_target = Some(inter);
            final_res?;
            scene_passes_encoded += 1;
        }

        // 6. Bracket ONLY DMA-BUFs actually sampled in this frame pass (plus any scanout slot and
        //    staged explicit-sync semaphores) with merged foreign-queue acquire/release barriers in
        //    ONE `wgpu::Queue::submit` call.
        let active_dmabuf_textures: Vec<&ImportedClientTexture> = drawn_dmabuf_ids
            .iter()
            .filter_map(|&id| self.dmabuf_cache.get(id))
            .collect();
        let active_dmabuf_count = active_dmabuf_textures.len();

        let scene_cmd = encoder.finish();
        let submitted_command_buffers =
            submit_stage_b_commands(ctx, scene_cmd, &active_dmabuf_textures, hooks)?;

        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: total_blur_stats,
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count,
            used_intermediate_blur_target: use_intermediate,
            submitted_command_buffers,
        })
    }

    /// Strict session-lock rendering pass: clears to opaque black (`[0.0, 0.0, 0.0, 1.0]`),
    /// completely suppresses wallpaper, all client windows, Luau/SSD decorations, popups, X11
    /// override-redirect windows, overview HUD, DnD icons, and all `kylver_shell_v1` panels, and
    /// composites **only** this output's committed `ext_session_lock_surface_v1` (either
    /// `kylver_rune_surface_v1` via `MemfdPanelHost` or standard `wl_shm`/DMA-BUF/single-pixel)
    /// plus an optional cursor.
    ///
    /// When the output has no committed lock surface yet, or when the session is in `Locking` or
    /// `LockedCrashed`, renders solid opaque black (plus optional cursor) only.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors render_output_frame_into_view_inner single-submit contract for locked frames"
    )]
    fn render_locked_output_frame_into_view_inner(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        hooks: StageBSubmitHooks<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        const LOCK_CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

        let (out_w, out_h) = spec.physical_size;
        let effective_scale = spec.effective_scale();
        let target_logical = spec.effective_logical_size();
        let scene_output_id = spec.mirror_source.unwrap_or(spec.output_id);
        let core_output_snap = state.core.output(scene_output_id).cloned();
        let multi_output = state.core.outputs().len() > 1;

        let source_logical_rect = if spec.mirror_source.is_some() {
            core_output_snap
                .as_ref()
                .map(|o| o.logical_rect)
                .unwrap_or(Rect::new(
                    spec.logical_rect.x,
                    spec.logical_rect.y,
                    target_logical[0],
                    target_logical[1],
                ))
        } else {
            Rect::new(
                spec.logical_rect.x,
                spec.logical_rect.y,
                target_logical[0],
                target_logical[1],
            )
        };
        let src_origin_x = source_logical_rect.x;
        let src_origin_y = source_logical_rect.y;
        let src_logical_w = source_logical_rect.width.max(1.0);
        let src_logical_h = source_logical_rect.height.max(1.0);
        let src_logical_size = [src_logical_w, src_logical_h];

        let mirror_letterbox = spec
            .mirror_source
            .map(|_| compute_mirror_letterbox_viewport(src_logical_size, target_logical));
        let active_color_matrix = spec
            .color_matrix
            .filter(|&matrix| !is_identity_color_matrix(matrix));

        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();

        let active_lock_client = state.session_lock.active_client_id();

        let committed_lock_surface = (state.core.session_lock_phase()
            == kylver_core::SessionLockPhase::Locked)
            .then(|| {
                state
                    .session_lock
                    .committed_surface_for_output(scene_output_id)
                    .map(|entry| entry.lock_surface.wl_surface().clone())
            })
            .flatten();

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-locked-frame-encoder"),
                });

        let (dirty_panels_encoded, lock_rune_panel_id) = if let Some(ref lock_wl) =
            committed_lock_surface
        {
            self.sync_and_encode_lock_rune_surface(state, panel_host, &mut encoder, &lock_wl.id())?
        } else {
            // Reclaim GPU resources for any dead Rune lock surfaces even while rendering black.
            let _ = state.rune_surfaces.prune_dead_surfaces();
            for removed_id in state.rune_surfaces.take_removed_panel_ids() {
                let _ = panel_host.unregister_panel(removed_id);
                let _ = self
                    .compositor
                    .evict_texture(SceneTextureKey::ShellPanel(removed_id));
            }
            (0, None)
        };

        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();

        let max_tex_dim = ctx.device().limits().max_texture_dimension_2d.max(1);
        let (scene_phys_size, scene_scale, scene_transform) =
            if let Some(letterbox) = mirror_letterbox {
                let mir_w = (letterbox.dst_rect.width * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_h = (letterbox.dst_rect.height * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_scale = ((mir_w as f32) / src_logical_w).clamp(0.5, 4.0);
                ((mir_w, mir_h), mir_scale, OutputTransform::Normal)
            } else {
                ((out_w, out_h), effective_scale, spec.transform)
            };

        let software_cursor_metrics = if options.include_cursor {
            let icon = if active_lock_client.is_some()
                && let CursorImageStatus::Named(named) = state.cursor_status
            {
                named
            } else {
                CursorIcon::Default
            };
            let scale_120 = scale_to_scale_120(scene_scale);
            Some(self.ensure_software_cursor_uploaded(ctx, state, icon, scale_120)?)
        } else {
            None
        };

        let lock_cursor_surface = if options.include_cursor
            && let Some(ref lock_client) = active_lock_client
            && let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && cursor_surface.alive()
            && cursor_surface
                .client()
                .is_some_and(|client| client.id() == *lock_client)
        {
            Some(cursor_surface.clone())
        } else {
            None
        };

        let synced = self.sync_lock_surface_buffers(
            ctx,
            state,
            if lock_rune_panel_id.is_some() {
                None
            } else {
                committed_lock_surface.as_ref()
            },
            lock_cursor_surface.as_ref(),
        );

        let use_intermediate = mirror_letterbox.is_some() || active_color_matrix.is_some();
        let taken_intermediate = if use_intermediate {
            Some(self.take_or_create_intermediate_target(
                ctx,
                scene_phys_size.0,
                scene_phys_size.1,
                target_format,
            ))
        } else {
            None
        };
        let active_view = taken_intermediate.as_ref().map_or(target_view, |t| &t.view);

        let mut pending_items: Vec<SceneItem<'_>> = Vec::with_capacity(8);

        if let Some(panel_id) = lock_rune_panel_id {
            if panel_host_ref.panel(panel_id).is_some() {
                let quad = SceneQuad::new(screen_pose(
                    Rect::new(0.0, 0.0, src_logical_w, src_logical_h),
                    1.0,
                ));
                pending_items.push(SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ShellPanel(panel_id),
                    quad,
                });
            }
        } else if let Some(ref lock_wl) = committed_lock_surface {
            push_surface_tree_items(&mut pending_items, lock_wl, (0, 0), 1.0, &synced);
        }

        let local_pointer = Point::<f64, Logical>::from((
            state.pointer_location.x - f64::from(src_origin_x),
            state.pointer_location.y - f64::from(src_origin_y),
        ));
        let pointer_on_output = !multi_output
            || (local_pointer.x >= -64.0
                && local_pointer.y >= -64.0
                && local_pointer.x <= f64::from(src_logical_w) + 64.0
                && local_pointer.y <= f64::from(src_logical_h) + 64.0);

        if pointer_on_output
            && let Some((cursor_w, cursor_h, cursor_hx, cursor_hy)) = software_cursor_metrics
        {
            let lock_cursor_hidden = active_lock_client.is_some()
                && matches!(state.cursor_status, CursorImageStatus::Hidden);
            if !lock_cursor_hidden {
                if let Some(ref cursor_surface) = lock_cursor_surface {
                    let hotspot = with_states(cursor_surface, |states| {
                        states
                            .data_map
                            .get::<CursorImageSurfaceData>()
                            .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
                            .unwrap_or_default()
                    });
                    let cx = local_pointer.x.round() as i32 - hotspot.x;
                    let cy = local_pointer.y.round() as i32 - hotspot.y;
                    let before = pending_items.len();
                    push_surface_tree_items(
                        &mut pending_items,
                        cursor_surface,
                        (cx, cy),
                        1.0,
                        &synced,
                    );
                    if pending_items.len() == before {
                        push_software_cursor_item(
                            &mut pending_items,
                            local_pointer,
                            (cursor_w, cursor_h),
                            (cursor_hx, cursor_hy),
                        );
                    }
                } else {
                    push_software_cursor_item(
                        &mut pending_items,
                        local_pointer,
                        (cursor_w, cursor_h),
                        (cursor_hx, cursor_hy),
                    );
                }
            }
        }

        let frame = SceneFrame {
            output_width: scene_phys_size.0,
            output_height: scene_phys_size.1,
            logical_size: src_logical_size,
            output_scale: scene_scale,
            output_transform: scene_transform,
            color_matrix: None,
            clear_color: LOCK_CLEAR_COLOR,
            items: &pending_items,
        };
        let mut resources = SceneResources {
            dmabufs: Some(&self.dmabuf_cache),
            shm: Some(&self.shm_cache),
            single_pixel: Some(&self.single_pixel_cache),
            panels: Some(panel_host_ref),
            external_views: &[],
            backdrop_blur: None,
            ssd_atlas: None,
        };
        let pass_res = self.compositor.encode_pass(
            ctx,
            &mut encoder,
            active_view,
            target_format,
            &frame,
            &mut resources,
            SceneLoadOp::Clear,
        );
        if let Err(err) = pass_res {
            if let Some(inter) = taken_intermediate {
                self.intermediate_target = Some(inter);
            }
            return Err(err);
        }
        let mut scene_passes_encoded = 1_usize;

        if let Some(inter) = taken_intermediate {
            let final_res = if let Some(letterbox) = mirror_letterbox {
                let blit_item = [SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                    quad: SceneQuad::new(screen_pose(letterbox.dst_rect, 1.0)),
                }];
                let blit_frame = SceneFrame {
                    output_width: out_w,
                    output_height: out_h,
                    logical_size: target_logical,
                    output_scale: effective_scale,
                    output_transform: spec.transform,
                    color_matrix: active_color_matrix,
                    clear_color: LOCK_CLEAR_COLOR,
                    items: &blit_item,
                };
                let external = [(
                    INTERMEDIATE_SCENE_VIEW_ID,
                    ExternalTextureRef {
                        view: &inter.view,
                        generation: inter.generation,
                    },
                )];
                let mut blit_resources = SceneResources {
                    external_views: &external,
                    ..SceneResources::default()
                };
                self.compositor.encode_pass(
                    ctx,
                    &mut encoder,
                    target_view,
                    target_format,
                    &blit_frame,
                    &mut blit_resources,
                    SceneLoadOp::Clear,
                )
            } else if let Some(ctm) = active_color_matrix {
                self.compositor
                    .encode_color_matrix_pass(
                        ctx,
                        &mut encoder,
                        &inter.view,
                        target_view,
                        target_format,
                        ctm,
                    )
                    .map(|_| ())
            } else {
                let blit_item = [SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                    quad: SceneQuad::new(screen_pose(
                        Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
                        1.0,
                    )),
                }];
                let blit_frame = SceneFrame::new(out_w, out_h, LOCK_CLEAR_COLOR, &blit_item);
                let external = [(
                    INTERMEDIATE_SCENE_VIEW_ID,
                    ExternalTextureRef {
                        view: &inter.view,
                        generation: inter.generation,
                    },
                )];
                let mut blit_resources = SceneResources {
                    external_views: &external,
                    ..SceneResources::default()
                };
                self.compositor.encode_pass(
                    ctx,
                    &mut encoder,
                    target_view,
                    target_format,
                    &blit_frame,
                    &mut blit_resources,
                    SceneLoadOp::Clear,
                )
            };
            self.intermediate_target = Some(inter);
            final_res?;
            scene_passes_encoded += 1;
        }

        let active_dmabuf_textures: Vec<&ImportedClientTexture> = synced
            .active_dmabuf_ids
            .iter()
            .filter_map(|&id| self.dmabuf_cache.get(id))
            .collect();
        let active_dmabuf_count = active_dmabuf_textures.len();

        let scene_cmd = encoder.finish();
        let submitted_command_buffers =
            submit_stage_b_commands(ctx, scene_cmd, &active_dmabuf_textures, hooks)?;

        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: BlurPassStats {
                output_pixels: u64::from(scene_phys_size.0) * u64::from(scene_phys_size.1),
                ..BlurPassStats::default()
            },
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count,
            used_intermediate_blur_target: use_intermediate,
            submitted_command_buffers,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors render_output_frame_into_view_inner single-submit contract for frozen screenshot frames"
    )]
    fn render_frozen_output_frame_into_view_inner(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
        hooks: StageBSubmitHooks<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        const FROZEN_CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

        let (out_w, out_h) = spec.physical_size;
        let effective_scale = spec.effective_scale();
        let target_logical = spec.effective_logical_size();
        let scene_output_id = spec.mirror_source.unwrap_or(spec.output_id);
        let core_output_snap = state.core.output(scene_output_id).cloned();
        let multi_output = state.core.outputs().len() > 1;

        let source_logical_rect = if spec.mirror_source.is_some() {
            core_output_snap
                .as_ref()
                .map(|o| o.logical_rect)
                .unwrap_or(Rect::new(
                    spec.logical_rect.x,
                    spec.logical_rect.y,
                    target_logical[0],
                    target_logical[1],
                ))
        } else {
            Rect::new(
                spec.logical_rect.x,
                spec.logical_rect.y,
                target_logical[0],
                target_logical[1],
            )
        };
        let src_origin_x = source_logical_rect.x;
        let src_origin_y = source_logical_rect.y;
        let src_logical_w = source_logical_rect.width.max(1.0);
        let src_logical_h = source_logical_rect.height.max(1.0);
        let src_logical_size = [src_logical_w, src_logical_h];

        let mirror_letterbox = spec
            .mirror_source
            .map(|_| compute_mirror_letterbox_viewport(src_logical_size, target_logical));
        let active_color_matrix = spec
            .color_matrix
            .filter(|&matrix| !is_identity_color_matrix(matrix));

        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-frozen-frame-encoder"),
                });
        let dirty_panels_encoded =
            self.sync_and_encode_shell_panels(state, panel_host, &mut encoder)?;

        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();

        let max_tex_dim = ctx.device().limits().max_texture_dimension_2d.max(1);
        let (scene_phys_size, scene_scale, scene_transform) =
            if let Some(letterbox) = mirror_letterbox {
                let mir_w = (letterbox.dst_rect.width * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_h = (letterbox.dst_rect.height * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_scale = ((mir_w as f32) / src_logical_w).clamp(0.5, 4.0);
                ((mir_w, mir_h), mir_scale, OutputTransform::Normal)
            } else {
                ((out_w, out_h), effective_scale, spec.transform)
            };

        let software_cursor_metrics = if options.include_cursor {
            let icon = if let CursorImageStatus::Named(named) = state.cursor_status {
                named
            } else {
                CursorIcon::Default
            };
            let scale_120 = scale_to_scale_120(scene_scale);
            Some(self.ensure_software_cursor_uploaded(ctx, state, icon, scale_120)?)
        } else {
            None
        };

        let use_intermediate = mirror_letterbox.is_some() || active_color_matrix.is_some();
        let taken_intermediate = if use_intermediate {
            Some(self.take_or_create_intermediate_target(
                ctx,
                scene_phys_size.0,
                scene_phys_size.1,
                target_format,
            ))
        } else {
            None
        };
        let active_view = taken_intermediate
            .as_ref()
            .map_or(target_view, |inter| &inter.view);

        let mut pending_items: Vec<SceneItem> = Vec::with_capacity(4);

        // Layer 0..8: Frozen desktop snapshot (windows, popovers, overview, shell panels).
        pending_items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(FROZEN_CAPTURE_VIEW_ID),
            quad: SceneQuad::new(screen_pose(
                Rect::new(0.0, 0.0, src_logical_w, src_logical_h),
                1.0,
            )),
        });

        // Layer 8b: Live interactive capture overlay / HUD stacked above the frozen backdrop.
        let mut panels_btf = state.shell.visible_panels_front_to_back();
        panels_btf.reverse();
        for panel in panels_btf {
            if !matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            ) {
                continue;
            }
            if !panel_belongs_to_output(
                panel,
                state,
                scene_output_id,
                core_output_snap.as_ref(),
                multi_output,
            ) {
                continue;
            }
            if panel_host_ref
                .panel(panel.id)
                .and_then(|s| s.texture_view())
                .is_none()
            {
                continue;
            }
            pending_items.push(SceneItem::TexturedQuad {
                texture: SceneTextureKey::ShellPanel(panel.id),
                quad: SceneQuad::new(screen_pose(panel_geometry_rect(panel), 1.0)),
            });
        }

        // Layer 10: Live pointer cursor above capture-overlay.
        let local_pointer = Point::<f64, Logical>::from((
            state.pointer_location.x - f64::from(src_origin_x),
            state.pointer_location.y - f64::from(src_origin_y),
        ));
        let pointer_on_output = !multi_output
            || (local_pointer.x >= -64.0
                && local_pointer.y >= -64.0
                && local_pointer.x <= f64::from(src_logical_w) + 64.0
                && local_pointer.y <= f64::from(src_logical_h) + 64.0);
        if pointer_on_output
            && let Some((cursor_w, cursor_h, cursor_hx, cursor_hy)) = software_cursor_metrics
        {
            push_software_cursor_item(
                &mut pending_items,
                local_pointer,
                (cursor_w, cursor_h),
                (cursor_hx, cursor_hy),
            );
        }

        let Some(frozen) = self.frozen_outputs.get(&scene_output_id) else {
            if let Some(inter) = taken_intermediate {
                self.intermediate_target = Some(inter);
            }
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        };
        let frozen_external = [(
            FROZEN_CAPTURE_VIEW_ID,
            ExternalTextureRef {
                view: &frozen.base.view,
                generation: frozen.base.generation,
            },
        )];
        let frame = SceneFrame {
            output_width: scene_phys_size.0,
            output_height: scene_phys_size.1,
            logical_size: src_logical_size,
            output_scale: scene_scale,
            output_transform: scene_transform,
            color_matrix: None,
            clear_color: FROZEN_CLEAR_COLOR,
            items: &pending_items,
        };
        let mut resources = SceneResources {
            dmabufs: None,
            shm: Some(&self.shm_cache),
            single_pixel: None,
            panels: Some(panel_host_ref),
            external_views: &frozen_external,
            backdrop_blur: None,
            ssd_atlas: None,
        };
        let pass_res = self.compositor.encode_pass(
            ctx,
            &mut encoder,
            active_view,
            target_format,
            &frame,
            &mut resources,
            SceneLoadOp::Clear,
        );
        if let Err(err) = pass_res {
            if let Some(inter) = taken_intermediate {
                self.intermediate_target = Some(inter);
            }
            return Err(err);
        }
        let mut scene_passes_encoded = 1_usize;

        if let Some(inter) = taken_intermediate {
            let final_res = if let Some(letterbox) = mirror_letterbox {
                let blit_item = [SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                    quad: SceneQuad::new(screen_pose(letterbox.dst_rect, 1.0)),
                }];
                let blit_frame = SceneFrame {
                    output_width: out_w,
                    output_height: out_h,
                    logical_size: target_logical,
                    output_scale: effective_scale,
                    output_transform: spec.transform,
                    color_matrix: active_color_matrix,
                    clear_color: FROZEN_CLEAR_COLOR,
                    items: &blit_item,
                };
                let external = [(
                    INTERMEDIATE_SCENE_VIEW_ID,
                    ExternalTextureRef {
                        view: &inter.view,
                        generation: inter.generation,
                    },
                )];
                let mut blit_resources = SceneResources {
                    external_views: &external,
                    ..SceneResources::default()
                };
                self.compositor.encode_pass(
                    ctx,
                    &mut encoder,
                    target_view,
                    target_format,
                    &blit_frame,
                    &mut blit_resources,
                    SceneLoadOp::Clear,
                )
            } else if let Some(ctm) = active_color_matrix {
                self.compositor
                    .encode_color_matrix_pass(
                        ctx,
                        &mut encoder,
                        &inter.view,
                        target_view,
                        target_format,
                        ctm,
                    )
                    .map(|_| ())
            } else {
                let blit_item = [SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
                    quad: SceneQuad::new(screen_pose(
                        Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
                        1.0,
                    )),
                }];
                let blit_frame = SceneFrame::new(out_w, out_h, FROZEN_CLEAR_COLOR, &blit_item);
                let external = [(
                    INTERMEDIATE_SCENE_VIEW_ID,
                    ExternalTextureRef {
                        view: &inter.view,
                        generation: inter.generation,
                    },
                )];
                let mut blit_resources = SceneResources {
                    external_views: &external,
                    ..SceneResources::default()
                };
                self.compositor.encode_pass(
                    ctx,
                    &mut encoder,
                    target_view,
                    target_format,
                    &blit_frame,
                    &mut blit_resources,
                    SceneLoadOp::Clear,
                )
            };
            self.intermediate_target = Some(inter);
            final_res?;
            scene_passes_encoded += 1;
        }

        let scene_cmd = encoder.finish();
        let submitted_command_buffers = submit_stage_b_commands(ctx, scene_cmd, &[], hooks)?;

        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: BlurPassStats {
                output_pixels: u64::from(scene_phys_size.0) * u64::from(scene_phys_size.1),
                ..BlurPassStats::default()
            },
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count: 0,
            used_intermediate_blur_target: use_intermediate,
            submitted_command_buffers,
        })
    }

    /// Returns `true` if at least one output currently has a frozen screenshot texture cached.
    #[must_use]
    pub(crate) fn has_frozen_frames(&self) -> bool {
        !self.frozen_outputs.is_empty()
    }

    /// Releases all frozen screenshot GPU textures and evicts any cached external bind group.
    /// Returns `true` if any frozen textures were present and cleared.
    pub(crate) fn clear_frozen_frames(&mut self) -> bool {
        if self.frozen_outputs.is_empty() {
            return false;
        }
        self.frozen_outputs.clear();
        let _ = self
            .compositor
            .evict_texture(SceneTextureKey::ExternalView(FROZEN_CAPTURE_VIEW_ID));
        true
    }

    /// Snapshots all enabled non-mirrored outputs (or the focused output fallback) into dedicated
    /// `Rgba8Unorm` GPU textures with `exclude_capture_ui: true` before `capture-overlay` takes
    /// focus. Also captures a freeze-time cursor variant for any output under the pointer so
    /// toggling "Include cursor" captures the exact pre-overlay cursor.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering any output snapshot fails.
    pub(crate) fn capture_frozen_frames_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
    ) -> Result<(), GpuError> {
        if panel_host.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let max_dim = panel_host
            .context()
            .device()
            .limits()
            .max_texture_dimension_2d
            .max(1);

        let mut specs: Vec<OutputRenderTargetSpec> = state
            .outputs
            .iter()
            .filter(|out| out.enabled && out.mirror_of.is_none())
            .map(|out| {
                let scale =
                    f32::from(u16::try_from(out.info.scale_120.clamp(60, 480)).unwrap_or(120))
                        / 120.0;
                let log_w = out.logical_rect.width.round().max(1.0);
                let log_h = out.logical_rect.height.round().max(1.0);
                let phys_w = (log_w * scale).round().clamp(1.0, max_dim as f32) as u32;
                let phys_h = (log_h * scale).round().clamp(1.0, max_dim as f32) as u32;
                OutputRenderTargetSpec {
                    output_id: out.id,
                    logical_rect: out.logical_rect,
                    physical_size: (phys_w, phys_h),
                    scale,
                    transform: OutputTransform::Normal,
                    mirror_source: None,
                    color_matrix: None,
                }
            })
            .collect();

        if specs.is_empty() {
            let focused_id = state.core.focused_output();
            let out_size = state.core.output_size();
            let w = u32::try_from(out_size.width.max(1)).unwrap_or(1);
            let h = u32::try_from(out_size.height.max(1)).unwrap_or(1);
            specs.push(OutputRenderTargetSpec::unscaled(focused_id, (w, h)));
        }

        let multi_output = state.core.outputs().len() > 1;
        let pointer_loc = state.pointer_location;
        let mut captured: HashMap<OutputId, FrozenOutputFrame> =
            HashMap::with_capacity(specs.len());

        for target_spec in specs {
            let (phys_w, phys_h) = target_spec.physical_size;
            let base_gen = self.allocate_target_generation();
            let base = PooledRenderTarget::new(
                panel_host.context().device(),
                "kylver-stage-b-frozen-base",
                phys_w,
                phys_h,
                wgpu::TextureFormat::Rgba8Unorm,
                base_gen,
            );
            self.render_output_frame_into_view(
                state,
                panel_host,
                &base.view,
                Some(&base.texture),
                base.format,
                target_spec,
                StageBRenderOptions {
                    include_cursor: false,
                    exclude_capture_ui: true,
                    only_window: None,
                    target_source_key: None,
                },
            )?;

            let local_px = pointer_loc.x - f64::from(target_spec.logical_rect.x);
            let local_py = pointer_loc.y - f64::from(target_spec.logical_rect.y);
            let pointer_on_output = !multi_output
                || (local_px >= -64.0
                    && local_py >= -64.0
                    && local_px <= f64::from(target_spec.logical_rect.width) + 64.0
                    && local_py <= f64::from(target_spec.logical_rect.height) + 64.0);

            let with_cursor = if pointer_on_output {
                let cursor_gen = self.allocate_target_generation();
                let cursor_target = PooledRenderTarget::new(
                    panel_host.context().device(),
                    "kylver-stage-b-frozen-cursor",
                    phys_w,
                    phys_h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    cursor_gen,
                );
                self.render_output_frame_into_view(
                    state,
                    panel_host,
                    &cursor_target.view,
                    Some(&cursor_target.texture),
                    cursor_target.format,
                    target_spec,
                    StageBRenderOptions {
                        include_cursor: true,
                        exclude_capture_ui: true,
                        only_window: None,
                        target_source_key: None,
                    },
                )?;
                Some(cursor_target)
            } else {
                None
            };

            captured.insert(
                target_spec.output_id,
                FrozenOutputFrame {
                    base,
                    with_cursor,
                    scale: target_spec.scale,
                },
            );
        }

        let _ = self
            .compositor
            .evict_texture(SceneTextureKey::ExternalView(FROZEN_CAPTURE_VIEW_ID));
        self.frozen_outputs = captured;
        Ok(())
    }

    /// Reads a screenshot crop directly from the focused output's frozen snapshot texture (with
    /// optional freeze-time cursor) when frozen screenshot mode is active.
    pub(crate) fn read_frozen_screenshot_sync(
        &mut self,
        state: &KylverState,
        panel_host: &MemfdPanelHost,
        crop: CaptureCropRect,
        logical_output_dims: (u32, u32),
        include_cursor: bool,
    ) -> Option<Result<CaptureReadbackResult, GpuError>> {
        let focused_id = state.core.focused_output();
        let frozen = self.frozen_outputs.get(&focused_id)?;
        let target = if include_cursor {
            frozen.with_cursor.as_ref().unwrap_or(&frozen.base)
        } else {
            &frozen.base
        };
        let phys_crop = if (target.width, target.height) == logical_output_dims {
            crop
        } else {
            let scaled = logical_rect_to_physical_transformed(
                Rect::new(
                    crop.x as f32,
                    crop.y as f32,
                    crop.width as f32,
                    crop.height as f32,
                ),
                [logical_output_dims.0 as f32, logical_output_dims.1 as f32],
                (target.width, target.height),
                frozen.scale,
                OutputTransform::Normal,
            );
            let x = (scaled.x.round().max(0.0) as u32).min(target.width.saturating_sub(1));
            let y = (scaled.y.round().max(0.0) as u32).min(target.height.saturating_sub(1));
            let max_w = target.width.saturating_sub(x).max(1);
            let max_h = target.height.saturating_sub(y).max(1);
            let w = (scaled.width.round().max(1.0) as u32).min(max_w);
            let h = (scaled.height.round().max(1.0) as u32).min(max_h);
            CaptureCropRect::new(x, y, w, h)
        };
        Some(self.capture_readback.read_region_sync(
            panel_host.context(),
            &target.texture,
            target.format,
            (target.width, target.height),
            phys_crop,
        ))
    }

    /// Synchronizes and encodes **only** the `kylver_rune_surface_v1` backing `lock_surface_id`
    /// while locked, without touching any desktop `kylver-shell` panels or client Rune windows.
    fn sync_and_encode_lock_rune_surface(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        encoder: &mut wgpu::CommandEncoder,
        lock_surface_id: &ObjectId,
    ) -> Result<(usize, Option<PanelId>), GpuError> {
        let _ = state.rune_surfaces.prune_dead_surfaces();
        for removed_id in state.rune_surfaces.take_removed_panel_ids() {
            let _ = panel_host.unregister_panel(removed_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShellPanel(removed_id));
        }

        let mut dirty_encoded = 0_usize;
        let mut deferred_dones: Vec<(PanelId, u32, u32)> = Vec::new();
        let mut device_lost = false;
        let mut resolved_panel_id: Option<PanelId> = None;

        if let Some(record) = state.rune_surfaces.surface_mut(lock_surface_id)
            && (record.pending_commit.is_some()
                || (record.logical_width > 0 && record.logical_height > 0)
                || panel_host.panel(record.id).is_some())
        {
            let width = record.logical_width.clamp(1, MAX_RUNE_SURFACE_DIMENSION);
            let height = record.logical_height.clamp(1, MAX_RUNE_SURFACE_DIMENSION);
            resolved_panel_id = Some(record.id);

            if panel_host.panel(record.id).is_none() {
                if let Err(err) =
                    panel_host.register_panel(record.id, &record.panel_key, width, height)
                {
                    for old in record.superseded_atlas_commits.drain(..) {
                        if record.resource.is_alive() {
                            record.resource.frame_done(old.slot_idx, old.frame_seq);
                        }
                    }
                    if let Some(commit) = record.pending_commit.take()
                        && record.resource.is_alive()
                    {
                        record
                            .resource
                            .frame_done(commit.slot_idx, commit.frame_seq);
                    }
                    if matches!(err, GpuError::DeviceLost) {
                        device_lost = true;
                    } else {
                        warn!(
                            panel = %record.id,
                            key = %record.panel_key,
                            error = %err,
                            "failed to register lock kylver_rune_surface_v1 on MemfdPanelHost"
                        );
                        resolved_panel_id = None;
                    }
                }
            } else if panel_host
                .panel(record.id)
                .is_some_and(|existing| existing.width() != width || existing.height() != height)
                && let Err(err) = panel_host.resize(record.id, width, height)
            {
                if matches!(err, GpuError::DeviceLost) {
                    for old in record.superseded_atlas_commits.drain(..) {
                        if record.resource.is_alive() {
                            record.resource.frame_done(old.slot_idx, old.frame_seq);
                        }
                    }
                    if let Some(commit) = record.pending_commit.take()
                        && record.resource.is_alive()
                    {
                        record
                            .resource
                            .frame_done(commit.slot_idx, commit.frame_seq);
                    }
                    device_lost = true;
                } else {
                    warn!(
                        panel = %record.id,
                        width,
                        height,
                        error = %err,
                        "failed to resize lock kylver_rune_surface_v1"
                    );
                }
            }

            if !device_lost
                && resolved_panel_id.is_some()
                && let Some(ring) = record.pending_ring.take()
                && let Err(err) = panel_host.attach_ring(record.id, ring)
            {
                warn!(
                    panel = %record.id,
                    error = %err,
                    "failed to attach memfd ring for lock kylver_rune_surface_v1"
                );
            }

            if !device_lost
                && resolved_panel_id.is_some()
                && let Some(commit) = record.pending_commit.take()
            {
                let mut synced_superseded =
                    Vec::with_capacity(record.superseded_atlas_commits.len());
                for superseded in record.superseded_atlas_commits.drain(..) {
                    if let Err(err) = panel_host.queue_commit(record.id, superseded) {
                        warn!(
                            panel = %record.id,
                            frame_seq = superseded.frame_seq,
                            error = %err,
                            "skipping faulty superseded lock kylver_rune_surface_v1 atlas commit"
                        );
                        if record.resource.is_alive() {
                            record
                                .resource
                                .frame_done(superseded.slot_idx, superseded.frame_seq);
                        }
                    } else {
                        synced_superseded.push(superseded);
                    }
                }
                match panel_host.ingest_commit_into_encoder(record.id, &commit, encoder) {
                    Ok(encoded) => {
                        if encoded {
                            dirty_encoded += 1;
                        }
                        record.last_frame_seq = Some(commit.frame_seq);
                        for superseded in synced_superseded {
                            deferred_dones.push((
                                record.id,
                                superseded.slot_idx,
                                superseded.frame_seq,
                            ));
                        }
                        deferred_dones.push((record.id, commit.slot_idx, commit.frame_seq));
                    }
                    Err(GpuError::DeviceLost) => {
                        if record.resource.is_alive() {
                            for superseded in synced_superseded {
                                record
                                    .resource
                                    .frame_done(superseded.slot_idx, superseded.frame_seq);
                            }
                            record
                                .resource
                                .frame_done(commit.slot_idx, commit.frame_seq);
                        }
                        device_lost = true;
                    }
                    Err(err) => {
                        warn!(
                            panel = %record.id,
                            frame_seq = commit.frame_seq,
                            error = %err,
                            "skipping faulty lock kylver_rune_surface_v1 commit"
                        );
                        if record.resource.is_alive() {
                            for superseded in synced_superseded {
                                record
                                    .resource
                                    .frame_done(superseded.slot_idx, superseded.frame_seq);
                            }
                            record
                                .resource
                                .frame_done(commit.slot_idx, commit.frame_seq);
                        }
                    }
                }
            }
        }

        for (panel_id, slot_idx, frame_seq) in deferred_dones {
            state
                .rune_surfaces
                .queue_frame_done(panel_id, slot_idx, frame_seq);
        }
        if device_lost {
            state.rune_surfaces.flush_frame_dones();
            return Err(GpuError::DeviceLost);
        }

        Ok((dirty_encoded, resolved_panel_id))
    }

    /// Synchronizes GPU buffers **only** for the committed lock surface (if standard Wayland
    /// `wl_shm`/DMA-BUF/single-pixel) and optional lock-client cursor surface.
    fn sync_lock_surface_buffers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        lock_surface: Option<&WlSurface>,
        cursor_surface: Option<&WlSurface>,
    ) -> SyncedSurfaceBuffers {
        let mut synced = SyncedSurfaceBuffers::default();
        let mut active_dmabuf_set = HashSet::new();
        let mut visited = HashSet::new();
        let mut surfaces = Vec::new();

        for root in lock_surface.into_iter().chain(cursor_surface) {
            with_surface_tree_downward(
                root,
                (),
                |_, _, ()| TraversalAction::DoChildren(()),
                |surf, _, ()| {
                    if visited.insert(surf.id()) {
                        surfaces.push(surf.clone());
                    }
                },
                |_, _, ()| true,
            );
        }

        for surface in &surfaces {
            if let Some(resolved) = self.sync_single_surface(ctx, state, surface) {
                if resolved.is_dmabuf
                    && let Some(buf_id) = resolved.buffer_id
                    && active_dmabuf_set.insert(buf_id)
                {
                    synced.active_dmabuf_ids.push(buf_id);
                }
                synced.surfaces.insert(surface.id(), resolved);
            }
        }

        synced
    }

    /// Resets every GPU cache, pipeline, pooled render target, SSD renderer, decoration host, and
    /// capture readback ring cleanly on `GPU_LOST`, triggers [`MemfdPanelHost::handle_gpu_reset`],
    /// and rebuilds [`SceneCompositor`] and [`DecorationRenderHost`] on the recreated
    /// [`VulkanHostContext`].
    ///
    /// # Errors
    /// Returns [`GpuError`] if recreating `panel_host`, `SceneCompositor`, or
    /// `DecorationRenderHost` fails.
    pub fn reset_for_gpu_lost(&mut self, panel_host: &mut MemfdPanelHost) -> Result<(), GpuError> {
        self.dmabuf_cache.clear();
        self.shm_cache.clear();
        self.single_pixel_cache.clear();
        self.backdrop_blur.invalidate();
        self.capture_readback.reset_for_gpu_lost();
        self.dmabuf_capture_blitter.reset_for_gpu_lost();
        self.ssd_builder.invalidate_all();
        self.scanout_stats.reset();
        self.retired_surface_buffers.clear();
        self.shm_commits.clear();
        self.surface_commit_revs.clear();
        self.buffer_commit_revs.clear();
        self.fallback_surfaces.clear();
        self.window_snapshots.clear();
        self.crossfades.clear();
        self.cursor_generation = u64::MAX;
        self.uploaded_cursor = None;
        self.wallpaper_slots[0].1 = None;
        self.wallpaper_slots[1].1 = None;
        self.clear_decorations();
        // Drop all GPU backing textures owned by `decoration_host` BEFORE `panel_host` tears down
        // the old `VulkanHostContext` / `VkDevice`.
        self.decoration_host.clear();
        self.intermediate_target = None;
        self.capture_target = None;
        self.frozen_outputs.clear();

        panel_host.handle_gpu_reset()?;
        self.compositor.reset_for_gpu_lost(panel_host.context())?;
        self.decoration_host
            .handle_gpu_reset(panel_host.context())?;
        self.deco_ctx_generation = panel_host.context_generation();
        Ok(())
    }

    /// Synchronous offscreen capture helper used by [`crate::capture`] for screenshots and
    /// `zwlr_screencopy_v1`: reuses `rendered_output` directly when eligible (zero redundant
    /// full-scene re-render) or renders a capture-filtered frame into the pooled offscreen
    /// `Rgba8Unorm` capture texture.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or reading back the capture region fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "capture helper threads state, panel host, optional rendered output, size, crop, options, and cursor flag"
    )]
    pub(crate) fn capture_region_sync_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        output_size: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let target_id = state.core.focused_output();
        let target_spec = OutputRenderTargetSpec::unscaled(target_id, output_size);
        self.capture_region_sync_for_output(
            state,
            panel_host,
            rendered_output,
            rendered_output.map(|_| target_id),
            target_spec,
            crop,
            options,
            rendered_has_cursor,
        )
    }

    /// Per-output synchronous capture helper for multi-output `zwlr_screencopy_v1` `wl_shm`
    /// fulfillment: reuses `rendered_output` directly only when `rendered_output_id` matches
    /// `target_spec.output_id`, otherwise renders `target_spec` into the pooled offscreen capture
    /// texture before reading back.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or reading back the capture region fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "per-output capture helper threads state, panel host, optional rendered output, target spec, crop, options, and cursor flag"
    )]
    pub(crate) fn capture_region_sync_for_output(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        rendered_output_id: Option<OutputId>,
        target_spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let output_size = target_spec.physical_size;
        let matches_rendered_output = rendered_output_id == Some(target_spec.output_id);
        let can_reuse_rendered = matches_rendered_output
            && can_reuse_rendered_output(
                state,
                rendered_output,
                output_size,
                options,
                rendered_has_cursor,
            );
        if can_reuse_rendered && let Some((tex, fmt, size)) = rendered_output {
            return self.capture_readback.read_region_sync(
                panel_host.context(),
                tex,
                fmt,
                size,
                crop,
            );
        }

        // Render capture-filtered scene for `target_spec` into pooled offscreen Rgba8Unorm target.
        let (out_w, out_h) = output_size;
        let target = self.take_or_create_capture_target(panel_host.context(), out_w, out_h)?;
        let render_res = self.render_output_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            target_spec,
            options,
        );
        let read_res = match render_res {
            Ok(_report) => self.capture_readback.read_region_sync(
                panel_host.context(),
                &target.texture,
                target.format,
                (target.width, target.height),
                crop,
            ),
            Err(err) => Err(err),
        };
        self.capture_target = Some(target);
        read_res
    }

    /// Per-output zero-copy GPU-to-DMA-BUF capture blit helper for `zwlr_screencopy_v1` (v3+) and
    /// `ext-image-copy-capture-v1`: blits `crop` directly into a client-supplied destination
    /// [`ScanoutDmabufDesc`] via [`DmabufCaptureBlitter`] with zero CPU readback.
    ///
    /// Reuses `rendered_output` directly (zero re-render) when `rendered_output_id` matches
    /// `target_spec.output_id` and its texture usages satisfy the selected blit strategy;
    /// otherwise renders `target_spec` into the pooled offscreen capture target before blitting.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering, DMA-BUF validation/import, GPU blit, or synchronization
    /// fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "zero-copy DMA-BUF capture helper threads state, panel host, optional rendered output, target spec, crop, options, cursor flag, and client destination descriptor"
    )]
    pub(crate) fn capture_dmabuf_for_output(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        rendered_output_id: Option<OutputId>,
        target_spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
        dst: &ScanoutDmabufDesc<'_>,
    ) -> Result<CaptureBlitReport, GpuError> {
        let output_size = target_spec.physical_size;
        let matches_rendered_output = rendered_output_id == Some(target_spec.output_id);
        let can_reuse_rendered = matches_rendered_output
            && can_reuse_rendered_output_for_dmabuf(
                state,
                rendered_output,
                output_size,
                options,
                rendered_has_cursor,
                dst.fourcc,
            );
        if can_reuse_rendered && let Some((tex, fmt, size)) = rendered_output {
            match self.dmabuf_capture_blitter.blit_to_dmabuf(
                panel_host.context(),
                tex,
                fmt,
                size,
                crop,
                dst,
            ) {
                Ok(report) => return Ok(report),
                Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
                Err(_) if !tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) => {
                    // Rendered scanout/swapchain texture lacked `TEXTURE_BINDING` while the
                    // client DMA-BUF modifier required `ShaderBlit`; fall through to the pooled
                    // offscreen capture target (`RENDER_ATTACHMENT | TEXTURE_BINDING | COPY_SRC`).
                }
                Err(err) => return Err(err),
            }
        }

        // Render capture-filtered scene for `target_spec` into pooled offscreen capture target
        // (`RENDER_ATTACHMENT | TEXTURE_BINDING | COPY_SRC`) and zero-copy blit into client DMA-BUF.
        let (out_w, out_h) = output_size;
        let target = self.take_or_create_capture_target(panel_host.context(), out_w, out_h)?;
        let render_res = self.render_output_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            target_spec,
            options,
        );
        let blit_res = match render_res {
            Ok(_report) => self.dmabuf_capture_blitter.blit_to_dmabuf(
                panel_host.context(),
                &target.texture,
                target.format,
                (target.width, target.height),
                crop,
                dst,
            ),
            Err(err) => Err(err),
        };
        self.capture_target = Some(target);
        blit_res
    }

    /// Non-blocking asynchronous capture copy helper used by [`crate::capture`] for active video
    /// recordings. Reuses `rendered_output` when eligible or renders a filtered scene into the
    /// pooled capture target, encodes a staging copy, submits it, and begins async `MAP_READ`.
    ///
    /// Returns `Ok(None)` if all staging slots are currently busy (backpressure).
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or encoding the staging copy fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "async capture helper threads state, panel host, optional rendered output, size, crop, options, and cursor flag"
    )]
    pub(crate) fn start_capture_region_async_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        output_size: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }

        let can_reuse_rendered = can_reuse_rendered_output(
            state,
            rendered_output,
            output_size,
            options,
            rendered_has_cursor,
        );
        if can_reuse_rendered && let Some((tex, fmt, size)) = rendered_output {
            let ctx = panel_host.context();
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-capture-async-copy"),
                    });
            let ticket =
                self.capture_readback
                    .encode_copy(ctx, &mut encoder, tex, fmt, size, crop)?;
            let _submission = ctx.queue().submit([encoder.finish()]);
            self.capture_readback.begin_map(ticket);
            return Ok(Some(ticket));
        }

        let (out_w, out_h) = output_size;
        let target = self.take_or_create_capture_target(panel_host.context(), out_w, out_h)?;
        let render_res = self.render_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            (target.width, target.height),
            options,
        );
        let encode_res = match render_res {
            Ok(_report) => {
                let ctx = panel_host.context();
                let mut encoder =
                    ctx.device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("kylver-capture-async-copy-offscreen"),
                        });
                match self.capture_readback.encode_copy(
                    ctx,
                    &mut encoder,
                    &target.texture,
                    target.format,
                    (target.width, target.height),
                    crop,
                ) {
                    Ok(ticket) => {
                        let _submission = ctx.queue().submit([encoder.finish()]);
                        self.capture_readback.begin_map(ticket);
                        Ok(Some(ticket))
                    }
                    Err(err) => Err(err),
                }
            }
            Err(err) => Err(err),
        };
        self.capture_target = Some(target);
        encode_res
    }

    fn take_or_create_capture_target(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
    ) -> Result<PooledRenderTarget, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let format = wgpu::TextureFormat::Rgba8Unorm;
        if let Some(existing) = self.capture_target.take()
            && existing.matches(width, height, format)
        {
            return Ok(existing);
        }
        let generation = self.allocate_target_generation();
        Ok(PooledRenderTarget::new(
            ctx.device(),
            "kylver-stage-b-capture-target",
            width,
            height,
            format,
            generation,
        ))
    }

    fn take_or_create_intermediate_target(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> PooledRenderTarget {
        take_or_create_intermediate_target_fields(
            &mut self.intermediate_target,
            &mut self.next_target_generation,
            ctx,
            width,
            height,
            format,
        )
    }

    fn allocate_target_generation(&mut self) -> u64 {
        let generation = self.next_target_generation;
        self.next_target_generation = self.next_target_generation.wrapping_add(1).max(1);
        generation
    }

    /// Synchronizes the internal [`CursorThemeCache`] against `state.cursor_generation()` and
    /// `state.effective_cursor_config()`, clearing any cached software cursor upload whenever the
    /// active theme or logical cursor size changed.
    ///
    /// Returns `true` when the cursor theme or generation changed and any software-cursor frame
    /// should redraw.
    pub fn sync_cursor_generation(&mut self, state: &KylverState) -> bool {
        let state_gen = state.cursor_generation();
        if self.cursor_generation == state_gen {
            return false;
        }
        let was_initialized = self.cursor_generation != u64::MAX;
        let (theme, size) = state.effective_cursor_config();
        let reloaded = self.cursor_theme.reload(theme, size);
        self.cursor_generation = state_gen;
        if reloaded || was_initialized {
            self.uploaded_cursor = None;
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn set_cursor_theme_cache_for_test(&mut self, cache: CursorThemeCache) {
        self.cursor_theme = cache;
        self.cursor_generation = u64::MAX;
        self.uploaded_cursor = None;
    }

    fn ensure_software_cursor_uploaded(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        icon: CursorIcon,
        scale_120: u32,
    ) -> Result<(u32, u32, i32, i32), GpuError> {
        let clamped_scale_120 = scale_120.clamp(60, 480);
        let _ = self.sync_cursor_generation(state);
        if let Some(cached) = self.uploaded_cursor
            && cached.icon == icon
            && cached.scale_120 == clamped_scale_120
            && self.shm_cache.contains(SOFTWARE_CURSOR_BUFFER_ID)
        {
            return Ok((
                cached.logical_width,
                cached.logical_height,
                cached.logical_hotspot_x,
                cached.logical_hotspot_y,
            ));
        }
        let sprite = self
            .cursor_theme
            .get_for_scale(icon, clamped_scale_120)
            .clone();
        let _ = self.shm_cache.upload_full(
            ctx,
            SOFTWARE_CURSOR_BUFFER_ID,
            sprite.width,
            sprite.height,
            sprite.width * 4,
            ShmPixelFormat::Abgr8888,
            &sprite.rgba8_premul,
        )?;
        let uploaded = UploadedSoftwareCursor {
            icon,
            scale_120: clamped_scale_120,
            logical_width: sprite.logical_width.max(1),
            logical_height: sprite.logical_height.max(1),
            logical_hotspot_x: sprite.logical_hotspot_x,
            logical_hotspot_y: sprite.logical_hotspot_y,
        };
        self.uploaded_cursor = Some(uploaded);
        Ok((
            uploaded.logical_width,
            uploaded.logical_height,
            uploaded.logical_hotspot_x,
            uploaded.logical_hotspot_y,
        ))
    }

    fn prune_closed_windows(&mut self, live_ids: &HashSet<WindowId>) {
        self.window_snapshots.retain(|id, _| live_ids.contains(id));
        self.crossfades.retain(|id, _| live_ids.contains(id));
        self.window_decorations
            .retain(|id, _| live_ids.contains(id));
        for removed in self.decoration_host.prune_windows(live_ids) {
            self.evict_decoration_view_id(removed);
        }
        self.ssd_builder.retain_windows(|id| live_ids.contains(&id));
        self.compositor
            .retain_ssd_windows(|id| live_ids.contains(&id));
    }

    fn sync_and_encode_shell_panels(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<usize, GpuError> {
        let _ = state.rune_surfaces.prune_dead_surfaces();

        for removed_id in state
            .shell
            .take_removed_panel_ids()
            .into_iter()
            .chain(state.rune_surfaces.take_removed_panel_ids())
        {
            let _ = panel_host.unregister_panel(removed_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShellPanel(removed_id));
            let evicted_backdrops = self
                .backdrop_blur
                .retain_cached_panels(|key| key.panel_id != removed_id.0);
            for key in evicted_backdrops {
                let _ = self
                    .compositor
                    .evict_texture(SceneTextureKey::CachedBackdrop(key));
            }
        }

        let mut dirty_encoded = 0_usize;
        let mut deferred_frame_dones: Vec<(PanelId, u32, u32)> = Vec::new();
        let mut deferred_rune_frame_dones: Vec<(PanelId, u32, u32)> = Vec::new();
        let mut device_lost = false;

        for panel in state.shell.panels_mut() {
            if !panel.visible && panel.pending_commit.is_none() {
                continue;
            }
            let width = panel.geometry.width.max(1);
            let height = panel.geometry.height.max(1);

            if panel_host.panel(panel.id).is_none() {
                if let Err(err) =
                    panel_host.register_panel(panel.id, &panel.panel_key, width, height)
                {
                    for old in panel.superseded_atlas_commits.drain(..) {
                        if panel.resource.is_alive() {
                            panel.resource.frame_done(old.slot_idx, old.frame_seq);
                        }
                    }
                    if let Some(commit) = panel.pending_commit.take()
                        && panel.resource.is_alive()
                    {
                        panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                    }
                    if matches!(err, GpuError::DeviceLost) {
                        device_lost = true;
                        break;
                    }
                    warn!(
                        panel = %panel.id,
                        key = %panel.panel_key,
                        error = %err,
                        "failed to register out-of-process shell panel on Stage B MemfdPanelHost"
                    );
                    continue;
                }
            } else if panel_host
                .panel(panel.id)
                .is_some_and(|existing| existing.width() != width || existing.height() != height)
                && let Err(err) = panel_host.resize(panel.id, width, height)
            {
                if matches!(err, GpuError::DeviceLost) {
                    for old in panel.superseded_atlas_commits.drain(..) {
                        if panel.resource.is_alive() {
                            panel.resource.frame_done(old.slot_idx, old.frame_seq);
                        }
                    }
                    if let Some(commit) = panel.pending_commit.take()
                        && panel.resource.is_alive()
                    {
                        panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                    }
                    device_lost = true;
                    break;
                }
                warn!(panel = %panel.id, width, height, error = %err, "failed to resize shell panel");
            }

            if let Some(ring) = panel.pending_ring.take()
                && let Err(err) = panel_host.attach_ring(panel.id, ring)
            {
                warn!(panel = %panel.id, error = %err, "failed to attach memfd ring on Stage B MemfdPanelHost");
            }

            if let Some(commit) = panel.pending_commit.take() {
                let mut synced_superseded =
                    Vec::with_capacity(panel.superseded_atlas_commits.len());
                for superseded in panel.superseded_atlas_commits.drain(..) {
                    if let Err(err) = panel_host.queue_commit(panel.id, superseded) {
                        warn!(
                            panel = %panel.id,
                            frame_seq = superseded.frame_seq,
                            error = %err,
                            "skipping faulty superseded shell panel atlas commit"
                        );
                        if panel.resource.is_alive() {
                            panel
                                .resource
                                .frame_done(superseded.slot_idx, superseded.frame_seq);
                        }
                    } else {
                        synced_superseded.push(superseded);
                    }
                }
                match panel_host.ingest_commit_into_encoder(panel.id, &commit, encoder) {
                    Ok(encoded) => {
                        if encoded {
                            dirty_encoded += 1;
                        }
                        panel.last_frame_seq = Some(commit.frame_seq);
                        if panel.visible {
                            for superseded in synced_superseded {
                                deferred_frame_dones.push((
                                    panel.id,
                                    superseded.slot_idx,
                                    superseded.frame_seq,
                                ));
                            }
                            deferred_frame_dones.push((
                                panel.id,
                                commit.slot_idx,
                                commit.frame_seq,
                            ));
                        } else if panel.resource.is_alive() {
                            for superseded in synced_superseded {
                                panel
                                    .resource
                                    .frame_done(superseded.slot_idx, superseded.frame_seq);
                            }
                            panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                        }
                    }
                    Err(GpuError::DeviceLost) => {
                        if panel.resource.is_alive() {
                            for superseded in synced_superseded {
                                panel
                                    .resource
                                    .frame_done(superseded.slot_idx, superseded.frame_seq);
                            }
                            panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                        }
                        device_lost = true;
                        break;
                    }
                    Err(err) => {
                        // Isolate faulty/unattached panels so one broken panel never aborts the
                        // rest of the desktop frame, and emit frame_done to avoid stalling shell.
                        warn!(
                            panel = %panel.id,
                            frame_seq = commit.frame_seq,
                            error = %err,
                            "skipping faulty shell panel commit on Stage B MemfdPanelHost"
                        );
                        if panel.resource.is_alive() {
                            for superseded in synced_superseded {
                                panel
                                    .resource
                                    .frame_done(superseded.slot_idx, superseded.frame_seq);
                            }
                            panel.resource.frame_done(commit.slot_idx, commit.frame_seq);
                        }
                    }
                }
            }
        }

        if !device_lost {
            for record in state.rune_surfaces.surfaces_mut() {
                if record.pending_commit.is_none()
                    && (record.logical_width == 0 || record.logical_height == 0)
                    && panel_host.panel(record.id).is_none()
                {
                    continue;
                }
                let width = record.logical_width.clamp(1, MAX_RUNE_SURFACE_DIMENSION);
                let height = record.logical_height.clamp(1, MAX_RUNE_SURFACE_DIMENSION);

                if panel_host.panel(record.id).is_none() {
                    if let Err(err) =
                        panel_host.register_panel(record.id, &record.panel_key, width, height)
                    {
                        for old in record.superseded_atlas_commits.drain(..) {
                            if record.resource.is_alive() {
                                record.resource.frame_done(old.slot_idx, old.frame_seq);
                            }
                        }
                        if let Some(commit) = record.pending_commit.take()
                            && record.resource.is_alive()
                        {
                            record
                                .resource
                                .frame_done(commit.slot_idx, commit.frame_seq);
                        }
                        if matches!(err, GpuError::DeviceLost) {
                            device_lost = true;
                            break;
                        }
                        warn!(
                            panel = %record.id,
                            key = %record.panel_key,
                            error = %err,
                            "failed to register kylver_rune_surface_v1 on Stage B MemfdPanelHost"
                        );
                        continue;
                    }
                } else if panel_host.panel(record.id).is_some_and(|existing| {
                    existing.width() != width || existing.height() != height
                }) && let Err(err) = panel_host.resize(record.id, width, height)
                {
                    if matches!(err, GpuError::DeviceLost) {
                        for old in record.superseded_atlas_commits.drain(..) {
                            if record.resource.is_alive() {
                                record.resource.frame_done(old.slot_idx, old.frame_seq);
                            }
                        }
                        if let Some(commit) = record.pending_commit.take()
                            && record.resource.is_alive()
                        {
                            record
                                .resource
                                .frame_done(commit.slot_idx, commit.frame_seq);
                        }
                        device_lost = true;
                        break;
                    }
                    warn!(
                        panel = %record.id,
                        width,
                        height,
                        error = %err,
                        "failed to resize kylver_rune_surface_v1"
                    );
                }

                if let Some(ring) = record.pending_ring.take()
                    && let Err(err) = panel_host.attach_ring(record.id, ring)
                {
                    warn!(
                        panel = %record.id,
                        error = %err,
                        "failed to attach memfd ring for kylver_rune_surface_v1 on Stage B MemfdPanelHost"
                    );
                }

                if let Some(commit) = record.pending_commit.take() {
                    let mut synced_superseded =
                        Vec::with_capacity(record.superseded_atlas_commits.len());
                    for superseded in record.superseded_atlas_commits.drain(..) {
                        if let Err(err) = panel_host.queue_commit(record.id, superseded) {
                            warn!(
                                panel = %record.id,
                                frame_seq = superseded.frame_seq,
                                error = %err,
                                "skipping faulty superseded kylver_rune_surface_v1 atlas commit"
                            );
                            if record.resource.is_alive() {
                                record
                                    .resource
                                    .frame_done(superseded.slot_idx, superseded.frame_seq);
                            }
                        } else {
                            synced_superseded.push(superseded);
                        }
                    }
                    match panel_host.ingest_commit_into_encoder(record.id, &commit, encoder) {
                        Ok(encoded) => {
                            if encoded {
                                dirty_encoded += 1;
                            }
                            record.last_frame_seq = Some(commit.frame_seq);
                            for superseded in synced_superseded {
                                deferred_rune_frame_dones.push((
                                    record.id,
                                    superseded.slot_idx,
                                    superseded.frame_seq,
                                ));
                            }
                            deferred_rune_frame_dones.push((
                                record.id,
                                commit.slot_idx,
                                commit.frame_seq,
                            ));
                        }
                        Err(GpuError::DeviceLost) => {
                            if record.resource.is_alive() {
                                for superseded in synced_superseded {
                                    record
                                        .resource
                                        .frame_done(superseded.slot_idx, superseded.frame_seq);
                                }
                                record
                                    .resource
                                    .frame_done(commit.slot_idx, commit.frame_seq);
                            }
                            device_lost = true;
                            break;
                        }
                        Err(err) => {
                            warn!(
                                panel = %record.id,
                                frame_seq = commit.frame_seq,
                                error = %err,
                                "skipping faulty kylver_rune_surface_v1 commit on Stage B MemfdPanelHost"
                            );
                            if record.resource.is_alive() {
                                for superseded in synced_superseded {
                                    record
                                        .resource
                                        .frame_done(superseded.slot_idx, superseded.frame_seq);
                                }
                                record
                                    .resource
                                    .frame_done(commit.slot_idx, commit.frame_seq);
                            }
                        }
                    }
                }
            }
        }

        // Always flush/queue deferred `frame_done` acknowledgements collected before any error so
        // earlier panels/surfaces whose `pending_commit` was consumed are never stalled.
        for (panel_id, slot_idx, frame_seq) in deferred_frame_dones {
            state.shell.queue_frame_done(panel_id, slot_idx, frame_seq);
        }
        for (panel_id, slot_idx, frame_seq) in deferred_rune_frame_dones {
            state
                .rune_surfaces
                .queue_frame_done(panel_id, slot_idx, frame_seq);
        }
        if device_lost {
            state.shell.flush_frame_dones();
            state.rune_surfaces.flush_frame_dones();
            return Err(GpuError::DeviceLost);
        }

        // Also encode any commits queued directly on `panel_host` outside `state.shell`.
        match panel_host.encode_dirty_panels(encoder) {
            Ok(extra) => dirty_encoded += extra,
            Err(GpuError::DeviceLost) => {
                state.shell.flush_frame_dones();
                state.rune_surfaces.flush_frame_dones();
                return Err(GpuError::DeviceLost);
            }
            Err(err) => {
                warn!(error = %err, "skipping directly-queued dirty panel error");
            }
        }

        Ok(dirty_encoded)
    }

    fn sync_single_surface(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        surface: &WlSurface,
    ) -> Option<ResolvedSurfaceBuffer> {
        let surface_id = surface.id();

        let xw_scale = state.xwayland_surface_scale(surface);
        let mut extracted = match extract_surface_buffer_state(surface) {
            SurfaceBufferExtract::Renderer(buf) => {
                self.fallback_surfaces.remove(&surface_id);
                buf
            }
            SurfaceBufferExtract::FallbackNew(buf) => buf,
            SurfaceBufferExtract::FallbackRemoved => {
                self.fallback_surfaces.remove(&surface_id);
                self.surface_commit_revs.remove(&surface_id);
                if let Some((_, prev_retired)) = self.retired_surface_buffers.remove(&surface_id) {
                    self.evict_client_buffers(&[prev_retired]);
                }
                return None;
            }
            SurfaceBufferExtract::FallbackUnchanged => {
                return self
                    .fallback_surfaces
                    .get(&surface_id)
                    .cloned()
                    .map(|mut cached| {
                        if let Some((sx, sy)) = xw_scale
                            && !matches!(cached.texture_key, SceneTextureKey::SinglePixel(_))
                        {
                            let (bw, bh) = if cached.buffer_transform.swaps_axes() {
                                (cached.buffer_size.1, cached.buffer_size.0)
                            } else {
                                (cached.buffer_size.0, cached.buffer_size.1)
                            };
                            cached.surface_size = (
                                (f64::from(bw.max(1)) / sx).round().max(1.0) as i32,
                                (f64::from(bh.max(1)) / sy).round().max(1.0) as i32,
                            );
                        }
                        cached
                    });
            }
            SurfaceBufferExtract::None => {
                self.surface_commit_revs.remove(&surface_id);
                if let Some((_, prev_retired)) = self.retired_surface_buffers.remove(&surface_id) {
                    self.evict_client_buffers(&[prev_retired]);
                }
                return None;
            }
        };

        if let Some((sx, sy)) = xw_scale {
            extracted.surface_size = (
                (f64::from(extracted.surface_size.0.max(1)) / sx)
                    .round()
                    .max(1.0) as i32,
                (f64::from(extracted.surface_size.1.max(1)) / sy)
                    .round()
                    .max(1.0) as i32,
            );
        }

        let is_fallback = extracted.commit.is_none();

        // 1. Check `wp_single_pixel_buffer_v1` BEFORE assigning a `ClientBufferId` so transient
        //    single-pixel buffers never allocate or retain entries in `state.buffer_ids`.
        if let Ok(spb) = get_single_pixel_buffer(&extracted.wl_buffer) {
            if let Some((_, prev_retired)) = self.retired_surface_buffers.remove(&surface_id) {
                self.evict_client_buffers(&[prev_retired]);
            }
            let rgba = SinglePixelTextureCache::rgba8_from_wp_u32(spb.r, spb.g, spb.b, spb.a);
            if is_fallback {
                extracted.wl_buffer.release();
            }
            match self
                .single_pixel_cache
                .get_or_create_with_evicted(ctx, rgba)
            {
                Ok((_, Some(evicted_rgba))) => {
                    let _ = self
                        .compositor
                        .evict_texture(SceneTextureKey::SinglePixel(evicted_rgba));
                }
                Ok((_, None)) => {}
                Err(err) => {
                    debug!(error = %err, "single-pixel texture cache creation failed");
                    return None;
                }
            }
            let resolved = ResolvedSurfaceBuffer {
                texture_key: SceneTextureKey::SinglePixel(rgba),
                buffer_id: None,
                buffer_size: (1, 1),
                surface_size: extracted.surface_size,
                src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                commit: extracted.commit,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: extracted.buffer_transform,
                is_opaque: rgba[3] == u8::MAX,
                held_buffer: None,
            };
            if is_fallback {
                self.fallback_surfaces.insert(surface_id, resolved.clone());
            }
            return Some(resolved);
        }

        // Resolve the unified `ClientBufferId`. When a client legally commits a `wl_buffer` and
        // immediately destroys it while keeping the surface mapped (`!wl_buffer.is_alive()`),
        // cache its retired ID per surface so subsequent frames reuse the existing GPU texture
        // instead of allocating a fresh `ClientBufferId` every frame, and evict it once replaced
        // or when the surface unmaps.
        let buffer_id = if extracted.wl_buffer.is_alive() {
            let live_id = state.client_buffer_id(&extracted.wl_buffer);
            if let Some((_, prev_retired)) = self.retired_surface_buffers.remove(&surface_id)
                && prev_retired != live_id
            {
                self.evict_client_buffers(&[prev_retired]);
            }
            live_id
        } else {
            let wl_buf_obj = extracted.wl_buffer.id();
            if let Some((cached_obj, cached_id)) = self.retired_surface_buffers.get(&surface_id)
                && *cached_obj == wl_buf_obj
            {
                *cached_id
            } else {
                let retired_id = state.client_buffer_id(&extracted.wl_buffer);
                if let Some((_, prev_retired)) = self
                    .retired_surface_buffers
                    .insert(surface_id.clone(), (wl_buf_obj, retired_id))
                    && prev_retired != retired_id
                {
                    self.evict_client_buffers(&[prev_retired]);
                }
                retired_id
            }
        };

        // Advance the monotonic surface/buffer commit revision whenever this surface attached a
        // new buffer, advanced its `CommitCounter`, or incremented its per-surface visual commit
        // sequence (capturing DMA-BUF swapchain reuse and in-place `wl_shm` commits even when a
        // client omits explicit damage rects).
        let surface_seq = surface_content_commit_seq(surface);
        let commit_changed = is_fallback
            || self.surface_commit_revs.get(&surface_id).is_none_or(
                |&(prev_commit, prev_buf, prev_seq, _)| {
                    prev_commit != extracted.commit
                        || prev_buf != Some(buffer_id)
                        || prev_seq != surface_seq
                },
            );
        if commit_changed {
            let rev = self.next_surface_content_rev;
            self.next_surface_content_rev = self.next_surface_content_rev.wrapping_add(1).max(1);
            self.surface_commit_revs.insert(
                surface_id.clone(),
                (extracted.commit, Some(buffer_id), surface_seq, rev),
            );
            self.buffer_commit_revs.insert(buffer_id, rev);
        }

        // 2. DMA-BUF fast path (zero-copy external memory import).
        if let Ok(dmabuf) = get_dmabuf(&extracted.wl_buffer) {
            let width = u32::try_from(dmabuf.size().w).ok()?;
            let height = u32::try_from(dmabuf.size().h).ok()?;
            if width == 0 || height == 0 {
                return None;
            }
            let fmt = dmabuf.format();
            let fourcc = fmt.code as u32;
            let modifier = u64::from(fmt.modifier);

            // Fast-path cache hit without allocating a plane descriptor Vec.
            let imported = if let Some(cached) = self.dmabuf_cache.get(buffer_id) {
                Ok(cached)
            } else {
                let mut planes = Vec::with_capacity(dmabuf.num_planes().min(MAX_DMABUF_PLANES));
                for ((fd, offset), stride) in dmabuf
                    .handles()
                    .zip(dmabuf.offsets())
                    .zip(dmabuf.strides())
                    .take(MAX_DMABUF_PLANES)
                {
                    planes.push(DmabufPlaneDesc { fd, offset, stride });
                }
                let desc = ClientDmabufDesc {
                    width,
                    height,
                    fourcc,
                    modifier,
                    planes: &planes,
                };
                self.dmabuf_cache.get_or_import(ctx, buffer_id, &desc)
            };

            match imported {
                Ok(imported) => {
                    let is_opaque = extracted.is_opaque || imported.format().is_opaque;
                    let resolved = ResolvedSurfaceBuffer {
                        texture_key: SceneTextureKey::ClientBuffer(buffer_id),
                        buffer_id: Some(buffer_id),
                        buffer_size: (width, height),
                        surface_size: extracted.surface_size,
                        src_uv: extracted.src_uv,
                        commit: extracted.commit,
                        is_dmabuf: true,
                        dmabuf_format: Some((fourcc, modifier)),
                        buffer_transform: extracted.buffer_transform,
                        is_opaque,
                        held_buffer: extracted.held_buffer,
                    };
                    if is_fallback {
                        self.fallback_surfaces.insert(surface_id, resolved.clone());
                    }
                    return Some(resolved);
                }
                Err(err) => {
                    debug!(
                        buffer = %buffer_id,
                        error = %err,
                        "DMA-BUF import failed for client surface"
                    );
                    return None;
                }
            }
        }

        // 3. `wl_shm` CPU buffer path.
        //    Key commit tracking by `(surface_id, buffer_id)` so double-buffered clients
        //    alternating between buffers with partial damage never lose prior damage!
        let shm_key = (surface_id.clone(), buffer_id);
        let prev_shm_commit = self.shm_commits.get(&shm_key).copied();
        let already_current = !commit_changed
            && extracted.commit.is_some()
            && prev_shm_commit == extracted.commit
            && self.shm_cache.contains(buffer_id);
        if already_current && let Some(cached) = self.shm_cache.get(buffer_id) {
            return Some(ResolvedSurfaceBuffer {
                texture_key: SceneTextureKey::ShmBuffer(buffer_id),
                buffer_id: Some(buffer_id),
                buffer_size: (cached.width(), cached.height()),
                surface_size: extracted.surface_size,
                src_uv: extracted.src_uv,
                commit: extracted.commit,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: extracted.buffer_transform,
                is_opaque: extracted.is_opaque || cached.format().is_opaque,
                held_buffer: None,
            });
        }

        let damage_rects = if let Some(prev) = prev_shm_commit {
            collect_surface_damage_since(surface, Some(prev))
        } else {
            Vec::new()
        };

        let use_damage_upload = prev_shm_commit.is_some()
            && !damage_rects.is_empty()
            && self.shm_cache.contains(buffer_id);

        let upload_res = with_wl_shm_buffer_bytes(&extracted.wl_buffer, |validated, pixels| {
            let imported = if use_damage_upload {
                self.shm_cache.upload_damage(
                    ctx,
                    buffer_id,
                    validated.width,
                    validated.height,
                    validated.stride,
                    validated.format,
                    pixels,
                    &damage_rects,
                )
            } else {
                self.shm_cache.upload_full(
                    ctx,
                    buffer_id,
                    validated.width,
                    validated.height,
                    validated.stride,
                    validated.format,
                    pixels,
                )
            }?;
            Ok::<_, GpuError>((
                validated.width,
                validated.height,
                imported.format().is_opaque,
            ))
        });

        // When `track_renderer_buffers == false`, we took `NewBuffer` out of `SurfaceAttributes`
        // and finished reading the CPU pixels inside `with_wl_shm_buffer_bytes`, so release the
        // `wl_buffer` immediately so single-buffered `wl_shm` clients never stall. When
        // `track_renderer_buffers == true`, Smithay's `RendererSurfaceState` owns
        // `Arc<InnerBuffer>` and sends `wl_buffer::release` on replacement/destruction (calling it
        // manually here would emit a duplicate release).
        if is_fallback {
            extracted.wl_buffer.release();
        }

        match upload_res {
            Ok(Ok((width, height, format_is_opaque))) => {
                if let Some(commit) = extracted.commit {
                    self.shm_commits.insert(shm_key, commit);
                }
                let resolved = ResolvedSurfaceBuffer {
                    texture_key: SceneTextureKey::ShmBuffer(buffer_id),
                    buffer_id: Some(buffer_id),
                    buffer_size: (width, height),
                    surface_size: extracted.surface_size,
                    src_uv: extracted.src_uv,
                    commit: extracted.commit,
                    is_dmabuf: false,
                    dmabuf_format: None,
                    buffer_transform: extracted.buffer_transform,
                    is_opaque: extracted.is_opaque || format_is_opaque,
                    held_buffer: None,
                };
                if is_fallback {
                    self.fallback_surfaces.insert(surface_id, resolved.clone());
                }
                Some(resolved)
            }
            Ok(Err(err)) => {
                trace!(buffer = %buffer_id, error = %err, "wl_shm upload failed");
                None
            }
            Err(err) => {
                // If Smithay caught SIGBUS while reading client shared memory inside
                // `with_buffer_contents`, drop any half-uploaded cache entry for this buffer.
                self.shm_cache.evict(buffer_id);
                self.shm_commits.remove(&shm_key);
                trace!(buffer = %buffer_id, error = %err, "skipping unsupported wl_buffer");
                None
            }
        }
    }

    fn update_window_snapshots(
        &mut self,
        state: &KylverState,
        synced: &SyncedSurfaceBuffers,
        now: Instant,
    ) {
        for win in state.core.windows_back_to_front() {
            let Some(managed) = state.windows.get(&win.id) else {
                continue;
            };
            let Some(wl_surface) = managed.wl_surface() else {
                continue;
            };
            let Some(resolved) = synced.get(&wl_surface) else {
                continue;
            };

            let geo_offset = match managed {
                ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
                ManagedWindow::X11(_) => (0, 0).into(),
            };

            let matches_prev = self.window_snapshots.get(&win.id).is_some_and(|prev| {
                prev.commit == resolved.commit
                    && prev.committed_size == win.committed_size
                    && prev.texture_key == resolved.texture_key
            });
            if matches_prev {
                continue;
            }

            if let Some(prev) = self.window_snapshots.get(&win.id)
                && prev.committed_size != win.committed_size
                && prev.committed_size.width > 0
                && prev.committed_size.height > 0
                && win.committed_size.width > 0
                && win.committed_size.height > 0
                && prev.texture_key != resolved.texture_key
            {
                self.crossfades.insert(
                    win.id,
                    StageBResizeCrossfade {
                        old_texture_key: prev.texture_key,
                        old_surface_size: prev.surface_size,
                        old_src_uv: prev.src_uv,
                        old_geo_offset: prev.geo_offset,
                        _held_buffer: prev.held_buffer.clone(),
                        started_at: now,
                        duration: RESIZE_CROSSFADE_DURATION,
                    },
                );
            }

            self.window_snapshots.insert(
                win.id,
                StageBWindowSnapshot {
                    commit: resolved.commit,
                    committed_size: win.committed_size,
                    texture_key: resolved.texture_key,
                    surface_size: resolved.surface_size,
                    src_uv: resolved.src_uv,
                    geo_offset,
                    held_buffer: resolved.held_buffer.clone(),
                },
            );
        }
    }

    fn prune_expired_crossfades(&mut self, now: Instant) {
        self.crossfades.retain(|_, fade| {
            crossfade_old_alpha(
                now.saturating_duration_since(fade.started_at),
                fade.duration,
            ) > 0.001
        });
    }

    fn active_crossfade(&mut self, win_id: WindowId, now: Instant) -> Option<ActiveCrossfadeDraw> {
        let alpha = {
            let fade = self.crossfades.get(&win_id)?;
            crossfade_old_alpha(
                now.saturating_duration_since(fade.started_at),
                fade.duration,
            )
        };
        if alpha <= 0.001 {
            self.crossfades.remove(&win_id);
            return None;
        }
        self.crossfades.get(&win_id).map(|f| ActiveCrossfadeDraw {
            texture_key: f.old_texture_key,
            surface_size: f.old_surface_size,
            src_uv: f.old_src_uv,
            geo_offset: f.old_geo_offset,
            alpha,
        })
    }
}

/// Submits a finished Stage B scene `CommandBuffer` bracketed by pre/post acquire/release barrier
/// command buffers (merged into at most `3` command buffers total on the [`StageBSubmitHooks::Scanout`]
/// path) and optional staged explicit-sync wait/signal semaphores in **one** `wgpu::Queue::submit`.
fn submit_stage_b_commands(
    ctx: &VulkanHostContext,
    scene_cmd: wgpu::CommandBuffer,
    active_dmabuf_textures: &[&ImportedClientTexture],
    hooks: StageBSubmitHooks<'_>,
) -> Result<usize, GpuError> {
    match hooks {
        StageBSubmitHooks::CommandBuffers { pre, post } => {
            let acquire_cmd = encode_foreign_queue_acquire(ctx, active_dmabuf_textures);
            let release_cmd = encode_foreign_queue_release(ctx, active_dmabuf_textures);
            let submit_cmds = [pre, acquire_cmd, Some(scene_cmd), release_cmd, post];
            let submitted_count = submit_cmds.iter().filter(|cmd| cmd.is_some()).count();
            let _submission = ctx.queue().submit(submit_cmds.into_iter().flatten());
            Ok(submitted_count)
        }
        StageBSubmitHooks::Scanout(mut scanout) => {
            let pre_barrier_cmd = encode_composited_acquire_barriers(
                ctx,
                scanout.acquire_slot,
                active_dmabuf_textures,
            );
            let post_barrier_cmd = encode_composited_release_barriers(
                ctx,
                scanout.release_slot,
                active_dmabuf_textures,
            );
            let submit_cmds = [pre_barrier_cmd, Some(scene_cmd), post_barrier_cmd];
            let submitted_count = submit_cmds.iter().filter(|cmd| cmd.is_some()).count();

            if let Some(mut sync) = scanout.explicit_sync.take() {
                let waits = std::mem::take(&mut sync.waits);
                let signal = sync.signal.take();
                let requested_signal = signal.as_ref().is_some_and(|s| !s.is_noop());
                let res = sync.pool.submit_wgpu_with_sync(
                    ctx,
                    submit_cmds.into_iter().flatten(),
                    waits,
                    signal,
                )?;
                *sync.outcome = match res.release_sync_fd {
                    Some(fd) => StageBExplicitSyncOutcome::SyncFd(fd),
                    None if requested_signal => StageBExplicitSyncOutcome::AlreadySignaled,
                    None => StageBExplicitSyncOutcome::NotSignaled,
                };
            } else {
                let _submission = ctx.queue().submit(submit_cmds.into_iter().flatten());
            }

            Ok(submitted_count)
        }
    }
}

fn take_or_create_intermediate_target_fields(
    slot: &mut Option<PooledRenderTarget>,
    next_target_generation: &mut u64,
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> PooledRenderTarget {
    if let Some(existing) = slot.take()
        && existing.matches(width, height, format)
    {
        return existing;
    }
    let generation = *next_target_generation;
    *next_target_generation = next_target_generation.wrapping_add(1).max(1);
    PooledRenderTarget::new(
        ctx.device(),
        "kylver-stage-b-intermediate-blur-target",
        width,
        height,
        format,
        generation,
    )
}

struct PlannedPanelBackdrop {
    insert_before_item: usize,
    cache_key: BackdropCacheKey,
    phys_region: BackdropBlurRegion,
    logical_output_bounds: Rect,
    fingerprint: BackdropContentFingerprint,
    cached_hit: Option<CachedBackdropQuad>,
}

fn panel_needs_backdrop(region: &BackdropBlurRegion) -> bool {
    region.blur_px > 0 || (region.shadow_radius_px > 0.0 && region.shadow_color[3] > 0.0)
}

fn compute_panel_logical_halo_rect(
    logical_region: &BackdropBlurRegion,
    phys_blur_px: u32,
    scene_phys_size: (u32, u32),
    src_logical_size: [f32; 2],
    scene_transform: OutputTransform,
) -> Option<Rect> {
    if phys_blur_px == 0 {
        return None;
    }
    let phys_halo = backdrop_blur_halo_px(phys_blur_px);
    let (px_per_lx, px_per_ly) = if scene_transform.swaps_axes() {
        (
            (scene_phys_size.1 as f32) / src_logical_size[0].max(1.0),
            (scene_phys_size.0 as f32) / src_logical_size[1].max(1.0),
        )
    } else {
        (
            (scene_phys_size.0 as f32) / src_logical_size[0].max(1.0),
            (scene_phys_size.1 as f32) / src_logical_size[1].max(1.0),
        )
    };
    let halo_lx = (phys_halo as f32) / px_per_lx.max(0.01) + 1.0;
    let halo_ly = (phys_halo as f32) / px_per_ly.max(0.01) + 1.0;
    Some(Rect::new(
        logical_region.rect.x - halo_lx,
        logical_region.rect.y - halo_ly,
        logical_region.rect.width + 2.0 * halo_lx,
        logical_region.rect.height + 2.0 * halo_ly,
    ))
}

fn panel_backdrop_logical_bounds(region: &BackdropBlurRegion) -> Rect {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    if region.blur_px > 0 && region.rect.width > 0.0 && region.rect.height > 0.0 {
        min_x = min_x.min(region.rect.x - 1.0);
        min_y = min_y.min(region.rect.y - 1.0);
        max_x = max_x.max(region.rect.x + region.rect.width + 1.0);
        max_y = max_y.max(region.rect.y + region.rect.height + 1.0);
    }
    if region.shadow_radius_px.is_finite()
        && region.shadow_radius_px > 0.0
        && region.shadow_color[3].is_finite()
        && region.shadow_color[3] > 0.0
    {
        let halo = (3.0 * region.shadow_radius_px.min(MAX_SHADOW_RADIUS_PX)).ceil() + 1.0;
        let ox = if region.shadow_offset[0].is_finite() {
            region.shadow_offset[0]
        } else {
            0.0
        };
        let oy = if region.shadow_offset[1].is_finite() {
            region.shadow_offset[1]
        } else {
            0.0
        };
        min_x = min_x.min(region.rect.x + ox - halo);
        min_y = min_y.min(region.rect.y + oy - halo);
        max_x = max_x.max(region.rect.x + ox + region.rect.width + halo);
        max_y = max_y.max(region.rect.y + oy + region.rect.height + halo);
    }
    if min_x < max_x && min_y < max_y {
        Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        Rect::default()
    }
}

fn pose_logical_aabb(pose: &WindowPose, opacity_override: Option<f32>) -> Option<Rect> {
    let opacity = opacity_override.unwrap_or(pose.opacity);
    if !opacity.is_finite() || opacity <= 0.0 {
        return None;
    }
    if !pose.rect.x.is_finite()
        || !pose.rect.y.is_finite()
        || !pose.rect.width.is_finite()
        || !pose.rect.height.is_finite()
        || !pose.scale.is_finite()
        || !pose.anchor.x.is_finite()
        || !pose.anchor.y.is_finite()
        || !pose.rotation.is_finite()
        || pose.rect.width <= 0.0
        || pose.rect.height <= 0.0
        || pose.scale <= 0.0
    {
        return None;
    }

    if pose.rotation == 0.0 {
        let w = pose.rect.width * pose.scale;
        let h = pose.rect.height * pose.scale;
        let x = pose.rect.x + (pose.rect.width - w) * pose.anchor.x;
        let y = pose.rect.y + (pose.rect.height - h) * pose.anchor.y;
        return Some(Rect::new(x - 1.0, y - 1.0, w + 2.0, h + 2.0));
    }

    let ax = pose.rect.width * pose.anchor.x;
    let ay = pose.rect.height * pose.anchor.y;
    let (sin_r, cos_r) = pose.rotation.sin_cos();
    let corners = [
        (0.0_f32, 0.0_f32),
        (pose.rect.width, 0.0_f32),
        (0.0_f32, pose.rect.height),
        (pose.rect.width, pose.rect.height),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let rel_x = (cx - ax) * pose.scale;
        let rel_y = (cy - ay) * pose.scale;
        let px = pose.rect.x + ax + rel_x * cos_r - rel_y * sin_r;
        let py = pose.rect.y + ay + rel_x * sin_r + rel_y * cos_r;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Some(Rect::new(
        min_x - 1.0,
        min_y - 1.0,
        (max_x - min_x).max(0.0) + 2.0,
        (max_y - min_y).max(0.0) + 2.0,
    ))
}

fn scene_item_logical_aabb(item: &SceneItem<'_>) -> Option<Rect> {
    match item {
        SceneItem::SolidRect { pose, .. } => pose_logical_aabb(pose, None),
        SceneItem::TexturedQuad { quad, .. } => {
            pose_logical_aabb(&quad.pose, quad.opacity_override)
        }
        SceneItem::SsdOverlay(ssd) => {
            if ssd.instances.is_empty() {
                None
            } else {
                pose_logical_aabb(&ssd.pose, None)
            }
        }
        SceneItem::PhysicalTexturedQuad { .. } => None,
    }
}

fn rects_intersect_logical(a: Rect, b: Rect) -> bool {
    if !a.x.is_finite()
        || !a.y.is_finite()
        || !a.width.is_finite()
        || !a.height.is_finite()
        || !b.x.is_finite()
        || !b.y.is_finite()
        || !b.width.is_finite()
        || !b.height.is_finite()
    {
        return true;
    }
    if a.width <= 0.0 || a.height <= 0.0 || b.width <= 0.0 || b.height <= 0.0 {
        return false;
    }
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

struct BackdropFingerprintHasher {
    lo: u64,
    hi: u64,
}

impl BackdropFingerprintHasher {
    const fn new() -> Self {
        Self {
            lo: 0xcbf2_9ce4_8422_2325,
            hi: 0x9e37_79b9_7f4a_7c15,
        }
    }

    fn mix_u64(&mut self, value: u64) {
        self.lo ^= value;
        self.lo = self.lo.wrapping_mul(0x0000_0100_0000_01b3);
        let mixed = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        self.hi = (self.hi ^ mixed)
            .rotate_left(27)
            .wrapping_mul(0x94d0_49bb_1331_11eb);
        self.hi ^= self.lo.rotate_right(19);
    }

    fn mix_u32(&mut self, value: u32) {
        self.mix_u64(u64::from(value));
    }

    fn mix_f32(&mut self, value: f32) {
        let bits = if !value.is_finite() || value == 0.0 {
            0.0_f32.to_bits()
        } else {
            value.to_bits()
        };
        self.mix_u32(bits);
    }

    fn mix_rect(&mut self, rect: Rect) {
        self.mix_f32(rect.x);
        self.mix_f32(rect.y);
        self.mix_f32(rect.width);
        self.mix_f32(rect.height);
    }

    fn mix_pose(&mut self, pose: &WindowPose) {
        self.mix_rect(pose.rect);
        self.mix_f32(pose.scale);
        self.mix_f32(pose.anchor.x);
        self.mix_f32(pose.anchor.y);
        self.mix_f32(pose.rotation);
        self.mix_f32(pose.opacity);
    }

    fn finish(mut self) -> BackdropContentFingerprint {
        self.lo ^= self.lo >> 33;
        self.lo = self.lo.wrapping_mul(0xff51_afd7_ed55_8ccd);
        self.lo ^= self.lo >> 33;
        self.hi ^= self.hi >> 30;
        self.hi = self.hi.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        self.hi ^= self.hi >> 27;
        BackdropContentFingerprint((u128::from(self.hi) << 64) | u128::from(self.lo))
    }
}

fn transform_discriminant(t: OutputTransform) -> u64 {
    match t {
        OutputTransform::Normal => 0,
        OutputTransform::Rotate90 => 1,
        OutputTransform::Rotate180 => 2,
        OutputTransform::Rotate270 => 3,
        OutputTransform::Flipped => 4,
        OutputTransform::Flipped90 => 5,
        OutputTransform::Flipped180 => 6,
        OutputTransform::Flipped270 => 7,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "backdrop fingerprinting inspects all output geometry, prior scene items, prior backdrops, and texture revision caches without mutating state"
)]
fn compute_panel_backdrop_fingerprint(
    scene_phys_size: (u32, u32),
    src_logical_size: [f32; 2],
    scene_scale: f32,
    scene_transform: OutputTransform,
    target_format: wgpu::TextureFormat,
    clear_color: [f32; 4],
    phys_region: &BackdropBlurRegion,
    logical_halo_rect: Option<Rect>,
    prior_items: &[SceneItem<'_>],
    prior_backdrops: &[PlannedPanelBackdrop],
    dmabuf_cache: &DmabufImportCache,
    shm_cache: &ShmTextureCache,
    buffer_commit_revs: &HashMap<ClientBufferId, u64>,
    wallpaper_slots: &[(ClientBufferId, Option<u64>); 2],
    cursor_generation: u64,
    panel_host: &MemfdPanelHost,
    deco_external_gens: &[(u64, u64)],
    deco_content_revs: &HashMap<u64, u64>,
) -> BackdropContentFingerprint {
    let mut h = BackdropFingerprintHasher::new();
    h.mix_u32(scene_phys_size.0);
    h.mix_u32(scene_phys_size.1);
    h.mix_f32(src_logical_size[0]);
    h.mix_f32(src_logical_size[1]);
    h.mix_f32(scene_scale);
    h.mix_u64(transform_discriminant(scene_transform));
    h.mix_u64(u64::from(target_format.is_srgb()));
    for c in clear_color {
        h.mix_f32(c);
    }
    h.mix_rect(phys_region.rect);
    h.mix_f32(phys_region.corner_radius_px);
    h.mix_u32(phys_region.blur_px);
    h.mix_u32(u32::from(phys_region.opacity_u8));
    for c in phys_region.tint_rgba {
        h.mix_f32(c);
    }
    h.mix_f32(phys_region.shadow_radius_px);
    h.mix_f32(phys_region.shadow_offset[0]);
    h.mix_f32(phys_region.shadow_offset[1]);
    for c in phys_region.shadow_color {
        h.mix_f32(c);
    }

    let Some(halo_rect) = logical_halo_rect else {
        // Shadow-only panel (`blur_px == 0`): does not sample scene pixels underneath.
        return h.finish();
    };

    // Walk all earlier scene items and earlier panel backdrops in exact back-to-front draw order,
    // hashing every intersecting item's geometry, style, and backing texture content revision.
    let mut backdrop_idx = 0_usize;
    for (item_idx, item) in prior_items.iter().enumerate() {
        while backdrop_idx < prior_backdrops.len()
            && prior_backdrops[backdrop_idx].insert_before_item == item_idx
        {
            let earlier = &prior_backdrops[backdrop_idx];
            if rects_intersect_logical(earlier.logical_output_bounds, halo_rect) {
                h.mix_u64(0xBADC_0FFE_0000_0001);
                h.mix_u32(earlier.cache_key.output_id);
                h.mix_u64(earlier.cache_key.panel_id);
                h.mix_u64(earlier.fingerprint.0 as u64);
                h.mix_u64((earlier.fingerprint.0 >> 64) as u64);
                h.mix_rect(earlier.logical_output_bounds);
            }
            backdrop_idx += 1;
        }

        let Some(bounds) = scene_item_logical_aabb(item) else {
            continue;
        };
        if !rects_intersect_logical(bounds, halo_rect) {
            continue;
        }

        match item {
            SceneItem::SolidRect {
                pose,
                corner_radius_px,
                color,
            } => {
                h.mix_u64(1);
                h.mix_pose(pose);
                h.mix_f32(*corner_radius_px);
                for c in *color {
                    h.mix_f32(c);
                }
            }
            SceneItem::TexturedQuad { texture, quad } => {
                h.mix_u64(2);
                h.mix_pose(&quad.pose);
                h.mix_f32(quad.corner_radius_px);
                h.mix_rect(quad.uv_rect);
                h.mix_f32(quad.effective_opacity());
                h.mix_u32(
                    u32::from(quad.flags.force_opaque)
                        | (u32::from(quad.flags.swap_rb) << 1)
                        | (u32::from(quad.flags.straight_alpha) << 2),
                );
                if let Some(clip) = quad.clip_rect {
                    h.mix_u64(1);
                    h.mix_rect(clip.rect);
                    h.mix_f32(clip.corner_radius_px);
                } else {
                    h.mix_u64(0);
                }
                match *texture {
                    SceneTextureKey::ClientBuffer(buf_id) => {
                        h.mix_u64(10);
                        h.mix_u64(buf_id.0);
                        h.mix_u64(buffer_commit_revs.get(&buf_id).copied().unwrap_or(0));
                        if let Some(tex) = dmabuf_cache.get(buf_id) {
                            h.mix_u64(tex.generation());
                            h.mix_u64(tex.upload_revision());
                            h.mix_u32(tex.width());
                            h.mix_u32(tex.height());
                        }
                    }
                    SceneTextureKey::ShmBuffer(buf_id) => {
                        h.mix_u64(11);
                        h.mix_u64(buf_id.0);
                        if buf_id == WALLPAPER_BUFFER_IDS[0] {
                            h.mix_u64(wallpaper_slots[0].1.unwrap_or(0));
                        } else if buf_id == WALLPAPER_BUFFER_IDS[1] {
                            h.mix_u64(wallpaper_slots[1].1.unwrap_or(0));
                        } else if buf_id == SOFTWARE_CURSOR_BUFFER_ID {
                            h.mix_u64(cursor_generation);
                        } else {
                            h.mix_u64(buffer_commit_revs.get(&buf_id).copied().unwrap_or(0));
                        }
                        if let Some(tex) = shm_cache.get(buf_id) {
                            h.mix_u64(tex.generation());
                            h.mix_u64(tex.upload_revision());
                            h.mix_u32(tex.width());
                            h.mix_u32(tex.height());
                        }
                    }
                    SceneTextureKey::SinglePixel(rgba) => {
                        h.mix_u64(12);
                        h.mix_u32(u32::from_le_bytes(rgba));
                    }
                    SceneTextureKey::ShellPanel(panel_id) => {
                        h.mix_u64(13);
                        h.mix_u64(panel_id.0);
                        if let Some(panel) = panel_host.panel(panel_id) {
                            h.mix_u64(panel.target_generation());
                            h.mix_u64(panel.render_count());
                            h.mix_u32(panel.last_frame_seq().unwrap_or(u32::MAX));
                            h.mix_u32(panel.width());
                            h.mix_u32(panel.height());
                        }
                    }
                    SceneTextureKey::ExternalView(ext_id) => {
                        h.mix_u64(14);
                        h.mix_u64(ext_id);
                        h.mix_u64(deco_content_revs.get(&ext_id).copied().unwrap_or(0));
                        if let Some(&(_, generation)) =
                            deco_external_gens.iter().find(|(id, _)| *id == ext_id)
                        {
                            h.mix_u64(generation);
                        }
                    }
                    SceneTextureKey::CachedBackdrop(cache_key) => {
                        h.mix_u64(15);
                        h.mix_u32(cache_key.output_id);
                        h.mix_u64(cache_key.panel_id);
                    }
                }
            }
            SceneItem::SsdOverlay(ssd) => {
                h.mix_u64(3);
                h.mix_u64(ssd.window_id.0);
                h.mix_pose(&ssd.pose);
                h.mix_u64(ssd.instances.len() as u64);
                if let Some(rev) = ssd.content_revision {
                    h.mix_u64(1);
                    h.mix_u64(rev);
                } else {
                    h.mix_u64(0);
                    for inst in ssd.instances {
                        for v in inst.rect {
                            h.mix_f32(v);
                        }
                        for v in inst.radii {
                            h.mix_f32(v);
                        }
                        for v in inst.fill {
                            h.mix_f32(v);
                        }
                        for v in inst.border {
                            h.mix_f32(v);
                        }
                        for v in inst.params {
                            h.mix_f32(v);
                        }
                        for v in inst.uv {
                            h.mix_f32(v);
                        }
                        for v in inst.clip {
                            h.mix_f32(v);
                        }
                        for v in inst.fade {
                            h.mix_u32(v);
                        }
                    }
                }
            }
            SceneItem::PhysicalTexturedQuad { .. } => {}
        }
    }

    // Flush any remaining earlier panel backdrops positioned right at `prior_items.len()`.
    while backdrop_idx < prior_backdrops.len() {
        let earlier = &prior_backdrops[backdrop_idx];
        if rects_intersect_logical(earlier.logical_output_bounds, halo_rect) {
            h.mix_u64(0xBADC_0FFE_0000_0001);
            h.mix_u32(earlier.cache_key.output_id);
            h.mix_u64(earlier.cache_key.panel_id);
            h.mix_u64(earlier.fingerprint.0 as u64);
            h.mix_u64((earlier.fingerprint.0 >> 64) as u64);
            h.mix_rect(earlier.logical_output_bounds);
        }
        backdrop_idx += 1;
    }

    h.finish()
}

struct PanelDrawSpec {
    panel_id: PanelId,
    layer: PanelLayer,
    rect: Rect,
    blur_region: BackdropBlurRegion,
}

fn panel_belongs_to_output(
    panel: &ShellPanelRecord,
    state: &KylverState,
    output_id: OutputId,
    core_output: Option<&kylver_core::OutputCoreState>,
    multi_output: bool,
) -> bool {
    if !multi_output {
        return true;
    }
    match panel.output_name.as_deref() {
        Some(pname) => core_output.is_some_and(|out| out.name == pname),
        None => state.core.focused_output() == output_id,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "per-output panel draw collection takes state, host, theme tokens, logical bounds, output metadata, and filtering flags"
)]
fn collect_visible_panel_draws_for_output(
    state: &KylverState,
    panel_host: &MemfdPanelHost,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
    output_id: OutputId,
    core_output: Option<&kylver_core::OutputCoreState>,
    multi_output: bool,
    isolating_window: bool,
    has_fullscreen: bool,
    exclude_capture_ui: bool,
) -> Vec<PanelDrawSpec> {
    if isolating_window {
        return Vec::new();
    }

    // Reverse front-to-back order to get deterministic back-to-front painter's order.
    let mut panels_btf = state.shell.visible_panels_front_to_back();
    panels_btf.reverse();

    let mut out = Vec::with_capacity(panels_btf.len());
    for panel in panels_btf {
        if !panel_belongs_to_output(panel, state, output_id, core_output, multi_output) {
            continue;
        }
        if has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top) {
            continue;
        }
        if exclude_capture_ui
            && matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            )
        {
            continue;
        }
        let Some(host_surface) = panel_host.panel(panel.id) else {
            continue;
        };
        if host_surface.texture_view().is_none() {
            continue;
        }

        let glass = host_surface.glass_spec();
        let effective_glass = if glass.blur_px > 0 || glass.opacity_u8 != u8::MAX {
            glass
        } else {
            panel.last_glass
        };

        out.push(build_panel_draw_spec(
            panel,
            effective_glass,
            tokens,
            logical_output_size,
        ));
    }

    out
}

/// Resolves the visible bar chrome rectangle for a `PanelRole::Bar` surface's backdrop blur.
///
/// When a status bar expands `panel.geometry` to carry transparent shadow/glow bleed margins,
/// `kylver-shell` commits a `wl_surface.set_input_region` bounding strictly the visible bar strip.
/// Translating the union of positive `RectangleKind::Add` rects in that committed input region by
/// `(panel.geometry.x, panel.geometry.y)` (clamped to `panel.geometry`) keeps compositor frosted
/// glass strictly behind the bar pill instead of blurring the shadow bleed area, and preserves
/// rounded corners on floating Glassy bars whose expanded bleed reaches full output width.
fn bar_chrome_blur_rect(panel: &ShellPanelRecord) -> Rect {
    let full = panel_geometry_rect(panel);
    if panel.role != PanelRole::Bar {
        return full;
    }
    let Some(local_bounds) = with_states(&panel.surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let region = guard.current().input_region.as_ref()?;
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for (kind, r) in &region.rects {
            if !matches!(kind, RectangleKind::Add) || r.size.w <= 0 || r.size.h <= 0 {
                continue;
            }
            min_x = min_x.min(r.loc.x);
            min_y = min_y.min(r.loc.y);
            max_x = max_x.max(r.loc.x.saturating_add(r.size.w));
            max_y = max_y.max(r.loc.y.saturating_add(r.size.h));
        }
        if min_x < max_x && min_y < max_y {
            Some((min_x, min_y, max_x - min_x, max_y - min_y))
        } else {
            None
        }
    }) else {
        return full;
    };

    let (lx, ly, lw, lh) = local_bounds;
    let x0 = panel.geometry.x.saturating_add(lx).max(panel.geometry.x);
    let y0 = panel.geometry.y.saturating_add(ly).max(panel.geometry.y);
    let max_x = panel.geometry.x.saturating_add(panel.geometry.width as i32);
    let max_y = panel
        .geometry
        .y
        .saturating_add(panel.geometry.height as i32);
    let x1 = panel
        .geometry
        .x
        .saturating_add(lx)
        .saturating_add(lw)
        .min(max_x);
    let y1 = panel
        .geometry
        .y
        .saturating_add(ly)
        .saturating_add(lh)
        .min(max_y);
    if x1 <= x0 || y1 <= y0 {
        return full;
    }
    Rect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32)
}

fn build_panel_draw_spec(
    panel: &ShellPanelRecord,
    effective_glass: kylver_protocol::shm_ring::PanelGlassSpec,
    tokens: &SemanticTokens,
    logical_output_size: (u32, u32),
) -> PanelDrawSpec {
    let rect = panel_geometry_rect(panel);
    let blur_rect = bar_chrome_blur_rect(panel);

    let is_full_width_bar = panel.role == PanelRole::Bar
        && (blur_rect.width >= logical_output_size.0 as f32
            || blur_rect.height >= logical_output_size.1 as f32);
    let is_fullscreen_panel = panel.geometry.width >= logical_output_size.0
        && panel.geometry.height >= logical_output_size.1;

    let corner_radius_px = if is_full_width_bar || is_fullscreen_panel {
        0.0
    } else {
        tokens.scaled_radius(tokens.base_radius * 2.0)
    };

    let base_tint = match panel.layer {
        PanelLayer::Bar => tokens.surface.bar,
        PanelLayer::Top | PanelLayer::Overlay => tokens.surface.overlay,
        PanelLayer::Background | PanelLayer::Bottom => tokens.surface.raised,
        _ => tokens.surface.overlay,
    };
    // Keep frosted-glass tint subtle so the live blurred scene shows cleanly behind the
    // panel's own Rune surface.
    let glass_tint_alpha = (1.0 - tokens.transparency.surface_opacity).clamp(0.08, 0.35);
    let tint = Rgba {
        r: base_tint.r,
        g: base_tint.g,
        b: base_tint.b,
        a: glass_tint_alpha,
    };

    // Apply analytical drop shadows only to floating Top/Overlay panels (not bars, wallpapers,
    // or fullscreen capture overlays).
    let wants_shadow = matches!(panel.layer, PanelLayer::Top | PanelLayer::Overlay)
        && !is_fullscreen_panel
        && !is_full_width_bar
        && !matches!(
            panel.panel_key.as_str(),
            CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
        );
    let shadow_color = if wants_shadow {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.38,
        }
    } else {
        Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }
    };
    let mut effects = tokens.effects;
    if !wants_shadow {
        effects.shadow_blur = 0.0;
    }

    let blur_region = BackdropBlurRegion::from_tokens(
        blur_rect,
        corner_radius_px,
        effective_glass,
        &tokens.transparency,
        &effects,
        tint,
        shadow_color,
    );

    PanelDrawSpec {
        panel_id: panel.id,
        layer: panel.layer,
        rect,
        blur_region,
    }
}

fn can_reuse_rendered_output(
    state: &KylverState,
    rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    output_size: (u32, u32),
    options: StageBRenderOptions,
    rendered_has_cursor: bool,
) -> bool {
    let Some((tex, fmt, size)) = rendered_output else {
        return false;
    };
    if size != output_size {
        return false;
    }
    if !tex.usage().contains(wgpu::TextureUsages::COPY_SRC) {
        return false;
    }
    if CapturePixelFormat::from_wgpu_format(fmt).is_err() {
        return false;
    }
    if options.only_window.is_some() {
        return false;
    }
    if options.include_cursor != rendered_has_cursor {
        return false;
    }
    if options.exclude_capture_ui && has_visible_capture_ui(state) {
        return false;
    }
    true
}

fn can_reuse_rendered_output_for_dmabuf(
    state: &KylverState,
    rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    output_size: (u32, u32),
    options: StageBRenderOptions,
    rendered_has_cursor: bool,
    dst_fourcc: u32,
) -> bool {
    let Some((tex, fmt, size)) = rendered_output else {
        return false;
    };
    if size != output_size {
        return false;
    }
    if options.only_window.is_some() {
        return false;
    }
    if options.include_cursor != rendered_has_cursor {
        return false;
    }
    if options.exclude_capture_ui && has_visible_capture_ui(state) {
        return false;
    }
    let Some(dst_format) = fourcc_to_client_format(dst_fourcc) else {
        return false;
    };
    // Verify the rendered texture has the usages (`COPY_SRC` or `TEXTURE_BINDING`) needed to blit
    // directly into `dst_fourcc` without falling back to an offscreen capture render target.
    select_capture_blit_plan(fmt, tex.usage(), dst_format, true, true).is_ok()
}

/// Returns `true` if either `capture-overlay` or `capture-hud` is currently visible.
#[must_use]
pub(crate) fn has_visible_capture_ui(state: &KylverState) -> bool {
    state.shell.panels().any(|panel| {
        panel.visible
            && matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            )
    })
}

fn panel_geometry_rect(panel: &ShellPanelRecord) -> Rect {
    Rect::new(
        panel.geometry.x as f32,
        panel.geometry.y as f32,
        panel.geometry.width as f32,
        panel.geometry.height as f32,
    )
}

const fn scale_rect(rect: Rect, scale: f32) -> Rect {
    Rect::new(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    )
}

/// Maps an output-local logical rectangle into physical output pixels according to `caps.scale`
/// and `caps.transform` while preserving exact `logical * scale` extents for fractional-scale
/// Direct Scanout tolerance verification.
fn logical_to_physical_scanout_rect(local_rect: Rect, caps: &OutputScanoutCaps) -> Rect {
    let scale = if caps.scale.is_finite() && caps.scale > 0.0 {
        caps.scale
    } else {
        1.0
    };
    let scaled = scale_rect(local_rect, scale);
    let pw = caps.output_size.width.max(0) as f32;
    let ph = caps.output_size.height.max(0) as f32;

    match caps.transform {
        OutputTransform::Normal => scaled,
        OutputTransform::Rotate90 => Rect::new(
            scaled.y,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Rotate180 => Rect::new(
            pw - scaled.x - scaled.width,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Rotate270 => Rect::new(
            pw - scaled.y - scaled.height,
            scaled.x,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Flipped => Rect::new(
            pw - scaled.x - scaled.width,
            scaled.y,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped90 => Rect::new(scaled.y, scaled.x, scaled.height, scaled.width),
        OutputTransform::Flipped180 => Rect::new(
            scaled.x,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped270 => Rect::new(
            pw - scaled.y - scaled.height,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
    }
}

struct OrderedVisibleWindow {
    id: WindowId,
    pose: WindowPose,
    committed_size: Size,
    fullscreen: bool,
    outgoing: bool,
    in_overview: bool,
}

fn translate_pose_by_origin(mut pose: WindowPose, origin: (f32, f32)) -> WindowPose {
    pose.rect.x -= origin.0;
    pose.rect.y -= origin.1;
    pose
}

/// Resolves the canonical compositor-global logical [`WindowPose`] used for isolated single-window
/// capture (`only_window: Some(win_id)`).
///
/// Shared by both `ext-image-copy-capture-v1` geometry resolution and Stage B scene rendering so
/// off-workspace, overview-scaled, sliding, or hidden windows always capture at their full
/// unscaled `desired_pose` with zero geometry divergence.
#[must_use]
pub(crate) fn resolve_isolated_window_pose(
    state: &KylverState,
    win_id: WindowId,
    output_id: OutputId,
) -> Option<WindowPose> {
    let win = state.core.window(win_id)?;
    let target_workspace = state
        .core
        .output(output_id)
        .map_or_else(|| state.core.active_workspace(), |o| o.active_workspace);
    let multi_output = state.core.outputs().len() > 1;
    let overview_active =
        state.core.is_overview_active() && state.core.focused_output() == output_id;
    let sliding = state.reconciler.is_workspace_sliding()
        && (!multi_output || state.core.focused_output() == output_id);

    let use_desired = win.workspace != target_workspace || overview_active || sliding;
    if !use_desired
        && let Some(vis) = state.visual_pose(win_id)
        && !vis.hidden
        && vis.opacity > 0.01
        && (vis.scale - 1.0).abs() <= 1e-3
        && vis.rect.width > 0.0
        && vis.rect.height > 0.0
    {
        return Some(vis);
    }

    let mut pose = if state.core.is_overview_active() {
        state
            .core
            .pre_overview_pose(win_id)
            .cloned()
            .unwrap_or_else(|| win.desired_pose.clone())
    } else {
        win.desired_pose.clone()
    };
    pose.hidden = false;
    pose.opacity = 1.0;
    pose.scale = 1.0;
    if (pose.rect.width <= 0.0 || pose.rect.height <= 0.0)
        && let Some(managed) = state
            .outputs
            .get(output_id)
            .or_else(|| state.primary_output())
    {
        pose.rect = Rect::new(
            managed.logical_rect.x,
            managed.logical_rect.y,
            win.committed_size.width.max(1) as f32,
            win.committed_size.height.max(1) as f32,
        );
    }
    Some(pose)
}

fn collect_visible_windows_for_output_into(
    state: &KylverState,
    output_id: OutputId,
    target_workspace: u32,
    logical_origin: (f32, f32),
    only_window: Option<WindowId>,
    out: &mut Vec<OrderedVisibleWindow>,
    seen: &mut HashSet<WindowId>,
) {
    out.clear();
    seen.clear();
    if let Some(target) = only_window {
        if let Some(win) = state.core.window(target)
            && let Some(pose) = resolve_isolated_window_pose(state, target, output_id)
            && pose.rect.width > 0.0
            && pose.rect.height > 0.0
        {
            out.push(OrderedVisibleWindow {
                id: win.id,
                pose: translate_pose_by_origin(pose, logical_origin),
                committed_size: win.committed_size,
                fullscreen: win.fullscreen,
                outgoing: false,
                in_overview: false,
            });
        }
        return;
    }

    let multi_output = state.core.outputs().len() > 1;
    let overview_on_this_output =
        state.core.is_overview_active() && state.core.focused_output() == output_id;
    for entry in state.reconciler.visible_windows(&state.core) {
        if entry.pose.hidden || entry.pose.opacity <= 0.01 {
            continue;
        }
        // Never leak focused-output overview poses onto non-focused outputs.
        if !overview_on_this_output && entry.in_overview {
            continue;
        }
        let Some(win) = state.core.window(entry.id) else {
            continue;
        };
        if win.stashed && !(overview_on_this_output && entry.in_overview) {
            continue;
        }
        if multi_output {
            let matches_workspace = (overview_on_this_output && entry.in_overview)
                || win.workspace == target_workspace
                || (entry.outgoing && state.core.workspace_output(win.workspace) == output_id);
            if !matches_workspace {
                continue;
            }
        }
        seen.insert(entry.id);
        out.push(OrderedVisibleWindow {
            id: entry.id,
            pose: translate_pose_by_origin(entry.pose, logical_origin),
            committed_size: win.committed_size,
            fullscreen: win.fullscreen,
            outgoing: entry.outgoing,
            in_overview: entry.in_overview,
        });
    }

    // Populate secondary-output active windows (since `reconciler.visible_windows` only tracks
    // the focused output) and freshly added windows in tests before `tick_animations`. Only
    // suppress this fallback on the output currently running a workspace slide animation.
    let sliding_this_output = state.reconciler.is_workspace_sliding()
        && (!multi_output || state.core.focused_output() == output_id);
    if !sliding_this_output {
        let in_overview = overview_on_this_output;
        let fallback_windows = if multi_output {
            state.core.windows_back_to_front_on_output(output_id)
        } else {
            state.core.windows_back_to_front()
        };
        for win in fallback_windows {
            if seen.contains(&win.id) {
                continue;
            }
            let pose = if state.core.is_overview_active() && !overview_on_this_output {
                state
                    .core
                    .pre_overview_pose(win.id)
                    .cloned()
                    .unwrap_or_else(|| win.desired_pose.clone())
            } else {
                state
                    .visual_pose(win.id)
                    .unwrap_or_else(|| win.desired_pose.clone())
            };
            if pose.hidden || pose.opacity <= 0.01 {
                continue;
            }
            seen.insert(win.id);
            out.push(OrderedVisibleWindow {
                id: win.id,
                pose: translate_pose_by_origin(pose, logical_origin),
                committed_size: win.committed_size,
                fullscreen: win.fullscreen,
                outgoing: false,
                in_overview,
            });
        }
        if overview_on_this_output {
            for &id in &state.core.overview().all_items {
                if seen.contains(&id) {
                    continue;
                }
                let Some(win) = state.core.window(id) else {
                    continue;
                };
                let pose = state
                    .visual_pose(id)
                    .unwrap_or_else(|| win.desired_pose.clone());
                if pose.hidden || pose.opacity <= 0.01 {
                    continue;
                }
                seen.insert(id);
                out.push(OrderedVisibleWindow {
                    id: win.id,
                    pose: translate_pose_by_origin(pose, logical_origin),
                    committed_size: win.committed_size,
                    fullscreen: win.fullscreen,
                    outgoing: false,
                    in_overview: true,
                });
            }
        }
    }
    if !state.modal_windows.is_empty() || !sliding_this_output {
        out.sort_by_key(|w| {
            (
                !w.outgoing,
                state.effective_modal_z_index(w.id, w.pose.z_index),
                w.id,
            )
        });
    }
}

fn screen_pose(rect: Rect, opacity: f32) -> WindowPose {
    WindowPose {
        rect,
        opacity,
        decorations: DecorationStyle::None,
        ..WindowPose::default()
    }
}

fn push_decoration_subquad_item(
    items: &mut Vec<SceneItem<'_>>,
    external_view_id: u64,
    src_uv: Rect,
    dst_rect: Rect,
    alpha: f32,
    viewport_clip: Option<Rect>,
) {
    if dst_rect.width <= 0.0
        || dst_rect.height <= 0.0
        || src_uv.width <= 0.0
        || src_uv.height <= 0.0
        || alpha <= 0.005
    {
        return;
    }
    let (final_rect, final_uv) = match viewport_clip {
        Some(vp) => {
            let Some(clipped) = clip_rect_with_uv(dst_rect, src_uv, vp) else {
                return;
            };
            clipped
        }
        None => (dst_rect, src_uv),
    };
    let mut quad = SceneQuad::new(screen_pose(final_rect, alpha));
    quad.uv_rect = final_uv;
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(external_view_id),
        quad,
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "9-slice and full-frame decoration quad emission takes target dims, mode, rect, alpha, and clip"
)]
fn push_decoration_pass_items(
    items: &mut Vec<SceneItem<'_>>,
    external_view_id: u64,
    mode: RenderMode,
    target_width: u32,
    target_height: u32,
    window_rect: Rect,
    alpha: f32,
    viewport_clip: Option<Rect>,
) {
    let tw = target_width.max(1) as f32;
    let th = target_height.max(1) as f32;
    let x = window_rect.x;
    let y = window_rect.y;
    let vis_w = window_rect.width;
    let vis_h = window_rect.height;

    match mode {
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            ..
        } => {
            let ox = x - bleed.left as f32;
            let oy = y - bleed.top as f32;
            let ow = vis_w + (bleed.left + bleed.right) as f32;
            let oh = vis_h + (bleed.top + bleed.bottom) as f32;
            let sl = slice_left as f32;
            let st = slice_top as f32;
            let sr = slice_right as f32;
            let sb = slice_bottom as f32;
            let pw = patch_width as f32;
            let ph = patch_height as f32;
            let mid_src_w = (pw - sl - sr).max(1.0);
            let mid_src_h = (ph - st - sb).max(1.0);
            let mid_dst_w = ow - sl - sr;
            let mid_dst_h = oh - st - sb;

            let uv =
                |sx: f32, sy: f32, sw: f32, sh: f32| Rect::new(sx / tw, sy / th, sw / tw, sh / th);

            // 8 non-overlapping corner + edge quads (center intentionally omitted: 0 interior overdraw)
            let slices = [
                // Top-left corner
                (uv(0.0, 0.0, sl, st), Rect::new(ox, oy, sl, st)),
                // Top edge
                (
                    uv(sl, 0.0, mid_src_w, st),
                    Rect::new(ox + sl, oy, mid_dst_w, st),
                ),
                // Top-right corner
                (
                    uv(pw - sr, 0.0, sr, st),
                    Rect::new(ox + ow - sr, oy, sr, st),
                ),
                // Left edge
                (
                    uv(0.0, st, sl, mid_src_h),
                    Rect::new(ox, oy + st, sl, mid_dst_h),
                ),
                // Right edge
                (
                    uv(pw - sr, st, sr, mid_src_h),
                    Rect::new(ox + ow - sr, oy + st, sr, mid_dst_h),
                ),
                // Bottom-left corner
                (
                    uv(0.0, ph - sb, sl, sb),
                    Rect::new(ox, oy + oh - sb, sl, sb),
                ),
                // Bottom edge
                (
                    uv(sl, ph - sb, mid_src_w, sb),
                    Rect::new(ox + sl, oy + oh - sb, mid_dst_w, sb),
                ),
                // Bottom-right corner
                (
                    uv(pw - sr, ph - sb, sr, sb),
                    Rect::new(ox + ow - sr, oy + oh - sb, sr, sb),
                ),
            ];
            for (src_uv, dst_rect) in slices {
                push_decoration_subquad_item(
                    items,
                    external_view_id,
                    src_uv,
                    dst_rect,
                    alpha,
                    viewport_clip,
                );
            }
        }
        RenderMode::FullFrame {
            width,
            height,
            bleed,
            ..
        } => {
            let ox = x - bleed.left as f32;
            let oy = y - bleed.top as f32;
            let cw = width as f32;
            let ch = height as f32;
            let src_uv = Rect::new(0.0, 0.0, cw / tw, ch / th);
            push_decoration_subquad_item(
                items,
                external_view_id,
                src_uv,
                Rect::new(ox, oy, cw, ch),
                alpha,
                viewport_clip,
            );
        }
    }
}

/// Transforms a screen-space clip rectangle into `pose`'s unscaled coordinate space around
/// `pose`'s scaling pivot so unscaled child quads (client content, grow pads) rendered with
/// [`child_pose_sharing_pivot`] clip accurately to the exact same screen-space boundary when
/// `pose.scale != 1.0`.
fn unscale_clip_for_pose(clip: Rect, pose: &WindowPose) -> Rect {
    let scale = pose.scale;
    if !scale.is_finite() || (scale - 1.0).abs() <= 1e-4 || scale <= 1e-4 {
        return clip;
    }
    let pivot_x = pose.rect.x + pose.rect.width * pose.anchor.x;
    let pivot_y = pose.rect.y + pose.rect.height * pose.anchor.y;
    let inv_scale = 1.0 / scale;
    let x0 = pivot_x + (clip.x - pivot_x) * inv_scale;
    let y0 = pivot_y + (clip.y - pivot_y) * inv_scale;
    let x1 = pivot_x + (clip.x + clip.width - pivot_x) * inv_scale;
    let y1 = pivot_y + (clip.y + clip.height - pivot_y) * inv_scale;
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// Computes a child [`WindowPose`] whose `rect` is `child_rect` while sharing the exact same
/// output-space scale/rotation pivot as `parent_pose`.
fn child_pose_sharing_pivot(parent_pose: &WindowPose, child_rect: Rect) -> WindowPose {
    let pivot_x = parent_pose.rect.x + parent_pose.rect.width * parent_pose.anchor.x;
    let pivot_y = parent_pose.rect.y + parent_pose.rect.height * parent_pose.anchor.y;
    let anchor = if child_rect.width > f32::EPSILON && child_rect.height > f32::EPSILON {
        Anchor {
            x: (pivot_x - child_rect.x) / child_rect.width,
            y: (pivot_y - child_rect.y) / child_rect.height,
        }
    } else {
        parent_pose.anchor
    };
    WindowPose {
        rect: child_rect,
        anchor,
        ..parent_pose.clone()
    }
}

/// Computes up to two non-overlapping exposed grow-pad rectangles in logical coordinates when the
/// committed client buffer is smaller than `content_rect`.
///
/// Honors [`ContentResizeAnchor`] so uncovered strips appear along the moving edge(s) (left/top
/// when bottom-right anchored during top/left edge resizes; right/bottom when top-left anchored).
fn compute_logical_pad_strips(
    content_rect: Rect,
    committed: Size,
    anchor: ContentResizeAnchor,
) -> [Option<Rect>; 2] {
    let vis_w = content_rect.width.max(0.0);
    let vis_h = content_rect.height.max(0.0);
    if vis_w <= 0.0 || vis_h <= 0.0 {
        return [None, None];
    }
    if committed.width <= 0 || committed.height <= 0 {
        return [Some(content_rect), None];
    }

    let covered_w = (committed.width as f32).clamp(0.0, vis_w);
    let covered_h = (committed.height as f32).clamp(0.0, vis_h);

    let horiz_strip = if vis_w > covered_w + 0.5 {
        let pad_w = vis_w - covered_w;
        let strip_x = if anchor.anchor_right {
            content_rect.x
        } else {
            content_rect.x + covered_w
        };
        Some(Rect::new(strip_x, content_rect.y, pad_w, vis_h))
    } else {
        None
    };

    let vert_strip = if vis_h > covered_h + 0.5 && covered_w > 0.0 {
        let pad_h = vis_h - covered_h;
        let covered_x = if anchor.anchor_right {
            content_rect.x + (vis_w - covered_w)
        } else {
            content_rect.x
        };
        let strip_y = if anchor.anchor_bottom {
            content_rect.y
        } else {
            content_rect.y + covered_h
        };
        Some(Rect::new(covered_x, strip_y, covered_w, pad_h))
    } else {
        None
    };

    [horiz_strip, vert_strip]
}

/// Returns physical pixels per output-local logical unit along the logical `(X, Y)` axes
/// matching `kylver_gpu::compute_output_ndc_basis` across all 8 [`OutputTransform`] orientations.
fn physical_pixels_per_logical(
    phys_size: (u32, u32),
    logical_size: [f32; 2],
    transform: OutputTransform,
) -> (f32, f32) {
    let (phys_x, phys_y) = if transform.swaps_axes() {
        (phys_size.1.max(1) as f32, phys_size.0.max(1) as f32)
    } else {
        (phys_size.0.max(1) as f32, phys_size.1.max(1) as f32)
    };
    let lw = if logical_size[0].is_finite() && logical_size[0] > 0.0 {
        logical_size[0]
    } else {
        phys_x
    };
    let lh = if logical_size[1].is_finite() && logical_size[1] > 0.0 {
        logical_size[1]
    } else {
        phys_y
    };
    (phys_x / lw, phys_y / lh)
}

/// Snaps a logical coordinate or offset onto the nearest physical pixel grid line.
fn snap_coord_to_physical_grid(coord: f32, px_per_logical: f32) -> f32 {
    if !coord.is_finite() || !px_per_logical.is_finite() || px_per_logical <= 0.0 {
        return coord;
    }
    (coord * px_per_logical).round() / px_per_logical
}

/// Snaps a positive logical extent onto the nearest non-zero physical pixel count.
fn snap_extent_to_physical_grid(extent: f32, px_per_logical: f32) -> f32 {
    if !extent.is_finite() || !px_per_logical.is_finite() || px_per_logical <= 0.0 {
        return extent;
    }
    (extent * px_per_logical).round().max(1.0) / px_per_logical
}

/// Returns `true` when a managed window is at rest (unscaled, unrotated, not in overview, not
/// sliding between workspaces, and without active geometry springs) and should snap onto the
/// physical pixel grid for razor-sharp 1:1 texel presentation.
fn should_snap_window_to_pixel_grid(
    pose: &WindowPose,
    in_overview: bool,
    outgoing: bool,
    overview_active: bool,
    is_workspace_sliding: bool,
    window_geometry_animating: bool,
) -> bool {
    !in_overview
        && !outgoing
        && !overview_active
        && !is_workspace_sliding
        && !window_geometry_animating
        && (pose.scale - 1.0).abs() <= 1e-4
        && pose.rotation.abs() <= 1e-4
}

/// Snaps a resting window's `content_rect` origin and size onto the output physical pixel grid
/// and shifts/resizes `pose.rect` by the exact same subpixel delta so SSD titlebars and Luau
/// borders stay flush with client surfaces with zero seams or gaps.
fn snap_window_pose_and_content_rect(
    pose: &WindowPose,
    insets: kylver_ssd::SsdInsets,
    px_per_logical: (f32, f32),
) -> (WindowPose, Rect) {
    let raw_content = insets.content_rect(pose.rect);
    let snapped_x = snap_coord_to_physical_grid(raw_content.x, px_per_logical.0);
    let snapped_y = snap_coord_to_physical_grid(raw_content.y, px_per_logical.1);
    let snapped_w = snap_extent_to_physical_grid(raw_content.width, px_per_logical.0);
    let snapped_h = snap_extent_to_physical_grid(raw_content.height, px_per_logical.1);
    let dx = snapped_x - raw_content.x;
    let dy = snapped_y - raw_content.y;
    let dw = snapped_w - raw_content.width;
    let dh = snapped_h - raw_content.height;

    let mut snapped_pose = pose.clone();
    snapped_pose.rect = Rect::new(
        pose.rect.x + dx,
        pose.rect.y + dy,
        (pose.rect.width + dw).max(1.0),
        (pose.rect.height + dh).max(1.0),
    );
    let snapped_content = Rect::new(snapped_x, snapped_y, snapped_w, snapped_h);
    (snapped_pose, snapped_content)
}

/// Resolves logical drawing dimensions `(width, height)` plus per-axis `(native_x, native_y)`
/// flags indicating whether the client buffer maps 1:1 to physical output pixels.
///
/// When `snap_pixel_grid` is `true` and a non-single-pixel surface's cropped buffer texel count
/// matches `surface_size * px_per_logical` within `1.25` physical pixels (covering Wayland
/// `wp_fractional_scale_v1` `floor`/`round`/`ceil` sizing), returns `src_texels / px_per_logical`
/// so texel centers align 1:1 with framebuffer pixel centers without linear-filter blurring.
fn resolve_surface_logical_draw_size(
    resolved: &ResolvedSurfaceBuffer,
    px_per_logical: (f32, f32),
    snap_pixel_grid: bool,
) -> (f32, f32, bool, bool) {
    let logical_w = resolved.surface_size.0.max(1) as f32;
    let logical_h = resolved.surface_size.1.max(1) as f32;
    if !snap_pixel_grid || matches!(resolved.texture_key, SceneTextureKey::SinglePixel(_)) {
        return (logical_w, logical_h, false, false);
    }
    let (buf_w, buf_h) = if resolved.buffer_transform.swaps_axes() {
        (resolved.buffer_size.1 as f32, resolved.buffer_size.0 as f32)
    } else {
        (resolved.buffer_size.0 as f32, resolved.buffer_size.1 as f32)
    };
    let src_texels_w = buf_w * resolved.src_uv.width;
    let src_texels_h = buf_h * resolved.src_uv.height;

    let resolve_axis = |logical: f32, src_texels: f32, scale: f32| -> (f32, bool) {
        if !scale.is_finite() || scale <= 0.0 || !src_texels.is_finite() || src_texels < 1.0 {
            return (logical, false);
        }
        let expected_phys = logical * scale;
        if (src_texels - expected_phys).abs() <= 1.25 {
            (src_texels / scale, true)
        } else {
            (logical, false)
        }
    };

    let (eff_w, native_x) = resolve_axis(logical_w, src_texels_w, px_per_logical.0);
    let (eff_h, native_y) = resolve_axis(logical_h, src_texels_h, px_per_logical.1);
    (eff_w, eff_h, native_x, native_y)
}

/// Computes the 1:1 native drawn destination rectangle and corresponding normalized UV crop rect
/// for a client surface positioned inside `content_rect` with Wayland CSD `geo_offset`.
fn compute_native_cropped_quad(
    content_rect: Rect,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
) -> Option<(Rect, Rect)> {
    compute_native_cropped_quad_f32(
        content_rect,
        (surface_size.0 as f32, surface_size.1 as f32),
        src_uv,
        (geo_offset.x as f32, geo_offset.y as f32),
        (0.0, 0.0),
    )
}

/// Floating-point counterpart of [`compute_native_cropped_quad`] supporting physical-pixel-exact
/// fractional-scale buffer dimensions, snapped CSD `geo_offset`s (including negative offsets when
/// a subsurface extends past `(0, 0)`), and top/left resize `anchor_offset`s.
fn compute_native_cropped_quad_f32(
    content_rect: Rect,
    surface_size: (f32, f32),
    src_uv: Rect,
    geo_offset: (f32, f32),
    anchor_offset: (f32, f32),
) -> Option<(Rect, Rect)> {
    let surf_w = surface_size.0;
    let surf_h = surface_size.1;
    if surf_w <= 0.0 || surf_h <= 0.0 || content_rect.width <= 0.0 || content_rect.height <= 0.0 {
        return None;
    }

    // Positive `geo_offset` crops off left/top CSD shadow regions inside the root surface before
    // placement so shadows never bleed into exposed resize pad strips. Negative `geo_offset`
    // (valid only when a mapped subsurface extends past `(0, 0)`) shifts the root surface inward
    // relative to the window geometry origin.
    let crop_l = geo_offset.0.clamp(0.0, surf_w);
    let crop_t = geo_offset.1.clamp(0.0, surf_h);
    let neg_x = (-geo_offset.0).max(0.0);
    let neg_y = (-geo_offset.1).max(0.0);
    let avail_w = (surf_w - crop_l).max(0.0);
    let avail_h = (surf_h - crop_t).max(0.0);
    if avail_w <= 0.0 || avail_h <= 0.0 {
        return None;
    }

    let base_rect = Rect::new(
        content_rect.x + anchor_offset.0 + neg_x,
        content_rect.y + anchor_offset.1 + neg_y,
        avail_w,
        avail_h,
    );
    let base_uv = Rect::new(
        src_uv.x + (crop_l / surf_w) * src_uv.width,
        src_uv.y + (crop_t / surf_h) * src_uv.height,
        (avail_w / surf_w) * src_uv.width,
        (avail_h / surf_h) * src_uv.height,
    );

    clip_rect_with_uv(base_rect, base_uv, content_rect)
}

/// Builds the textured [`SceneQuad`] for a window's root surface, applying 1:1 native physical
/// buffer sizing (when `snap_pixel_grid` is `true`), top/left resize anchoring, and clipping to
/// the window's rounded `content_rect` when `content_radius_px > 0.0`.
#[expect(
    clippy::too_many_arguments,
    reason = "root surface quad construction threads pose, content rect, viewport clip, radius, buffer metrics, geo/anchor offsets, and pixel-grid scale"
)]
fn build_root_surface_quad(
    pose: &WindowPose,
    content_rect: Rect,
    clipped_content_rect: Rect,
    content_radius_px: f32,
    resolved: &ResolvedSurfaceBuffer,
    geo_offset: Point<i32, Logical>,
    anchor_offset: (f32, f32),
    px_per_logical: (f32, f32),
    snap_pixel_grid: bool,
) -> Option<SceneQuad> {
    let (eff_w, eff_h, native_x, native_y) =
        resolve_surface_logical_draw_size(resolved, px_per_logical, snap_pixel_grid);
    let eff_geo = (
        if native_x {
            snap_coord_to_physical_grid(geo_offset.x as f32, px_per_logical.0)
        } else {
            geo_offset.x as f32
        },
        if native_y {
            snap_coord_to_physical_grid(geo_offset.y as f32, px_per_logical.1)
        } else {
            geo_offset.y as f32
        },
    );
    let eff_anchor = if snap_pixel_grid {
        (
            snap_coord_to_physical_grid(anchor_offset.0, px_per_logical.0),
            snap_coord_to_physical_grid(anchor_offset.1, px_per_logical.1),
        )
    } else {
        anchor_offset
    };
    let (draw_rect, uv_rect) = compute_native_cropped_quad_f32(
        content_rect,
        (eff_w, eff_h),
        resolved.src_uv,
        eff_geo,
        eff_anchor,
    )?;
    let (final_rect, final_uv) = clip_rect_with_uv(draw_rect, uv_rect, clipped_content_rect)?;
    let mut quad = SceneQuad::new(child_pose_sharing_pivot(pose, final_rect));
    quad.uv_rect = final_uv;
    if content_radius_px > 0.0 {
        quad.clip_rect = Some(RoundedClipRect::new(content_rect, content_radius_px));
    }
    Some(quad)
}

/// Builds the textured [`SceneQuad`] for a child `wl_subsurface`, keeping it locked to the
/// window's snapped physical pixel grid when at rest, shifting in lockstep with any active
/// top/left resize anchor, sizing native-scale buffers 1:1, and clipping against the window's
/// rounded `content_rect` (`RoundedClipRect`) so corner-reaching subsurfaces respect rounded
/// window corners without rounding interior subsurface edges.
#[expect(
    clippy::too_many_arguments,
    reason = "subsurface quad construction threads pose, content rect, viewport clip, radius, buffer metrics, subsurface/geo/anchor offsets, and pixel-grid scale"
)]
fn build_subsurface_quad(
    pose: &WindowPose,
    content_rect: Rect,
    clipped_content_rect: Rect,
    content_radius_px: f32,
    resolved: &ResolvedSurfaceBuffer,
    sub_offset: Point<i32, Logical>,
    geo_offset: Point<i32, Logical>,
    anchor_offset: (f32, f32),
    px_per_logical: (f32, f32),
    snap_pixel_grid: bool,
) -> Option<SceneQuad> {
    let (eff_w, eff_h, _, _) =
        resolve_surface_logical_draw_size(resolved, px_per_logical, snap_pixel_grid);
    let rel_x = anchor_offset.0 + (sub_offset.x - geo_offset.x) as f32;
    let rel_y = anchor_offset.1 + (sub_offset.y - geo_offset.y) as f32;
    let sub_x = content_rect.x
        + if snap_pixel_grid {
            snap_coord_to_physical_grid(rel_x, px_per_logical.0)
        } else {
            rel_x
        };
    let sub_y = content_rect.y
        + if snap_pixel_grid {
            snap_coord_to_physical_grid(rel_y, px_per_logical.1)
        } else {
            rel_y
        };
    let sub_rect = Rect::new(sub_x, sub_y, eff_w, eff_h);
    let (clipped_rect, clipped_uv) =
        clip_rect_with_uv(sub_rect, resolved.src_uv, clipped_content_rect)?;
    let mut quad = SceneQuad::new(child_pose_sharing_pivot(pose, clipped_rect));
    quad.uv_rect = clipped_uv;
    if content_radius_px > 0.0 {
        quad.clip_rect = Some(RoundedClipRect::new(content_rect, content_radius_px));
    }
    Some(quad)
}

fn clip_rect_with_uv(rect: Rect, uv: Rect, clip: Rect) -> Option<(Rect, Rect)> {
    if rect.width <= 0.0 || rect.height <= 0.0 || clip.width <= 0.0 || clip.height <= 0.0 {
        return None;
    }
    let x0 = rect.x.max(clip.x);
    let y0 = rect.y.max(clip.y);
    let x1 = (rect.x + rect.width).min(clip.x + clip.width);
    let y1 = (rect.y + rect.height).min(clip.y + clip.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let fx0 = (x0 - rect.x) / rect.width;
    let fy0 = (y0 - rect.y) / rect.height;
    let fw = (x1 - x0) / rect.width;
    let fh = (y1 - y0) / rect.height;

    Some((
        Rect::new(x0, y0, x1 - x0, y1 - y0),
        Rect::new(
            uv.x + fx0 * uv.width,
            uv.y + fy0 * uv.height,
            fw * uv.width,
            fh * uv.height,
        ),
    ))
}

fn subsurface_offset_from_states(
    surf: &WlSurface,
    root_id: &ObjectId,
    states: &SurfaceData,
) -> Point<i32, Logical> {
    if surf.id() == *root_id {
        return Point::from((0, 0));
    }
    states
        .cached_state
        .get::<SubsurfaceCachedState>()
        .current()
        .location
}

/// Collects `root` and all mapped descendant subsurfaces in exact Wayland back-to-front painter's
/// order (`with_surface_tree_upward`) with each surface's accumulated logical position.
///
/// Smithay's `with_surface_tree_upward` passes the parent's accumulated location (`initial`) to
/// `processor` and only forwards `filter`'s `TraversalAction::DoChildren(loc)` to child surfaces;
/// therefore both `filter` and `processor` MUST add each subsurface's own
/// `SubsurfaceCachedState.location` (matching Smithay's `under_from_surface_tree` and
/// `render_elements_from_surface_tree`).
fn collect_surface_tree_back_to_front(
    root: &WlSurface,
    origin: (i32, i32),
) -> Vec<(WlSurface, Point<i32, Logical>)> {
    let root_id = root.id();
    let mut entries: Vec<(WlSurface, Point<i32, Logical>)> = Vec::new();
    with_surface_tree_upward(
        root,
        Point::<i32, Logical>::from(origin),
        |surf, states, &parent_loc| {
            let is_mapped = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .is_none_or(|data| {
                    data.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .view()
                        .is_some()
                });
            if !is_mapped {
                return TraversalAction::SkipChildren;
            }
            let loc = parent_loc + subsurface_offset_from_states(surf, &root_id, states);
            TraversalAction::DoChildren(loc)
        },
        |surf, states, &parent_loc| {
            let loc = parent_loc + subsurface_offset_from_states(surf, &root_id, states);
            entries.push((surf.clone(), loc));
        },
        |_, _, _| true,
    );
    entries
}

fn surface_has_subsurfaces(root: &WlSurface) -> bool {
    let root_id = root.id();
    let found = Cell::new(false);
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |surf, _, ()| {
            if surf.id() != root_id {
                found.set(true);
            }
        },
        |_, _, ()| !found.get(),
    );
    found.get()
}

fn push_surface_tree_items(
    items: &mut Vec<SceneItem<'_>>,
    root: &WlSurface,
    origin: (i32, i32),
    opacity: f32,
    synced: &SyncedSurfaceBuffers,
) {
    for (surf, loc) in collect_surface_tree_back_to_front(root, origin) {
        let Some(resolved) = synced.get(&surf) else {
            continue;
        };
        let w = resolved.surface_size.0.max(1) as f32;
        let h = resolved.surface_size.1.max(1) as f32;
        let mut quad = SceneQuad::new(screen_pose(
            Rect::new(loc.x as f32, loc.y as f32, w, h),
            opacity,
        ));
        quad.uv_rect = resolved.src_uv;
        items.push(SceneItem::TexturedQuad {
            texture: resolved.texture_key,
            quad,
        });
    }
}

fn push_software_cursor_item(
    items: &mut Vec<SceneItem<'_>>,
    pointer_location: Point<f64, Logical>,
    size: (u32, u32),
    hotspot: (i32, i32),
) {
    let mut quad = SceneQuad::new(screen_pose(
        Rect::new(
            pointer_location.x as f32 - hotspot.0 as f32,
            pointer_location.y as f32 - hotspot.1 as f32,
            size.0.max(1) as f32,
            size.1.max(1) as f32,
        ),
        1.0,
    ));
    quad.flags = SceneQuadFlags {
        force_opaque: false,
        swap_rb: false,
        straight_alpha: false,
    };
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShmBuffer(SOFTWARE_CURSOR_BUFFER_ID),
        quad,
    });
}

struct ExtractedSurfaceBuffer {
    wl_buffer: WlBuffer,
    held_buffer: Option<RendererBuffer>,
    surface_size: (i32, i32),
    src_uv: Rect,
    commit: Option<CommitCounter>,
    buffer_transform: OutputTransform,
    is_opaque: bool,
}

enum SurfaceBufferExtract {
    Renderer(ExtractedSurfaceBuffer),
    FallbackNew(ExtractedSurfaceBuffer),
    FallbackRemoved,
    FallbackUnchanged,
    None,
}

fn extract_surface_buffer_state(surface: &WlSurface) -> SurfaceBufferExtract {
    if let Some(maybe_buf) = with_renderer_surface_state(surface, |rs| {
        let buffer = rs.buffer()?.clone();
        let wl_buffer: WlBuffer = (*buffer).clone();
        let buf_logical = rs.buffer_size()?;
        let view = rs.view();
        let dst = view.map(|v| v.dst).unwrap_or(buf_logical);
        let src_uv = if let Some(v) = view
            && buf_logical.w > 0
            && buf_logical.h > 0
        {
            let bw = f64::from(buf_logical.w);
            let bh = f64::from(buf_logical.h);
            Rect::new(
                (v.src.loc.x / bw).clamp(0.0, 1.0) as f32,
                (v.src.loc.y / bh).clamp(0.0, 1.0) as f32,
                (v.src.size.w / bw).clamp(0.0, 1.0) as f32,
                (v.src.size.h / bh).clamp(0.0, 1.0) as f32,
            )
        } else {
            Rect::new(0.0, 0.0, 1.0, 1.0)
        };

        let commit = rs.current_commit();
        let is_opaque = rs.opaque_regions().is_some_and(|regions| {
            regions
                .iter()
                .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
        });

        Some(ExtractedSurfaceBuffer {
            wl_buffer,
            held_buffer: Some(buffer),
            surface_size: (dst.w.max(1), dst.h.max(1)),
            src_uv,
            commit: Some(commit),
            buffer_transform: map_smithay_transform(rs.buffer_transform()),
            is_opaque,
        })
    }) {
        return match maybe_buf {
            Some(buf) => SurfaceBufferExtract::Renderer(buf),
            None => SurfaceBufferExtract::None,
        };
    }

    // Fallback when `track_renderer_buffers == false` (e.g., headless unit tests): take newly
    // attached buffers out of `SurfaceAttributes` so copied SHM/single-pixel buffers are released
    // cleanly without fabricating a fake `CommitCounter`.
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        match attrs.buffer.take() {
            Some(BufferAssignment::NewBuffer(wl_buffer)) => {
                let Some(dims) = smithay::backend::renderer::buffer_dimensions(&wl_buffer) else {
                    wl_buffer.release();
                    return SurfaceBufferExtract::None;
                };
                let scale = attrs.buffer_scale.max(1);
                let logical_w = (dims.w / scale).max(1);
                let logical_h = (dims.h / scale).max(1);
                SurfaceBufferExtract::FallbackNew(ExtractedSurfaceBuffer {
                    wl_buffer,
                    held_buffer: None,
                    surface_size: (logical_w, logical_h),
                    src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                    commit: None,
                    buffer_transform: map_smithay_transform(attrs.buffer_transform.into()),
                    is_opaque: false,
                })
            }
            Some(BufferAssignment::Removed) => SurfaceBufferExtract::FallbackRemoved,
            None => SurfaceBufferExtract::FallbackUnchanged,
        }
    })
}

fn collect_surface_damage_since(
    surface: &WlSurface,
    prev_commit: Option<CommitCounter>,
) -> Vec<(u32, u32, u32, u32)> {
    with_renderer_surface_state(surface, |rs| {
        rs.damage_since(prev_commit)
            .into_iter()
            .filter_map(|r| {
                let x = u32::try_from(r.loc.x.max(0)).ok()?;
                let y = u32::try_from(r.loc.y.max(0)).ok()?;
                let w = u32::try_from(r.size.w).ok()?;
                let h = u32::try_from(r.size.h).ok()?;
                (w > 0 && h > 0).then_some((x, y, w, h))
            })
            .collect()
    })
    .unwrap_or_default()
}

fn commit_counter_to_u64(commit: CommitCounter) -> Option<u64> {
    commit
        .distance(Some(CommitCounter::default()))
        .and_then(|d| u64::try_from(d).ok())
}

fn u64_to_commit_counter(raw: u64) -> Option<CommitCounter> {
    usize::try_from(raw).ok().map(CommitCounter::from)
}

fn hash_object_id(id: &ObjectId) -> u64 {
    use std::hash::{Hash as _, Hasher as _};

    struct FnvHasher(u64);
    impl std::hash::Hasher for FnvHasher {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 ^= u64::from(b);
                self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }

    let mut hasher = FnvHasher(0xcbf2_9ce4_8422_2325);
    id.hash(&mut hasher);
    hasher.finish()
}

fn expand_rect_by_render_mode_bleed(rect: Rect, mode: RenderMode) -> Rect {
    let bleed = match mode {
        RenderMode::NineSlice { bleed, .. } | RenderMode::FullFrame { bleed, .. } => bleed,
    };
    Rect::new(
        rect.x - bleed.left as f32,
        rect.y - bleed.top as f32,
        rect.width + (bleed.left + bleed.right) as f32,
        rect.height + (bleed.top + bleed.bottom) as f32,
    )
}

fn hash_scene_texture_key(hash: &mut u64, key: SceneTextureKey) {
    match key {
        SceneTextureKey::ClientBuffer(id) => {
            fnv1a_mix_u64(hash, 1);
            fnv1a_mix_u64(hash, id.0);
        }
        SceneTextureKey::ShmBuffer(id) => {
            fnv1a_mix_u64(hash, 2);
            fnv1a_mix_u64(hash, id.0);
        }
        SceneTextureKey::SinglePixel(rgba) => {
            fnv1a_mix_u64(hash, 3);
            for c in rgba {
                fnv1a_mix_u64(hash, u64::from(c));
            }
        }
        SceneTextureKey::ShellPanel(id) => {
            fnv1a_mix_u64(hash, 4);
            fnv1a_mix_u64(hash, id.0);
        }
        SceneTextureKey::ExternalView(id) => {
            fnv1a_mix_u64(hash, 5);
            fnv1a_mix_u64(hash, id);
        }
        SceneTextureKey::CachedBackdrop(cache_key) => {
            fnv1a_mix_u64(hash, 6);
            fnv1a_mix_u64(hash, u64::from(cache_key.output_id));
            fnv1a_mix_u64(hash, cache_key.panel_id);
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "surface damage element builder needs tracker, surface metadata, resolved buffer, draw/clip rects, and output projection parameters"
)]
fn build_surface_damage_element(
    tracker: &OutputDamageTracker,
    key: DamageElementKey,
    surface: &WlSurface,
    resolved: &ResolvedSurfaceBuffer,
    draw_rect: Rect,
    uv_rect: Rect,
    opacity: f32,
    corner_radius_px: f32,
    src_logical_size: [f32; 2],
    scene_phys_size: (u32, u32),
    scene_scale: f32,
    scene_transform: OutputTransform,
) -> Option<TrackedDamageElement> {
    let visual_bounds = project_logical_rect_to_physical(
        draw_rect,
        src_logical_size,
        scene_phys_size,
        scene_scale,
        scene_transform,
        1,
    )?;

    let mut state_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix_u64(
        &mut state_hash,
        u64::from(resolved.buffer_size.0) | (u64::from(resolved.buffer_size.1) << 32),
    );
    fnv1a_mix_u64(
        &mut state_hash,
        u64::from(resolved.surface_size.0 as u32)
            | (u64::from(resolved.surface_size.1 as u32) << 32),
    );
    fnv1a_mix_u64(&mut state_hash, u64::from(uv_rect.x.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(uv_rect.y.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(uv_rect.width.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(uv_rect.height.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(resolved.buffer_transform as u8));
    fnv1a_mix_u64(&mut state_hash, u64::from(resolved.is_opaque));
    fnv1a_mix_u64(&mut state_hash, u64::from(opacity.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(corner_radius_px.to_bits()));

    let surface_commit = resolved.commit.and_then(commit_counter_to_u64);
    // Double/triple-buffered Wayland DMA-BUF and `wl_shm` clients cycle `wl_buffer` IDs on every
    // frame while posting incremental sub-surface damage; only include `texture_key` in the
    // structural hash when no `CommitCounter` is available or for single-pixel/panel textures.
    if surface_commit.is_none()
        || matches!(
            resolved.texture_key,
            SceneTextureKey::SinglePixel(_) | SceneTextureKey::ShellPanel(_)
        )
    {
        hash_scene_texture_key(&mut state_hash, resolved.texture_key);
    }

    let prev_commit = tracker.prev_surface_commit(key);
    let committed_damage = if let (Some(prev_raw), Some(cur_raw)) = (prev_commit, surface_commit)
        && prev_raw != cur_raw
        && let Some(prev_cc) = u64_to_commit_counter(prev_raw)
    {
        let raw_buf_rects = collect_surface_damage_since(surface, Some(prev_cc));
        let mut phys_rects = Vec::with_capacity(raw_buf_rects.len());
        for buf_rect in raw_buf_rects {
            if let Some(logical_dmg) = project_buffer_damage_to_logical(
                buf_rect,
                resolved.buffer_size,
                uv_rect,
                resolved.buffer_transform,
                draw_rect,
            ) && let Some(phys_dmg) = project_logical_rect_to_physical(
                logical_dmg,
                src_logical_size,
                scene_phys_size,
                scene_scale,
                scene_transform,
                1,
            ) {
                // Clamp sub-surface damage strictly inside the clipped surface's physical bounds.
                let x0 = phys_dmg.x.max(visual_bounds.x);
                let y0 = phys_dmg.y.max(visual_bounds.y);
                let x1 = phys_dmg.right().min(visual_bounds.right());
                let y1 = phys_dmg.bottom().min(visual_bounds.bottom());
                if x1 > x0 && y1 > y0 {
                    phys_rects.push(PhysicalRect::new(x0, y0, x1 - x0, y1 - y0));
                }
            }
        }
        Some(phys_rects)
    } else {
        None
    };

    Some(TrackedDamageElement {
        key,
        visual_bounds,
        content_bounds: Some(visual_bounds),
        blur_halo_bounds: None,
        state_hash,
        surface_commit,
        committed_damage,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "snapshot builder summarizes the full per-output Stage B scene graph in one pass without duplicating state"
)]
fn build_output_damage_snapshot(
    tracker: &OutputDamageTracker,
    state: &KylverState,
    panel_host: &MemfdPanelHost,
    synced: &SyncedSurfaceBuffers,
    ordered_windows: &[OrderedVisibleWindow],
    window_ssd_specs: &HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    window_decorations: &HashMap<WindowId, WindowDecorationPlan>,
    deco_view_ids: &HashMap<DecorationSurfaceId, (u64, u64)>,
    panel_specs: &[PanelDrawSpec],
    ssd_metrics: &SsdMetrics,
    spec: OutputRenderTargetSpec,
    src_origin: (f32, f32),
    src_logical_size: [f32; 2],
    scene_phys_size: (u32, u32),
    scene_scale: f32,
    scene_transform: OutputTransform,
    px_per_logical: (f32, f32),
    multi_output: bool,
    scene_output_id: OutputId,
    target_workspace: u32,
    theme_revision: u64,
    wallpaper_generations: [Option<u64>; 2],
    has_fullscreen: bool,
    active_color_matrix: Option<[f32; 9]>,
    force_full_frame: bool,
    software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    ssd_hover_cursor: SsdCursorIcon,
    overview_active: bool,
    isolating_window: bool,
    is_workspace_sliding: bool,
) -> OutputSceneSnapshot {
    let global = OutputSceneGlobalState {
        physical_size: spec.physical_size,
        scale_120: scale_to_scale_120(spec.effective_scale()),
        transform: spec.transform as u8,
        mirror_of: spec.mirror_source.map(|id| u64::from(id.0)),
        theme_revision,
        wallpaper_generations,
        active_workspace: target_workspace,
        has_fullscreen,
        shader_ctm_bits: active_color_matrix.map(|m| m.map(f32::to_bits)),
        force_full_frame,
    };

    if force_full_frame {
        return OutputSceneSnapshot {
            global,
            elements: Vec::new(),
        };
    }

    let (src_origin_x, src_origin_y) = src_origin;
    let [src_logical_w, src_logical_h] = src_logical_size;
    let mut elements: Vec<TrackedDamageElement> =
        Vec::with_capacity(ordered_windows.len() * 2 + panel_specs.len() + 8);

    let push_panel_layer_elements = |layer: PanelLayer, out: &mut Vec<TrackedDamageElement>| {
        for panel in panel_specs.iter().filter(|p| p.layer == layer) {
            let br = &panel.blur_region;
            let has_shadow = br.shadow_radius_px > 0.0 && br.shadow_color[3] > 0.0;
            let has_blur = br.blur_px > 0;
            let shadow_pad = if has_shadow {
                br.shadow_radius_px + br.shadow_offset[0].abs().max(br.shadow_offset[1].abs()) + 2.0
            } else {
                0.0
            };
            let visual_logical = Rect::new(
                panel.rect.x - shadow_pad,
                panel.rect.y - shadow_pad,
                panel.rect.width + shadow_pad * 2.0,
                panel.rect.height + shadow_pad * 2.0,
            );
            let Some(visual_bounds) = project_logical_rect_to_physical(
                visual_logical,
                src_logical_size,
                scene_phys_size,
                scene_scale,
                scene_transform,
                1,
            ) else {
                continue;
            };
            let blur_halo_bounds = if has_blur || has_shadow {
                let halo_pad = (br.blur_px as f32).max(shadow_pad) + 2.0;
                let halo_logical = Rect::new(
                    panel.rect.x - halo_pad,
                    panel.rect.y - halo_pad,
                    panel.rect.width + halo_pad * 2.0,
                    panel.rect.height + halo_pad * 2.0,
                );
                project_logical_rect_to_physical(
                    halo_logical,
                    src_logical_size,
                    scene_phys_size,
                    scene_scale,
                    scene_transform,
                    1,
                )
            } else {
                None
            };

            let mut state_hash: u64 = 0xcbf2_9ce4_8422_2325;
            fnv1a_mix_u64(&mut state_hash, panel.layer as u64);
            fnv1a_mix_u64(&mut state_hash, u64::from(br.blur_px));
            fnv1a_mix_u64(&mut state_hash, u64::from(br.corner_radius_px.to_bits()));
            fnv1a_mix_u64(&mut state_hash, u64::from(br.shadow_radius_px.to_bits()));
            fnv1a_mix_u64(&mut state_hash, u64::from(br.opacity_u8));
            for c in br.tint_rgba {
                fnv1a_mix_u64(&mut state_hash, u64::from(c.to_bits()));
            }
            for c in br.shadow_color {
                fnv1a_mix_u64(&mut state_hash, u64::from(c.to_bits()));
            }
            if let Some(surf) = panel_host.panel(panel.panel_id) {
                fnv1a_mix_u64(&mut state_hash, surf.target_generation());
                fnv1a_mix_u64(
                    &mut state_hash,
                    surf.last_frame_seq().map_or(u64::MAX, u64::from),
                );
            }
            out.push(TrackedDamageElement {
                key: DamageElementKey::ShellPanel(panel.panel_id.0),
                visual_bounds,
                content_bounds: Some(visual_bounds),
                blur_halo_bounds,
                state_hash,
                surface_commit: None,
                committed_damage: None,
            });
        }
    };

    // Layer 1 & 2: Background & Bottom panels.
    push_panel_layer_elements(PanelLayer::Background, &mut elements);
    push_panel_layer_elements(PanelLayer::Bottom, &mut elements);

    // Layer 3: Managed windows back-to-front.
    let sliding_this_output =
        is_workspace_sliding && (!multi_output || state.core.focused_output() == scene_output_id);
    for item in ordered_windows {
        let win_id = item.id;
        let raw_pose = &item.pose;
        let committed_size = item.committed_size;
        let is_fullscreen = item.fullscreen;

        let deco_plan = window_decorations.get(&win_id).copied();
        let (insets, ssd_radius_px, pending_ssd) =
            if let Some((ssd_spec, pending)) = window_ssd_specs.get(&win_id) {
                let use_insets = pending.is_some();
                let insets = if use_insets {
                    ssd_metrics.insets(ssd_spec.style, ssd_spec.state)
                } else {
                    kylver_ssd::SsdInsets::ZERO
                };
                let radius = if is_fullscreen {
                    0.0
                } else {
                    ssd_metrics.content_radius(ssd_spec.style, ssd_spec.state)
                };
                (insets, radius, pending.as_ref())
            } else {
                (kylver_ssd::SsdInsets::ZERO, 0.0, None)
            };

        let snap_pixel_grid = should_snap_window_to_pixel_grid(
            raw_pose,
            item.in_overview,
            item.outgoing,
            overview_active,
            sliding_this_output,
            state.reconciler.is_window_geometry_animating(win_id),
        );
        let (effective_pose, content_rect) = if snap_pixel_grid {
            snap_window_pose_and_content_rect(raw_pose, insets, px_per_logical)
        } else {
            (raw_pose.clone(), insets.content_rect(raw_pose.rect))
        };
        let pose = &effective_pose;

        let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
        let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
        let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
        let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;
        if vis_y_f + vis_h_f <= 0.0 || vis_y_f >= src_logical_h {
            continue;
        }
        let visual_rect = Rect::new(vis_x_f, vis_y_f, vis_w_f, vis_h_f);

        let deco_radius_px = if is_fullscreen {
            0.0
        } else {
            let raw_max = deco_plan.map_or(0.0_f32, |p| {
                p.client_radii.into_iter().fold(0.0_f32, f32::max)
            });
            if pose.scale < 0.999 {
                raw_max * pose.scale.clamp(0.35, 1.0)
            } else {
                raw_max
            }
        };
        let content_radius_px = ssd_radius_px.max(deco_radius_px);

        // Expand chrome bounding rect by Luau underlay/overlay decoration bleed and tab strip.
        let mut chrome_logical = visual_rect;
        let union_rect = |a: Rect, b: Rect| -> Rect {
            let x0 = a.x.min(b.x);
            let y0 = a.y.min(b.y);
            let x1 = (a.x + a.width).max(b.x + b.width);
            let y1 = (a.y + a.height).max(b.y + b.height);
            Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
        };
        let mut chrome_hash: u64 = 0xcbf2_9ce4_8422_2325;
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.rect.x.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.rect.y.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.rect.width.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.rect.height.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.scale.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.rotation.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(pose.opacity.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(content_radius_px.to_bits()));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(committed_size.width as u32));
        fnv1a_mix_u64(&mut chrome_hash, u64::from(committed_size.height as u32));
        fnv1a_mix_u64(
            &mut chrome_hash,
            u64::from(state.has_active_modal_child(win_id)),
        );
        if let Some(ssd) = pending_ssd {
            fnv1a_mix_u64(&mut chrome_hash, ssd.content_revision);
        }
        if let Some(plan) = deco_plan {
            if let Some((surf_id, mode, _, _)) = plan.underlay {
                chrome_logical = union_rect(
                    chrome_logical,
                    expand_rect_by_render_mode_bleed(visual_rect, mode),
                );
                if let Some(&(ext_id, generation)) = deco_view_ids.get(&surf_id) {
                    fnv1a_mix_u64(&mut chrome_hash, ext_id);
                    fnv1a_mix_u64(&mut chrome_hash, generation);
                }
            }
            if let Some((surf_id, mode, _, _)) = plan.overlay {
                chrome_logical = union_rect(
                    chrome_logical,
                    expand_rect_by_render_mode_bleed(visual_rect, mode),
                );
                if let Some(&(ext_id, generation)) = deco_view_ids.get(&surf_id) {
                    fnv1a_mix_u64(&mut chrome_hash, ext_id);
                    fnv1a_mix_u64(&mut chrome_hash, generation);
                }
            }
            if let Some((tab_id, off_x, off_y, cw, ch, _, _)) = plan.tab_indicator {
                let tab_rect = Rect::new(
                    vis_x_f + off_x as f32,
                    vis_y_f + off_y as f32,
                    cw.max(1) as f32,
                    ch.max(1) as f32,
                );
                chrome_logical = union_rect(chrome_logical, tab_rect);
                if let Some(&(ext_id, generation)) = deco_view_ids.get(&tab_id) {
                    fnv1a_mix_u64(&mut chrome_hash, ext_id);
                    fnv1a_mix_u64(&mut chrome_hash, generation);
                }
            }
        }

        let resize_anchor = state.content_resize_anchor(win_id);
        let anchor_offset =
            compute_resize_anchor_offset(content_rect, committed_size, resize_anchor);

        // Emit window chrome element first, followed by client surface tree nodes.
        if let Some(chrome_bounds) = project_logical_rect_to_physical(
            chrome_logical,
            src_logical_size,
            scene_phys_size,
            scene_scale,
            scene_transform,
            1,
        ) {
            let content_bounds = project_logical_rect_to_physical(
                content_rect,
                src_logical_size,
                scene_phys_size,
                scene_scale,
                scene_transform,
                1,
            );
            elements.push(TrackedDamageElement {
                key: DamageElementKey::WindowChrome(win_id.0),
                visual_bounds: chrome_bounds,
                content_bounds,
                blur_halo_bounds: None,
                state_hash: chrome_hash,
                surface_commit: None,
                committed_damage: None,
            });
        }

        if let Some(window) = state.windows.get(&win_id)
            && let Some(wl_surface) = window.wl_surface()
        {
            let geo_offset = match window {
                ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
                ManagedWindow::X11(_) => (0, 0).into(),
            };

            if let ManagedWindow::Wayland(_) = window
                && let Some(rune_surf) = state.rune_surfaces.surface(&wl_surface.id())
            {
                if let Some(panel_surf) = panel_host.panel(rune_surf.id)
                    && let Some(rune_bounds) = project_logical_rect_to_physical(
                        content_rect,
                        src_logical_size,
                        scene_phys_size,
                        scene_scale,
                        scene_transform,
                        1,
                    )
                {
                    let mut rune_hash: u64 = 0xcbf2_9ce4_8422_2325;
                    fnv1a_mix_u64(&mut rune_hash, rune_surf.id.0);
                    fnv1a_mix_u64(&mut rune_hash, panel_surf.target_generation());
                    fnv1a_mix_u64(
                        &mut rune_hash,
                        panel_surf.last_frame_seq().map_or(u64::MAX, u64::from),
                    );
                    elements.push(TrackedDamageElement {
                        key: DamageElementKey::WindowSurface {
                            window_id: win_id.0,
                            surface_hash: hash_object_id(&wl_surface.id()),
                        },
                        visual_bounds: rune_bounds,
                        content_bounds: Some(rune_bounds),
                        blur_halo_bounds: None,
                        state_hash: rune_hash,
                        surface_commit: None,
                        committed_damage: None,
                    });
                }
            } else {
                let root_id = wl_surface.id();
                for (surf, sub_offset) in collect_surface_tree_back_to_front(&wl_surface, (0, 0)) {
                    let Some(resolved) = synced.get(&surf) else {
                        continue;
                    };
                    let quad = if surf.id() == root_id {
                        build_root_surface_quad(
                            pose,
                            content_rect,
                            content_rect,
                            content_radius_px,
                            resolved,
                            geo_offset,
                            anchor_offset,
                            px_per_logical,
                            snap_pixel_grid,
                        )
                    } else {
                        build_subsurface_quad(
                            pose,
                            content_rect,
                            content_rect,
                            content_radius_px,
                            resolved,
                            sub_offset,
                            geo_offset,
                            anchor_offset,
                            px_per_logical,
                            snap_pixel_grid,
                        )
                    };
                    if let Some(quad) = quad {
                        let key = DamageElementKey::WindowSurface {
                            window_id: win_id.0,
                            surface_hash: hash_object_id(&surf.id()),
                        };
                        if let Some(elem) = build_surface_damage_element(
                            tracker,
                            key,
                            &surf,
                            resolved,
                            quad.pose.rect,
                            quad.uv_rect,
                            quad.effective_opacity(),
                            quad.corner_radius_px,
                            src_logical_size,
                            scene_phys_size,
                            scene_scale,
                            scene_transform,
                        ) {
                            elements.push(elem);
                        }
                    }
                }
            }
        }
    }

    // Layer 4: Docked status bar panels.
    push_panel_layer_elements(PanelLayer::Bar, &mut elements);

    // Layer 5: Active `xdg_popup` trees.
    for item in ordered_windows {
        if item.outgoing {
            continue;
        }
        let win_id = item.id;
        let pose = &item.pose;
        let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
            continue;
        };
        let insets = window_ssd_specs
            .get(&win_id)
            .filter(|(_, pending)| pending.is_some())
            .map(|(ssd_spec, _)| ssd_metrics.insets(ssd_spec.style, ssd_spec.state))
            .unwrap_or(kylver_ssd::SsdInsets::ZERO);
        let content_rect = insets.content_rect(pose.rect);
        let win_x = content_rect.x.round() as i32;
        let win_y = content_rect.y.round() as i32;
        for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
            let popup_geo_loc = popup.geometry().loc;
            let px = win_x + popup_loc.x - popup_geo_loc.x;
            let py = win_y + popup_loc.y - popup_geo_loc.y;
            for (surf, sub_offset) in
                collect_surface_tree_back_to_front(popup.wl_surface(), (px, py))
            {
                let Some(resolved) = synced.get(&surf) else {
                    continue;
                };
                let dst = Rect::new(
                    sub_offset.x as f32,
                    sub_offset.y as f32,
                    resolved.surface_size.0.max(1) as f32,
                    resolved.surface_size.1.max(1) as f32,
                );
                let key = DamageElementKey::PopupSurface(hash_object_id(&surf.id()));
                if let Some(elem) = build_surface_damage_element(
                    tracker,
                    key,
                    &surf,
                    resolved,
                    dst,
                    resolved.src_uv,
                    pose.opacity,
                    0.0,
                    src_logical_size,
                    scene_phys_size,
                    scene_scale,
                    scene_transform,
                ) {
                    elements.push(elem);
                }
            }
        }
    }

    // Layer 6: XWayland override-redirect windows.
    for or_win in &state.override_redirect_windows {
        if !or_win.alive() {
            continue;
        }
        let Some(wl_surface) = or_win.wl_surface() else {
            continue;
        };
        let geo = state.x11_surface_logical_rect(or_win);
        let local_x = snap_coord_to_physical_grid(geo.x - src_origin_x, px_per_logical.0);
        let local_y = snap_coord_to_physical_grid(geo.y - src_origin_y, px_per_logical.1);
        if multi_output {
            let or_rect = Rect::new(local_x, local_y, geo.width.max(1.0), geo.height.max(1.0));
            if or_rect.x >= src_logical_w
                || or_rect.x + or_rect.width <= 0.0
                || or_rect.y >= src_logical_h
                || or_rect.y + or_rect.height <= 0.0
            {
                continue;
            }
        }
        for (surf, sub_offset) in collect_surface_tree_back_to_front(&wl_surface, (0, 0)) {
            let Some(resolved) = synced.get(&surf) else {
                continue;
            };
            let (eff_w, eff_h, _, _) =
                resolve_surface_logical_draw_size(resolved, px_per_logical, true);
            let dst = Rect::new(
                local_x + sub_offset.x as f32,
                local_y + sub_offset.y as f32,
                eff_w,
                eff_h,
            );
            let key = DamageElementKey::OverrideRedirectSurface(hash_object_id(&surf.id()));
            if let Some(elem) = build_surface_damage_element(
                tracker,
                key,
                &surf,
                resolved,
                dst,
                resolved.src_uv,
                1.0,
                0.0,
                src_logical_size,
                scene_phys_size,
                scene_scale,
                scene_transform,
            ) {
                elements.push(elem);
            }
        }
    }

    // Layer 7 & 8: Top & Overlay shell panels.
    push_panel_layer_elements(PanelLayer::Top, &mut elements);
    push_panel_layer_elements(PanelLayer::Overlay, &mut elements);

    // Layer 8.5: Active IME candidate popups.
    if !state.core.is_locked() && !isolating_window {
        let ime_popups = if multi_output {
            state.ime.visible_popups_for_output(scene_output_id)
        } else {
            state.ime.visible_popups()
        };
        for popup in ime_popups {
            for (surf, sub_offset) in collect_surface_tree_back_to_front(
                popup.surface.wl_surface(),
                (popup.origin.x, popup.origin.y),
            ) {
                let Some(resolved) = synced.get(&surf) else {
                    continue;
                };
                let dst = Rect::new(
                    sub_offset.x as f32,
                    sub_offset.y as f32,
                    resolved.surface_size.0.max(1) as f32,
                    resolved.surface_size.1.max(1) as f32,
                );
                let key = DamageElementKey::ImePopupSurface(hash_object_id(&surf.id()));
                if let Some(elem) = build_surface_damage_element(
                    tracker,
                    key,
                    &surf,
                    resolved,
                    dst,
                    resolved.src_uv,
                    1.0,
                    0.0,
                    src_logical_size,
                    scene_phys_size,
                    scene_scale,
                    scene_transform,
                ) {
                    elements.push(elem);
                }
            }
        }
    }

    let local_pointer = Point::<f64, Logical>::from((
        state.pointer_location.x - f64::from(src_origin_x),
        state.pointer_location.y - f64::from(src_origin_y),
    ));
    let pointer_on_output = !multi_output
        || (local_pointer.x >= -64.0
            && local_pointer.y >= -64.0
            && local_pointer.x <= f64::from(src_logical_w) + 64.0
            && local_pointer.y <= f64::from(src_logical_h) + 64.0);

    // Layer 9: Drag-and-drop preview icon.
    if pointer_on_output
        && let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        let icon_x = local_pointer.x.round() as i32 + dnd_icon.offset.x;
        let icon_y = local_pointer.y.round() as i32 + dnd_icon.offset.y;
        for (surf, sub_offset) in
            collect_surface_tree_back_to_front(&dnd_icon.surface, (icon_x, icon_y))
        {
            let Some(resolved) = synced.get(&surf) else {
                continue;
            };
            let dst = Rect::new(
                sub_offset.x as f32,
                sub_offset.y as f32,
                resolved.surface_size.0.max(1) as f32,
                resolved.surface_size.1.max(1) as f32,
            );
            let key = DamageElementKey::DndIconSurface(hash_object_id(&surf.id()));
            if let Some(elem) = build_surface_damage_element(
                tracker,
                key,
                &surf,
                resolved,
                dst,
                resolved.src_uv,
                1.0,
                0.0,
                src_logical_size,
                scene_phys_size,
                scene_scale,
                scene_transform,
            ) {
                elements.push(elem);
            }
        }
    }

    // Layer 10: Software / client pointer cursor (only when hardware cursor plane is inactive).
    if pointer_on_output
        && let Some((cursor_w, cursor_h, cursor_hx, cursor_hy)) = software_cursor_metrics
    {
        let force_default_cursor = state.shell.has_visible_overlay_or_launcher() || overview_active;
        let ssd_override = !force_default_cursor && ssd_hover_cursor != SsdCursorIcon::Default;
        let locked_hidden = !force_default_cursor && state.is_pointer_locked();
        match &state.cursor_status {
            _ if locked_hidden => {}
            CursorImageStatus::Hidden if !force_default_cursor => {}
            CursorImageStatus::Surface(cursor_surface)
                if !force_default_cursor && !ssd_override =>
            {
                let hotspot = with_states(cursor_surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
                        .unwrap_or_default()
                });
                let cx = local_pointer.x.round() as i32 - hotspot.x;
                let cy = local_pointer.y.round() as i32 - hotspot.y;
                let mut pushed_client = false;
                for (surf, sub_offset) in
                    collect_surface_tree_back_to_front(cursor_surface, (cx, cy))
                {
                    let Some(resolved) = synced.get(&surf) else {
                        continue;
                    };
                    let dst = Rect::new(
                        sub_offset.x as f32,
                        sub_offset.y as f32,
                        resolved.surface_size.0.max(1) as f32,
                        resolved.surface_size.1.max(1) as f32,
                    );
                    if let Some(elem) = build_surface_damage_element(
                        tracker,
                        DamageElementKey::ClientCursorSurface(hash_object_id(&surf.id())),
                        &surf,
                        resolved,
                        dst,
                        resolved.src_uv,
                        1.0,
                        0.0,
                        src_logical_size,
                        scene_phys_size,
                        scene_scale,
                        scene_transform,
                    ) {
                        elements.push(elem);
                        pushed_client = true;
                    }
                }
                if !pushed_client {
                    let dst = Rect::new(
                        local_pointer.x.round() as f32 - cursor_hx as f32,
                        local_pointer.y.round() as f32 - cursor_hy as f32,
                        cursor_w as f32,
                        cursor_h as f32,
                    );
                    if let Some(bounds) = project_logical_rect_to_physical(
                        dst,
                        src_logical_size,
                        scene_phys_size,
                        scene_scale,
                        scene_transform,
                        1,
                    ) {
                        let mut cur_hash: u64 = 0xcbf2_9ce4_8422_2325;
                        fnv1a_mix_u64(&mut cur_hash, state.cursor_generation());
                        fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_w));
                        fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_h));
                        fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_hx as u32));
                        fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_hy as u32));
                        elements.push(TrackedDamageElement {
                            key: DamageElementKey::SoftwareCursor,
                            visual_bounds: bounds,
                            content_bounds: Some(bounds),
                            blur_halo_bounds: None,
                            state_hash: cur_hash,
                            surface_commit: None,
                            committed_damage: None,
                        });
                    }
                }
            }
            _ => {
                let dst = Rect::new(
                    local_pointer.x.round() as f32 - cursor_hx as f32,
                    local_pointer.y.round() as f32 - cursor_hy as f32,
                    cursor_w as f32,
                    cursor_h as f32,
                );
                if let Some(bounds) = project_logical_rect_to_physical(
                    dst,
                    src_logical_size,
                    scene_phys_size,
                    scene_scale,
                    scene_transform,
                    1,
                ) {
                    let mut cur_hash: u64 = 0xcbf2_9ce4_8422_2325;
                    fnv1a_mix_u64(&mut cur_hash, state.cursor_generation());
                    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_w));
                    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_h));
                    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_hx as u32));
                    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_hy as u32));
                    fnv1a_mix_u64(&mut cur_hash, ssd_hover_cursor as u64);
                    if let CursorImageStatus::Named(named) = state.cursor_status {
                        fnv1a_mix_u64(&mut cur_hash, named as u64);
                    }
                    elements.push(TrackedDamageElement {
                        key: DamageElementKey::SoftwareCursor,
                        visual_bounds: bounds,
                        content_bounds: Some(bounds),
                        blur_halo_bounds: None,
                        state_hash: cur_hash,
                        surface_commit: None,
                        committed_damage: None,
                    });
                }
            }
        }
    }

    OutputSceneSnapshot { global, elements }
}

struct SurfaceScanoutInfo {
    wl_buffer: WlBuffer,
    fourcc: u32,
    modifier: u64,
    buffer_transform: OutputTransform,
    is_opaque: bool,
}

fn inspect_surface_scanout_info(surface: &WlSurface) -> Option<SurfaceScanoutInfo> {
    // Non-destructively inspect the committed buffer without mutating `SurfaceAttributes`.
    let (wl_buffer, buffer_transform, is_opaque) = if let Some(Some(info)) =
        with_renderer_surface_state(surface, |rs| {
            let buffer = rs.buffer()?;
            let wl_buffer: WlBuffer = (**buffer).clone();
            let dst = rs.surface_size().or_else(|| rs.buffer_size())?;
            let is_opaque = rs.opaque_regions().is_some_and(|regions| {
                regions
                    .iter()
                    .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
            });
            Some((
                wl_buffer,
                map_smithay_transform(rs.buffer_transform()),
                is_opaque,
            ))
        }) {
        info
    } else {
        with_states(surface, |states| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            let attrs = guard.current();
            let BufferAssignment::NewBuffer(ref wl_buffer) = *attrs.buffer.as_ref()? else {
                return None;
            };
            Some((
                wl_buffer.clone(),
                map_smithay_transform(attrs.buffer_transform.into()),
                false,
            ))
        })?
    };

    let dmabuf = get_dmabuf(&wl_buffer).ok()?;
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let format_opaque = kylver_gpu::fourcc_to_client_format(fourcc).is_some_and(|f| f.is_opaque);
    Some(SurfaceScanoutInfo {
        wl_buffer,
        fourcc,
        modifier,
        buffer_transform,
        is_opaque: is_opaque || format_opaque,
    })
}

/// Computes the ease-out opacity (`1.0 -> 0.0`) of the previous 1:1 texture during a resize
/// crossfade transition.
#[must_use]
pub fn crossfade_old_alpha(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() || elapsed >= duration {
        return 0.0;
    }
    let t = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
    let remaining = 1.0 - t;
    remaining * remaining
}

/// Computes up to two non-overlapping exposed backdrop pad rectangles (`[right_strip, bottom_strip]`)
/// between the 1:1 committed client buffer size and the animated window clip rect.
///
/// Shrinking yields `[None, None]` (cropped cleanly with zero pad). Growing yields only the
/// exposed strip(s) outside the committed client pixels, preserving translucent terminal alpha
/// over the already-painted region while seamlessly filling growing edges with `surface.canvas`.
#[must_use]
pub fn compute_pad_strips(
    clip: Rectangle<i32, Physical>,
    committed: Size,
    pose_scale: f32,
) -> [Option<Rectangle<i32, Physical>>; 2] {
    let vis_w = clip.size.w.max(0);
    let vis_h = clip.size.h.max(0);
    if vis_w == 0 || vis_h == 0 {
        return [None, None];
    }

    if committed.width <= 0 || committed.height <= 0 {
        return [Some(clip), None];
    }

    let scale = f64::from(pose_scale.max(0.05));
    let cw = (f64::from(committed.width) * scale).round() as i32;
    let ch = (f64::from(committed.height) * scale).round() as i32;
    let covered_w = cw.clamp(0, vis_w);
    let covered_h = ch.clamp(0, vis_h);

    let right_strip = if vis_w > covered_w {
        Some(Rectangle::<i32, Physical>::new(
            (clip.loc.x + covered_w, clip.loc.y).into(),
            (vis_w - covered_w, vis_h).into(),
        ))
    } else {
        None
    };

    let bottom_strip = if vis_h > covered_h && covered_w > 0 {
        Some(Rectangle::<i32, Physical>::new(
            (clip.loc.x, clip.loc.y + covered_h).into(),
            (covered_w, vis_h - covered_h).into(),
        ))
    } else {
        None
    };

    [right_strip, bottom_strip]
}

/// Returns the default 16×22 RGBA8 pointer arrow pixels (`hotspot = (0, 0)`), shared between the
/// bare-metal DRM software cursor and XWayland's default root cursor.
#[must_use]
pub fn default_cursor_rgba() -> Vec<u8> {
    const PATTERN: [&str; CURSOR_HEIGHT as usize] = [
        "X...............",
        "XX..............",
        "X.X.............",
        "X..X............",
        "X...X...........",
        "X....X..........",
        "X.....X.........",
        "X......X........",
        "X.......X.......",
        "X........X......",
        "X.........X.....",
        "X..........X....",
        "X......XXXXX....",
        "X...X..X........",
        "X..X.X..X.......",
        "X.X..X..X.......",
        "XX....X..X......",
        "X.....X..X......",
        ".......X..X.....",
        ".......X..X.....",
        "........XX......",
        "................",
    ];
    rasterize_cursor_rgba(&PATTERN)
}

/// Converts the ASCII outline pattern into RGBA8 bytes with dark outline and bright white interior.
#[must_use]
pub fn rasterize_cursor_rgba(pattern: &[&str]) -> Vec<u8> {
    let mut out = vec![0u8; (CURSOR_WIDTH * CURSOR_HEIGHT * 4) as usize];
    for (y, row) in pattern.iter().enumerate() {
        let bytes = row.as_bytes();
        let first_x = bytes.iter().position(|&b| b == b'X');
        let last_x = bytes.iter().rposition(|&b| b == b'X');
        for (x, &ch) in bytes.iter().enumerate() {
            let idx = (y * (CURSOR_WIDTH as usize) + x) * 4;
            if ch == b'X' {
                out[idx] = 11;
                out[idx + 1] = 14;
                out[idx + 2] = 20;
                out[idx + 3] = 255;
            } else if let (Some(lo), Some(hi)) = (first_x, last_x)
                && x > lo
                && x < hi
                && y < 20
            {
                let left_walls = bytes[..x].iter().filter(|&&b| b == b'X').count();
                let is_gap = (13..=17).contains(&y) && left_walls == 2;
                let is_single_stem_row = y == 17 && left_walls == 1;
                if !is_gap && !is_single_stem_row {
                    out[idx] = 244;
                    out[idx + 1] = 247;
                    out[idx + 2] = 252;
                    out[idx + 3] = 255;
                }
            }
        }
    }
    out
}

const fn map_smithay_transform(transform: Transform) -> OutputTransform {
    match transform {
        Transform::Normal => OutputTransform::Normal,
        Transform::_90 => OutputTransform::Rotate90,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate270,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped90,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped270,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ValidatedShmCopy {
    width: u32,
    height: u32,
    stride: u32,
    offset: usize,
    byte_len: usize,
    format: ShmPixelFormat,
}

fn validate_shm_copy_params(data: BufferData, pool_len: usize) -> Result<ValidatedShmCopy, String> {
    let format = map_wl_shm_format(data.format)
        .ok_or_else(|| format!("unsupported wl_shm format {:?}", data.format))?;
    let width = u32::try_from(data.width).map_err(|_| "negative wl_shm width".to_owned())?;
    let height = u32::try_from(data.height).map_err(|_| "negative wl_shm height".to_owned())?;
    let stride = u32::try_from(data.stride).map_err(|_| "negative wl_shm stride".to_owned())?;
    let offset = usize::try_from(data.offset).map_err(|_| "negative wl_shm offset".to_owned())?;
    if width == 0 || height == 0 {
        return Err("empty wl_shm buffer dimensions".to_owned());
    }
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "wl_shm row byte overflow".to_owned())?;
    if stride < row_bytes {
        return Err("wl_shm stride smaller than row bytes".to_owned());
    }
    let byte_len = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "wl_shm buffer byte length overflow".to_owned())?;
    let end = offset
        .checked_add(byte_len)
        .ok_or_else(|| "wl_shm pool end overflow".to_owned())?;
    if end > pool_len {
        return Err("wl_shm buffer exceeds shm pool bounds".to_owned());
    }
    if isize::try_from(end).is_err() {
        return Err("wl_shm buffer span exceeds isize::MAX".to_owned());
    }
    Ok(ValidatedShmCopy {
        width,
        height,
        stride,
        offset,
        byte_len,
        format,
    })
}

/// Borrows a validated client `wl_shm` pixel slice directly from Smithay's SIGBUS-guarded
/// `with_buffer_contents` mapping without allocating or copying into an intermediate `Vec<u8>`.
#[expect(
    unsafe_code,
    reason = "Smithay 0.7's wl_shm::with_buffer_contents exposes a raw *const u8 into the SIGBUS-guarded shm pool mapping; constructing a tightly scoped &[u8] inside the closure enables zero-copy wgpu::Queue::write_texture uploads"
)]
fn with_wl_shm_buffer_bytes<T, F>(buffer: &WlBuffer, f: F) -> Result<T, String>
where
    F: FnOnce(ValidatedShmCopy, &[u8]) -> T,
{
    with_buffer_contents(buffer, |ptr, pool_len, data| {
        let validated = validate_shm_copy_params(data, pool_len)?;
        if ptr.is_null() {
            return Err("null wl_shm pool mapping pointer".to_owned());
        }
        let src_ptr = ptr.wrapping_add(validated.offset);
        if src_ptr.is_null() {
            return Err("null wl_shm buffer slice pointer".to_owned());
        }
        // SAFETY:
        // - `ptr` is non-null and backed by Smithay's `RwLock<MemMap>` read guard + thread-local
        //   SIGBUS handler for the entire duration of this closure.
        // - `validate_shm_copy_params` verified `validated.offset + validated.byte_len <= pool_len`
        //   and `<= isize::MAX`, with `validated.byte_len >= 4`, so `src_ptr` is non-null,
        //   trivially aligned for `u8` (align = 1), and valid for reads of `validated.byte_len`
        //   initialized bytes within a single mapped object.
        // - Per the Wayland `wl_shm` protocol, the client must not mutate this committed buffer
        //   until the compositor sends `wl_buffer.release` (which happens strictly after this
        //   closure returns).
        // - The slice lifetime is strictly confined to `f` inside this closure and never escapes.
        let pixels = unsafe { std::slice::from_raw_parts(src_ptr, validated.byte_len) };
        Ok(f(validated, pixels))
    })
    .map_err(|err| format!("wl_shm read error: {err:?}"))?
}

const fn map_wl_shm_format(format: wl_shm::Format) -> Option<ShmPixelFormat> {
    match format {
        wl_shm::Format::Argb8888 => Some(ShmPixelFormat::Argb8888),
        wl_shm::Format::Xrgb8888 => Some(ShmPixelFormat::Xrgb8888),
        wl_shm::Format::Abgr8888 => Some(ShmPixelFormat::Abgr8888),
        wl_shm::Format::Xbgr8888 => Some(ShmPixelFormat::Xbgr8888),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::net::UnixStream,
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    use kylver_core::{Action, Rect, Size};
    use kylver_gpu::{
        DirectScanoutDecision, DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps,
        OutputTransform, PanelId, VulkanHostContext, readback_texture_rgba,
    };
    use kylver_protocol::{
        ipc::{CaptureAction, CaptureEventPayload, CaptureTarget},
        shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
        wayland::client::{
            kylver_shell_manager_v1::{
                Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
            },
            kylver_shell_panel_v1::{self, KylverShellPanelV1},
        },
    };
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_compositor::WlCompositor,
            wl_registry::{self, WlRegistry},
            wl_surface::{self, WlSurface},
        },
    };

    use super::*;
    use crate::state::ClientState;

    #[derive(Clone)]
    struct TestPanelModel {
        bg: Color,
        label: &'static str,
    }

    fn test_panel_view(model: &TestPanelModel, _: &mut Cx<TestPanelModel>) -> El {
        col().w_full().h_full().fill(model.bg).child(
            el().w_full().h(28.0).child(
                text(model.label)
                    .font(TextStyle::new(16.0, 600.0))
                    .color(Color::WHITE),
            ),
        )
    }

    #[derive(Default)]
    struct MockShellClient {
        compositor: Option<WlCompositor>,
        manager: Option<KylverShellManagerV1>,
    }

    impl Dispatch<WlRegistry, ()> for MockShellClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _data: &(),
            _conn: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                if interface == "wl_compositor" && state.compositor.is_none() {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                } else if interface == "kylver_shell_manager_v1" && state.manager.is_none() {
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
            }
        }
    }

    impl Dispatch<WlCompositor, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &WlCompositor,
            _event: wayland_client::protocol::wl_compositor::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<wayland_client::protocol::wl_region::WlRegion, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &wayland_client::protocol::wl_region::WlRegion,
            _event: wayland_client::protocol::wl_region::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<WlSurface, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &WlSurface,
            _event: wl_surface::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<KylverShellManagerV1, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &KylverShellManagerV1,
            _event: kylver_protocol::wayland::client::kylver_shell_manager_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<KylverShellPanelV1, ()> for MockShellClient {
        fn event(
            _state: &mut Self,
            _proxy: &KylverShellPanelV1,
            _event: kylver_shell_panel_v1::Event,
            _data: &(),
            _conn: &Connection,
            _qh: &QueueHandle<Self>,
        ) {
        }
    }

    struct MountedMockPanel {
        _surface: WlSurface,
        _panel: KylverShellPanelV1,
        _writer: ShmRingWriter,
    }

    struct MockPanelSpec<'a> {
        panel_key: &'a str,
        layer: PanelLayer,
        role: PanelRole,
        geom: (i32, i32, u32, u32),
        bg: Color,
        label: &'static str,
        glass: PanelGlassSpec,
    }

    fn mount_mock_shell_panel(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_conn: &Connection,
        qh: &QueueHandle<MockShellClient>,
        client: &MockShellClient,
        spec: MockPanelSpec<'_>,
    ) -> MountedMockPanel {
        let compositor = client.compositor.as_ref().expect("wl_compositor bound");
        let manager = client.manager.as_ref().expect("shell manager bound");

        let surface = compositor.create_surface(qh, ());
        let panel = manager.create_panel(
            &surface,
            None,
            spec.role,
            spec.layer,
            spec.panel_key.to_owned(),
            qh,
            (),
        );
        panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
        panel.set_exclusive_zone(Edge::None, 0);
        panel.set_keyboard_interactivity(KeyboardInteractivity::None);
        panel.set_visible(1);

        let mut rt = Runtime::new(
            TestPanelModel {
                bg: spec.bg,
                label: spec.label,
            },
            test_panel_view,
            (spec.geom.2 as f32, spec.geom.3 as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        rt.set_transparent(true);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
        let writer = ShmRingWriter::create(spec.panel_key, layout).expect("create memfd ring");
        let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
        let inst_count = writer
            .write_slot_instances(0, inst_bytes)
            .expect("write instances");
        let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
            .expect("atlas height");
        let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
            let y1 = y1.min(atlas_h);
            let start = (y0 as usize) * (rune::text::ATLAS_SIZE as usize);
            let end = (y1 as usize) * (rune::text::ATLAS_SIZE as usize);
            writer
                .write_slot_atlas_rows(0, y0, y1, &rt.text.atlas.data[start..end])
                .expect("write atlas rows");
            (y0, y1)
        } else {
            (0, 0)
        };

        let ring_fd = writer.try_clone_fd().expect("clone ring fd");
        panel.attach_ring(
            std::os::fd::AsFd::as_fd(&ring_fd),
            u32::try_from(writer.byte_size()).expect("ring bytes fit u32"),
        );
        let commit = FrameCommitMeta {
            slot_idx: 0,
            frame_seq: 1,
            instance_count: inst_count,
            atlas_dirty_y_start: dirty_y0,
            atlas_dirty_y_end: dirty_y1,
            atlas_width: rune::text::ATLAS_SIZE,
            atlas_height: atlas_h,
            glass: spec.glass,
            wants_next_frame: false,
        };
        panel.commit_frame(
            commit.slot_idx,
            commit.frame_seq,
            commit.instance_count,
            commit.atlas_dirty_y_start,
            commit.atlas_dirty_y_end,
            commit.atlas_width,
            commit.atlas_height,
            commit.glass.blur_px,
            u32::from(commit.glass.opacity_u8),
            u32::from(commit.wants_next_frame),
        );

        client_conn.flush().expect("flush client requests");
        display
            .dispatch_clients(state)
            .expect("dispatch client requests");
        display.flush_clients().expect("flush server events");

        MountedMockPanel {
            _surface: surface,
            _panel: panel,
            _writer: writer,
        }
    }

    fn connect_mock_shell(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> (
        Connection,
        wayland_client::EventQueue<MockShellClient>,
        MockShellClient,
    ) {
        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut queue = conn.new_event_queue::<MockShellClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = MockShellClient::default();

        // Pump bidirectional handshake between server and client on the same thread.
        for _ in 0..8 {
            conn.flush().expect("client flush");
            display.dispatch_clients(state).expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(&mut client)
                .expect("client dispatch");
            if client.compositor.is_some() && client.manager.is_some() {
                break;
            }
        }
        assert!(client.compositor.is_some(), "wl_compositor must bind");
        assert!(
            client.manager.is_some(),
            "kylver_shell_manager_v1 must bind"
        );
        (conn, queue, client)
    }

    fn create_offscreen_target(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        usage: wgpu::TextureUsages,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("stage-b-test-output"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view)
    }

    fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    #[test]
    fn stage_b_scene_host_renders_ssd_frosted_panel_capture_exclusion_and_wgpu_capture() {
        let out_w = 320_u32;
        let out_h = 200_u32;

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-stage-b-scene-test".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Add a floating window with Rune SSD titlebar chrome.
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(20.0, 20.0, 180.0, 120.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Connect a trusted mock shell client and mount:
        // 1. A translucent frosted-glass panel (`blur_px: 12`, green tint) at `(140, 60, 140, 80)`.
        // 2. A bright red `capture-overlay` panel at `(220, 10, 80, 40)` to test capture exclusion.
        let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
        let qh = queue.handle();
        let _frosted_panel = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &conn,
            &qh,
            &client,
            MockPanelSpec {
                panel_key: "frosted-card",
                layer: PanelLayer::Overlay,
                role: PanelRole::Panel,
                geom: (140, 60, 140, 80),
                bg: Color {
                    r: 0.10,
                    g: 0.65,
                    b: 0.35,
                    a: 0.65,
                },
                label: "GLASS",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 220,
                },
            },
        );
        let _capture_overlay = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &conn,
            &qh,
            &client,
            MockPanelSpec {
                panel_key: CAPTURE_OVERLAY_PANEL_KEY,
                layer: PanelLayer::Overlay,
                role: PanelRole::Hud,
                geom: (220, 10, 80, 40),
                bg: Color {
                    r: 0.95,
                    g: 0.08,
                    b: 0.08,
                    a: 1.0,
                },
                label: "CAP",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 255,
                },
            },
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext on llvmpipe/GPU");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        // Render live display frame into a target WITHOUT `TEXTURE_BINDING` (simulating a
        // `wgpu::SurfaceTexture`) to verify automatic intermediate blur target routing in 1 submit.
        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let report = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions::display(),
            )
            .expect("render Stage B display frame");

        assert_eq!(report.dirty_panels_encoded, 2);
        assert!(report.used_intermediate_blur_target);
        assert!(
            report.blur_stats.blur_passes_executed >= 2,
            "frosted panel must execute separable Gaussian blur passes, got {:?}",
            report.blur_stats
        );
        assert!(
            report.compositor_stats.ssd_renders_last_frame >= 1,
            "floating window must rasterize Rune SSD chrome"
        );

        let display_rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
            .expect("readback display");

        // Background corner pixel at bottom-right (away from the default `(0, 0)` software cursor)
        // must match theme `surface.base` (arctic dusk maritime slate `#283641`).
        let bg = pixel_at(&display_rgba, out_w, out_w - 3, out_h - 3);
        let expected_bg = kylver_tokens::SemanticTokens::default().surface.base;
        let exp_r = (expected_bg.r * 255.0).round() as u8;
        let exp_g = (expected_bg.g * 255.0).round() as u8;
        let exp_b = (expected_bg.b * 255.0).round() as u8;
        assert!(
            bg[0].abs_diff(exp_r) <= 3
                && bg[1].abs_diff(exp_g) <= 3
                && bg[2].abs_diff(exp_b) <= 3
                && bg[3] == 255,
            "bg={bg:?}, expected≈[{exp_r}, {exp_g}, {exp_b}, 255]"
        );

        // Frosted green panel interior at (210, 110) must be visibly greenish (different from bg).
        let glass_px = pixel_at(&display_rgba, out_w, 210, 110);
        assert!(
            glass_px[1] > glass_px[0] + 20 && glass_px[1] > 60,
            "expected green frosted panel pixel at (210,110), got {glass_px:?}"
        );

        // Bright red `capture-overlay` pixel at (260, 25) MUST be visible in live display frame
        // (Rune encodes linear Color(0.95, 0.08, 0.08) to sRGB ~[249, 80, 80, 255]).
        let cap_px_display = pixel_at(&display_rgba, out_w, 260, 25);
        assert!(
            cap_px_display[0] > 200
                && cap_px_display[0] > cap_px_display[1].saturating_add(100)
                && cap_px_display[3] == 255,
            "expected bright red capture-overlay pixel in display pass, got {cap_px_display:?}"
        );

        // Now render with `exclude_capture_ui = true` into a sampleable target and verify the
        // red `capture-overlay` is completely excluded while the frosted panel remains visible.
        let (filtered_tex, filtered_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let filtered_report = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &filtered_view,
                Some(&filtered_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions {
                    include_cursor: false,
                    exclude_capture_ui: true,
                    only_window: None,
                    target_source_key: None,
                },
            )
            .expect("render capture-filtered frame");
        assert!(
            !filtered_report.used_intermediate_blur_target,
            "target with TEXTURE_BINDING must blur directly without intermediate target"
        );
        assert_eq!(
            filtered_report.dirty_panels_encoded, 0,
            "unchanged panels must do zero Rune work on subsequent frames"
        );

        let filtered_rgba =
            readback_texture_rgba(panel_host.context(), &filtered_tex, out_w, out_h)
                .expect("readback filtered");
        let cap_px_filtered = pixel_at(&filtered_rgba, out_w, 260, 25);
        assert!(
            cap_px_filtered[0].abs_diff(exp_r) <= 3
                && cap_px_filtered[1].abs_diff(exp_g) <= 3
                && cap_px_filtered[2].abs_diff(exp_b) <= 3,
            "capture-overlay must be excluded when exclude_capture_ui=true, got {cap_px_filtered:?}"
        );
        let glass_px_filtered = pixel_at(&filtered_rgba, out_w, 210, 110);
        assert!(
            glass_px_filtered[1] > 60,
            "normal frosted panel must still render when exclude_capture_ui=true, got {glass_px_filtered:?}"
        );

        // Test `evaluate_output_scanout` records telemetry and falls back cleanly while capture
        // overlay + floating windows are active.
        let caps = OutputScanoutCaps {
            output_size: Size::new(out_w as i32, out_h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
        };
        let decision = scene_host.evaluate_output_scanout(&state, &caps);
        assert_eq!(
            decision,
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::CaptureOverlay
                )
            }
        );
        assert_eq!(scene_host.scanout_stats.total_frames, 1);
        assert_eq!(scene_host.scanout_stats.composite_frames, 1);

        // Test `KylverState::process_wgpu_captures` (filtered offscreen fallback while
        // `capture-overlay` is visible): queue a cropped region screenshot covering both the
        // frosted panel and the excluded `capture-overlay` area, and verify the saved PNG has
        // exact dimensions and excludes the red `capture-overlay`!
        let dir = tempfile::tempdir().expect("tempdir");
        let png_path = dir.path().join("stage-b-crop.png");
        let _ = state
            .execute_capture_action(CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 140,
                    y: 10,
                    width: 150,
                    height: 130,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(png_path.to_string_lossy().into_owned()),
            })
            .expect("queue screenshot");

        state.process_wgpu_captures(
            &mut scene_host,
            &mut panel_host,
            Some((&target_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
            true,
        );

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut saved_event = None;
        while Instant::now() < deadline {
            let events = state.capture.poll_completions();
            if let Some(ev) = events
                .into_iter()
                .find(|e| matches!(e, CaptureEventPayload::ScreenshotSaved { .. }))
            {
                saved_event = Some(ev);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                saved_event,
                Some(CaptureEventPayload::ScreenshotSaved {
                    width: 150,
                    height: 130,
                    ..
                })
            ),
            "expected ScreenshotSaved 150x130, got {saved_event:?}"
        );

        let img = image::open(&png_path)
            .expect("open captured PNG")
            .to_rgba8();
        assert_eq!(img.dimensions(), (150, 130));
        // Point (260, 25) in output coords maps to (120, 15) in crop (140, 10) -> must NOT be red!
        let crop_cap_px = img.get_pixel(120, 15).0;
        assert!(
            crop_cap_px[0] < 50 && crop_cap_px[3] == 255,
            "captured PNG must exclude capture-overlay and force opaque alpha, got {crop_cap_px:?}"
        );
        // Point (210, 110) in output coords maps to (70, 100) in crop -> green frosted panel!
        let crop_glass_px = img.get_pixel(70, 100).0;
        assert!(
            crop_glass_px[1] > 60 && crop_glass_px[3] == 255,
            "captured PNG must contain green frosted panel pixels, got {crop_glass_px:?}"
        );

        // Hide `capture-overlay` and verify direct zero-rerender reuse of `filtered_tex` via
        // `process_wgpu_captures`.
        for panel in state.shell.panels_mut() {
            if panel.panel_key == CAPTURE_OVERLAY_PANEL_KEY {
                panel.visible = false;
            }
        }
        let reuse_png_path = dir.path().join("stage-b-reuse.png");
        let _ = state
            .execute_capture_action(CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 150,
                    y: 70,
                    width: 90,
                    height: 60,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(reuse_png_path.to_string_lossy().into_owned()),
            })
            .expect("queue reuse screenshot");
        state.process_wgpu_captures(
            &mut scene_host,
            &mut panel_host,
            Some((
                &filtered_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
            )),
            false,
        );
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut reused_event = None;
        while Instant::now() < deadline {
            let events = state.capture.poll_completions();
            if let Some(ev) = events
                .into_iter()
                .find(|e| matches!(e, CaptureEventPayload::ScreenshotSaved { .. }))
            {
                reused_event = Some(ev);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                reused_event,
                Some(CaptureEventPayload::ScreenshotSaved {
                    width: 90,
                    height: 60,
                    ..
                })
            ),
            "expected direct-reuse ScreenshotSaved 90x60, got {reused_event:?}"
        );
        let reuse_img = image::open(&reuse_png_path)
            .expect("open direct-reuse PNG")
            .to_rgba8();
        assert_eq!(reuse_img.dimensions(), (90, 60));
        let reuse_px = reuse_img.get_pixel(45, 30).0;
        assert!(
            reuse_px[1] > 60 && reuse_px[3] == 255,
            "direct-reuse PNG must match green frosted panel pixels, got {reuse_px:?}"
        );
    }

    #[test]
    fn stage_b_evict_client_buffers_cleans_caches_and_scanout_reports_no_candidate_when_empty() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let id = ClientBufferId(77);
        let pixels = vec![255_u8; 4 * 4 * 4];
        let _ = scene_host
            .shm_cache
            .upload_full(
                panel_host.context(),
                id,
                4,
                4,
                16,
                ShmPixelFormat::Abgr8888,
                &pixels,
            )
            .expect("upload test shm");
        assert!(scene_host.shm_cache.contains(id));

        scene_host.evict_client_buffers(&[id]);
        assert!(!scene_host.shm_cache.contains(id));

        let display: Display<KylverState> = Display::new().expect("display");
        let state = KylverState::new(
            display.handle(),
            "kylver-scanout-empty-test".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let caps = OutputScanoutCaps {
            output_size: Size::new(640, 480),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
        };
        assert_eq!(
            scene_host.evaluate_output_scanout(&state, &caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::NoCandidate,
            }
        );

        let _ = panel_host.register_panel(PanelId(1), "test-bar", 640, 30);
        scene_host
            .reset_for_gpu_lost(&mut panel_host)
            .expect("GPU reset recovery must succeed cleanly");
        assert_eq!(scene_host.scanout_stats.total_frames, 0);
    }

    #[test]
    fn validate_shm_copy_params_rejects_negative_zero_overflow_and_unsupported_formats() {
        let valid = BufferData {
            offset: 64,
            width: 8,
            height: 4,
            stride: 40,
            format: wl_shm::Format::Argb8888,
        };
        let ok = validate_shm_copy_params(valid, 64 + 40 * 4).expect("valid shm params");
        assert_eq!(
            (ok.width, ok.height, ok.stride, ok.offset, ok.byte_len),
            (8, 4, 40, 64, 160)
        );
        assert_eq!(ok.format, ShmPixelFormat::Argb8888);

        // Negative width/height/stride/offset.
        assert!(validate_shm_copy_params(BufferData { width: -1, ..valid }, 1024).is_err());
        assert!(
            validate_shm_copy_params(
                BufferData {
                    height: -2,
                    ..valid
                },
                1024
            )
            .is_err()
        );
        assert!(
            validate_shm_copy_params(
                BufferData {
                    stride: -16,
                    ..valid
                },
                1024
            )
            .is_err()
        );
        assert!(
            validate_shm_copy_params(
                BufferData {
                    offset: -4,
                    ..valid
                },
                1024
            )
            .is_err()
        );

        // Zero width/height.
        assert!(validate_shm_copy_params(BufferData { width: 0, ..valid }, 1024).is_err());
        assert!(validate_shm_copy_params(BufferData { height: 0, ..valid }, 1024).is_err());

        // Stride smaller than width * 4.
        assert!(
            validate_shm_copy_params(
                BufferData {
                    stride: 28,
                    ..valid
                },
                1024
            )
            .is_err()
        );

        // Row byte overflow (i32::MAX * 4 overflows u32).
        assert!(
            validate_shm_copy_params(
                BufferData {
                    width: i32::MAX,
                    stride: i32::MAX,
                    height: 1,
                    offset: 0,
                    format: wl_shm::Format::Argb8888,
                },
                usize::MAX
            )
            .is_err()
        );

        // Exceeds pool bounds.
        assert!(validate_shm_copy_params(valid, 64 + 40 * 4 - 1).is_err());

        // Unsupported format.
        assert!(
            validate_shm_copy_params(
                BufferData {
                    format: wl_shm::Format::Rgb565,
                    ..valid
                },
                1024
            )
            .is_err()
        );
    }

    #[test]
    fn double_buffered_wl_shm_partial_damage_and_single_pixel_buffer_id_hygiene() {
        use std::{
            fs::File,
            io::{Seek, SeekFrom, Write},
            os::fd::AsFd,
        };
        use wayland_client::protocol::{
            wl_buffer as c_wl_buffer, wl_shm as c_wl_shm, wl_shm_pool as c_wl_shm_pool,
        };
        use wayland_protocols::{
            wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::{
                self, WpSinglePixelBufferManagerV1,
            },
            xdg::shell::client::{
                xdg_surface as c_xdg_surface, xdg_toplevel as c_xdg_toplevel,
                xdg_wm_base as c_xdg_wm_base,
            },
        };

        #[derive(Default)]
        struct ShmTestClient {
            compositor: Option<WlCompositor>,
            shm: Option<c_wl_shm::WlShm>,
            wm_base: Option<c_xdg_wm_base::XdgWmBase>,
            spb_mgr: Option<WpSinglePixelBufferManagerV1>,
            configured: bool,
        }

        impl Dispatch<WlRegistry, ()> for ShmTestClient {
            fn event(
                s: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            s.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "wl_shm" => {
                            s.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            s.wm_base = Some(reg.bind(name, version.min(3), qh, ()));
                        }
                        "wp_single_pixel_buffer_manager_v1" => {
                            s.spb_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_shm::WlShm, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm::WlShm,
                _: c_wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_shm_pool::WlShmPool, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm_pool::WlShmPool,
                _: c_wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_buffer::WlBuffer, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &c_wl_buffer::WlBuffer,
                _: c_wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WpSinglePixelBufferManagerV1, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &WpSinglePixelBufferManagerV1,
                _: wp_single_pixel_buffer_manager_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_xdg_wm_base::XdgWmBase, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                wm: &c_xdg_wm_base::XdgWmBase,
                ev: c_xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let c_xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<c_xdg_surface::XdgSurface, ()> for ShmTestClient {
            fn event(
                s: &mut Self,
                xs: &c_xdg_surface::XdgSurface,
                ev: c_xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let c_xdg_surface::Event::Configure { serial } = ev {
                    xs.ack_configure(serial);
                    s.configured = true;
                }
            }
        }
        impl Dispatch<c_xdg_toplevel::XdgToplevel, ()> for ShmTestClient {
            fn event(
                _: &mut Self,
                _: &c_xdg_toplevel::XdgToplevel,
                _: c_xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<ShmTestClient>,
                    client: &mut ShmTestClient| {
            for _ in 0..6 {
                conn.flush().expect("flush");
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shm-test".to_owned(),
            Size::new(320, 200),
            true, // track_renderer_buffers = true
            None,
            None,
            None,
        )
        .expect("init state");

        let (server_sock, client_sock) = UnixStream::pair().expect("pair");
        let _sc = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let mut queue = conn.new_event_queue::<ShmTestClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = ShmTestClient::default();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let comp = client.compositor.as_ref().expect("compositor").clone();
        let shm = client.shm.as_ref().expect("wl_shm").clone();
        let wm = client.wm_base.as_ref().expect("xdg_wm_base").clone();
        let spb_mgr = client.spb_mgr.as_ref().expect("spb").clone();

        // Create toplevel surface + configure handshake.
        let surf = comp.create_surface(&qh, ());
        let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.configured);

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        // 1. Attach a single-pixel buffer first and verify zero `buffer_ids` entries are allocated!
        let spb_buf = spb_mgr.create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &qh, ());
        surf.attach(Some(&spb_buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let synced_spb = scene_host.sync_surface_buffers(panel_host.context(), &mut state);
        assert_eq!(synced_spb.surfaces.len(), 1);
        assert_eq!(
            state.tracked_client_buffer_count(),
            0,
            "single-pixel buffers must never allocate entries in KylverState buffer_ids"
        );

        // 2. Create a double-buffered wl_shm pool (offset 32, padded stride 24 for 4x4 ARGB8888).
        let w = 4_i32;
        let h = 4_i32;
        let stride = 24_i32; // padded beyond 4 * 4 = 16
        let buf_bytes = (stride * h) as usize;
        let offset1 = 32_usize;
        let offset2 = offset1 + buf_bytes;
        let total_pool = offset2 + buf_bytes;

        let mut shm_file: File = tempfile::tempfile().expect("shm tempfile");
        let mut pool_data = vec![0_u8; total_pool];
        // Fill B1 with solid blue (BGRA: B=255, G=0, R=0, A=255).
        for row in 0..(h as usize) {
            for col in 0..(w as usize) {
                let p = offset1 + row * (stride as usize) + col * 4;
                pool_data[p..p + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }
        // Fill B2 with solid green (BGRA: B=0, G=255, R=0, A=255).
        for row in 0..(h as usize) {
            for col in 0..(w as usize) {
                let p = offset2 + row * (stride as usize) + col * 4;
                pool_data[p..p + 4].copy_from_slice(&[0, 255, 0, 255]);
            }
        }
        shm_file.write_all(&pool_data).expect("write shm pool");
        shm_file.flush().expect("flush shm pool");

        let pool = shm.create_pool(shm_file.as_fd(), total_pool as i32, &qh, ());
        let b1 = pool.create_buffer(
            offset1 as i32,
            w,
            h,
            stride,
            c_wl_shm::Format::Argb8888,
            &qh,
            (),
        );
        let b2 = pool.create_buffer(
            offset2 as i32,
            w,
            h,
            stride,
            c_wl_shm::Format::Argb8888,
            &qh,
            (),
        );

        // Commit 1: B1 full buffer (blue).
        surf.attach(Some(&b1), 0, 0);
        surf.damage_buffer(0, 0, w, h);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let synced1 = scene_host.sync_surface_buffers(panel_host.context(), &mut state);
        let b1_id = synced1
            .surfaces
            .values()
            .next()
            .and_then(|r| r.buffer_id)
            .expect("B1 buffer_id");
        assert_eq!(scene_host.shm_commits.len(), 1);

        // Verify `with_wl_shm_buffer_bytes` directly on the server's committed WlBuffer (non-zero
        // offset + padded stride) without allocating an intermediate full-frame `Vec<u8>`.
        let server_surf = state
            .windows
            .values()
            .next()
            .and_then(ManagedWindow::wl_surface)
            .expect("server wl_surface");
        let (validated, first_pixel) = with_renderer_surface_state(&server_surf, |rs| {
            let b = rs.buffer().expect("attached wl_buffer");
            with_wl_shm_buffer_bytes(b, |validated, pixels| {
                assert_eq!(pixels.len(), validated.byte_len);
                (validated, [pixels[0], pixels[1], pixels[2], pixels[3]])
            })
            .expect("with_wl_shm_buffer_bytes")
        })
        .expect("renderer surface state");
        assert_eq!(
            (validated.width, validated.height, validated.stride),
            (4, 4, 24)
        );
        assert_eq!(first_pixel, [255, 0, 0, 255]);

        // Commit 2: B2 full buffer (green) with partial damage rect (0, 0, 2, 2).
        surf.attach(Some(&b2), 0, 0);
        surf.damage_buffer(0, 0, 2, 2);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let synced2 = scene_host.sync_surface_buffers(panel_host.context(), &mut state);
        let b2_id = synced2
            .surfaces
            .values()
            .next()
            .and_then(|r| r.buffer_id)
            .expect("B2 buffer_id");
        assert_ne!(b1_id, b2_id);
        assert_eq!(
            scene_host.shm_commits.len(),
            2,
            "double-buffered wl_shm must track commits per (surface, buffer_id)"
        );

        // Commit 3: Mutate B1 pixel (0, 0) (which was damaged during Commit 2!) AND pixel (3, 3)
        // (damaged in Commit 3) to red, and commit B1 with ONLY Commit 3's damage (3, 3, 1, 1).
        // Because `shm_commits` is keyed by `(surface, B1)`, `damage_since(commit1)` unions
        // Commit 2's `(0, 0, 2, 2)` AND Commit 3's `(3, 3, 1, 1)` so BOTH updated pixels upload!
        shm_file
            .seek(SeekFrom::Start(offset1 as u64))
            .expect("seek B1 (0,0)");
        shm_file
            .write_all(&[0, 0, 255, 255])
            .expect("write red (0,0)");
        shm_file
            .seek(SeekFrom::Start(
                (offset1 + 3 * (stride as usize) + 3 * 4) as u64,
            ))
            .expect("seek B1 (3,3)");
        shm_file
            .write_all(&[0, 0, 255, 255])
            .expect("write red (3,3)");
        shm_file.flush().expect("flush");

        surf.attach(Some(&b1), 0, 0);
        surf.damage_buffer(3, 3, 1, 1);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let _synced3 = scene_host.sync_surface_buffers(panel_host.context(), &mut state);

        // Read back B1's uploaded GPU texture (Bgra8Unorm) and verify BOTH (0,0) and (3,3) are red!
        let b1_tex = scene_host.shm_cache.get(b1_id).expect("B1 in shm_cache");
        let b1_gpu = readback_texture_rgba(panel_host.context(), b1_tex.texture(), 4, 4)
            .expect("readback B1 GPU texture");
        // Bgra8Unorm stores [B, G, R, A]; red is [0, 0, 255, 255].
        assert_eq!(
            pixel_at(&b1_gpu, 4, 0, 0),
            [0, 0, 255, 255],
            "Commit 2 damage must be replayed onto B1 on Commit 3"
        );
        assert_eq!(
            pixel_at(&b1_gpu, 4, 3, 3),
            [0, 0, 255, 255],
            "Commit 3 damage must upload onto B1"
        );
        assert_eq!(
            pixel_at(&b1_gpu, 4, 2, 2),
            [255, 0, 0, 255],
            "undamaged interior pixel stays blue"
        );

        // Evicting B1 must prune its entry from `shm_commits` while keeping B2 intact.
        scene_host.evict_client_buffers(&[b1_id]);
        assert_eq!(scene_host.shm_commits.len(), 1);
        assert!(!scene_host.shm_cache.contains(b1_id));
        assert!(scene_host.shm_cache.contains(b2_id));
    }

    #[test]
    fn direct_wl_shm_upload_fallback_release_order_and_non_shm_rejection() {
        use std::{fs::File, io::Write, os::fd::AsFd};
        use wayland_client::protocol::{
            wl_buffer as c_wl_buffer, wl_shm as c_wl_shm, wl_shm_pool as c_wl_shm_pool,
        };
        use wayland_protocols::{
            wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::{
                self, WpSinglePixelBufferManagerV1,
            },
            xdg::shell::client::{
                xdg_surface as c_xdg_surface, xdg_toplevel as c_xdg_toplevel,
                xdg_wm_base as c_xdg_wm_base,
            },
        };

        #[derive(Default)]
        struct FallbackShmClient {
            compositor: Option<WlCompositor>,
            shm: Option<c_wl_shm::WlShm>,
            wm_base: Option<c_xdg_wm_base::XdgWmBase>,
            spb_mgr: Option<WpSinglePixelBufferManagerV1>,
            configured: bool,
            releases: usize,
        }

        impl Dispatch<WlRegistry, ()> for FallbackShmClient {
            fn event(
                s: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            s.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "wl_shm" => {
                            s.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            s.wm_base = Some(reg.bind(name, version.min(3), qh, ()));
                        }
                        "wp_single_pixel_buffer_manager_v1" => {
                            s.spb_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_shm::WlShm, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm::WlShm,
                _: c_wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_shm_pool::WlShmPool, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm_pool::WlShmPool,
                _: c_wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_buffer::WlBuffer, ()> for FallbackShmClient {
            fn event(
                s: &mut Self,
                _: &c_wl_buffer::WlBuffer,
                ev: c_wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, c_wl_buffer::Event::Release) {
                    s.releases += 1;
                }
            }
        }
        impl Dispatch<WpSinglePixelBufferManagerV1, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                _: &WpSinglePixelBufferManagerV1,
                _: wp_single_pixel_buffer_manager_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_xdg_wm_base::XdgWmBase, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                wm: &c_xdg_wm_base::XdgWmBase,
                ev: c_xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let c_xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<c_xdg_surface::XdgSurface, ()> for FallbackShmClient {
            fn event(
                s: &mut Self,
                xs: &c_xdg_surface::XdgSurface,
                ev: c_xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let c_xdg_surface::Event::Configure { serial } = ev {
                    xs.ack_configure(serial);
                    s.configured = true;
                }
            }
        }
        impl Dispatch<c_xdg_toplevel::XdgToplevel, ()> for FallbackShmClient {
            fn event(
                _: &mut Self,
                _: &c_xdg_toplevel::XdgToplevel,
                _: c_xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<FallbackShmClient>,
                    client: &mut FallbackShmClient| {
            for _ in 0..6 {
                conn.flush().expect("flush");
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shm-fallback-test".to_owned(),
            Size::new(320, 200),
            false, // track_renderer_buffers = false -> exercises `is_fallback` release path
            None,
            None,
            None,
        )
        .expect("init state");

        let (server_sock, client_sock) = UnixStream::pair().expect("pair");
        let _sc = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let mut queue = conn.new_event_queue::<FallbackShmClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = FallbackShmClient::default();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let comp = client.compositor.as_ref().expect("compositor").clone();
        let shm = client.shm.as_ref().expect("wl_shm").clone();
        let wm = client.wm_base.as_ref().expect("xdg_wm_base").clone();
        let spb_mgr = client.spb_mgr.as_ref().expect("spb").clone();

        let surf = comp.create_surface(&qh, ());
        let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.configured);

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        // Create an opaque XRGB8888 wl_shm buffer with non-zero offset (16) and padded stride (20).
        let w = 3_i32;
        let h = 2_i32;
        let stride = 20_i32;
        let offset = 16_usize;
        let total_pool = offset + (stride * h) as usize;
        let mut pool_data = vec![0_u8; total_pool];
        for row in 0..(h as usize) {
            for col in 0..(w as usize) {
                let p = offset + row * (stride as usize) + col * 4;
                // BGRA bytes: B=0x12, G=0x34, R=0x56, X=0xFF
                pool_data[p..p + 4].copy_from_slice(&[0x12, 0x34, 0x56, 0xFF]);
            }
        }
        let mut shm_file: File = tempfile::tempfile().expect("shm tempfile");
        shm_file.write_all(&pool_data).expect("write shm pool");
        shm_file.flush().expect("flush shm pool");

        let pool = shm.create_pool(shm_file.as_fd(), total_pool as i32, &qh, ());
        let buf = pool.create_buffer(
            offset as i32,
            w,
            h,
            stride,
            c_wl_shm::Format::Xrgb8888,
            &qh,
            (),
        );

        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, w, h);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.releases, 0,
            "wl_buffer must not be released before sync_surface_buffers reads it"
        );

        let synced = scene_host.sync_surface_buffers(panel_host.context(), &mut state);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.releases, 1,
            "is_fallback direct wl_shm upload must emit wl_buffer.release after upload completes"
        );

        let resolved = synced.surfaces.values().next().expect("synced surface");
        assert!(resolved.is_opaque, "Xrgb8888 buffer must resolve as opaque");
        assert_eq!(resolved.buffer_size, (3, 2));
        let buf_id = resolved.buffer_id.expect("SHM buffer_id");
        let tex = scene_host.shm_cache.get(buf_id).expect("uploaded SHM tex");
        let readback = readback_texture_rgba(panel_host.context(), tex.texture(), 3, 2)
            .expect("readback Xrgb8888 texture");
        assert_eq!(pixel_at(&readback, 3, 2, 1), [0x12, 0x34, 0x56, 0xFF]);

        // Verify `with_wl_shm_buffer_bytes` rejects a non-SHM single-pixel WlBuffer cleanly.
        let spb_buf = spb_mgr.create_u32_rgba_buffer(0, u32::MAX, 0, u32::MAX, &qh, ());
        surf.attach(Some(&spb_buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let server_surf = state
            .windows
            .values()
            .next()
            .and_then(ManagedWindow::wl_surface)
            .expect("server wl_surface");
        let non_shm_err = smithay::wayland::compositor::with_states(&server_surf, |states| {
            let mut attrs = states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>();
            match attrs.current().buffer.as_ref() {
                Some(smithay::wayland::compositor::BufferAssignment::NewBuffer(wl_buf)) => {
                    with_wl_shm_buffer_bytes(wl_buf, |_, _| ()).is_err()
                }
                _ => false,
            }
        });
        assert!(
            non_shm_err,
            "with_wl_shm_buffer_bytes must reject non-SHM buffers with Err"
        );
    }

    #[test]
    fn stage_b_wgpu_captures_cover_async_recording_screencopy_and_window_isolation() {
        use kylver_protocol::ipc::CaptureAudioMode;
        use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1 as ServerScFrame,
            zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 as ServerScMgr,
        };
        use std::{
            fs::File,
            io::{Read, Seek, SeekFrom, Write},
            os::fd::AsFd,
            sync::{Arc as StdArc, Mutex},
        };
        use wayland_client::{
            Proxy,
            backend::{
                Backend, ObjectData, ObjectId as ClientObjectId,
                protocol::{Argument, Message},
            },
            protocol::{
                wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_shm as c_wl_shm,
                wl_shm_pool as c_wl_shm_pool,
            },
        };

        let out_w = 240_u32;
        let out_h = 160_u32;

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-wgpu-capture-suite".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        // Add a floating window at (20, 20, 120, 90) for CaptureTarget::Window isolation test.
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(20.0, 20.0, 120.0, 90.0),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        // Mount a bright red overlay panel covering the window + a faulty unattached panel to also
        // verify per-panel error isolation!
        let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
        let shell_qh = shell_queue.handle();
        let _cover_panel = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &shell_conn,
            &shell_qh,
            &shell_client,
            MockPanelSpec {
                panel_key: "red-overlay",
                layer: PanelLayer::Overlay,
                role: PanelRole::Panel,
                geom: (10, 10, 160, 110),
                bg: Color {
                    r: 0.95,
                    g: 0.05,
                    b: 0.05,
                    a: 1.0,
                },
                label: "COVER",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 255,
                },
            },
        );
        // Faulty panel: commits a frame WITHOUT attaching a memfd ring.
        let faulty_surf = shell_client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&shell_qh, ());
        let faulty_panel = shell_client.manager.as_ref().expect("mgr").create_panel(
            &faulty_surf,
            None,
            PanelRole::Panel,
            PanelLayer::Overlay,
            "faulty-no-ring".to_owned(),
            &shell_qh,
            (),
        );
        faulty_panel.set_geometry(0, 0, 40, 20);
        faulty_panel.set_visible(1);
        faulty_panel.commit_frame(0, 1, 1, 0, 0, 2048, 256, 0, 255, 0);
        shell_conn.flush().expect("flush faulty panel");
        display
            .dispatch_clients(&mut state)
            .expect("dispatch faulty");
        display.flush_clients().expect("flush server");

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let (out_tex, out_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );

        // Per-panel error isolation: faulty panel (RingNotAttached) is skipped while valid panel
        // still renders cleanly (`dirty_panels_encoded == 1`).
        let report = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &out_view,
                Some(&out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions::display(),
            )
            .expect("faulty panel must not abort desktop frame");
        assert_eq!(report.dirty_panels_encoded, 1);

        // HiDPI scanout blocker scaling check: at scale = 2.0 on 480x320 physical output,
        // red-overlay logical (10, 10, 160, 110) maps to physical (20, 20, 320, 220) and obstructs.
        let hidpi_caps = OutputScanoutCaps {
            output_size: Size::new((out_w * 2) as i32, (out_h * 2) as i32),
            scale: 2.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
        };
        assert_eq!(
            scene_host.evaluate_output_scanout(&state, &hidpi_caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::ShellPanel
                )
            }
        );

        let dir = tempfile::tempdir().expect("tempdir");

        // (a) CaptureTarget::Window isolation: must capture exact 120x90 window bounds and
        //     EXCLUDE the bright red overlay panel sitting over it!
        let win_png = dir.path().join("window-isolated.png");
        let _ = state
            .execute_capture_action(CaptureAction::Screenshot {
                target: CaptureTarget::Window { id: win_id.0 },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(win_png.to_string_lossy().into_owned()),
            })
            .expect("queue window screenshot");
        state.process_wgpu_captures(
            &mut scene_host,
            &mut panel_host,
            Some((&out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
            false,
        );
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut win_saved = false;
        while Instant::now() < deadline {
            if state.capture.poll_completions().into_iter().any(|e| {
                matches!(
                    e,
                    CaptureEventPayload::ScreenshotSaved {
                        width: 120,
                        height: 90,
                        ..
                    }
                )
            }) {
                win_saved = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            win_saved,
            "CaptureTarget::Window screenshot must save 120x90 PNG"
        );
        let win_img = image::open(&win_png).expect("open window PNG").to_rgba8();
        assert_eq!(win_img.dimensions(), (120, 90));
        let center_px = win_img.get_pixel(60, 60).0;
        assert!(
            center_px[0] < 80 && center_px[3] == 255,
            "isolated window capture must exclude bright red overlay panel, got {center_px:?}"
        );

        // (b) Async video recording lifecycle: RecordStart -> process_wgpu_captures -> drained
        //     frames -> RecordStop + mismatched-session/dimension guard!
        let rec_path = dir.path().join("stage-b-rec.mp4");
        let _ = state
            .execute_capture_action(CaptureAction::RecordStart {
                target: CaptureTarget::Region {
                    x: 10,
                    y: 10,
                    width: 64,
                    height: 48,
                },
                fps: 60,
                audio: CaptureAudioMode::None,
                include_cursor: false,
                save_path: Some(rec_path.to_string_lossy().into_owned()),
            })
            .expect("start recording");

        for _ in 0..8 {
            state.process_wgpu_captures(
                &mut scene_host,
                &mut panel_host,
                Some((&out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
                false,
            );
            thread::sleep(Duration::from_millis(18));
        }

        // Stop session 1 and immediately start session 2 with DIFFERENT dimensions (80x60);
        // verify any leftover async readback from session 1 is dropped cleanly and session 2
        // writes valid frames without panicking or corrupting dimensions.
        let stop_msg = state
            .execute_capture_action(CaptureAction::RecordStop)
            .expect("stop session 1");
        assert!(stop_msg.contains("Recording stopped"), "msg={stop_msg}");

        let rec_path_2 = dir.path().join("stage-b-rec-2.mp4");
        let _ = state
            .execute_capture_action(CaptureAction::RecordStart {
                target: CaptureTarget::Region {
                    x: 0,
                    y: 0,
                    width: 80,
                    height: 60,
                },
                fps: 60,
                audio: CaptureAudioMode::None,
                include_cursor: false,
                save_path: Some(rec_path_2.to_string_lossy().into_owned()),
            })
            .expect("start session 2");

        for _ in 0..5 {
            state.process_wgpu_captures(
                &mut scene_host,
                &mut panel_host,
                Some((&out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
                false,
            );
            thread::sleep(Duration::from_millis(18));
        }
        let _ = state
            .execute_capture_action(CaptureAction::RecordStop)
            .expect("stop session 2");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && (!rec_path.exists() || !rec_path_2.exists()) {
            let _ = state.capture.poll_completions();
            thread::sleep(Duration::from_millis(10));
        }
        let rec1_text = std::fs::read_to_string(&rec_path).expect("read session 1 mock recording");
        let rec2_text =
            std::fs::read_to_string(&rec_path_2).expect("read session 2 mock recording");
        assert!(
            rec1_text.starts_with("kylver-headless-recording 64x48 frames="),
            "unexpected session 1 header: {rec1_text:?}"
        );
        let rec1_frames: u64 = rec1_text
            .trim()
            .rsplit_once("frames=")
            .and_then(|(_, n)| n.parse().ok())
            .unwrap_or(0);
        assert!(
            rec1_frames >= 1,
            "session 1 async wgpu recording must drain >= 1 frame, got {rec1_text:?}"
        );
        assert!(
            rec2_text.starts_with("kylver-headless-recording 80x60 frames="),
            "unexpected session 2 header: {rec2_text:?}"
        );
        let rec2_frames: u64 = rec2_text
            .trim()
            .rsplit_once("frames=")
            .and_then(|(_, n)| n.parse().ok())
            .unwrap_or(0);
        assert!(
            rec2_frames >= 1,
            "session 2 async wgpu recording must drain >= 1 frame without stale session 1 corruption, got {rec2_text:?}"
        );

        // (c) `zwlr_screencopy_v1` over `process_wgpu_captures`: real Wayland wire client binds
        //     `wl_shm`, `wl_output`, and `zwlr_screencopy_manager_v1`, requests a 64x48 region
        //     over `red-overlay`, supplies a `wl_shm` buffer, and verifies `Ready` + pixel copy!
        #[derive(Default)]
        struct ScFrameLog {
            buffer_dims: Option<(u32, u32, u32)>,
            ready: bool,
            failed: bool,
        }
        struct ScFrameData(StdArc<Mutex<ScFrameLog>>);
        impl ObjectData for ScFrameData {
            fn event(
                self: StdArc<Self>,
                _backend: &Backend,
                msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<StdArc<dyn ObjectData>> {
                let mut log = self.0.lock().expect("lock frame log");
                match msg.opcode {
                    0 => {
                        // buffer(format, width, height, stride)
                        if let [
                            Argument::Uint(_fmt),
                            Argument::Uint(w),
                            Argument::Uint(h),
                            Argument::Uint(stride),
                        ] = msg.args.as_slice()
                        {
                            log.buffer_dims = Some((*w, *h, *stride));
                        }
                    }
                    2 => log.ready = true,
                    3 => log.failed = true,
                    _ => {}
                }
                None
            }
            fn destroyed(&self, _: ClientObjectId) {}
        }

        struct NoopObjData;
        impl ObjectData for NoopObjData {
            fn event(
                self: StdArc<Self>,
                _: &Backend,
                _: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<StdArc<dyn ObjectData>> {
                None
            }
            fn destroyed(&self, _: ClientObjectId) {}
        }

        #[derive(Default)]
        struct ScClient {
            shm: Option<c_wl_shm::WlShm>,
            output: Option<c_wl_output::WlOutput>,
            sc_global: Option<(u32, u32)>,
        }
        impl Dispatch<WlRegistry, ()> for ScClient {
            fn event(
                s: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
                        "wl_output" => s.output = Some(reg.bind(name, version.min(3), qh, ())),
                        "zwlr_screencopy_manager_v1" => s.sc_global = Some((name, version.min(3))),
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<c_wl_shm::WlShm, ()> for ScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm::WlShm,
                _: c_wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_shm_pool::WlShmPool, ()> for ScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm_pool::WlShmPool,
                _: c_wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_buffer::WlBuffer, ()> for ScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_buffer::WlBuffer,
                _: c_wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<c_wl_output::WlOutput, ()> for ScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_output::WlOutput,
                _: c_wl_output::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let (sc_server_sock, sc_client_sock) = UnixStream::pair().expect("sc pair");
        let _sc_srv = display
            .handle()
            .insert_client(sc_server_sock, Arc::new(ClientState::default()))
            .expect("insert sc client");
        let sc_conn = Connection::from_socket(sc_client_sock).expect("sc conn");
        let mut sc_queue = sc_conn.new_event_queue::<ScClient>();
        let sc_qh = sc_queue.handle();
        let sc_reg = sc_conn.display().get_registry(&sc_qh, ());
        let mut sc_client = ScClient::default();

        for _ in 0..8 {
            sc_conn.flush().expect("sc flush");
            display.dispatch_clients(&mut state).expect("srv dispatch");
            display.flush_clients().expect("srv flush");
            if let Some(g) = sc_conn.prepare_read() {
                let _ = g.read();
            }
            sc_queue
                .dispatch_pending(&mut sc_client)
                .expect("sc dispatch");
        }
        let (sc_name, sc_ver) = sc_client.sc_global.expect("screencopy manager global");
        let sc_output = sc_client.output.as_ref().expect("wl_output").clone();
        let sc_shm = sc_client.shm.as_ref().expect("wl_shm").clone();

        // Bind `zwlr_screencopy_manager_v1` via raw registry.bind request (opcode 0).
        let backend = sc_conn.backend();
        let mgr_id = backend
            .send_request(
                Message {
                    sender_id: sc_reg.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstring"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(StdArc::new(NoopObjData)),
                Some((ServerScMgr::interface(), sc_ver)),
            )
            .expect("bind zwlr_screencopy_manager_v1");

        // Issue `capture_output_region` (opcode 1) over (20, 20, 64, 48) inside `red-overlay`.
        let frame_log = StdArc::new(Mutex::new(ScFrameLog::default()));
        let frame_id = backend
            .send_request(
                Message {
                    sender_id: mgr_id,
                    opcode: 1,
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0), // overlay_cursor = 0
                        Argument::Object(sc_output.id()),
                        Argument::Int(20),
                        Argument::Int(20),
                        Argument::Int(64),
                        Argument::Int(48),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(StdArc::new(ScFrameData(StdArc::clone(&frame_log)))),
                Some((ServerScFrame::interface(), sc_ver)),
            )
            .expect("capture_output_region");

        for _ in 0..6 {
            sc_conn.flush().expect("sc flush");
            display.dispatch_clients(&mut state).expect("srv dispatch");
            display.flush_clients().expect("srv flush");
            if let Some(g) = sc_conn.prepare_read() {
                let _ = g.read();
            }
            sc_queue
                .dispatch_pending(&mut sc_client)
                .expect("sc dispatch");
        }
        let (sc_w, sc_h, sc_stride) = frame_log
            .lock()
            .expect("lock")
            .buffer_dims
            .expect("screencopy Buffer event must advertise dimensions");
        assert_eq!((sc_w, sc_h, sc_stride), (64, 48, 64 * 4));

        // Create wl_shm buffer and send `copy` (opcode 0) on zwlr_screencopy_frame_v1.
        let sc_bytes_len = (sc_stride * sc_h) as usize;
        let mut sc_file: File = tempfile::tempfile().expect("sc shm file");
        sc_file
            .write_all(&vec![0_u8; sc_bytes_len])
            .expect("zero sc shm");
        sc_file.flush().expect("flush sc shm");
        let sc_pool = sc_shm.create_pool(sc_file.as_fd(), sc_bytes_len as i32, &sc_qh, ());
        let sc_buf = sc_pool.create_buffer(
            0,
            sc_w as i32,
            sc_h as i32,
            sc_stride as i32,
            c_wl_shm::Format::Argb8888,
            &sc_qh,
            (),
        );
        let _ = backend
            .send_request(
                Message {
                    sender_id: frame_id,
                    opcode: 0,
                    args: [Argument::Object(sc_buf.id())].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("send screencopy copy");

        sc_conn.flush().expect("sc flush copy");
        display
            .dispatch_clients(&mut state)
            .expect("srv dispatch copy");

        // Execute Stage B wgpu capture -> fulfills zwlr_screencopy_frame_v1 into `sc_buf`!
        state.process_wgpu_captures(
            &mut scene_host,
            &mut panel_host,
            Some((&out_tex, wgpu::TextureFormat::Rgba8Unorm, (out_w, out_h))),
            false,
        );

        for _ in 0..6 {
            display.flush_clients().expect("srv flush ready");
            if let Some(g) = sc_conn.prepare_read() {
                let _ = g.read();
            }
            sc_queue
                .dispatch_pending(&mut sc_client)
                .expect("sc dispatch ready");
        }
        let final_log = frame_log.lock().expect("lock final");
        assert!(
            final_log.ready && !final_log.failed,
            "zwlr_screencopy_v1 must deliver Ready event via process_wgpu_captures"
        );

        // Verify the client's `wl_shm` file now contains opaque BGRA pixels of `red-overlay`!
        sc_file.seek(SeekFrom::Start(0)).expect("seek sc shm");
        let mut out_bytes = vec![0_u8; sc_bytes_len];
        sc_file.read_exact(&mut out_bytes).expect("read sc shm");
        let mid_idx = ((24 * sc_w + 32) * 4) as usize;
        // ARGB8888 little-endian = [B, G, R, A]: red-overlay has high R (>200) and A == 255.
        assert!(
            out_bytes[mid_idx + 2] > 200 && out_bytes[mid_idx + 3] == 255,
            "screencopy shm pixel must contain bright red overlay in BGRA8, got {:?}",
            &out_bytes[mid_idx..mid_idx + 4]
        );
    }

    #[test]
    fn stage_b_sync_window_decorations_fast_path_skip_and_transient_nine_slice_routing() {
        use std::os::unix::net::UnixStream;
        use std::path::Path;
        use std::sync::Arc;

        use kylver_core::Action;
        use kylver_tokens::ThemeStore;
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{wl_compositor, wl_registry, wl_surface},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        use crate::state::ClientState;

        #[derive(Default)]
        struct DecoClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for DecoClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for DecoClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for DecoClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for DecoClient {
            fn event(
                _: &mut Self,
                wm_base: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for DecoClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for DecoClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<DecoClient>,
                    client: &mut DecoClient| {
            for _ in 0..6 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        let step_16ms = |state: &mut KylverState| -> bool {
            state.last_tick = state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            state.tick_animations()
        };

        let ctx = VulkanHostContext::new()
            .or_else(|_| VulkanHostContext::new_headless_fallback())
            .expect("init VulkanHostContext");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-stage-b-deco-fastpath".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<DecoClient>();
        let qh = queue.handle();
        let mut client = DecoClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");

        let s1 = compositor.create_surface(&qh, ());
        let x1 = wm_base.get_xdg_surface(&s1, &qh, ());
        let t1 = x1.get_toplevel(&qh, ());
        s1.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let s2 = compositor.create_surface(&qh, ());
        let x2 = wm_base.get_xdg_surface(&s2, &qh, ());
        let _t2 = x2.get_toplevel(&qh, ());
        s2.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
        ids.sort();
        assert_eq!(ids.len(), 2);
        let (w1, w2) = (ids[0], ids[1]);
        assert_eq!(state.core.focused_window(), Some(w2));

        for _ in 0..200 {
            if !step_16ms(&mut state) {
                break;
            }
        }
        assert!(!state.decorations_dirty);

        let ctx_ref = panel_host.context();
        let ctx_gen = panel_host.context_generation();
        let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state);
        let (u1, o1) = scene.window_decoration_surface_ids(w1);
        assert!(
            matches!(u1, Some(DecorationSurfaceId::NineSlicePatch(_)))
                || matches!(o1, Some(DecorationSurfaceId::NineSlicePatch(_))),
            "settled window must use shared NineSlicePatch cache: underlay={u1:?}, overlay={o1:?}"
        );

        // Idle cursor-only motion frames inside the focused window must hit the O(1) skip with
        // 0 full runs and 0 GPU renders.
        let w2_rect = state.visual_pose(w2).expect("w2 pose").rect;
        let w2_cx = f64::from(w2_rect.x + w2_rect.width * 0.5);
        let w2_cy = f64::from(w2_rect.y + w2_rect.height * 0.5);
        let runs_settled = scene.deco_sync_full_runs;
        let renders_settled = scene.decoration_host.render_count();
        for i in 0..5 {
            state.apply_pointer_motion((w2_cx + f64::from(i) * 4.0, w2_cy).into(), 100 + i * 8);
            assert!(!step_16ms(&mut state));
            assert!(!scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state));
        }
        assert_eq!(scene.deco_sync_full_runs, runs_settled);
        assert_eq!(scene.decoration_host.render_count(), renders_settled);

        // Focus transition routes 9-slice to per-window transient `WindowNineSlice` without
        // bloating the shared `NineSlicePatch` LRU cache, then switches back once settled.
        state.dispatch(Action::FocusWindow { id: w1 });
        assert!(step_16ms(&mut state));
        assert!(state.ssd_engine.is_window_transitioning(w1, true));
        let patches_before = scene.decoration_host.patch_cache_len();
        let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state);
        let (u1_mid, o1_mid) = scene.window_decoration_surface_ids(w1);
        assert_eq!(
            u1_mid,
            Some(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 0,
            })
        );
        assert_eq!(
            o1_mid,
            Some(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 1,
            })
        );
        assert_eq!(scene.decoration_host.patch_cache_len(), patches_before);

        for _ in 0..240 {
            let _ = step_16ms(&mut state);
            if !state.ssd_engine.is_window_transitioning(w1, true) {
                break;
            }
        }
        let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state);
        let (u1_settled, o1_settled) = scene.window_decoration_surface_ids(w1);
        assert!(matches!(
            u1_settled,
            Some(DecorationSurfaceId::NineSlicePatch(_))
        ));
        assert!(matches!(
            o1_settled,
            Some(DecorationSurfaceId::NineSlicePatch(_))
        ));

        // Overview mode renders `WindowLabel` backing and re-renders on `ToggleFloating`.
        state.dispatch(Action::OpenOverview);
        for _ in 0..240 {
            if !step_16ms(&mut state) {
                break;
            }
        }
        let _ = scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state);
        assert!(scene.has_decoration_backing(DecorationSurfaceId::WindowLabel { window_id: w1 }));

        let renders_before_float = scene.decoration_host.render_count();
        state.dispatch(Action::ToggleFloating { id: w1 });
        let _ = step_16ms(&mut state);
        assert!(scene.sync_window_decorations(ctx_ref, ctx_gen, &mut state));
        assert!(scene.decoration_host.render_count() > renders_before_float);

        // Closing `w1` prunes its GPU decoration backings cleanly.
        t1.destroy();
        x1.destroy();
        s1.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let live: HashSet<WindowId> = state.windows.keys().copied().collect();
        scene.prune_closed_windows(&live);
        assert!(
            !scene.has_decoration_backing(DecorationSurfaceId::WindowNineSlice {
                window_id: w1,
                pass_tag: 0,
            })
        );
    }

    #[test]
    fn stage_b_rune_surface_memfd_renders_into_scene_and_cleans_up() {
        use std::os::unix::net::UnixStream;
        use std::path::Path;
        use std::sync::Arc;

        use kylver_gpu::readback_texture_rgba;
        use kylver_protocol::{
            shm_ring::{INSTANCE_BYTE_SIZE, RingLayout, ShmRingWriter},
            wayland::client::{
                kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
                kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
            },
        };
        use kylver_tokens::ThemeStore;
        use rune::render::{Instance, KIND_RECT, NO_CLIP};
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{wl_compositor, wl_registry, wl_surface},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        use crate::state::ClientState;

        #[derive(Default)]
        struct RuneClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            rune_manager: Option<KylverRuneSurfaceManagerV1>,
            frame_dones: Vec<(u32, u32)>,
            gpu_resets: usize,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for RuneClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "kylver_rune_surface_manager_v1" => {
                            state.rune_manager = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for RuneClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for RuneClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for RuneClient {
            fn event(
                _: &mut Self,
                wm_base: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for RuneClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for RuneClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverRuneSurfaceManagerV1, ()> for RuneClient {
            fn event(
                state: &mut Self,
                _: &KylverRuneSurfaceManagerV1,
                event: kylver_protocol::wayland::client::kylver_rune_surface_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(
                    event,
                    kylver_protocol::wayland::client::kylver_rune_surface_manager_v1::Event::GpuReset
                ) {
                    state.gpu_resets += 1;
                }
            }
        }
        impl Dispatch<KylverRuneSurfaceV1, ()> for RuneClient {
            fn event(
                state: &mut Self,
                _: &KylverRuneSurfaceV1,
                event: kylver_rune_surface_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let kylver_rune_surface_v1::Event::FrameDone {
                    slot_idx,
                    frame_seq,
                } = event
                {
                    state.frame_dones.push((slot_idx, frame_seq));
                }
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<RuneClient>,
                    client: &mut RuneClient| {
            for _ in 0..6 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        let ctx = VulkanHostContext::new()
            .or_else(|_| VulkanHostContext::new_headless_fallback())
            .expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-stage-b-rune-surface-test".to_owned(),
            Size::new(320, 200),
            true,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<RuneClient>();
        let qh = queue.handle();
        let mut client = RuneClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let rune_mgr = client
            .rune_manager
            .clone()
            .expect("kylver_rune_surface_manager_v1");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        let rune_surface = rune_mgr.attach_surface(&surface, &qh, ());
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let layout = RingLayout::new(16, 64, 32).expect("valid layout");
        let writer = ShmRingWriter::create("stage-b-rune-ring", layout).expect("create ring");
        rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());

        // Bright green rect filling the entire 320x200 Rune surface window.
        let green_inst = Instance {
            rect: [0.0, 0.0, 320.0, 200.0],
            radii: [0.0; 4],
            fill: [0.05, 0.90, 0.15, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let bytes: &[u8] = bytemuck::bytes_of(&green_inst);
        assert_eq!(bytes.len(), INSTANCE_BYTE_SIZE);
        let count = writer.write_slot_instances(0, bytes).expect("write slot 0");
        assert_eq!(count, 1);
        rune_surface.commit_frame(0, 1, 1, 0, 0, 64, 32, 320, 200, 0, 255, 1);
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(state.rune_surfaces.has_pending_commits());
        let panel_id = state
            .rune_surfaces
            .surfaces()
            .next()
            .expect("rune surface record")
            .id;

        // Settle initial spawn spring/fade animation so the window reaches full opacity.
        for _ in 0..200 {
            state.last_tick = state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            if !state.tick_animations() {
                break;
            }
        }

        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            320,
            200,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let report = scene
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (320, 200),
                StageBRenderOptions::display(),
            )
            .expect("render Stage B frame with kylver_rune_surface_v1");
        assert_eq!(report.dirty_panels_encoded, 1);
        assert!(!state.rune_surfaces.has_pending_commits());
        assert!(panel_host.panel(panel_id).is_some());
        assert!(state.rune_surfaces.has_pending_frame_dones());

        // Center pixel of the rendered frame must show the bright green Rune surface!
        let rgba = readback_texture_rgba(panel_host.context(), &target_tex, 320, 200)
            .expect("readback rendered frame");
        let center = pixel_at(&rgba, 320, 160, 100);
        assert!(
            center[1] > 180 && center[1] > center[0].saturating_add(100) && center[3] == 255,
            "expected bright green kylver_rune_surface_v1 window pixel at center, got {center:?}"
        );

        state.rune_surfaces.flush_frame_dones();
        state.rune_surfaces.send_gpu_reset();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.frame_dones, vec![(0, 1)]);
        assert_eq!(client.gpu_resets, 1);

        // Destroying wl_surface cleans up MemfdPanelHost on the next render frame.
        toplevel.destroy();
        xdg_surface.destroy();
        surface.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.rune_surfaces.any_wants_next_frame());

        let _ = scene
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (320, 200),
                StageBRenderOptions::display(),
            )
            .expect("render after surface destroy");
        assert!(panel_host.panel(panel_id).is_none());

        rune_surface.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.rune_surfaces.is_empty());
    }

    #[test]
    fn unscale_clip_for_pose_aligns_scaled_content_with_screen_viewport_clip() {
        let pose = WindowPose {
            rect: Rect::new(100.0, -40.0, 600.0, 400.0),
            scale: 0.5,
            anchor: Anchor { x: 0.5, y: 0.5 },
            ..WindowPose::default()
        };
        // Pivot is (400, 160). At scale 0.5, visual_rect spans y in [60, 260]; slide it up so it
        // crosses top_inset = 36:
        let sliding_pose = WindowPose {
            rect: Rect::new(100.0, -140.0, 600.0, 400.0),
            ..pose
        };
        // Pivot is (400, 60); visual_rect spans y in [-40, 160].
        let screen_clip = Rect::new(0.0, 36.0, 1280.0, 684.0);
        let pose_clip = unscale_clip_for_pose(screen_clip, &sliding_pose);
        let (clipped, _) =
            clip_rect_with_uv(sliding_pose.rect, Rect::new(0.0, 0.0, 1.0, 1.0), pose_clip)
                .expect("clipped rect");

        // Forward-transform clipped top/bottom edges around pivot (400, 60) with scale 0.5.
        let pivot_y = sliding_pose.rect.y + sliding_pose.rect.height * sliding_pose.anchor.y;
        let screen_top = pivot_y + (clipped.y - pivot_y) * sliding_pose.scale;
        let screen_bottom = pivot_y + (clipped.y + clipped.height - pivot_y) * sliding_pose.scale;
        assert!(
            (screen_top - 36.0).abs() < 1e-3,
            "scaled clipped top edge must land exactly on top_inset=36, got {screen_top}"
        );
        assert!(
            (screen_bottom - 160.0).abs() < 1e-3,
            "scaled clipped bottom edge must remain at visual bottom=160, got {screen_bottom}"
        );
    }

    #[test]
    fn target_source_key_never_aliases_internal_intermediate_blur_target() {
        let out_w = 200_u32;
        let out_h = 160_u32;

        let mut red_tokens = SemanticTokens::dark_default();
        red_tokens.surface.base = Rgba::from_rgb8(242, 12, 12);
        red_tokens.transparency.frosted_glass = true;
        red_tokens.transparency.raised_opacity = 0.0;
        red_tokens.effects.shadow_blur = 0.0;

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-blur-key-isolation-test".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(red_tokens.clone()),
        )
        .expect("init isolated KylverState");

        let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
        let qh = queue.handle();
        let _frosted = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &conn,
            &qh,
            &client,
            MockPanelSpec {
                panel_key: "clear-glass",
                layer: PanelLayer::Overlay,
                role: PanelRole::Panel,
                geom: (40, 40, 120, 80),
                bg: Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                },
                label: "",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 0,
                },
            },
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        // Frame 1: non-sampleable target forces `intermediate_target` path (caches internal key
        // with bright RED backdrop).
        let (non_sampleable_tex, non_sampleable_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let rep_1 = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &non_sampleable_view,
                Some(&non_sampleable_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render Frame 1 via intermediate blur target");
        assert!(rep_1.used_intermediate_blur_target);
        assert!(rep_1.blur_stats.blur_passes_executed >= 2);
        let rgba_1 = readback_texture_rgba(panel_host.context(), &non_sampleable_tex, out_w, out_h)
            .expect("readback Frame 1");
        let px_1 = pixel_at(&rgba_1, out_w, 100, 80);
        assert!(
            px_1[0] > 180 && px_1[2] < 60,
            "Frame 1 frosted panel over red backdrop must be red, got {px_1:?}"
        );

        // Frame 2: switch backdrop to bright BLUE and render into a sampleable target with
        // `target_source_key: Some((1, 1))` (the old colliding ID). Must sample the BLUE target
        // rather than the stale RED intermediate target!
        let mut blue_tokens = red_tokens.clone();
        blue_tokens.surface.base = Rgba::from_rgb8(12, 12, 242);
        let _ = state.theme_store.replace(blue_tokens);

        let (sampleable_tex, sampleable_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let rep_2 = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &sampleable_view,
                Some(&sampleable_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions {
                    include_cursor: false,
                    target_source_key: Some((1, 1)),
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render Frame 2 into sampleable target with key (1, 1)");
        assert!(!rep_2.used_intermediate_blur_target);
        let rgba_2 = readback_texture_rgba(panel_host.context(), &sampleable_tex, out_w, out_h)
            .expect("readback Frame 2");
        let px_2 = pixel_at(&rgba_2, out_w, 100, 80);
        assert!(
            px_2[2] > 180 && px_2[0] < 60,
            "Frame 2 frosted panel with target_source_key=(1, 1) must blur BLUE target instead of aliasing stale RED intermediate, got {px_2:?}"
        );

        // Frame 3: even if a caller passes the reserved `u64::MAX` source ID, the guard filters
        // it to uncached instead of aliasing the internal intermediate target.
        let mut green_tokens = red_tokens;
        green_tokens.surface.base = Rgba::from_rgb8(12, 242, 12);
        let _ = state.theme_store.replace(green_tokens);

        let rep_3 = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &sampleable_view,
                Some(&sampleable_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions {
                    include_cursor: false,
                    target_source_key: Some((u64::MAX, 1)),
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render Frame 3 with reserved u64::MAX key");
        assert!(!rep_3.used_intermediate_blur_target);
        let rgba_3 = readback_texture_rgba(panel_host.context(), &sampleable_tex, out_w, out_h)
            .expect("readback Frame 3");
        let px_3 = pixel_at(&rgba_3, out_w, 100, 80);
        assert!(
            px_3[1] > 180 && px_3[0] < 60 && px_3[2] < 60,
            "Frame 3 frosted panel with reserved u64::MAX key must fall back cleanly and blur GREEN target, got {px_3:?}"
        );
    }

    #[test]
    fn collect_surface_tree_back_to_front_preserves_subsurface_offsets_and_painter_order() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::desktop::{WindowSurfaceType, utils::under_from_surface_tree};
        use smithay::reexports::wayland_server::Display;
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use wayland_client::protocol::{
            wl_buffer::{self, WlBuffer},
            wl_shm::{self, Format as ShmFormat, WlShm},
            wl_shm_pool::{self, WlShmPool},
            wl_subcompositor::{self, WlSubcompositor},
            wl_subsurface::{self, WlSubsurface},
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Default)]
        struct SubClient {
            compositor: Option<WlCompositor>,
            subcompositor: Option<WlSubcompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
        }

        impl Dispatch<WlRegistry, ()> for SubClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                _data: &(),
                _conn: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_subcompositor" => {
                            state.subcompositor = Some(registry.bind::<WlSubcompositor, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        "wl_shm" => {
                            state.shm =
                                Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSubcompositor, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlSubcompositor,
                _: wl_subcompositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSubsurface, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlSubsurface,
                _: wl_subsurface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for SubClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for SubClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for SubClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-scene-subsurface-order-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(crate::state::ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut eq = conn.new_event_queue::<SubClient>();
        let qh = eq.handle();
        let mut cstate = SubClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<SubClient>,
                    cstate: &mut SubClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };

        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let compositor = cstate.compositor.clone().expect("wl_compositor");
        let subcompositor = cstate.subcompositor.clone().expect("wl_subcompositor");
        let shm = cstate.shm.clone().expect("wl_shm");
        let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

        // Allocate a shared SHM pool large enough for 600x400 RGBA buffers.
        let pool_bytes = 600_i32 * 400 * 4;
        let memfd =
            memfd_create(c"kylver-subsurface-test", MemfdFlags::CLOEXEC).expect("memfd_create");
        let pool_file = std::fs::File::from(memfd);
        pool_file.set_len(pool_bytes as u64).expect("set_len");
        let pool = shm.create_pool(pool_file.as_fd(), pool_bytes, &qh, ());
        let make_buf =
            |w: i32, h: i32| pool.create_buffer(0, w, h, w * 4, ShmFormat::Argb8888, &qh, ());

        // Create root toplevel + below subsurface + above Chromium-style bubble subsurface +
        // nested grandchild subsurface.
        let root_wl = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&root_wl, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        let root_buf = make_buf(600, 400);
        root_wl.attach(Some(&root_buf), 0, 0);
        root_wl.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let below_wl = compositor.create_surface(&qh, ());
        let below_sub = subcompositor.get_subsurface(&below_wl, &root_wl, &qh, ());
        below_sub.set_desync();
        below_sub.place_below(&root_wl);
        below_sub.set_position(10, 20);
        let below_buf = make_buf(100, 80);
        below_wl.attach(Some(&below_buf), 0, 0);
        below_wl.commit();

        let bubble_wl = compositor.create_surface(&qh, ());
        let bubble_sub = subcompositor.get_subsurface(&bubble_wl, &root_wl, &qh, ());
        bubble_sub.set_desync();
        bubble_sub.place_above(&root_wl);
        bubble_sub.set_position(240, 60);
        let bubble_buf = make_buf(200, 120);
        bubble_wl.attach(Some(&bubble_buf), 0, 0);
        bubble_wl.commit();

        let grand_wl = compositor.create_surface(&qh, ());
        let grand_sub = subcompositor.get_subsurface(&grand_wl, &bubble_wl, &qh, ());
        grand_sub.set_desync();
        grand_sub.place_above(&bubble_wl);
        grand_sub.set_position(15, 25);
        let grand_buf = make_buf(80, 40);
        grand_wl.attach(Some(&grand_buf), 0, 0);
        grand_wl.commit();

        root_wl.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let server_root = state
            .windows
            .values()
            .next()
            .and_then(ManagedWindow::wl_surface)
            .expect("mapped toplevel surface");

        let collected = collect_surface_tree_back_to_front(&server_root, (100, 50));
        assert_eq!(
            collected.len(),
            4,
            "expected below + root + bubble + grandchild"
        );

        // Verify strict back-to-front painter's order AND exact accumulated coordinates:
        // 0: below subsurface at (100 + 10, 50 + 20) = (110, 70)
        // 1: root toplevel at (100, 50)
        // 2: bubble subsurface at (100 + 240, 50 + 60) = (340, 110)
        // 3: grandchild subsurface at (100 + 240 + 15, 50 + 60 + 25) = (355, 135)
        assert_eq!(collected[0].1, Point::from((110, 70)));
        assert_eq!(collected[1].0, server_root);
        assert_eq!(collected[1].1, Point::from((100, 50)));
        assert_eq!(collected[2].1, Point::from((340, 110)));
        assert_eq!(collected[3].1, Point::from((355, 135)));

        // Verify Smithay's `under_from_surface_tree` hit-tests the exact same bubble & grandchild
        // coordinates (relative to root origin (0, 0)) that `collect_surface_tree_back_to_front`
        // renders them at.
        let (hit_grand, hit_grand_loc) = under_from_surface_tree(
            &server_root,
            (260.0, 90.0).into(),
            (0, 0),
            WindowSurfaceType::ALL,
        )
        .expect("hit grandchild inside bubble");
        assert_eq!(hit_grand, collected[3].0);
        assert_eq!(hit_grand_loc, Point::from((255, 85)));

        let (hit_bubble, hit_bubble_loc) = under_from_surface_tree(
            &server_root,
            (245.0, 65.0).into(),
            (0, 0),
            WindowSurfaceType::ALL,
        )
        .expect("hit bubble outside grandchild");
        assert_eq!(hit_bubble, collected[2].0);
        assert_eq!(hit_bubble_loc, Point::from((240, 60)));
    }

    #[test]
    fn mirror_letterbox_viewport_preserves_aspect_ratio_across_letterbox_pillarbox_and_equal() {
        use super::compute_mirror_letterbox_viewport;

        // 1. Identical aspect ratio (16:9 -> 16:9 scaled up): zero bars.
        let equal = compute_mirror_letterbox_viewport([1920.0, 1080.0], [2560.0, 1440.0]);
        assert!((equal.scale - (2560.0 / 1920.0)).abs() < 1e-4);
        assert!(equal.offset_x.abs() < 1e-4);
        assert!(equal.offset_y.abs() < 1e-4);
        assert!((equal.dst_rect.width - 2560.0).abs() < 1e-3);
        assert!((equal.dst_rect.height - 1440.0).abs() < 1e-3);

        // 2. Ultrawide source (2560x1080) onto 16:9 target (1920x1080): top/bottom letterboxing.
        let letterbox = compute_mirror_letterbox_viewport([2560.0, 1080.0], [1920.0, 1080.0]);
        assert!((letterbox.scale - 0.75).abs() < 1e-4);
        assert!(letterbox.offset_x.abs() < 1e-4);
        assert!((letterbox.offset_y - 135.0).abs() < 1e-3);
        assert!((letterbox.dst_rect.width - 1920.0).abs() < 1e-3);
        assert!((letterbox.dst_rect.height - 810.0).abs() < 1e-3);

        // 3. 4:3 source (1024x768) onto 16:9 target (1920x1080): left/right pillarboxing.
        let pillarbox = compute_mirror_letterbox_viewport([1024.0, 768.0], [1920.0, 1080.0]);
        assert!((pillarbox.scale - 1.40625).abs() < 1e-4);
        assert!((pillarbox.offset_x - 240.0).abs() < 1e-3);
        assert!(pillarbox.offset_y.abs() < 1e-4);
        assert!((pillarbox.dst_rect.width - 1440.0).abs() < 1e-3);
        assert!((pillarbox.dst_rect.height - 1080.0).abs() < 1e-3);
    }

    #[test]
    fn output_render_target_spec_and_logical_to_physical_scanout_rect_cover_scale_and_transforms() {
        use super::{OutputRenderTargetSpec, logical_to_physical_scanout_rect};

        let spec = OutputRenderTargetSpec {
            output_id: OutputId(2),
            logical_rect: Rect::new(1920.0, 0.0, 0.0, 0.0),
            physical_size: (1920, 1080),
            scale: 1.5,
            transform: OutputTransform::Rotate90,
            mirror_source: None,
            color_matrix: None,
        };
        assert!((spec.effective_scale() - 1.5).abs() < 1e-6);
        let derived = spec.effective_logical_size();
        assert!((derived[0] - 720.0).abs() < 1e-3);
        assert!((derived[1] - 1280.0).abs() < 1e-3);

        // Fullscreen logical rect (0, 0, 720, 1280) on Rotate90 @ 1.5x -> physical (0, 0, 1920, 1080).
        let caps = OutputScanoutCaps {
            output_size: Size::new(1920, 1080),
            scale: 1.5,
            transform: OutputTransform::Rotate90,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: true,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
        };
        let phys_full = logical_to_physical_scanout_rect(Rect::new(0.0, 0.0, 720.0, 1280.0), &caps);
        assert!((phys_full.x - 0.0).abs() < 1e-3);
        assert!((phys_full.y - 0.0).abs() < 1e-3);
        assert!((phys_full.width - 1920.0).abs() < 1e-3);
        assert!((phys_full.height - 1080.0).abs() < 1e-3);

        // Non-fullscreen logical rect (0, 0, 720, 640) on Wayland CCW Rotate90 maps to left half
        // px = [0..960], py = [0..1080].
        let phys_half = logical_to_physical_scanout_rect(Rect::new(0.0, 0.0, 720.0, 640.0), &caps);
        assert!((phys_half.x - 0.0).abs() < 1e-3);
        assert!((phys_half.y - 0.0).abs() < 1e-3);
        assert!((phys_half.width - 960.0).abs() < 1e-3);
        assert!((phys_half.height - 1080.0).abs() < 1e-3);

        // Smaller logical rect (40, 20, 200, 60) across swapped CCW transforms:
        // scaled = (60, 30, 300, 90) on 1920x1080 physical output.
        let sample = Rect::new(40.0, 20.0, 200.0, 60.0);
        let r90 = logical_to_physical_scanout_rect(sample, &caps);
        assert!((r90.x - 30.0).abs() < 1e-3 && (r90.y - 720.0).abs() < 1e-3);
        assert!((r90.width - 90.0).abs() < 1e-3 && (r90.height - 300.0).abs() < 1e-3);

        let mut caps_270 = caps.clone();
        caps_270.transform = OutputTransform::Rotate270;
        let r270 = logical_to_physical_scanout_rect(sample, &caps_270);
        assert!((r270.x - 1800.0).abs() < 1e-3 && (r270.y - 60.0).abs() < 1e-3);
        assert!((r270.width - 90.0).abs() < 1e-3 && (r270.height - 300.0).abs() < 1e-3);

        let mut caps_f90 = caps.clone();
        caps_f90.transform = OutputTransform::Flipped90;
        let f90 = logical_to_physical_scanout_rect(sample, &caps_f90);
        assert!((f90.x - 30.0).abs() < 1e-3 && (f90.y - 60.0).abs() < 1e-3);
        assert!((f90.width - 90.0).abs() < 1e-3 && (f90.height - 300.0).abs() < 1e-3);

        let mut caps_f270 = caps;
        caps_f270.transform = OutputTransform::Flipped270;
        let f270 = logical_to_physical_scanout_rect(sample, &caps_f270);
        assert!((f270.x - 1800.0).abs() < 1e-3 && (f270.y - 720.0).abs() < 1e-3);
        assert!((f270.width - 90.0).abs() < 1e-3 && (f270.height - 300.0).abs() < 1e-3);
    }

    #[test]
    fn render_output_frame_applies_color_matrix_and_mirror_pillarbox_bars() {
        use super::OutputRenderTargetSpec;
        use crate::ctm::ColorTransformMatrix;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        // Clear target uses theme surface.base; override it to bright white so CTM & mirror bars
        // are clearly observable.
        let mut white_tokens = SemanticTokens::dark_default();
        white_tokens.surface.base = Rgba::from_rgb8(255, 255, 255);
        white_tokens.wallpaper = None;

        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-wp032-mirror-ctm-test".to_owned(),
            Size::new(64, 48),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(white_tokens),
        )
        .expect("init KylverState");

        let (target, target_view) = create_offscreen_target(
            panel_host.context(),
            96,
            48,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );

        // Mirror 4:3 source OutputId::DEFAULT (64x48) onto wider 2:1 target (96x48) with 3400K CTM.
        // Expected pillarbox viewport: dst_rect = (16, 0, 64, 48), leaving black bars at x < 16
        // and x >= 80, and warm 3400K-tinted white inside x in [16..80).
        let ctm_3400 = ColorTransformMatrix::from_kelvin(3400);
        let ctm_f32: [f32; 9] = ctm_3400.matrix.map(|v| v as f32);
        let mirror_spec = OutputRenderTargetSpec {
            output_id: OutputId(2),
            logical_rect: Rect::new(64.0, 0.0, 96.0, 48.0),
            physical_size: (96, 48),
            scale: 1.0,
            transform: OutputTransform::Normal,
            mirror_source: Some(OutputId::DEFAULT),
            color_matrix: Some(ctm_f32),
        };
        let mut opts = StageBRenderOptions::display();
        opts.include_cursor = false;

        let report = host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target),
                wgpu::TextureFormat::Rgba8Unorm,
                mirror_spec,
                opts,
            )
            .expect("render mirrored + CTM output frame");
        assert_eq!(report.compositor_stats.color_matrix_passes_last_frame, 1);

        let rgba = readback_texture_rgba(panel_host.context(), &target, 96, 48)
            .expect("readback mirror frame");
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * 96 + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };

        // Left & right pillarbox bars must be opaque black.
        assert_eq!(
            px(4, 24),
            [0, 0, 0, 255],
            "left pillarbox bar must be black"
        );
        assert_eq!(
            px(90, 24),
            [0, 0, 0, 255],
            "right pillarbox bar must be black"
        );

        // Center pixel inside mirrored 64x48 viewport must match ColorTransformMatrix::from_kelvin(3400).
        let center = px(48, 24);
        let exp_r = (ctm_3400.matrix[0] * 255.0).round() as i32;
        let exp_g = (ctm_3400.matrix[4] * 255.0).round() as i32;
        let exp_b = (ctm_3400.matrix[8] * 255.0).round() as i32;
        assert!((i32::from(center[0]) - exp_r).abs() <= 2);
        assert!((i32::from(center[1]) - exp_g).abs() <= 2);
        assert!((i32::from(center[2]) - exp_b).abs() <= 2);
        assert_eq!(center[3], 255);
    }

    #[test]
    fn secondary_output_windows_and_decorations_persist_during_primary_workspace_slide() {
        use kylver_core::{Action, OutputCoreState, OutputInsets, reduce};

        use super::collect_visible_windows_for_output_into;

        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-wp032-multi-output-slide-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Add a second independent output positioned at x = 1280 with its own active workspace 2.
        let secondary_id = OutputId(2);
        let secondary_output = OutputCoreState {
            id: secondary_id,
            name: "DP-2".to_owned(),
            logical_rect: Rect::new(1280.0, 0.0, 1920.0, 1080.0),
            scale_120: 180,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        };
        let _ = reduce(&mut state.core, Action::OutputAdded(secondary_output));

        // Add primary window on OutputId::DEFAULT (ws 1) and secondary window on OutputId(2) (ws 2).
        let w_primary = WindowId(101);
        let w_secondary = WindowId(202);
        let _ = reduce(&mut state.core, Action::WindowAdded { id: w_primary });
        let _ = reduce(&mut state.core, Action::WindowAdded { id: w_secondary });
        let _ = reduce(
            &mut state.core,
            Action::MoveWindowToOutput {
                window: w_secondary,
                output: secondary_id,
            },
        );
        // Ensure primary output is focused before initiating a workspace slide on it.
        let _ = reduce(
            &mut state.core,
            Action::FocusOutput {
                id: OutputId::DEFAULT,
            },
        );
        state.reconciler.reconcile(&state.core, 0.016);

        // Start a workspace slide on the focused primary output (workspace 1 -> 3).
        let _ = reduce(&mut state.core, Action::SwitchWorkspace(3));
        state.reconciler.reconcile(&state.core, 0.016);
        assert!(
            state.reconciler.is_workspace_sliding(),
            "primary output workspace switch must initiate a workspace slide"
        );
        assert_eq!(state.core.focused_output(), OutputId::DEFAULT);

        // Secondary output MUST keep its active window visible with local origin (1280, 0) subtracted.
        let secondary_ws = state
            .core
            .output(secondary_id)
            .expect("secondary output")
            .active_workspace;
        let mut visible = Vec::new();
        let mut seen = HashSet::new();
        collect_visible_windows_for_output_into(
            &state,
            secondary_id,
            secondary_ws,
            (1280.0, 0.0),
            None,
            &mut visible,
            &mut seen,
        );
        let sec_entry = visible
            .iter()
            .find(|w| w.id == w_secondary)
            .expect("secondary-output window must stay visible during primary workspace slide");
        assert!(
            sec_entry.pose.rect.x >= -1.0 && sec_entry.pose.rect.x < 1920.0,
            "secondary-output window must have output origin subtracted, got rect {:?}",
            sec_entry.pose.rect
        );
        assert!(
            !visible.iter().any(|w| w.id == w_primary),
            "primary-output window must not leak onto secondary output"
        );

        // Verify `sync_window_decorations` compiles Luau decoration plans for secondary-output
        // windows (even while the primary output is focused and sliding).
        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert!(
            host.window_decorations.contains_key(&w_secondary),
            "sync_window_decorations must produce a decoration plan for secondary-output windows"
        );
        // Second unchanged call must hit the O(1) fast-path skip.
        assert!(
            !host.sync_window_decorations(
                panel_host.context(),
                panel_host.context_generation(),
                &mut state,
            ),
            "unchanged multi-output frame must hit sync_window_decorations fast-path skip"
        );
    }

    #[test]
    fn overview_v2_chrome_multi_output_gating_and_cleanup_on_close() {
        use kylver_core::{Action, CloseOverviewMode, OutputCoreState, OutputInsets, reduce};
        use kylver_gpu::readback_texture_rgba;

        use super::{OutputRenderTargetSpec, collect_visible_windows_for_output_into};

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let mut white_tokens = SemanticTokens::dark_default();
        white_tokens.surface.base = Rgba::from_rgb8(240, 240, 240);
        white_tokens.wallpaper = None;

        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-overview-v2-multi-output-test".to_owned(),
            Size::new(1280, 960),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(white_tokens),
        )
        .expect("init KylverState");

        let secondary_id = OutputId(2);
        let _ = reduce(
            &mut state.core,
            Action::OutputAdded(OutputCoreState {
                id: secondary_id,
                name: "DP-2".to_owned(),
                logical_rect: Rect::new(1280.0, 0.0, 640.0, 480.0),
                scale_120: 120,
                transform: 0,
                insets: OutputInsets::default(),
                active_workspace: 2,
                prev_workspace: 2,
                mirror_of: None,
                enabled: true,
            }),
        );
        let _ = reduce(
            &mut state.core,
            Action::FocusOutput {
                id: OutputId::DEFAULT,
            },
        );

        // 1. Open overview on empty focused output -> compiles section header + empty-workspace hint.
        state.dispatch(Action::OpenOverview);
        state.reconciler.reconcile(&state.core, 0.016);
        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert_eq!(host.overview_section_plans.len(), 1);
        assert!(host.overview_section_plans[0].header.is_some());
        assert!(host.overview_section_plans[0].empty_hint.is_some());
        assert!(
            host.overview_empty_state.is_none(),
            "unfiltered empty workspace uses inline hint, not centered OverviewEmptyState"
        );

        // 2. Add windows across WS 1, secondary output WS 2, and Stash, open overview, verify
        //    shared card frame texture reuse across identical normal cards and distinct
        //    selected/stashed frames, AND verify secondary-output windows keep their desktop pose!
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        let w1 = state.core.allocate_window_id();
        let w2 = state.core.allocate_window_id();
        let w3 = state.core.allocate_window_id();
        let w4 = state.core.allocate_window_id();
        let w_sec = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w1 });
        state.dispatch(Action::WindowAdded { id: w2 });
        state.dispatch(Action::WindowAdded { id: w3 });
        state.dispatch(Action::WindowAdded { id: w4 });
        state.dispatch(Action::WindowAdded { id: w_sec });
        state.dispatch(Action::MoveWindowToOutput {
            window: w_sec,
            output: secondary_id,
        });
        state.dispatch(Action::FocusOutput {
            id: OutputId::DEFAULT,
        });
        let w_sec_desktop_pose = state
            .core
            .window(w_sec)
            .expect("w_sec before overview")
            .desired_pose
            .clone();
        assert!(
            w_sec_desktop_pose.rect.x >= 1280.0,
            "w_sec desktop pose must live on secondary output (x >= 1280), got {:?}",
            w_sec_desktop_pose.rect
        );
        state.dispatch(Action::StashWindow(w4));
        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSelectWindow(w1));
        state.reconciler.reconcile(&state.core, 0.016);

        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert_eq!(host.overview_section_plans.len(), 3); // WS 1 + WS 2 (DP-2) + STASH
        assert_eq!(host.overview_card_plans.len(), 5);
        // Normal unselected cards (w2 and w3) must share the EXACT same OverviewCardFrame surface!
        let card_frames: Vec<DecorationSurfaceId> = host
            .overview_card_plans
            .iter()
            .filter_map(|p| p.frame.map(|(id, _, _, _, _)| id))
            .collect();
        assert!(
            card_frames.len() >= 4,
            "expected visible card frames for WS1/WS2/Stash"
        );
        let f_w1 = host.overview_card_plans[0].frame.expect("w1 frame").0;
        let f_w2 = host.overview_card_plans[1].frame.expect("w2 frame").0;
        let f_w3 = host.overview_card_plans[2].frame.expect("w3 frame").0;
        let f_stash = host
            .overview_card_plans
            .last()
            .and_then(|p| p.frame.map(|(id, _, _, _, _)| id));
        assert_ne!(
            f_w1, f_w2,
            "selected and unselected card frames must differ"
        );
        assert_eq!(
            f_w2, f_w3,
            "identical unselected cards must share ONE GPU card frame surface"
        );
        if let Some(f_w4) = f_stash {
            assert_ne!(
                f_w2, f_w4,
                "stashed card frame must differ from normal card frame"
            );
        }

        // 3. Multi-output gating: rendering focused output applies the dark overview scrim and
        //    overview chrome, while secondary output renders its own WS 2 window `w_sec` at its
        //    preserved desktop pose with `in_overview == false` and NO overview scrim!
        let (focused_tex, focused_view) = create_offscreen_target(
            panel_host.context(),
            1280,
            960,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        host.render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &focused_view,
            Some(&focused_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            OutputRenderTargetSpec::unscaled(OutputId::DEFAULT, (1280, 960)),
            StageBRenderOptions {
                include_cursor: false,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render focused output with overview");
        let focused_rgba = readback_texture_rgba(panel_host.context(), &focused_tex, 1280, 960)
            .expect("readback focused");
        let focused_corner = pixel_at(&focused_rgba, 1280, 4, 4);
        assert!(
            focused_corner[0] < 185,
            "focused output must render overview dark scrim over white backdrop, got {focused_corner:?}"
        );

        let (sec_tex, sec_view) = create_offscreen_target(
            panel_host.context(),
            640,
            480,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        host.render_output_frame_into_view(
            &mut state,
            &mut panel_host,
            &sec_view,
            Some(&sec_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            OutputRenderTargetSpec {
                output_id: secondary_id,
                logical_rect: Rect::new(1280.0, 0.0, 640.0, 480.0),
                physical_size: (640, 480),
                scale: 1.0,
                transform: OutputTransform::Normal,
                mirror_source: None,
                color_matrix: None,
            },
            StageBRenderOptions {
                include_cursor: false,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render secondary output without overview");
        let sec_rgba =
            readback_texture_rgba(panel_host.context(), &sec_tex, 640, 480).expect("readback sec");
        let sec_corner = pixel_at(&sec_rgba, 640, 4, 4);
        assert!(
            sec_corner[0] >= 235 && sec_corner[1] >= 235 && sec_corner[2] >= 235,
            "secondary output must NOT render overview scrim or chrome, got {sec_corner:?}"
        );

        let mut sec_visible = Vec::new();
        let mut sec_seen = HashSet::new();
        collect_visible_windows_for_output_into(
            &state,
            secondary_id,
            2,
            (1280.0, 0.0),
            None,
            &mut sec_visible,
            &mut sec_seen,
        );
        assert!(
            sec_visible.iter().all(|w| !w.in_overview),
            "secondary output must never mark windows as in_overview"
        );
        let sec_win = sec_visible
            .iter()
            .find(|w| w.id == w_sec)
            .expect("secondary output must keep rendering its active WS 2 window during overview");
        assert!(
            (sec_win.pose.scale - 1.0).abs() < 1e-3,
            "secondary output window must stay at unscaled desktop pose (scale=1.0), got {}",
            sec_win.pose.scale
        );
        let expected_local_x = w_sec_desktop_pose.rect.x - 1280.0;
        assert!(
            (sec_win.pose.rect.x - expected_local_x).abs() < 1.0
                && (sec_win.pose.rect.width - w_sec_desktop_pose.rect.width).abs() < 1.0
                && (sec_win.pose.rect.height - w_sec_desktop_pose.rect.height).abs() < 1.0,
            "secondary output window must render at its preserved desktop rect (expected x={expected_local_x}, w={}, h={}), got {:?}",
            w_sec_desktop_pose.rect.width,
            w_sec_desktop_pose.rect.height,
            sec_win.pose.rect
        );

        // 4. Closing overview drops ALL overview section headers, card frames, filter bar, and
        //    empty state GPU surfaces cleanly with zero VRAM leaks.
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        state.reconciler.reconcile(&state.core, 0.016);
        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert!(host.overview_section_plans.is_empty());
        assert!(host.overview_card_plans.is_empty());
        assert!(host.overview_filter_bar.is_none());
        assert!(host.overview_empty_state.is_none());
        for surf_id in card_frames {
            assert!(
                !host.has_decoration_backing(surf_id),
                "overview card frame {surf_id:?} must be evicted on overview close"
            );
        }
        assert!(
            !host.deco_view_ids.keys().any(|id| matches!(
                id,
                DecorationSurfaceId::OverviewSectionHeader(_)
                    | DecorationSurfaceId::OverviewCardFrame(_)
                    | DecorationSurfaceId::OverviewFilterBar
                    | DecorationSurfaceId::OverviewEmptyState
            )),
            "all overview GPU surfaces must be evicted when overview closes"
        );
    }

    #[test]
    fn off_workspace_and_stashed_cards_receive_labels_on_frame_zero_fade_in() {
        use kylver_core::Action;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-overview-fadein-label-test".to_owned(),
            Size::new(1280, 2200),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let w_ws1 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w_ws1 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w_ws1,
            app_id: "foot".to_owned(),
            title: "WS1 Terminal".to_owned(),
        });

        state.dispatch(Action::SwitchWorkspace(2));
        let w_ws2 = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w_ws2 });
        state.dispatch(Action::WindowMetadataChanged {
            id: w_ws2,
            app_id: "firefox".to_owned(),
            title: "WS2 Browser".to_owned(),
        });

        let w_stash = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: w_stash });
        state.dispatch(Action::WindowMetadataChanged {
            id: w_stash,
            app_id: "discord".to_owned(),
            title: "Stashed Chat".to_owned(),
        });
        state.dispatch(Action::StashWindow(w_stash));

        state.dispatch(Action::SwitchWorkspace(1));
        state.reconciler.reconcile(&state.core, 0.016);

        // Open overview and step by a tiny `dt = 0.001` so off-workspace (`w_ws2`) and stashed
        // (`w_stash`) windows start fading in with `opacity <= 0.01` on frame 0.
        state.dispatch(Action::OpenOverview);
        state.reconciler.reconcile(&state.core, 0.001);

        let vis = state.reconciler.visible_windows(&state.core);
        let ws2_op0 = vis
            .iter()
            .find(|e| e.id == w_ws2)
            .expect("w_ws2 tracked in overview")
            .pose
            .opacity;
        let stash_op0 = vis
            .iter()
            .find(|e| e.id == w_stash)
            .expect("w_stash tracked in overview")
            .pose
            .opacity;
        assert!(
            ws2_op0 <= 0.01 && stash_op0 <= 0.01,
            "expected tiny frame-0 opacity <= 0.01 for fade-in test, got ws2={ws2_op0} stash={stash_op0}"
        );

        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        // Frame 0 MUST STILL compile label plans for off-workspace and stashed cards!
        assert!(
            host.window_decorations
                .get(&w_ws2)
                .and_then(|p| p.label)
                .is_some(),
            "off-workspace card at frame-0 opacity <= 0.01 must still receive a label plan"
        );
        assert!(
            host.window_decorations
                .get(&w_stash)
                .and_then(|p| p.label)
                .is_some(),
            "stashed card at frame-0 opacity <= 0.01 must still receive a label plan"
        );
        assert!(
            host.overview_card_plans.iter().all(|p| p.label.is_some()),
            "every visible overview card must have its label plan linked on frame 0"
        );

        // Subsequent frames finish fading in and retain their label plans cleanly.
        for _ in 0..30 {
            state.reconciler.reconcile(&state.core, 0.016);
        }
        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert!(host.has_decoration_backing(DecorationSurfaceId::WindowLabel { window_id: w_ws2 }));
        assert!(
            host.has_decoration_backing(DecorationSurfaceId::WindowLabel { window_id: w_stash })
        );
    }

    #[test]
    fn off_workspace_and_stashed_windows_retain_gpu_textures_until_removed() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use std::io::Write;
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use wayland_client::protocol::{
            wl_buffer::{self, WlBuffer},
            wl_compositor::{self, WlCompositor},
            wl_registry::{self, WlRegistry},
            wl_shm::{self, Format as ShmFormat, WlShm},
            wl_shm_pool::{self, WlShmPool},
            wl_surface::{self, WlSurface as ClientWlSurface},
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        use crate::state::ClientState;
        use kylver_core::Action;

        #[derive(Default)]
        struct RetainClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
        }
        impl Dispatch<WlRegistry, ()> for RetainClient {
            fn event(
                state: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for RetainClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for RetainClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for RetainClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for RetainClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientWlSurface, ()> for RetainClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for RetainClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for RetainClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for RetainClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<RetainClient>,
                    client: &mut RetainClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        };

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-retain-gpu-tex-test".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect");
        let mut queue = conn.new_event_queue::<RetainClient>();
        let qh = queue.handle();
        let mut client = RetainClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("compositor");
        let shm = client.shm.clone().expect("shm");
        let wm_base = client.wm_base.clone().expect("wm_base");

        let w = 64_i32;
        let h = 64_i32;
        let bytes_len = (w * h * 4) as usize;
        let memfd = memfd_create(c"kylver-retain-shm", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(&vec![0xFFu8; bytes_len]).expect("write");
        let pool = shm.create_pool(file.as_fd(), bytes_len as i32, &qh, ());
        let buf = pool.create_buffer(0, w, h, w * 4, ShmFormat::Argb8888, &qh, ());

        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("mapped window");
        let server_surf = state
            .windows
            .get(&win_id)
            .and_then(ManagedWindow::wl_surface)
            .expect("wl_surface");

        // Initial sync uploads the SHM texture.
        let synced1 = scene.sync_surface_buffers(panel_host.context(), &mut state);
        let buf_id = synced1
            .get(&server_surf)
            .and_then(|r| r.buffer_id)
            .expect("initial SHM buffer uploaded");
        assert!(scene.shm_cache.contains(buf_id));

        // 1. Move window off-workspace (switch active workspace to 2): texture MUST be retained!
        state.dispatch(Action::SwitchWorkspace(2));
        let synced_off_ws = scene.sync_surface_buffers(panel_host.context(), &mut state);
        assert!(
            synced_off_ws.get(&server_surf).is_some(),
            "off-workspace window must remain synced for instant overview previews"
        );
        assert!(
            scene.shm_cache.contains(buf_id),
            "off-workspace window GPU texture must NOT be evicted"
        );

        // 2. Stash window: texture MUST STILL be retained!
        state.dispatch(Action::StashWindow(win_id));
        assert!(state.core.is_window_stashed(win_id));
        let synced_stashed = scene.sync_surface_buffers(panel_host.context(), &mut state);
        assert!(
            synced_stashed.get(&server_surf).is_some(),
            "stashed window must remain synced for instant overview previews"
        );
        assert!(
            scene.shm_cache.contains(buf_id),
            "stashed window GPU texture must NOT be evicted"
        );

        // 3. Destroy window & buffer -> evicted cleanly on WindowRemoved.
        toplevel.destroy();
        xdg.destroy();
        surf.destroy();
        buf.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let evicted = state.take_evicted_client_buffers();
        scene.evict_client_buffers(&evicted);
        let _ = scene.sync_surface_buffers(panel_host.context(), &mut state);
        assert!(
            !scene.shm_cache.contains(buf_id),
            "destroyed window GPU texture must be evicted cleanly"
        );
    }

    #[test]
    fn ime_popup_composites_above_overlay_panel_blocks_scanout_and_is_censored_while_locked() {
        use std::{
            collections::HashMap as StdHashMap,
            fs::File,
            io::{IoSlice, Read, Write},
            os::{
                fd::{AsFd, BorrowedFd},
                unix::net::UnixStream,
            },
            sync::Arc,
        };

        use kylver_core::Action;
        use kylver_gpu::TearingPolicy;
        use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
        use smithay::utils::{Logical, Rectangle};
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_compositor::WlCompositor,
                wl_registry::{self, WlRegistry},
                wl_surface::WlSurface as ClientWlSurface,
            },
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        use crate::{focus::FocusTarget, ime::sync_text_input_focus, state::ClientState};

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let out_w = 160_u32;
        let out_h = 120_u32;
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-layer85-pixel-test".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        // 1. Connect a minimal Wayland app client with a focused `xdg_toplevel` at (0, 0, 160, 120).
        #[derive(Default)]
        struct AppClient {
            compositor: Option<WlCompositor>,
            wm_base: Option<XdgWmBase>,
        }
        impl Dispatch<WlRegistry, ()> for AppClient {
            fn event(
                st: &mut Self,
                reg: &WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            st.compositor =
                                Some(reg.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                        }
                        "xdg_wm_base" => {
                            st.wm_base =
                                Some(reg.bind::<XdgWmBase, _, _>(name, version.min(3), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for AppClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ClientWlSurface, ()> for AppClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wayland_client::protocol::wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for AppClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                ev: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for AppClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                ev: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for AppClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let (app_srv, app_cli) = UnixStream::pair().expect("app pair");
        let _app_client_handle = dh
            .insert_client(app_srv, Arc::new(ClientState::default()))
            .expect("insert app");
        let app_conn = Connection::from_socket(app_cli).expect("app conn");
        let mut app_q = app_conn.new_event_queue::<AppClient>();
        let app_qh = app_q.handle();
        let mut app_client = AppClient::default();
        let _app_reg = app_conn.display().get_registry(&app_qh, ());
        let pump_app = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        conn: &Connection,
                        q: &mut wayland_client::EventQueue<AppClient>,
                        cli: &mut AppClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(g) = q.prepare_read() {
                    let _ = g.read();
                }
                let _ = q.dispatch_pending(cli);
            }
        };
        pump_app(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_q,
            &mut app_client,
        );

        let app_surf = app_client
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&app_qh, ());
        let app_xdg = app_client
            .wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
        let _app_top = app_xdg.get_toplevel(&app_qh, ());
        app_surf.commit();
        pump_app(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_q,
            &mut app_client,
        );

        let win_id = *state.windows.keys().next().expect("app window");
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
        });
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        let server_app_surf = state
            .windows
            .get(&win_id)
            .and_then(ManagedWindow::wl_surface)
            .expect("server app wl_surface");
        let insets = crate::ssd_input::window_content_insets(
            &state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let win_pose = state.visual_pose(win_id).expect("app pose");
        let content_rect = insets.content_rect(win_pose.rect);

        sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(server_app_surf)));
        // Caret at (20, 16) with height 12 inside content rect -> IME popup anchors below at
        // (content_x + 20, content_y + 16 + 12 + 4).
        let caret = Rectangle::<i32, Logical>::new((20, 16).into(), (2, 12).into());
        state.ime.set_last_cursor_rectangle(Some(caret));
        let expected_x = (content_rect.x.round() as i32) + 20;
        let expected_y = (content_rect.y.round() as i32) + 16 + 12 + 4;

        // 2. Connect privileged raw Wayland IME daemon, bind `zwp_input_method_manager_v2` +
        //    `wl_shm`, create a `zwp_input_popup_surface_v2`, and commit a 32x20 bright magenta
        //    `wl_shm` ARGB8888 buffer (BGRA = [255, 0, 255, 255]).
        let wl_msg_u32s = |obj: u32, op: u16, args: &[u32]| -> Vec<u8> {
            let size = u16::try_from(8 + args.len() * 4).expect("msg size");
            let mut out = Vec::with_capacity(usize::from(size));
            out.extend_from_slice(&obj.to_ne_bytes());
            out.extend_from_slice(&((u32::from(size) << 16) | u32::from(op)).to_ne_bytes());
            for &a in args {
                out.extend_from_slice(&a.to_ne_bytes());
            }
            out
        };
        let wl_bind_msg = |reg: u32, name: u32, iface: &str, ver: u32, new_id: u32| -> Vec<u8> {
            let str_len = iface.len() + 1;
            let padded = (str_len + 3) & !3;
            let total = 8 + 4 + 4 + padded + 4 + 4;
            let size = u16::try_from(total).expect("bind size");
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(&reg.to_ne_bytes());
            out.extend_from_slice(&(u32::from(size) << 16).to_ne_bytes());
            out.extend_from_slice(&name.to_ne_bytes());
            out.extend_from_slice(&(u32::try_from(str_len).expect("len")).to_ne_bytes());
            out.extend_from_slice(iface.as_bytes());
            out.resize(out.len() + (padded - iface.len()), 0);
            out.extend_from_slice(&ver.to_ne_bytes());
            out.extend_from_slice(&new_id.to_ne_bytes());
            out
        };
        let send_raw = |sock: &mut UnixStream,
                        bytes: &[u8],
                        display: &mut Display<KylverState>,
                        state: &mut KylverState| {
            sock.write_all(bytes).expect("write raw wl");
            sock.flush().expect("flush raw wl");
            for _ in 0..3 {
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush");
            }
        };
        let send_raw_with_fd = |sock: &UnixStream,
                                bytes: &[u8],
                                fd: BorrowedFd<'_>,
                                display: &mut Display<KylverState>,
                                state: &mut KylverState| {
            let mut anc_space =
                [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut anc_buf = SendAncillaryBuffer::new(&mut anc_space);
            let fds = [fd];
            assert!(anc_buf.push(SendAncillaryMessage::ScmRights(&fds)));
            let ios = [IoSlice::new(bytes)];
            let sent = sendmsg(sock, &ios, &mut anc_buf, SendFlags::empty()).expect("sendmsg fd");
            assert_eq!(sent, bytes.len());
            for _ in 0..3 {
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush");
            }
        };
        let drain_raw = |sock: &mut UnixStream| -> Vec<u8> {
            sock.set_nonblocking(true).expect("nonblocking");
            let mut out = Vec::new();
            let mut buf = [0_u8; 4096];
            loop {
                match sock.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read raw wl failed: {e}"),
                }
            }
            sock.set_nonblocking(false).expect("blocking");
            out
        };
        let parse_globals = |bytes: &[u8], reg_id: u32| -> StdHashMap<String, u32> {
            let mut globals = StdHashMap::new();
            let mut off = 0_usize;
            while off + 8 <= bytes.len() {
                let obj = u32::from_ne_bytes(bytes[off..off + 4].try_into().expect("obj"));
                let hdr = u32::from_ne_bytes(bytes[off + 4..off + 8].try_into().expect("hdr"));
                let op = (hdr & 0xffff) as u16;
                let sz = (hdr >> 16) as usize;
                if sz < 8 || off + sz > bytes.len() {
                    break;
                }
                if obj == reg_id && op == 0 && sz >= 16 {
                    let name =
                        u32::from_ne_bytes(bytes[off + 8..off + 12].try_into().expect("name"));
                    let slen =
                        u32::from_ne_bytes(bytes[off + 12..off + 16].try_into().expect("slen"))
                            as usize;
                    if slen > 0 && off + 16 + slen <= off + sz {
                        let iface = String::from_utf8_lossy(&bytes[off + 16..off + 16 + slen - 1])
                            .into_owned();
                        globals.insert(iface, name);
                    }
                }
                off += sz;
            }
            globals
        };

        let (im_srv, mut im_cli) = UnixStream::pair().expect("im pair");
        let _im_client_handle = dh
            .insert_client(im_srv, Arc::new(ClientState::default()))
            .expect("insert im");
        send_raw(
            &mut im_cli,
            &wl_msg_u32s(1, 1, &[2]),
            &mut display,
            &mut state,
        );
        let globals = parse_globals(&drain_raw(&mut im_cli), 2);
        let seat_name = *globals.get("wl_seat").expect("wl_seat");
        let comp_name = *globals.get("wl_compositor").expect("wl_compositor");
        let shm_name = *globals.get("wl_shm").expect("wl_shm");
        let im_mgr_name = *globals
            .get("zwp_input_method_manager_v2")
            .expect("zwp_input_method_manager_v2");

        // Bind globals & create wl_shm (id 6) + popup surface (id 7) + zwp_input_method_v2 (id 8)
        // + zwp_input_popup_surface_v2 (id 9) with strictly sequential Wayland client object IDs.
        let mut setup = Vec::new();
        setup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        setup.extend_from_slice(&wl_bind_msg(2, comp_name, "wl_compositor", 6, 4));
        setup.extend_from_slice(&wl_bind_msg(
            2,
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            5,
        ));
        setup.extend_from_slice(&wl_bind_msg(2, shm_name, "wl_shm", 1, 6));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[7])); // create_surface(7)
        setup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 8])); // get_input_method(3, 8)
        setup.extend_from_slice(&wl_msg_u32s(8, 4, &[9, 7])); // get_input_popup_surface(9, 7)
        send_raw(&mut im_cli, &setup, &mut display, &mut state);

        // Create 32x20 ARGB8888 wl_shm buffer filled with bright magenta (BGRA = [255, 0, 255, 255]).
        let pop_w = 32_u32;
        let pop_h = 20_u32;
        let pop_stride = pop_w * 4;
        let pop_bytes = (pop_stride * pop_h) as usize;
        let mut shm_file: File = tempfile::tempfile().expect("ime shm tempfile");
        let mut magenta = Vec::with_capacity(pop_bytes);
        for _ in 0..(pop_w * pop_h) {
            magenta.extend_from_slice(&[255_u8, 0, 255, 255]);
        }
        shm_file.write_all(&magenta).expect("write magenta");
        shm_file.flush().expect("flush magenta");

        // wl_shm(6)::create_pool(new_id = 10, fd, size)
        let create_pool = wl_msg_u32s(6, 0, &[10, pop_bytes as u32]);
        send_raw_with_fd(
            &im_cli,
            &create_pool,
            shm_file.as_fd(),
            &mut display,
            &mut state,
        );
        // wl_shm_pool(10)::create_buffer(11, offset=0, w=32, h=20, stride=128, format=ARGB8888(0))
        // wl_surface(7)::attach(11, 0, 0) + damage(0, 0, 32, 20) + commit()
        let mut attach_commit = Vec::new();
        attach_commit.extend_from_slice(&wl_msg_u32s(10, 0, &[11, 0, pop_w, pop_h, pop_stride, 0]));
        attach_commit.extend_from_slice(&wl_msg_u32s(7, 1, &[11, 0, 0]));
        attach_commit.extend_from_slice(&wl_msg_u32s(7, 2, &[0, 0, pop_w, pop_h]));
        attach_commit.extend_from_slice(&wl_msg_u32s(7, 6, &[]));
        send_raw(&mut im_cli, &attach_commit, &mut display, &mut state);

        let visible_popups = state.ime.visible_popups();
        assert_eq!(visible_popups.len(), 1);
        assert_eq!(
            (visible_popups[0].origin.x, visible_popups[0].origin.y),
            (expected_x, expected_y),
            "IME popup must anchor at cursor-relative origin"
        );

        // 3. Before mounting any shell panel, verify active IME popup pushes an OverlayBlocker
        //    that immediately blocks Direct Scanout.
        let scanout_caps = OutputScanoutCaps {
            output_size: Size::new(out_w as i32, out_h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: TearingPolicy::Off,
        };
        assert_eq!(
            host.evaluate_output_scanout(&state, &scanout_caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::ShellPanel
                )
            },
            "active IME popup must push OverlayBlocker and drop out of Direct Scanout"
        );

        // 4. Mount a fullscreen solid-cyan `PanelLayer::Overlay` shell panel covering the entire
        //    output so any Layer <= 8 content is occluded — only Layer 8.5 IME popup can appear
        //    above it!
        let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
        let shell_qh = shell_queue.handle();
        let _overlay_panel = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &shell_conn,
            &shell_qh,
            &shell_client,
            MockPanelSpec {
                panel_key: "cyan-overlay-cover",
                layer: PanelLayer::Overlay,
                role: PanelRole::Panel,
                geom: (0, 0, out_w, out_h),
                bg: Color {
                    r: 0.0,
                    g: 0.85,
                    b: 0.90,
                    a: 1.0,
                },
                label: "",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 255,
                },
            },
        );

        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let mut opts = StageBRenderOptions::display();
        opts.include_cursor = false;
        let _report = host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                opts,
            )
            .expect("render unlocked frame with Overlay panel + Layer 8.5 IME popup");

        let rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
            .expect("readback unlocked IME frame");
        let px_inside_ime = pixel_at(
            &rgba,
            out_w,
            (expected_x + 12) as u32,
            (expected_y + 10) as u32,
        );
        assert!(
            px_inside_ime[0] >= 240 && px_inside_ime[1] <= 15 && px_inside_ime[2] >= 240,
            "IME popup must composite ABOVE PanelLayer::Overlay at ({expected_x}, {expected_y}), got {px_inside_ime:?}"
        );
        let px_overlay_bg = pixel_at(&rgba, out_w, 4, 4);
        assert!(
            px_overlay_bg[0] <= 20 && px_overlay_bg[1] >= 200 && px_overlay_bg[2] >= 210,
            "outside IME popup must show PanelLayer::Overlay cyan, got {px_overlay_bg:?}"
        );

        // 5. Single-window isolated capture MUST exclude the IME popup.
        let mut isolated_opts = StageBRenderOptions::display();
        isolated_opts.include_cursor = false;
        isolated_opts.only_window = Some(win_id);
        let _ = host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                isolated_opts,
            )
            .expect("render isolated window frame");
        let isolated_rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
            .expect("readback isolated window frame");
        let px_isolated = pixel_at(
            &isolated_rgba,
            out_w,
            (expected_x + 12) as u32,
            (expected_y + 10) as u32,
        );
        assert!(
            !(px_isolated[0] >= 240 && px_isolated[1] <= 15 && px_isolated[2] >= 240),
            "single-window isolated capture must NOT leak IME popup pixels, got {px_isolated:?}"
        );

        // 6. Lock session -> IME popup MUST be completely censored (solid opaque black).
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        let _ = host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                opts,
            )
            .expect("render locked frame");
        let locked_rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
            .expect("readback locked frame");
        let px_locked = pixel_at(
            &locked_rgba,
            out_w,
            (expected_x + 12) as u32,
            (expected_y + 10) as u32,
        );
        assert_eq!(
            px_locked,
            [0, 0, 0, 255],
            "locked frame must censor IME popup completely to opaque black"
        );
    }

    #[test]
    fn hidpi_software_cursor_renders_at_logical_extents_and_updates_pixels_after_generation_bump() {
        use super::OutputRenderTargetSpec;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        struct SyntheticXcursorFrame {
            nominal: u32,
            w: u32,
            h: u32,
            xhot: u32,
            yhot: u32,
            bgra: [u8; 4],
        }

        let build_xcursor = |frames: &[SyntheticXcursorFrame]| -> Vec<u8> {
            const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
            let ntoc = u32::try_from(frames.len()).expect("ntoc");
            let mut out = Vec::new();
            out.extend_from_slice(b"Xcur");
            out.extend_from_slice(&16_u32.to_le_bytes());
            out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
            out.extend_from_slice(&ntoc.to_le_bytes());
            let toc_start = out.len();
            out.resize(toc_start + frames.len() * 12, 0);
            for (i, frame) in frames.iter().enumerate() {
                let pos = u32::try_from(out.len()).expect("pos");
                let off = toc_start + i * 12;
                out[off..off + 4].copy_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
                out[off + 4..off + 8].copy_from_slice(&frame.nominal.to_le_bytes());
                out[off + 8..off + 12].copy_from_slice(&pos.to_le_bytes());
                out.extend_from_slice(&36_u32.to_le_bytes());
                out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
                out.extend_from_slice(&frame.nominal.to_le_bytes());
                out.extend_from_slice(&1_u32.to_le_bytes());
                out.extend_from_slice(&frame.w.to_le_bytes());
                out.extend_from_slice(&frame.h.to_le_bytes());
                out.extend_from_slice(&frame.xhot.to_le_bytes());
                out.extend_from_slice(&frame.yhot.to_le_bytes());
                out.extend_from_slice(&50_u32.to_le_bytes());
                for _ in 0..(frame.w * frame.h) {
                    out.extend_from_slice(&frame.bgra);
                }
            }
            out
        };

        let tmp = tempfile::tempdir().expect("tempdir");
        let red_dir = tmp.path().join("theme_red").join("cursors");
        let blue_dir = tmp.path().join("theme_blue").join("cursors");
        std::fs::create_dir_all(&red_dir).expect("mkdir theme_red");
        std::fs::create_dir_all(&blue_dir).expect("mkdir theme_blue");

        // `theme_red`: 24px = solid RED (BGRA=[0,0,255,255], hotspot=(4,4)),
        //              48px = solid GREEN (BGRA=[0,255,0,255], hotspot=(8,8)).
        std::fs::write(
            red_dir.join("default"),
            build_xcursor(&[
                SyntheticXcursorFrame {
                    nominal: 24,
                    w: 24,
                    h: 24,
                    xhot: 4,
                    yhot: 4,
                    bgra: [0, 0, 255, 255],
                },
                SyntheticXcursorFrame {
                    nominal: 48,
                    w: 48,
                    h: 48,
                    xhot: 8,
                    yhot: 8,
                    bgra: [0, 255, 0, 255],
                },
            ]),
        )
        .expect("write theme_red");
        // `theme_blue`: 24px = solid BLUE (BGRA=[255,0,0,255], hotspot=(4,4)),
        //               48px = solid YELLOW (BGRA=[0,255,255,255], hotspot=(8,8)).
        std::fs::write(
            blue_dir.join("default"),
            build_xcursor(&[
                SyntheticXcursorFrame {
                    nominal: 24,
                    w: 24,
                    h: 24,
                    xhot: 4,
                    yhot: 4,
                    bgra: [255, 0, 0, 255],
                },
                SyntheticXcursorFrame {
                    nominal: 48,
                    w: 48,
                    h: 48,
                    xhot: 8,
                    yhot: 8,
                    bgra: [0, 255, 255, 255],
                },
            ]),
        )
        .expect("write theme_blue");

        let mut dark_tokens = SemanticTokens::dark_default();
        dark_tokens.surface.base = Rgba::from_rgb8(10, 10, 10);
        dark_tokens.wallpaper = None;

        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-hidpi-cursor-pixel-test".to_owned(),
            Size::new(96, 96),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(dark_tokens),
        )
        .expect("init state");
        state.headless_mode = true;
        let _ = state
            .update_input_override(|ov| {
                let cursor = ov.cursor.get_or_insert_with(Default::default);
                cursor.theme = Some("theme_red".to_owned());
                cursor.size = Some(24);
            })
            .expect("set theme_red");
        state.pointer_location = Point::from((32.0, 32.0));

        host.set_cursor_theme_cache_for_test(CursorThemeCache::new(
            "theme_red".to_owned(),
            24,
            vec![tmp.path().to_path_buf()],
        ));

        let (tex_1x, view_1x) = create_offscreen_target(
            panel_host.context(),
            96,
            96,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let (tex_2x, view_2x) = create_offscreen_target(
            panel_host.context(),
            192,
            192,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );

        let spec_1x = OutputRenderTargetSpec {
            output_id: OutputId::DEFAULT,
            logical_rect: Rect::new(0.0, 0.0, 96.0, 96.0),
            physical_size: (96, 96),
            scale: 1.0,
            transform: OutputTransform::Normal,
            mirror_source: None,
            color_matrix: None,
        };
        let spec_2x = OutputRenderTargetSpec {
            output_id: OutputId::DEFAULT,
            logical_rect: Rect::new(0.0, 0.0, 96.0, 96.0),
            physical_size: (192, 192),
            scale: 2.0,
            transform: OutputTransform::Normal,
            mirror_source: None,
            color_matrix: None,
        };
        let mut opts = StageBRenderOptions::display();
        opts.include_cursor = true;

        // 1. Render at 1.0x -> logical cursor rect is [28..52, 28..52], solid RED.
        let _ = host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view_1x,
                Some(&tex_1x),
                wgpu::TextureFormat::Rgba8Unorm,
                spec_1x,
                opts,
            )
            .expect("render 1x cursor");
        let rgba_1x =
            readback_texture_rgba(panel_host.context(), &tex_1x, 96, 96).expect("readback 1x");
        assert_eq!(pixel_at(&rgba_1x, 96, 40, 40), [255, 0, 0, 255]);
        assert_eq!(
            pixel_at(&rgba_1x, 96, 26, 40),
            [10, 10, 10, 255],
            "left of logical hotspot offset must stay background"
        );
        assert_eq!(
            pixel_at(&rgba_1x, 96, 54, 40),
            [10, 10, 10, 255],
            "right of logical 24px cursor extent must stay background"
        );

        // 2. Render at 2.0x -> logical cursor rect is STILL [28..52, 28..52] = physical
        //    [56..104, 56..104], sampling the native 48x48 GREEN HiDPI XCursor frame!
        let _ = host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view_2x,
                Some(&tex_2x),
                wgpu::TextureFormat::Rgba8Unorm,
                spec_2x,
                opts,
            )
            .expect("render 2x cursor");
        let rgba_2x =
            readback_texture_rgba(panel_host.context(), &tex_2x, 192, 192).expect("readback 2x");
        assert_eq!(
            pixel_at(&rgba_2x, 192, 80, 80),
            [0, 255, 0, 255],
            "2.0x output must upload and sample the native 48px HiDPI sprite"
        );
        assert_eq!(
            pixel_at(&rgba_2x, 192, 52, 80),
            [10, 10, 10, 255],
            "2.0x cursor must preserve exact logical hotspot bounds (left edge at phys 56)"
        );
        assert_eq!(
            pixel_at(&rgba_2x, 192, 108, 80),
            [10, 10, 10, 255],
            "2.0x cursor must preserve exact 24px logical width (right edge at phys 104)"
        );

        // 3. Bump cursor_generation via `update_input_override` -> switch to `theme_blue`!
        let gen_before = state.cursor_generation();
        let _ = state
            .update_input_override(|ov| {
                ov.cursor.get_or_insert_with(Default::default).theme =
                    Some("theme_blue".to_owned());
            })
            .expect("switch to theme_blue");
        assert!(state.cursor_generation() > gen_before);

        // 2.0x render must now sample `theme_blue` 48px YELLOW frame!
        let _ = host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view_2x,
                Some(&tex_2x),
                wgpu::TextureFormat::Rgba8Unorm,
                spec_2x,
                opts,
            )
            .expect("render reloaded 2x cursor");
        let rgba_2x_reloaded = readback_texture_rgba(panel_host.context(), &tex_2x, 192, 192)
            .expect("readback reloaded 2x");
        assert_eq!(
            pixel_at(&rgba_2x_reloaded, 192, 80, 80),
            [255, 255, 0, 255],
            "cursor_generation bump must reload theme and update rendered 2.0x pixels"
        );

        // 1.0x render must now sample `theme_blue` 24px BLUE frame!
        let _ = host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view_1x,
                Some(&tex_1x),
                wgpu::TextureFormat::Rgba8Unorm,
                spec_1x,
                opts,
            )
            .expect("render reloaded 1x cursor");
        let rgba_1x_reloaded = readback_texture_rgba(panel_host.context(), &tex_1x, 96, 96)
            .expect("readback reloaded 1x");
        assert_eq!(
            pixel_at(&rgba_1x_reloaded, 96, 40, 40),
            [0, 0, 255, 255],
            "cursor_generation bump must reload theme and update rendered 1x pixels"
        );
    }

    #[test]
    fn overview_ghost_cards_render_png_icon_vector_fallback_lru_cap_and_evict_on_close() {
        use kylver_core::{Action, CloseOverviewMode, OverviewItemId};
        use kylver_protocol::ipc::AppCatalogWireEntry;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let dir = tempfile::tempdir().expect("tempdir");
        let png_path = dir.path().join("gimp.png");
        let svg_path = dir.path().join("inkscape.svg");
        let missing_path = dir.path().join("missing.png");

        // Write a real 32x32 bright magenta PNG icon and a dummy SVG file.
        let img = image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 0, 220, 255]));
        img.save(&png_path).expect("save test png");
        std::fs::write(&svg_path, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>")
            .expect("write dummy svg");

        let display =
            smithay::reexports::wayland_server::Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-ghost-scene-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");

        state.on_shell_app_catalog_sync(vec![
            AppCatalogWireEntry {
                desktop_id: "org.gimp.GIMP".to_owned(),
                name: "GIMP Photo".to_owned(),
                generic_name: "Image Editor".to_owned(),
                app_id: "gimp".to_owned(),
                keywords: vec!["photo".to_owned()],
                exec_basename: "gimp".to_owned(),
                icon_name: "gimp".to_owned(),
                icon_path: Some(png_path.to_string_lossy().into_owned()),
                pinned: true,
                recent_rank: 5,
                exec_argv: vec!["gimp".to_owned()],
                terminal: false,
            },
            AppCatalogWireEntry {
                desktop_id: "org.inkscape.Photo".to_owned(),
                name: "Inkscape Photo".to_owned(),
                generic_name: "Vector Photo Editor".to_owned(),
                app_id: "inkscape".to_owned(),
                keywords: vec!["photo".to_owned()],
                exec_basename: "inkscape".to_owned(),
                icon_name: "inkscape".to_owned(),
                icon_path: Some(svg_path.to_string_lossy().into_owned()),
                pinned: false,
                recent_rank: 2,
                exec_argv: vec!["inkscape".to_owned()],
                terminal: false,
            },
            AppCatalogWireEntry {
                desktop_id: "org.missing.Photo".to_owned(),
                name: "Missing Photo".to_owned(),
                generic_name: "Photo Viewer".to_owned(),
                app_id: "missing-photo".to_owned(),
                keywords: vec!["photo".to_owned()],
                exec_basename: "missing-photo".to_owned(),
                icon_name: "image-x-generic".to_owned(),
                icon_path: Some(missing_path.to_string_lossy().into_owned()),
                pinned: false,
                recent_rank: 1,
                exec_argv: vec!["missing-photo".to_owned()],
                terminal: false,
            },
        ]);

        // Open overview on empty desktop (workspace 2) and filter for "photo" -> 3 ghost cards!
        state.dispatch(Action::SwitchWorkspace(2));
        state.dispatch(Action::OpenOverview);
        state.dispatch(Action::OverviewSetFilter("photo".to_owned()));
        state.reconciler.reconcile(&state.core, 0.016);
        assert_eq!(state.core.overview().cards.len(), 3);
        assert!(
            state
                .core
                .overview()
                .cards
                .iter()
                .all(|c| matches!(c.item, OverviewItemId::GhostApp(_)))
        );

        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert_eq!(host.overview_card_plans.len(), 3);

        // Card 0 (GIMP with valid PNG) has external PNG icon texture; Cards 1 (SVG) and 2 (missing)
        // fall back cleanly to None (vector Rune icon).
        assert!(
            host.overview_card_plans[0].ghost_icon_view.is_some(),
            "valid PNG icon_path must load into GhostIconCache"
        );
        assert!(
            host.overview_card_plans[1].ghost_icon_view.is_none(),
            "SVG icon_path must fall back silently to Rune vector icon"
        );
        assert!(
            host.overview_card_plans[2].ghost_icon_view.is_none(),
            "missing icon_path must fall back silently to Rune vector icon"
        );
        for plan in &host.overview_card_plans {
            assert!(
                matches!(
                    plan.frame,
                    Some((DecorationSurfaceId::OverviewGhostCard(_), ..))
                ),
                "every ghost card must host an OverviewGhostCard frame surface"
            );
            assert!(
                matches!(
                    plan.label,
                    Some((DecorationSurfaceId::OverviewGhostCard(_), ..))
                ),
                "every ghost card must host an underneath label pill surface"
            );
        }
        assert_eq!(host.ghost_icon_cache.len(), 3);
        assert_eq!(host.ghost_icon_cache.loaded_count(), 1);

        // Render full scene and verify the decoded magenta PNG icon pixels appear centered inside
        // card 0's visual_rect!
        let (out_tex, out_view) = create_offscreen_target(
            panel_host.context(),
            1280,
            720,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let spec = OutputRenderTargetSpec {
            output_id: OutputId::DEFAULT,
            logical_rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
            physical_size: (1280, 720),
            scale: 1.0,
            transform: OutputTransform::Normal,
            mirror_source: None,
            color_matrix: None,
        };
        let _ = host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &out_view,
                Some(&out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                spec,
                StageBRenderOptions::display(),
            )
            .expect("render overview with ghost cards");

        let rgba =
            readback_texture_rgba(panel_host.context(), &out_tex, 1280, 720).expect("readback");
        let (scroll_x, scroll_y) = state.reconciler.overview_scroll_offset();
        let card0 = &state.core.overview().cards[0];
        let cx = (card0.visual_rect.x - scroll_x + card0.visual_rect.width * 0.5).round() as u32;
        let cy = (card0.visual_rect.y - scroll_y + card0.visual_rect.height * 0.5).round() as u32;
        let center_px = pixel_at(&rgba, 1280, cx, cy);
        assert!(
            center_px[0] >= 230 && center_px[1] <= 30 && center_px[2] >= 195,
            "ghost card 0 center ({cx},{cy}) must show decoded magenta PNG icon, got {center_px:?}"
        );

        // Verify bounded LRU eviction caps GhostIconCache strictly at 16 entries.
        let mut total_evicted = 0_usize;
        for i in 0..20_u32 {
            let p = dir.path().join(format!("lru-{i}.png"));
            let tile = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 100, 255]));
            tile.save(&p).expect("save lru png");
            let (loaded, evicted) = host.ghost_icon_cache.get_or_load(
                panel_host.context(),
                &p.to_string_lossy(),
                &mut host.next_deco_view_id,
            );
            assert!(loaded.is_some());
            total_evicted += evicted.len();
            assert!(
                host.ghost_icon_cache.len() <= MAX_GHOST_ICON_CACHE_ENTRIES,
                "GhostIconCache must never exceed {MAX_GHOST_ICON_CACHE_ENTRIES} entries"
            );
        }
        assert!(
            total_evicted > 0,
            "expected LRU evictions beyond 16 entries"
        );

        // Closing overview evicts ALL OverviewGhostCard GPU surfaces cleanly with zero VRAM leaks!
        state.dispatch(Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        });
        state.reconciler.reconcile(&state.core, 0.016);
        let _ = host.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            &mut state,
        );
        assert!(host.overview_card_plans.is_empty());
        assert!(
            !host.deco_view_ids.keys().any(|id| matches!(
                id,
                DecorationSurfaceId::OverviewGhostCard(_)
                    | DecorationSurfaceId::OverviewCardFrame(_)
                    | DecorationSurfaceId::OverviewSectionHeader(_)
                    | DecorationSurfaceId::OverviewFilterBar
                    | DecorationSurfaceId::OverviewEmptyState
            )),
            "closing overview must evict all OverviewGhostCard and overview HUD GPU surfaces"
        );
    }

    #[test]
    fn decode_png_icon_file_rejects_oversized_ihdr_png_bomb_before_pixel_allocation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bomb_path = dir.path().join("bomb-4096.png");

        // Create a tiny compressed solid-color 4096x4096 PNG (only a few KiB on disk, well below
        // the 2 MiB file size cap, but 64 MiB uncompressed and > 2048px dimension cap).
        let huge = image::RgbaImage::from_pixel(4096, 4096, image::Rgba([0, 0, 0, 255]));
        huge.save(&bomb_path).expect("save 4096x4096 png");
        let on_disk_len = std::fs::metadata(&bomb_path).expect("meta").len();
        assert!(
            on_disk_len < MAX_GHOST_ICON_FILE_BYTES,
            "test fixture must be < 2 MiB on disk to exercise IHDR/Limits rejection (got {on_disk_len} bytes)"
        );

        assert!(
            decode_png_icon_file(&bomb_path).is_none(),
            "decode_png_icon_file must reject 4096x4096 PNG via image::Limits before pixel allocation"
        );
    }

    #[test]
    fn render_output_frame_into_view_with_scanout_reports_command_count_and_cancels_sync_on_error()
    {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-scanout-submit-test".to_owned(),
            Size::new(64, 64),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(SemanticTokens::dark_default()),
        )
        .expect("init state");
        state.headless_mode = true;

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_offscreen(ctx);
        let mut explicit_sync = ExplicitSyncPool::with_max_pool_size(panel_host.context(), 4);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let tex = panel_host
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-test-scanout-submit-target"),
                size: wgpu::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let focused = state.core.focused_output();

        // 1. Steady-state frame with no scanout slot and no DMA-BUF surfaces submits ONLY 1
        //    CommandBuffer (no empty pre/post barrier encoders allocated).
        let mut outcome = StageBExplicitSyncOutcome::NotSignaled;
        let signal = explicit_sync
            .prepare_release_sync()
            .expect("prepare release sync");
        let report = host
            .render_output_frame_into_view_with_scanout(
                &mut state,
                &mut panel_host,
                &view,
                Some(&tex),
                wgpu::TextureFormat::Rgba8Unorm,
                OutputRenderTargetSpec::unscaled(focused, (64, 64)),
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
                StageBScanoutSubmission {
                    acquire_slot: None,
                    release_slot: None,
                    explicit_sync: Some(StageBExplicitSyncBatch {
                        pool: &mut explicit_sync,
                        waits: Vec::new(),
                        signal: Some(signal),
                        outcome: &mut outcome,
                    }),
                    damage: None,
                },
            )
            .expect("render frame with scanout submission");
        assert_eq!(
            report.submitted_command_buffers, 1,
            "zero scanout/DMA-BUF barriers must submit only the scene CommandBuffer"
        );
        if explicit_sync.is_explicit() {
            assert!(
                matches!(
                    outcome,
                    StageBExplicitSyncOutcome::SyncFd(_)
                        | StageBExplicitSyncOutcome::AlreadySignaled
                ),
                "explicit sync submission with release handle must report SyncFd or AlreadySignaled"
            );
            for _ in 0..200 {
                let _ = explicit_sync.reclaim_completed(panel_host.context());
                if explicit_sync.stats().in_flight_semaphores == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(explicit_sync.stats().in_flight_semaphores, 0);
        } else {
            assert!(matches!(outcome, StageBExplicitSyncOutcome::NotSignaled));
        }

        // 2. Early InvalidDimensions error must automatically cancel any unsubmitted release
        //    semaphore back to idle via `StageBExplicitSyncBatch::drop`.
        let stats_before_err = explicit_sync.stats();
        let err_signal = explicit_sync
            .prepare_release_sync()
            .expect("prepare release sync for error path");
        let mut err_outcome = StageBExplicitSyncOutcome::NotSignaled;
        let err = host.render_output_frame_into_view_with_scanout(
            &mut state,
            &mut panel_host,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            OutputRenderTargetSpec::unscaled(focused, (0, 64)),
            StageBRenderOptions::display(),
            StageBScanoutSubmission {
                acquire_slot: None,
                release_slot: None,
                explicit_sync: Some(StageBExplicitSyncBatch {
                    pool: &mut explicit_sync,
                    waits: Vec::new(),
                    signal: Some(err_signal),
                    outcome: &mut err_outcome,
                }),
                damage: None,
            },
        );
        assert!(matches!(
            err,
            Err(GpuError::InvalidDimensions {
                width: 0,
                height: 64
            })
        ));
        assert_eq!(
            explicit_sync.stats().in_flight_semaphores,
            stats_before_err.in_flight_semaphores,
            "early render error must never leave unsubmitted semaphores in-flight"
        );
        assert_eq!(
            explicit_sync.stats().idle_semaphores,
            stats_before_err.idle_semaphores,
            "early render error must return unsubmitted release semaphore to idle"
        );

        explicit_sync.destroy();
    }

    #[test]
    fn stage_b_sustained_composited_frame_loop_bounds_caches_and_explicit_sync_batches() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-sustained-loop-test".to_owned(),
            Size::new(64, 64),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(SemanticTokens::dark_default()),
        )
        .expect("init state");
        state.headless_mode = true;

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut explicit_sync = ExplicitSyncPool::with_max_pool_size(panel_host.context(), 8);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

        let tex = panel_host
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-test-sustained-loop-target"),
                size: wgpu::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let focused = state.core.focused_output();

        // Warm up 10 frames, then run 150 sustained composited frames verifying every internal
        // cache, bind-group table, uniform slab, and explicit-sync tracker stays strictly bounded.
        let mut baseline_bind_groups = 0_usize;
        let mut baseline_uniform_cap = 0_usize;
        for frame_idx in 0_u32..160 {
            let reclaim = explicit_sync.reclaim_completed_with_report(panel_host.context());
            assert!(
                reclaim.polled_wgpu,
                "each composited frame tick must perform non-blocking wgpu maintenance polling"
            );
            // Under real-GPU load an unpaced tight loop can temporarily outrun 8 in-flight
            // Vulkan fences; wait briefly for at least one slot to retire (like VBlank pacing).
            let mut wait_spins = 0_u32;
            while explicit_sync.in_flight_batch_count() >= 8 && wait_spins < 200 {
                std::thread::sleep(Duration::from_millis(1));
                let _ = explicit_sync.reclaim_completed_with_report(panel_host.context());
                wait_spins += 1;
            }

            let signal = explicit_sync
                .prepare_release_sync()
                .expect("prepare release sync");
            let mut outcome = StageBExplicitSyncOutcome::NotSignaled;
            let report = host
                .render_output_frame_into_view_with_scanout(
                    &mut state,
                    &mut panel_host,
                    &view,
                    Some(&tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    OutputRenderTargetSpec::unscaled(focused, (64, 64)),
                    StageBRenderOptions::display(),
                    StageBScanoutSubmission {
                        acquire_slot: None,
                        release_slot: None,
                        explicit_sync: Some(StageBExplicitSyncBatch {
                            pool: &mut explicit_sync,
                            waits: Vec::new(),
                            signal: Some(signal),
                            outcome: &mut outcome,
                        }),
                        damage: None,
                    },
                )
                .expect("render sustained frame");
            assert_eq!(report.submitted_command_buffers, 1);

            if frame_idx == 10 {
                baseline_bind_groups = report.compositor_stats.cached_bind_groups;
                baseline_uniform_cap = report.compositor_stats.uniform_slab_capacity;
            } else if frame_idx > 10 {
                assert_eq!(
                    report.compositor_stats.cached_bind_groups, baseline_bind_groups,
                    "steady-state compositing must not grow SceneCompositor cached_bind_groups"
                );
                assert_eq!(
                    report.compositor_stats.uniform_slab_capacity, baseline_uniform_cap,
                    "steady-state compositing must not grow uniform slab capacity"
                );
                assert_eq!(
                    report.compositor_stats.bind_groups_created_last_frame, 0,
                    "steady-state compositing must allocate 0 new bind groups per frame"
                );
            }

            assert!(
                explicit_sync.in_flight_batch_count() <= 8,
                "explicit sync in-flight batches must remain bounded under sustained compositing"
            );
        }

        // Drain any remaining GPU batches non-blockingly and verify all tracking state returns to
        // its bounded steady-state baseline.
        for _ in 0..200 {
            let report = explicit_sync.reclaim_completed_with_report(panel_host.context());
            assert!(report.polled_wgpu);
            if explicit_sync.in_flight_batch_count() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(explicit_sync.in_flight_batch_count(), 0);
        assert_eq!(explicit_sync.stats().in_flight_semaphores, 0);
        assert!(host.dmabuf_cache.is_empty());
        assert!(host.window_snapshots.is_empty());
        assert!(host.crossfades.is_empty());
        assert!(host.retired_surface_buffers.is_empty());
        assert!(host.shm_commits.is_empty());
        assert!(host.fallback_surfaces.is_empty());
        assert!(host.deco_view_ids.is_empty());

        explicit_sync.destroy();
    }

    #[test]
    fn stage_b_single_pixel_eviction_bounds_scene_compositor_bind_groups() {
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");
        host.single_pixel_cache = SinglePixelTextureCache::with_capacity(8);

        let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-spb-bound-target"),
            size: wgpu::Extent3d {
                width: 16,
                height: 16,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());

        for idx in 0_u8..32 {
            let rgba = [idx, idx.wrapping_mul(3), idx.wrapping_mul(7), 255];
            let (_, evicted) = host
                .single_pixel_cache
                .get_or_create_with_evicted(&ctx, rgba)
                .expect("create single-pixel texture");
            if let Some(evicted_rgba) = evicted {
                let _ = host
                    .compositor
                    .evict_texture(SceneTextureKey::SinglePixel(evicted_rgba));
            }
            let item = SceneItem::TexturedQuad {
                texture: SceneTextureKey::SinglePixel(rgba),
                quad: SceneQuad::new(WindowPose {
                    rect: Rect::new(0.0, 0.0, 16.0, 16.0),
                    ..WindowPose::default()
                }),
            };
            let items = [item];
            let frame = SceneFrame::new(16, 16, [0.0, 0.0, 0.0, 1.0], &items);
            let mut resources = SceneResources {
                single_pixel: Some(&host.single_pixel_cache),
                ..SceneResources::default()
            };
            let mut enc = ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-spb-bound-enc"),
                });
            host.compositor
                .encode_scene_pass(
                    &ctx,
                    &mut enc,
                    &view,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &frame,
                    &mut resources,
                )
                .expect("encode single-pixel pass");
            let _ = ctx.queue().submit([enc.finish()]);
            let _ = ctx.device().poll(wgpu::PollType::Poll);

            assert!(host.single_pixel_cache.len() <= 8);
            assert!(
                host.compositor.stats().cached_bind_groups <= 8,
                "evicting displaced single-pixel colors must cap SceneCompositor cached_bind_groups (got {})",
                host.compositor.stats().cached_bind_groups
            );
        }
    }

    #[test]
    fn stage_b_off_workspace_resize_crossfade_expires_cleanly() {
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");

        let started_at = Instant::now() - RESIZE_CROSSFADE_DURATION - Duration::from_millis(50);
        let win_id = WindowId(42);
        host.crossfades.insert(
            win_id,
            StageBResizeCrossfade {
                old_texture_key: SceneTextureKey::SinglePixel([255, 255, 255, 255]),
                old_surface_size: (400, 300),
                old_src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                old_geo_offset: (0, 0).into(),
                _held_buffer: None,
                started_at,
                duration: RESIZE_CROSSFADE_DURATION,
            },
        );
        assert!(host.has_active_crossfades());

        // Even without `win_id` appearing in `ordered_windows`, `prune_expired_crossfades` must
        // clear the expired entry so `has_active_crossfades()` stops requesting continuous redraws.
        host.prune_expired_crossfades(Instant::now());
        assert!(!host.has_active_crossfades());
        assert!(host.crossfades.is_empty());
    }

    #[test]
    fn stage_b_sync_wallpaper_skips_steady_state_and_detects_revision_or_size_changes() {
        use std::path::Path;

        use kylver_core::Action;
        use kylver_tokens::ThemeStore;

        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-stage-b-wallpaper-fastpath".to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        // First call syncs once.
        assert!(!host.sync_wallpaper(&state));
        assert_eq!(host.wallpaper_sync_runs, 1);

        // Steady-state calls with unchanged theme revision and output size hit O(1) skip.
        for _ in 0..10 {
            assert!(!host.sync_wallpaper(&state));
        }
        assert_eq!(host.wallpaper_sync_runs, 1);

        // Bumping theme revision invalidates the fast-path key and runs sync once more.
        let _ = state.theme_store.reload();
        assert!(!host.sync_wallpaper(&state));
        assert_eq!(host.wallpaper_sync_runs, 2);
        assert!(!host.sync_wallpaper(&state));
        assert_eq!(host.wallpaper_sync_runs, 2);

        // Changing output size invalidates the fast-path key and runs sync once more.
        state.dispatch(Action::OutputResized(Size::new(1920, 1080)));
        assert!(!host.sync_wallpaper(&state));
        assert_eq!(host.wallpaper_sync_runs, 3);
        assert!(!host.sync_wallpaper(&state));
        assert_eq!(host.wallpaper_sync_runs, 3);
    }

    #[test]
    fn stage_b_visible_zero_opacity_shell_panel_blocks_direct_scanout() {
        use std::path::Path;

        use kylver_gpu::{
            DirectScanoutDecision, DirectScanoutFallbackReason, OutputScanoutCaps,
            OverlayBlockerKind, TearingPolicy,
        };
        use kylver_tokens::ThemeStore;

        let out_w = 640_u32;
        let out_h = 360_u32;
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-stage-b-zero-opacity-panel-scanout".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("init KylverState");

        // Mount a visible fullscreen `PanelRole::Launcher` panel with `blur_px = 0, opacity_u8 = 0`
        // (matching Start Menu at `surface_opacity = 0.0` with `frosted_glass = false`).
        let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
        let shell_qh = shell_queue.handle();
        let _launcher = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &shell_conn,
            &shell_qh,
            &shell_client,
            MockPanelSpec {
                panel_key: "launcher",
                layer: PanelLayer::Overlay,
                role: PanelRole::Launcher,
                geom: (0, 0, out_w, out_h),
                bg: Color {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                },
                label: "START",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 0,
                },
            },
        );

        let scanout_caps = OutputScanoutCaps {
            output_size: Size::new(out_w as i32, out_h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: Vec::new(),
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: TearingPolicy::Off,
        };
        assert_eq!(
            host.evaluate_output_scanout(&state, &scanout_caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::ShellPanel
                )
            },
            "visible ShellPanel with blur_px=0, opacity_u8=0 must still block Direct Scanout"
        );
    }

    #[test]
    fn stage_b_transparent_and_glassy_bar_keep_foreground_opaque_and_background_accurate() {
        use std::path::Path;

        use kylver_gpu::{
            DirectScanoutDecision, DirectScanoutFallbackReason, OutputScanoutCaps,
            OverlayBlockerKind, TearingPolicy,
        };
        use kylver_tokens::ThemeStore;

        let out_w = 320_u32;
        let out_h = 200_u32;
        let bar_h = 30_u32;

        let make_state_and_bar = |name: &str,
                                  bg_color: Color,
                                  fg_color: Color,
                                  glass: PanelGlassSpec| {
            #[derive(Clone, Copy)]
            struct BarTestModel {
                bg: Color,
                fg: Color,
            }
            fn bar_test_view(m: &BarTestModel, _: &mut Cx<BarTestModel>) -> El {
                el().w_full()
                    .h_full()
                    .fill(m.bg)
                    .child(el().absolute(120.0, 6.0).size(60.0, 18.0).fill(m.fg))
            }

            let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
            let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
            // Solid vivid magenta desktop backdrop so any tint/blur/fade on the bar is
            // unmistakably measurable in readback pixels.
            let mut tokens = SemanticTokens::dark_default();
            tokens.surface.base = kylver_tokens::Rgba {
                r: 0.90,
                g: 0.10,
                b: 0.50,
                a: 1.0,
            };
            tokens.transparency.frosted_glass = true;
            tokens.transparency.surface_opacity = 0.72;
            let theme_store = ThemeStore::new(tokens);

            let mut state = KylverState::new_with_theme_store(
                display.handle(),
                name.to_owned(),
                Size::new(out_w as i32, out_h as i32),
                true,
                Some(&layouts_dir),
                None,
                Some("kylver.master"),
                theme_store,
            )
            .expect("init KylverState");

            let (conn, queue, client) = connect_mock_shell(&mut display, &mut state);
            let qh = queue.handle();
            let compositor: &WlCompositor = client.compositor.as_ref().expect("wl_compositor");
            let mgr = client.manager.as_ref().expect("kylver_shell_manager_v1");

            let surface = compositor.create_surface(&qh, ());
            let panel = mgr.create_panel(
                &surface,
                None,
                PanelRole::Bar,
                PanelLayer::Bar,
                "bar:DP-1".to_owned(),
                &qh,
                (),
            );
            panel.set_geometry(0, 0, out_w, bar_h);
            panel.set_exclusive_zone(Edge::Top, bar_h as i32);
            panel.set_keyboard_interactivity(KeyboardInteractivity::None);
            panel.set_visible(1);

            let mut rt = Runtime::new(
                BarTestModel {
                    bg: bg_color,
                    fg: fg_color,
                },
                bar_test_view,
                (out_w as f32, bar_h as f32),
                Env::new(true, 1.0),
            );
            rt.set_font_smoothing(FontSmoothing::Off);
            rt.set_transparent(true);
            let _ = rt.frame(0.0);

            let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
            let writer = ShmRingWriter::create(name, layout).expect("create ring");
            let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
            let count = writer
                .write_slot_instances(0, inst_bytes)
                .expect("write slot 0");
            assert!(count >= 1, "bar runtime must emit at least foreground rect");
            let atlas_h =
                u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
                    .expect("atlas height");
            let ring_fd = writer.try_clone_fd().expect("clone ring fd");
            panel.attach_ring(
                std::os::fd::AsFd::as_fd(&ring_fd),
                u32::try_from(writer.byte_size()).expect("ring bytes fit u32"),
            );
            panel.commit_frame(
                0,
                1,
                count,
                0,
                0,
                rune::text::ATLAS_SIZE,
                atlas_h,
                glass.blur_px,
                u32::from(glass.opacity_u8),
                0,
            );
            conn.flush().expect("flush bar requests");
            display
                .dispatch_clients(&mut state)
                .expect("dispatch bar requests");
            display.flush_clients().expect("flush server events");

            let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
            let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
            let mut scene_host =
                StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
            let (target_tex, target_view) = create_offscreen_target(
                panel_host.context(),
                out_w,
                out_h,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            );
            let report = scene_host
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions::display(),
                )
                .expect("render bar scene");
            assert_eq!(
                report.dirty_panels_encoded, 1,
                "bar shell panel must encode on Stage B"
            );
            let rgba = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                .expect("readback bar frame");

            let scanout_caps = OutputScanoutCaps {
                output_size: Size::new(out_w as i32, out_h as i32),
                scale: 1.0,
                transform: OutputTransform::Normal,
                primary_plane_formats: Vec::new(),
                supports_explicit_sync: false,
                has_hardware_cursor: true,
                has_ctm_color_override: false,
                supports_async_flip: false,
                tearing_policy: TearingPolicy::Off,
            };
            let scanout = scene_host.evaluate_output_scanout(&state, &scanout_caps);
            drop((panel, surface, writer, conn, queue, client, display));
            (rgba, report, scanout)
        };

        let fg_opaque_green = Color {
            r: 0.02,
            g: 0.90,
            b: 0.05,
            a: 1.0,
        };

        // 1. Transparent bar (`bg.a == 0.0`, `blur_px = 0`, `opacity_u8 = 255`):
        //    - Background pixel inside bar matches backdrop untouched (no tint/blur pass),
        //    - Foreground widget pixel stays 100% opaque bright green (not faded!),
        //    - Still blocks direct scanout so bar widgets stay visible over fullscreen content.
        let (trans_rgba, trans_report, trans_scanout) = make_state_and_bar(
            "kylver-stage-b-transparent-bar",
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            fg_opaque_green,
            PanelGlassSpec {
                blur_px: 0,
                opacity_u8: u8::MAX,
            },
        );
        assert_eq!(
            trans_report.blur_stats.blur_passes_executed, 0,
            "transparent bar must not run backdrop blur or tint overlay passes"
        );
        assert_eq!(
            trans_scanout,
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::ShellPanel
                )
            },
            "visible transparent bar must block Direct Scanout"
        );
        let backdrop_px = pixel_at(&trans_rgba, out_w, 20, 100);
        let trans_bar_bg_px = pixel_at(&trans_rgba, out_w, 20, 15);
        let trans_bar_fg_px = pixel_at(&trans_rgba, out_w, 150, 15);
        assert_eq!(
            trans_bar_bg_px, backdrop_px,
            "transparent bar background pixel must match desktop backdrop untouched: bar={trans_bar_bg_px:?}, backdrop={backdrop_px:?}"
        );
        assert!(
            trans_bar_fg_px[1] >= 220 && trans_bar_fg_px[0] <= 40 && trans_bar_fg_px[3] == 255,
            "transparent bar foreground pixel must remain 100% opaque bright green, got {trans_bar_fg_px:?}"
        );

        // 2. Glassy bar (`bg.a == 0.72` dark fill, `blur_px = 14`, `opacity_u8 = 184`):
        //    - Runs backdrop blur passes,
        //    - Background is visibly translucent over the bright magenta backdrop (not opaque black),
        //    - Foreground bright green widget stays 100% opaque (NOT faded by 184/255!).
        let (glass_rgba, glass_report, _) = make_state_and_bar(
            "kylver-stage-b-glassy-bar",
            Color {
                r: 0.01,
                g: 0.01,
                b: 0.02,
                a: 0.72,
            },
            fg_opaque_green,
            PanelGlassSpec {
                blur_px: 14,
                opacity_u8: 184,
            },
        );
        assert!(
            glass_report.blur_stats.blur_passes_executed >= 2,
            "glassy bar must execute backdrop blur passes, got {:?}",
            glass_report.blur_stats
        );
        let glass_bar_bg_px = pixel_at(&glass_rgba, out_w, 20, 15);
        let glass_bar_fg_px = pixel_at(&glass_rgba, out_w, 150, 15);
        assert!(
            glass_bar_bg_px[0] < backdrop_px[0].saturating_sub(40) && glass_bar_bg_px[0] > 15,
            "glassy bar background must blend translucently over magenta backdrop without double-attenuation: bg={glass_bar_bg_px:?}, backdrop={backdrop_px:?}"
        );
        assert!(
            glass_bar_fg_px[1] >= 220 && glass_bar_fg_px[0] <= 40 && glass_bar_fg_px[3] == 255,
            "glassy bar foreground pixel must remain 100% opaque (un-attenuated by glass.opacity_u8), got {glass_bar_fg_px:?}"
        );
    }

    #[test]
    fn stage_b_rune_surface_translucent_glass_keeps_opaque_foreground_full_alpha() {
        use std::path::Path;
        use std::time::Duration;

        use kylver_protocol::wayland::client::{
            kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
            kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
        };
        use kylver_tokens::ThemeStore;
        use rune::render::{Instance, KIND_RECT, NO_CLIP};
        use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
        use wayland_client::{Connection, Dispatch, QueueHandle};
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        #[derive(Default)]
        struct RuneGlassClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            rune_manager: Option<KylverRuneSurfaceManagerV1>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for RuneGlassClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                        }
                        "kylver_rune_surface_manager_v1" => {
                            state.rune_manager = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                xdg: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverRuneSurfaceManagerV1, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                _: &KylverRuneSurfaceManagerV1,
                _: kylver_protocol::wayland::client::kylver_rune_surface_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<KylverRuneSurfaceV1, ()> for RuneGlassClient {
            fn event(
                _: &mut Self,
                _: &KylverRuneSurfaceV1,
                _: kylver_rune_surface_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<RuneGlassClient>,
                    client: &mut RuneGlassClient| {
            for _ in 0..8 {
                conn.flush().expect("client flush");
                display.dispatch_clients(state).expect("server dispatch");
                display.flush_clients().expect("server flush");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        };

        let ctx = VulkanHostContext::new().expect("VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
        let mut display: Display<KylverState> = Display::new().expect("Display::new");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-stage-b-rune-glass-fg".to_owned(),
            Size::new(320, 200),
            true,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::load_from_paths(None, None),
        )
        .expect("KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("Connection");
        let mut queue = conn.new_event_queue::<RuneGlassClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = RuneGlassClient::default();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let rune_mgr = client
            .rune_manager
            .clone()
            .expect("kylver_rune_surface_manager_v1");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        let rune_surface = rune_mgr.attach_surface(&surface, &qh, ());
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let layout = RingLayout::new(16, 64, 32).expect("valid layout");
        let writer = ShmRingWriter::create("stage-b-rune-glass-fg", layout).expect("create ring");
        rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());

        // Opaque bright green foreground rect committed with translucent glass metadata
        // (`glass_opacity_u8 = 64` ~ 25%). The quad must NOT fade the opaque foreground to 25%!
        let green_inst = Instance {
            rect: [0.0, 0.0, 320.0, 200.0],
            radii: [0.0; 4],
            fill: [0.05, 0.95, 0.15, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let count = writer
            .write_slot_instances(0, bytemuck::bytes_of(&green_inst))
            .expect("write slot 0");
        assert_eq!(count, 1);
        rune_surface.commit_frame(0, 1, 1, 0, 0, 64, 32, 320, 200, 12, 64, 0);
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        for _ in 0..200 {
            state.last_tick = state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(state.last_tick);
            if !state.tick_animations() {
                break;
            }
        }

        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            320,
            200,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let _ = scene
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &target_view,
                Some(&target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (320, 200),
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render frame");

        let rgba =
            readback_texture_rgba(panel_host.context(), &target_tex, 320, 200).expect("readback");
        let center = pixel_at(&rgba, 320, 160, 100);
        assert!(
            center[1] >= 220 && center[0] <= 40 && center[3] == 255,
            "opaque foreground inside translucent kylver_rune_surface_v1 (glass_opacity_u8=64) must stay full brightness green, got {center:?}"
        );
    }

    #[test]
    fn pixel_grid_snapping_aligns_resting_windows_and_skips_animated_or_scaled_poses() {
        let assert_phys_int = |logical: f32, scale: f32, label: &str| {
            let phys = logical * scale;
            assert!(
                (phys - phys.round()).abs() <= 1e-4,
                "{label}: logical {logical} at scale {scale} landed on fractional physical {phys}"
            );
        };

        // 1. Scale 1.0 floating window at fractional dragged position `(349.37, 170.61)`.
        let floating_pose = WindowPose {
            rect: Rect::new(349.37, 170.61, 800.0, 600.0),
            ..WindowPose::default()
        };
        let insets = kylver_ssd::SsdInsets {
            left: 2.0,
            top: 32.0,
            right: 2.0,
            bottom: 2.0,
        };
        assert!(should_snap_window_to_pixel_grid(
            &floating_pose,
            false,
            false,
            false,
            false,
            false
        ));
        let (snapped_pose, snapped_content) =
            snap_window_pose_and_content_rect(&floating_pose, insets, (1.0, 1.0));
        assert_phys_int(snapped_content.x, 1.0, "scale 1.0 content.x");
        assert_phys_int(snapped_content.y, 1.0, "scale 1.0 content.y");
        assert_phys_int(snapped_content.width, 1.0, "scale 1.0 content.w");
        assert_phys_int(snapped_content.height, 1.0, "scale 1.0 content.h");
        // SSD frame must stay locked 1:1 to `content_rect` with zero seam/gap.
        assert_eq!(insets.content_rect(snapped_pose.rect), snapped_content);
        assert_eq!(snapped_pose.rect.x, 349.0);
        assert_eq!(snapped_pose.rect.y, 171.0);

        // 2. Fractional output scales (1.2, 1.25, 1.5, 2.0) and rotated output orientations:
        //    tiled windows at integer logical positions that would land on fractional physical
        //    pixels (`12 * 1.2 = 14.4`, `295 * 1.25 = 368.75`, `751 * 1.25 = 938.75`) snap cleanly
        //    to exact integer physical pixels while preserving SSD inset flush alignment.
        let scale_cases = [
            (
                (1920_u32, 1080_u32),
                [1600.0_f32, 900.0_f32],
                OutputTransform::Normal,
                1.2_f32,
            ),
            ((1920, 1080), [1536.0, 864.0], OutputTransform::Normal, 1.25),
            ((1920, 1080), [1280.0, 720.0], OutputTransform::Normal, 1.5),
            ((3840, 2160), [1920.0, 1080.0], OutputTransform::Normal, 2.0),
            (
                (1080, 1920),
                [1536.0, 864.0],
                OutputTransform::Rotate90,
                1.25,
            ),
        ];
        for (phys_size, logical_size, transform, expected_scale) in scale_cases {
            let px_per_logical = physical_pixels_per_logical(phys_size, logical_size, transform);
            assert!((px_per_logical.0 - expected_scale).abs() <= 1e-4);
            assert!((px_per_logical.1 - expected_scale).abs() <= 1e-4);

            let tiled_pose = WindowPose {
                rect: Rect::new(12.0, 295.0, 751.0, 341.0),
                ..WindowPose::default()
            };
            let (sp, sc) = snap_window_pose_and_content_rect(&tiled_pose, insets, px_per_logical);
            assert_phys_int(sc.x, px_per_logical.0, "fractional content.x");
            assert_phys_int(sc.y, px_per_logical.1, "fractional content.y");
            assert_phys_int(sc.width, px_per_logical.0, "fractional content.w");
            assert_phys_int(sc.height, px_per_logical.1, "fractional content.h");
            assert!((insets.content_rect(sp.rect).x - sc.x).abs() <= 1e-4);
            assert!((insets.content_rect(sp.rect).y - sc.y).abs() <= 1e-4);

            // Native-scale fractional buffer (`round(logical * scale)`) maps 1:1 to physical px.
            let surf_w = 747_i32;
            let surf_h = 307_i32;
            let buf_w = (surf_w as f32 * expected_scale).round() as u32;
            let buf_h = (surf_h as f32 * expected_scale).round() as u32;
            let resolved_root = ResolvedSurfaceBuffer {
                texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(1)),
                buffer_id: Some(ClientBufferId(1)),
                buffer_size: (buf_w, buf_h),
                surface_size: (surf_w, surf_h),
                src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                commit: None,
                is_dmabuf: false,
                dmabuf_format: None,
                buffer_transform: OutputTransform::Normal,
                is_opaque: true,
                held_buffer: None,
            };
            let root_quad = build_root_surface_quad(
                &sp,
                sc,
                sc,
                8.0,
                &resolved_root,
                (0, 0).into(),
                (0.0, 0.0),
                px_per_logical,
                true,
            )
            .expect("root quad");
            assert_phys_int(root_quad.pose.rect.x, px_per_logical.0, "root.x");
            assert_phys_int(root_quad.pose.rect.y, px_per_logical.1, "root.y");
            assert!(
                (root_quad.pose.rect.width * px_per_logical.0 - buf_w as f32).abs() <= 1e-3,
                "root width must map 1:1 to buffer physical width {buf_w} at scale {expected_scale}"
            );
            assert!(
                (root_quad.pose.rect.height * px_per_logical.1 - buf_h as f32).abs() <= 1e-3,
                "root height must map 1:1 to buffer physical height {buf_h} at scale {expected_scale}"
            );
            assert_eq!(root_quad.corner_radius_px, 0.0);
            assert_eq!(root_quad.clip_rect, Some(RoundedClipRect::new(sc, 8.0)));

            // Subsurface with odd offset `(13, 29)` stays on exact physical pixel grid AND
            // carries the parent window's rounded clip rect without rounding its own corners.
            let sub_w = 201_i32;
            let sub_h = 151_i32;
            let sub_buf_w = (sub_w as f32 * expected_scale).round() as u32;
            let sub_buf_h = (sub_h as f32 * expected_scale).round() as u32;
            let resolved_sub = ResolvedSurfaceBuffer {
                buffer_size: (sub_buf_w, sub_buf_h),
                surface_size: (sub_w, sub_h),
                ..resolved_root.clone()
            };
            let sub_quad = build_subsurface_quad(
                &sp,
                sc,
                sc,
                8.0,
                &resolved_sub,
                (13, 29).into(),
                (0, 0).into(),
                (0.0, 0.0),
                px_per_logical,
                true,
            )
            .expect("sub quad");
            assert_phys_int(sub_quad.pose.rect.x, px_per_logical.0, "sub.x");
            assert_phys_int(sub_quad.pose.rect.y, px_per_logical.1, "sub.y");
            assert!(
                (sub_quad.pose.rect.width * px_per_logical.0 - sub_buf_w as f32).abs() <= 1e-3,
                "subsurface width must map 1:1 to buffer physical width {sub_buf_w}"
            );
            assert_eq!(
                sub_quad.corner_radius_px, 0.0,
                "subsurface must NOT round its own quad corners"
            );
            assert_eq!(
                sub_quad.clip_rect,
                Some(RoundedClipRect::new(sc, 8.0)),
                "subsurface must clip to parent window rounded content_rect"
            );

            // Fullscreen window (`content_radius_px == 0.0`) must leave `clip_rect == None`.
            let fs_sub_quad = build_subsurface_quad(
                &sp,
                sc,
                sc,
                0.0,
                &resolved_sub,
                (0, 0).into(),
                (0, 0).into(),
                (0.0, 0.0),
                px_per_logical,
                true,
            )
            .expect("fullscreen sub quad");
            assert_eq!(fs_sub_quad.corner_radius_px, 0.0);
            assert_eq!(fs_sub_quad.clip_rect, None);
        }

        // 3. Non-native buffers (1x1 single-pixel buffer or 2x downscaled video) must keep their
        //    Wayland logical `surface_size` instead of shrinking/growing to `buffer_size / scale`.
        let spb_resolved = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::SinglePixel([255, 0, 0, 255]),
            buffer_id: None,
            buffer_size: (1, 1),
            surface_size: (200, 100),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: true,
            held_buffer: None,
        };
        let (spb_w, spb_h, spb_nx, spb_ny) =
            resolve_surface_logical_draw_size(&spb_resolved, (1.25, 1.25), true);
        assert_eq!((spb_w, spb_h, spb_nx, spb_ny), (200.0, 100.0, false, false));

        let scaled_video = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(9)),
            buffer_id: Some(ClientBufferId(9)),
            buffer_size: (1280, 720),
            surface_size: (640, 360),
            ..spb_resolved
        };
        let (vid_w, vid_h, vid_nx, vid_ny) =
            resolve_surface_logical_draw_size(&scaled_video, (1.0, 1.0), true);
        assert_eq!((vid_w, vid_h, vid_nx, vid_ny), (640.0, 360.0, false, false));

        // 4. Animated, scaled, rotated, overview, and workspace-sliding poses must NOT snap.
        assert!(!should_snap_window_to_pixel_grid(
            &floating_pose,
            false,
            false,
            false,
            false,
            true
        ));
        assert!(!should_snap_window_to_pixel_grid(
            &floating_pose,
            true,
            false,
            false,
            false,
            false
        ));
        assert!(!should_snap_window_to_pixel_grid(
            &floating_pose,
            false,
            true,
            false,
            false,
            false
        ));
        assert!(!should_snap_window_to_pixel_grid(
            &floating_pose,
            false,
            false,
            true,
            false,
            false
        ));
        assert!(!should_snap_window_to_pixel_grid(
            &floating_pose,
            false,
            false,
            false,
            true,
            false
        ));
        let scaled_pose = WindowPose {
            scale: 0.85,
            ..floating_pose.clone()
        };
        assert!(!should_snap_window_to_pixel_grid(
            &scaled_pose,
            false,
            false,
            false,
            false,
            false
        ));
        let rotated_pose = WindowPose {
            rotation: 0.12,
            ..floating_pose
        };
        assert!(!should_snap_window_to_pixel_grid(
            &rotated_pose,
            false,
            false,
            false,
            false,
            false
        ));
    }

    #[test]
    fn stage_b_resting_window_snaps_fractional_origin_and_scale_for_crisp_1px_stripes() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use std::io::Write as _;
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use wayland_client::protocol::{
            wl_buffer::{self, WlBuffer},
            wl_shm::{self, Format as ShmFormat, WlShm},
            wl_shm_pool::{self, WlShmPool},
        };
        use wayland_protocols::wp::viewporter::client::{
            wp_viewport::{self, WpViewport},
            wp_viewporter::{self, WpViewporter},
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Default)]
        struct CrispClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            viewporter: Option<WpViewporter>,
        }
        impl Dispatch<WlRegistry, ()> for CrispClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_shm" => {
                            state.shm =
                                Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        "wp_viewporter" => {
                            state.viewporter = Some(registry.bind::<WpViewporter, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for CrispClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for CrispClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WpViewporter, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WpViewporter,
                _: wp_viewporter::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WpViewport, ()> for CrispClient {
            fn event(
                _: &mut Self,
                _: &WpViewport,
                _: wp_viewport::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        scene_host.set_ssd_negotiation(SsdNegotiationPolicy::new(
            kylver_ssd::SsdNegotiationMode::AllowCsd,
        ));

        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-scene-pixel-snap-test".to_owned(),
            Size::new(160, 100),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(crate::state::ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut eq = conn.new_event_queue::<CrispClient>();
        let qh = eq.handle();
        let mut cstate = CrispClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<CrispClient>,
                    cstate: &mut CrispClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let compositor = cstate.compositor.clone().expect("wl_compositor");
        let shm = cstate.shm.clone().expect("wl_shm");
        let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");
        let viewporter = cstate.viewporter.clone().expect("wp_viewporter");

        // Build a 1px alternating black/white vertical stripe buffer (63 x 40 physical texels;
        // 63 = round(50 * 1.25) = 63, and at 1.0x it's a 63x40 surface).
        let buf_w = 63_i32;
        let buf_h = 40_i32;
        let mut stripe_bytes = Vec::with_capacity((buf_w * buf_h * 4) as usize);
        for _y in 0..buf_h {
            for x in 0..buf_w {
                let v = if x % 2 == 0 { 255_u8 } else { 0_u8 };
                // Wayland ARGB8888 little-endian: [B, G, R, A]
                stripe_bytes.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let memfd = memfd_create(c"kylver-stripe-shm", MemfdFlags::CLOEXEC).expect("memfd");
        let mut pool_file = std::fs::File::from(memfd);
        pool_file.write_all(&stripe_bytes).expect("write stripes");
        let pool = shm.create_pool(pool_file.as_fd(), stripe_bytes.len() as i32, &qh, ());
        let buf = pool.create_buffer(0, buf_w, buf_h, buf_w * 4, ShmFormat::Argb8888, &qh, ());

        let surf = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        let viewport = viewporter.get_viewport(&surf, &qh, ());
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let win_id = state.core.window_order()[0];
        if let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) {
            with_states(tl.wl_surface(), |states| {
                if let Some(mutex) = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    && let Ok(mut data) = mutex.lock()
                {
                    data.current.decoration_mode = Some(
                        smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
                    );
                }
            });
        }

        // Case A: Scale 1.0, resting floating window at fractional `(12.37, 10.61)` -> must snap
        // to exact `(12, 11)` physical so every stripe column reads back exact 0 or 255 (no grey).
        state.dispatch(kylver_core::Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(12.37, 10.61, buf_w as f32, buf_h as f32),
        });
        for _ in 0..120 {
            state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        assert!(!state.reconciler.is_window_geometry_animating(win_id));

        let (tex_a, view_a) = create_offscreen_target(
            panel_host.context(),
            160,
            100,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let spec_a = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (160, 100));
        scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view_a,
                Some(&tex_a),
                wgpu::TextureFormat::Rgba8Unorm,
                spec_a,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render scale 1.0 fractional floating window");
        let rgba_a =
            readback_texture_rgba(panel_host.context(), &tex_a, 160, 100).expect("readback A");
        for i in 12..50_u32 {
            let px = pixel_at(&rgba_a, 160, 12 + i, 30);
            let expected = if i % 2 == 0 { 255_u8 } else { 0_u8 };
            assert_eq!(
                px[0], expected,
                "scale 1.0 snapped floating window stripe col {i} must stay razor-sharp (expected {expected}, got {px:?})"
            );
        }

        // Case B: Fractional scale 1.25 (`160x100` physical, `128x80` logical) with integer
        // logical origin `(10.0, 10.0)` -> physical `(12.5, 12.5)` unsnapped! With `wp_viewport`
        // destination `(50, 32)` (where `round(50 * 1.25) = 63` and `32 * 1.25 = 40`), snapping
        // origin to `(13, 13)` and sizing 1:1 to `63x40` physical must render razor-sharp stripes.
        viewport.set_destination(50, 32);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);
        if let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) {
            with_states(tl.wl_surface(), |states| {
                if let Some(mutex) = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    && let Ok(mut data) = mutex.lock()
                {
                    data.current.decoration_mode = Some(
                        smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
                    );
                }
            });
        }
        state.dispatch(kylver_core::Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(10.0, 10.0, 50.0, 32.0),
        });
        for _ in 0..120 {
            state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }

        let (tex_b, view_b) = create_offscreen_target(
            panel_host.context(),
            160,
            100,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let spec_b = OutputRenderTargetSpec {
            output_id: state.core.focused_output(),
            logical_rect: Rect::new(0.0, 0.0, 128.0, 80.0),
            physical_size: (160, 100),
            scale: 1.25,
            transform: OutputTransform::Normal,
            mirror_source: None,
            color_matrix: None,
        };
        scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view_b,
                Some(&tex_b),
                wgpu::TextureFormat::Rgba8Unorm,
                spec_b,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render scale 1.25 window");
        let rgba_b =
            readback_texture_rgba(panel_host.context(), &tex_b, 160, 100).expect("readback B");
        // Snapped origin: round(10.0 * 1.25) = 13. Check interior columns well away from rounded corners.
        for i in 12..50_u32 {
            let px = pixel_at(&rgba_b, 160, 13 + i, 32);
            let expected = if i % 2 == 0 { 255_u8 } else { 0_u8 };
            assert_eq!(
                px[0], expected,
                "scale 1.25 snapped window stripe col {i} must map 1:1 without linear blur (expected {expected}, got {px:?})"
            );
        }
    }

    #[test]
    fn stage_b_subsurfaces_clip_to_window_rounded_corners_without_rounding_interior_edges() {
        use rustix::fs::{MemfdFlags, memfd_create};
        use std::io::Write as _;
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;
        use wayland_client::protocol::{
            wl_buffer::{self, WlBuffer},
            wl_shm::{self, Format as ShmFormat, WlShm},
            wl_shm_pool::{self, WlShmPool},
            wl_subcompositor::{self, WlSubcompositor},
            wl_subsurface::{self, WlSubsurface},
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        #[derive(Default)]
        struct ClipSubClient {
            compositor: Option<WlCompositor>,
            subcompositor: Option<WlSubcompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
        }
        impl Dispatch<WlRegistry, ()> for ClipSubClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_subcompositor" => {
                            state.subcompositor = Some(registry.bind::<WlSubcompositor, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        "wl_shm" => {
                            state.shm =
                                Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<WlCompositor, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wayland_client::protocol::wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSubcompositor, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlSubcompositor,
                _: wl_subcompositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSubsurface, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlSubsurface,
                _: wl_subsurface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlSurface, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShm, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlShmPool, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<WlBuffer, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<XdgWmBase, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                xdg: &XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg.ack_configure(serial);
                }
            }
        }
        impl Dispatch<XdgToplevel, ()> for ClipSubClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        // AllowCsd gives DecorationStyle::None with 8px rounded content corners and no border
        // overlay masking the corners — directly matching the worst-case scenario in #150.
        scene_host.set_ssd_negotiation(SsdNegotiationPolicy::new(
            kylver_ssd::SsdNegotiationMode::AllowCsd,
        ));

        let out_w = 160_u32;
        let out_h = 120_u32;
        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-scene-subsurface-corner-clip".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        // Use solid dark-blue backdrop (`[10, 20, 200]`) so clipped corners are unmistakably distinct
        // from red/green/black surface pixels.
        let mut tokens = state.theme_store.snapshot().tokens.clone();
        tokens.surface.base = Rgba::from_rgb8(10, 20, 200);
        let _ = state.theme_store.replace(tokens);

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(crate::state::ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("client connection");
        let mut eq = conn.new_event_queue::<ClipSubClient>();
        let qh = eq.handle();
        let mut cstate = ClipSubClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<ClipSubClient>,
                    cstate: &mut ClipSubClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let compositor = cstate.compositor.clone().expect("wl_compositor");
        let subcompositor = cstate.subcompositor.clone().expect("wl_subcompositor");
        let shm = cstate.shm.clone().expect("wl_shm");
        let wm_base = cstate.wm_base.clone().expect("xdg_wm_base");

        let make_solid_buf = |w: i32, h: i32, bgra: [u8; 4]| {
            let mut bytes = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                bytes.extend_from_slice(&bgra);
            }
            let memfd = memfd_create(c"kylver-solid-sub", MemfdFlags::CLOEXEC).expect("memfd");
            let mut file = std::fs::File::from(memfd);
            file.write_all(&bytes).expect("write solid shm");
            let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, &qh, ());
            let buf = pool.create_buffer(0, w, h, w * 4, ShmFormat::Argb8888, &qh, ());
            (pool, buf)
        };

        // Root surface (black) at full window size 120x80, plus:
        // 1. Corner-reaching red subsurface (120x80 at offset (0, 0), placed above root)
        // 2. Interior green subsurface (40x30 at offset (40, 25), placed above corner subsurface)
        let (_root_pool, root_buf) = make_solid_buf(120, 80, [0, 0, 0, 255]);
        let (_red_pool, red_buf) = make_solid_buf(120, 80, [0, 0, 250, 255]);
        let (_green_pool, green_buf) = make_solid_buf(40, 30, [0, 240, 0, 255]);

        let root_wl = compositor.create_surface(&qh, ());
        let xdg = wm_base.get_xdg_surface(&root_wl, &qh, ());
        let _toplevel = xdg.get_toplevel(&qh, ());
        root_wl.attach(Some(&root_buf), 0, 0);
        root_wl.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let corner_wl = compositor.create_surface(&qh, ());
        let corner_sub = subcompositor.get_subsurface(&corner_wl, &root_wl, &qh, ());
        corner_sub.set_desync();
        corner_sub.place_above(&root_wl);
        corner_sub.set_position(0, 0);
        corner_wl.attach(Some(&red_buf), 0, 0);
        corner_wl.commit();

        let inner_wl = compositor.create_surface(&qh, ());
        let inner_sub = subcompositor.get_subsurface(&inner_wl, &root_wl, &qh, ());
        inner_sub.set_desync();
        inner_sub.place_above(&corner_wl);
        inner_sub.set_position(40, 25);
        inner_wl.attach(Some(&green_buf), 0, 0);
        inner_wl.commit();
        pump(&mut display, &mut state, &conn, &mut eq, &mut cstate);

        let win_id = state.core.window_order()[0];
        if let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) {
            with_states(tl.wl_surface(), |states| {
                if let Some(mutex) = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    && let Ok(mut data) = mutex.lock()
                {
                    data.current.decoration_mode = Some(
                        smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
                    );
                }
            });
        }
        state.dispatch(kylver_core::Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(20.0, 20.0, 120.0, 80.0),
        });
        for _ in 0..120 {
            state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }

        let (tex, view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (out_w, out_h));
        scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view,
                Some(&tex),
                wgpu::TextureFormat::Rgba8Unorm,
                spec,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render rounded window with subsurfaces");

        let rgba = readback_texture_rgba(panel_host.context(), &tex, out_w, out_h)
            .expect("readback rounded subsurface frame");

        // 1. All 4 outer corners of the 120x80 window at (20, 20) MUST show the blue backdrop
        //    instead of leaking the red corner-reaching subsurface!
        for &(cx, cy) in &[(20_u32, 20_u32), (139, 20), (20, 99), (139, 99)] {
            let px = pixel_at(&rgba, out_w, cx, cy);
            assert!(
                px[2] > 170 && px[0] < 40,
                "outer corner ({cx}, {cy}) must be clipped to blue backdrop, not red subsurface: got {px:?}"
            );
        }
        // 2. Interior of the red corner-reaching subsurface (well inside the 8px corner arc) is red.
        let red_inside = pixel_at(&rgba, out_w, 32, 32);
        assert!(
            red_inside[0] > 220 && red_inside[2] < 30,
            "interior of corner-reaching subsurface must remain bright red, got {red_inside:?}"
        );
        // 3. All 4 exact corner pixels of the interior green subsurface at (60..100, 45..75) MUST
        //    stay sharp bright green (NOT rounded at the subsurface's own corners!).
        for &(gx, gy) in &[(60_u32, 45_u32), (99, 45), (60, 74), (99, 74)] {
            let px = pixel_at(&rgba, out_w, gx, gy);
            assert!(
                px[1] > 210 && px[0] < 30,
                "interior subsurface corner ({gx}, {gy}) must stay sharp green, got {px:?}"
            );
        }

        // 4. Fullscreen window (`content_radius_px = 0.0`): corner-reaching red subsurface fills
        //    the top-left corner `(0, 0)` completely unrounded.
        state.dispatch(kylver_core::Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        for _ in 0..120 {
            state.reconciler.reconcile(&state.core, 1.0 / 60.0);
        }
        scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &view,
                Some(&tex),
                wgpu::TextureFormat::Rgba8Unorm,
                spec,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render fullscreen window with subsurface");
        let fs_rgba = readback_texture_rgba(panel_host.context(), &tex, out_w, out_h)
            .expect("readback fullscreen frame");
        let fs_corner = pixel_at(&fs_rgba, out_w, 0, 0);
        assert!(
            fs_corner[0] > 220 && fs_corner[2] < 30,
            "fullscreen subsurface corner (0, 0) must stay sharp red with radius 0, got {fs_corner:?}"
        );
    }

    #[test]
    fn top_left_resize_anchor_pins_root_subsurface_and_pad_strips_for_grow_shrink_and_csd() {
        let base_pose = WindowPose {
            rect: Rect::new(114.0, 35.0, 1222.0, 731.0),
            z_index: 10,
            decorations: kylver_core::DecorationStyle::FloatingTitlebar,
            ..WindowPose::default()
        };
        let content_rect = Rect::new(116.0, 67.0, 1218.0, 697.0);
        let stale_committed = Size::new(1068, 597);
        let resolved_root = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(1)),
            buffer_id: Some(ClientBufferId(1)),
            buffer_size: (1068, 597),
            surface_size: (1068, 597),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: true,
            held_buffer: None,
        };
        let resolved_sub = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(2)),
            buffer_id: Some(ClientBufferId(2)),
            buffer_size: (200, 100),
            surface_size: (200, 100),
            ..resolved_root.clone()
        };

        // 1. TOP_LEFT grow: stale 1068x597 buffer stays pinned to fixed bottom-right (1334, 764),
        //    subsurface shifts by (+150, +100) in lockstep, and pad strips fill left & top edges.
        let tl_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::TOP_LEFT);
        let tl_off = compute_resize_anchor_offset(content_rect, stale_committed, tl_anchor);
        assert_eq!(tl_off, (150.0, 100.0));

        let root_quad = build_root_surface_quad(
            &base_pose,
            content_rect,
            content_rect,
            8.0,
            &resolved_root,
            (0, 0).into(),
            tl_off,
            (1.0, 1.0),
            false,
        )
        .expect("TOP_LEFT root quad");
        assert_eq!(root_quad.pose.rect, Rect::new(266.0, 167.0, 1068.0, 597.0));
        assert_eq!(root_quad.uv_rect, Rect::new(0.0, 0.0, 1.0, 1.0));
        assert_eq!(
            root_quad.clip_rect,
            Some(RoundedClipRect::new(content_rect, 8.0))
        );

        let sub_quad = build_subsurface_quad(
            &base_pose,
            content_rect,
            content_rect,
            8.0,
            &resolved_sub,
            (20, 30).into(),
            (0, 0).into(),
            tl_off,
            (1.0, 1.0),
            false,
        )
        .expect("TOP_LEFT sub quad");
        assert_eq!(sub_quad.pose.rect, Rect::new(286.0, 197.0, 200.0, 100.0));
        assert_eq!(
            sub_quad.clip_rect,
            Some(RoundedClipRect::new(content_rect, 8.0))
        );

        let tl_strips = compute_logical_pad_strips(content_rect, stale_committed, tl_anchor);
        assert_eq!(
            tl_strips,
            [
                Some(Rect::new(116.0, 67.0, 150.0, 697.0)),
                Some(Rect::new(266.0, 67.0, 1068.0, 100.0)),
            ]
        );

        // 2. TOP_LEFT shrink: content_rect shrinks to (416, 267, 918, 497) while bottom-right
        //    stays at (1334, 764); left/top of stale buffer is cropped via UV shift and zero pad
        //    strips are emitted.
        let shrunk_content = Rect::new(416.0, 267.0, 918.0, 497.0);
        let shrink_off = compute_resize_anchor_offset(shrunk_content, stale_committed, tl_anchor);
        assert_eq!(shrink_off, (-150.0, -100.0));
        let shrunk_root = build_root_surface_quad(
            &base_pose,
            shrunk_content,
            shrunk_content,
            8.0,
            &resolved_root,
            (0, 0).into(),
            shrink_off,
            (1.0, 1.0),
            false,
        )
        .expect("TOP_LEFT shrunk root quad");
        assert_eq!(shrunk_root.pose.rect, shrunk_content);
        assert!((shrunk_root.uv_rect.x - 150.0 / 1068.0).abs() < 1e-5);
        assert!((shrunk_root.uv_rect.y - 100.0 / 597.0).abs() < 1e-5);
        assert!((shrunk_root.uv_rect.width - 918.0 / 1068.0).abs() < 1e-5);
        assert!((shrunk_root.uv_rect.height - 497.0 / 597.0).abs() < 1e-5);
        assert_eq!(
            compute_logical_pad_strips(shrunk_content, stale_committed, tl_anchor),
            [None, None]
        );

        // 3. TOP_LEFT grow with CSD shadow (`geo_offset = (20, 20)` on 1108x637 buffer):
        //    left/top 20px shadow is cropped before placement so it never bleeds into left/top pad.
        let resolved_csd = ResolvedSurfaceBuffer {
            buffer_size: (1108, 637),
            surface_size: (1108, 637),
            ..resolved_root.clone()
        };
        let csd_quad = build_root_surface_quad(
            &base_pose,
            content_rect,
            content_rect,
            0.0,
            &resolved_csd,
            (20, 20).into(),
            tl_off,
            (1.0, 1.0),
            false,
        )
        .expect("TOP_LEFT CSD root quad");
        assert_eq!(csd_quad.pose.rect, Rect::new(266.0, 167.0, 1068.0, 597.0));
        assert!((csd_quad.uv_rect.x - 20.0 / 1108.0).abs() < 1e-5);
        assert!((csd_quad.uv_rect.y - 20.0 / 637.0).abs() < 1e-5);
        assert!((csd_quad.uv_rect.width - 1068.0 / 1108.0).abs() < 1e-5);
        assert!((csd_quad.uv_rect.height - 597.0 / 637.0).abs() < 1e-5);

        // 4. TOP-only, LEFT-only, and BOTTOM_RIGHT pad strip placement.
        let top_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::TOP);
        assert_eq!(
            compute_logical_pad_strips(
                Rect::new(266.0, 67.0, 1068.0, 697.0),
                stale_committed,
                top_anchor
            ),
            [None, Some(Rect::new(266.0, 67.0, 1068.0, 100.0))]
        );
        let left_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::LEFT);
        assert_eq!(
            compute_logical_pad_strips(
                Rect::new(116.0, 167.0, 1218.0, 597.0),
                stale_committed,
                left_anchor
            ),
            [Some(Rect::new(116.0, 167.0, 150.0, 597.0)), None]
        );
        let br_anchor = ContentResizeAnchor::from_edges(kylver_core::ResizeEdges::BOTTOM_RIGHT);
        assert_eq!(
            compute_logical_pad_strips(content_rect, stale_committed, br_anchor),
            [
                Some(Rect::new(1184.0, 67.0, 150.0, 697.0)),
                Some(Rect::new(116.0, 664.0, 1068.0, 100.0)),
            ]
        );

        // 5. Once client commits matching 1218x697 buffer: quad fills content_rect with zero pads.
        let matched_committed = Size::new(1218, 697);
        let resolved_matched = ResolvedSurfaceBuffer {
            buffer_size: (1218, 697),
            surface_size: (1218, 697),
            ..resolved_root
        };
        let matched_off = compute_resize_anchor_offset(content_rect, matched_committed, tl_anchor);
        assert_eq!(matched_off, (0.0, 0.0));
        let matched_quad = build_root_surface_quad(
            &base_pose,
            content_rect,
            content_rect,
            8.0,
            &resolved_matched,
            (0, 0).into(),
            matched_off,
            (1.0, 1.0),
            false,
        )
        .expect("matched root quad");
        assert_eq!(matched_quad.pose.rect, content_rect);
        assert_eq!(
            compute_logical_pad_strips(content_rect, matched_committed, tl_anchor),
            [None, None]
        );
    }

    #[test]
    fn negative_subsurface_geo_offset_aligns_subsurface_and_root_without_overlap() {
        let pose = WindowPose {
            rect: Rect::new(100.0, 100.0, 300.0, 230.0),
            z_index: 1,
            decorations: kylver_core::DecorationStyle::None,
            ..WindowPose::default()
        };
        let content_rect = pose.rect;
        let root_buf = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(10)),
            buffer_id: Some(ClientBufferId(10)),
            buffer_size: (300, 200),
            surface_size: (300, 200),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: true,
            held_buffer: None,
        };
        let top_sub_buf = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(11)),
            buffer_id: Some(ClientBufferId(11)),
            buffer_size: (300, 30),
            surface_size: (300, 30),
            ..root_buf.clone()
        };
        // Valid subsurface at (0, -30) -> clamped geo_offset = (0, -30): subsurface fills y=100..130
        // and root fills y=130..330 with zero overlap and zero empty band.
        let sub_quad = build_subsurface_quad(
            &pose,
            content_rect,
            content_rect,
            0.0,
            &top_sub_buf,
            (0, -30).into(),
            (0, -30).into(),
            (0.0, 0.0),
            (1.0, 1.0),
            false,
        )
        .expect("subsurface quad");
        let root_quad = build_root_surface_quad(
            &pose,
            content_rect,
            content_rect,
            0.0,
            &root_buf,
            (0, -30).into(),
            (0.0, 0.0),
            (1.0, 1.0),
            false,
        )
        .expect("root quad");
        assert_eq!(sub_quad.pose.rect, Rect::new(100.0, 100.0, 300.0, 30.0));
        assert_eq!(root_quad.pose.rect, Rect::new(100.0, 130.0, 300.0, 200.0));
    }

    #[test]
    fn glassy_bar_blur_region_uses_visible_input_region_instead_of_shadow_bleed() {
        use kylver_protocol::shm_ring::PanelGlassSpec;
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            PanelLayer as ClientLayer, PanelRole as ClientRole,
        };
        use kylver_tokens::{SemanticTokens, ThemeStore};
        use smithay::reexports::wayland_server::Display;
        use wayland_client::protocol::wl_compositor::WlCompositor;

        let mut display: Display<KylverState> = Display::new().expect("display");
        let layouts_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let theme_store = ThemeStore::load_from_paths(None, None);
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-glassy-bar-blur-test".to_owned(),
            Size::new(1920, 1080),
            false,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            theme_store,
        )
        .expect("init KylverState");

        let (conn, mut queue, mut client) = connect_mock_shell(&mut display, &mut state);
        let qh = queue.handle();
        let compositor: WlCompositor = client.compositor.clone().expect("wl_compositor");
        let mgr = client.manager.clone().expect("kylver_shell_manager_v1");

        let surface = compositor.create_surface(&qh, ());
        let panel = mgr.create_panel(
            &surface,
            None,
            ClientRole::Bar,
            ClientLayer::Bar,
            "bar:DP-1".to_owned(),
            &qh,
            (),
        );
        panel.set_visible(1);

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<MockShellClient>,
                    client: &mut MockShellClient| {
            for _ in 0..3 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush");
                let _ = queue.dispatch_pending(client);
            }
        };

        let tokens = SemanticTokens::dark_default();
        let glass = PanelGlassSpec {
            blur_px: 16,
            opacity_u8: 184,
        };
        let out_size = (1920, 1080);

        // 1. Docked Glassy Top bar expanded with 46px downward shadow bleed (1920x76),
        //    with committed input_region strictly covering the visible bar strip (0, 0, 1920, 30).
        panel.set_geometry(0, 0, 1920, 76);
        let docked_region = compositor.create_region(&qh, ());
        docked_region.add(0, 0, 1920, 30);
        surface.set_input_region(Some(&docked_region));
        surface.commit();
        docked_region.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let docked_rec = state
            .shell
            .panels()
            .find(|p| p.panel_key == "bar:DP-1")
            .expect("docked bar record");
        let docked_spec = build_panel_draw_spec(docked_rec, glass, &tokens, out_size);
        // Full Rune surface quad stays 1920x76 so shadows render unclipped...
        assert_eq!(docked_spec.rect, Rect::new(0.0, 0.0, 1920.0, 76.0));
        // ...while frosted-glass backdrop blur is clipped strictly to the 1920x30 bar strip
        // with sharp (0.0) full-width docked corners!
        assert_eq!(
            docked_spec.blur_region.rect,
            Rect::new(0.0, 0.0, 1920.0, 30.0)
        );
        assert_eq!(docked_spec.blur_region.corner_radius_px, 0.0);
        assert!(docked_spec.blur_region.blur_px > 0);

        // 2. Floating Glassy Top bar whose bleed reaches full width (0, 0, 1920, 84),
        //    with committed input_region strictly covering the floating pill (10, 8, 1900, 30).
        panel.set_geometry(0, 0, 1920, 84);
        let float_region = compositor.create_region(&qh, ());
        float_region.add(10, 8, 1900, 30);
        surface.set_input_region(Some(&float_region));
        surface.commit();
        float_region.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let float_rec = state
            .shell
            .panels()
            .find(|p| p.panel_key == "bar:DP-1")
            .expect("floating bar record");
        let float_spec = build_panel_draw_spec(float_rec, glass, &tokens, out_size);
        assert_eq!(float_spec.rect, Rect::new(0.0, 0.0, 1920.0, 84.0));
        assert_eq!(
            float_spec.blur_region.rect,
            Rect::new(10.0, 8.0, 1900.0, 30.0)
        );
        assert!(
            float_spec.blur_region.corner_radius_px > 0.0,
            "floating Glassy bar with side bleed must preserve rounded blur corners, got {}",
            float_spec.blur_region.corner_radius_px
        );

        // 3. Clearing input_region back to None falls back cleanly to full panel geometry.
        panel.set_geometry(0, 0, 1920, 30);
        surface.set_input_region(None);
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let fallback_rec = state
            .shell
            .panels()
            .find(|p| p.panel_key == "bar:DP-1")
            .expect("fallback bar record");
        let fallback_spec = build_panel_draw_spec(fallback_rec, glass, &tokens, out_size);
        assert_eq!(
            fallback_spec.blur_region.rect,
            Rect::new(0.0, 0.0, 1920.0, 30.0)
        );
        assert_eq!(fallback_spec.blur_region.corner_radius_px, 0.0);
    }

    #[test]
    fn xwayland_native_buffers_draw_one_to_one_on_scaled_and_unscaled_outputs() {
        // Output B: 3840x2160 @ 1.5x (logical 2560x1440). Under XWaylandScaleMode::Native, the
        // fullscreen X11 buffer is 3840x2160 physical pixels and sync_single_surface divides
        // surface_size by (1.5, 1.5) -> (2560, 1440).
        let buf_b = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(1)),
            buffer_id: Some(ClientBufferId(1)),
            buffer_size: (3840, 2160),
            surface_size: (2560, 1440),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: true,
            held_buffer: None,
        };
        let (eff_w_b, eff_h_b, native_x_b, native_y_b) =
            resolve_surface_logical_draw_size(&buf_b, (1.5, 1.5), true);
        assert!(native_x_b && native_y_b);
        assert!((eff_w_b - 2560.0).abs() < 1e-3);
        assert!((eff_h_b - 1440.0).abs() < 1e-3);

        let content_b = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let pose_b = screen_pose(content_b, 1.0);
        let quad_b = build_root_surface_quad(
            &pose_b,
            content_b,
            content_b,
            0.0,
            &buf_b,
            (0, 0).into(),
            (0.0, 0.0),
            (1.5, 1.5),
            true,
        )
        .expect("4K XWayland quad");
        assert!((quad_b.pose.rect.width - 2560.0).abs() < 1e-3);
        assert!((quad_b.pose.rect.height - 1440.0).abs() < 1e-3);
        assert!((quad_b.uv_rect.width - 1.0).abs() < 1e-5);
        assert!((quad_b.uv_rect.height - 1.0).abs() < 1e-5);

        // Output A: 1600x900 @ 1.0x (logical 1600x900).
        let buf_a = ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(2)),
            buffer_id: Some(ClientBufferId(2)),
            buffer_size: (1600, 900),
            surface_size: (1600, 900),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: true,
            held_buffer: None,
        };
        let (eff_w_a, eff_h_a, native_x_a, native_y_a) =
            resolve_surface_logical_draw_size(&buf_a, (1.0, 1.0), true);
        assert!(native_x_a && native_y_a);
        assert!((eff_w_a - 1600.0).abs() < 1e-3);
        assert!((eff_h_a - 900.0).abs() < 1e-3);
    }

    #[test]
    fn stage_b_frosted_panel_backdrop_blur_dirty_region_cache_hits_misses_partial_eviction_and_transforms()
     {
        use std::io::{Seek as _, Write as _};
        use std::os::fd::AsFd as _;
        use std::path::Path;

        use kylver_core::OutputId;
        use kylver_tokens::ThemeStore;
        use rustix::fs::{MemfdFlags, memfd_create};
        use wayland_client::protocol::wl_shm::{Format as ShmFormat, WlShm};
        use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
        };

        #[derive(Default)]
        struct ShmWindowClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            configured: bool,
        }
        impl Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()> for ShmWindowClient {
            fn event(
                state: &mut Self,
                reg: &wayland_client::protocol::wl_registry::WlRegistry,
                event: wayland_client::protocol::wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wayland_client::protocol::wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<XdgWmBase, ()> for ShmWindowClient {
            fn event(
                _: &mut Self,
                wm: &XdgWmBase,
                event: wayland_protocols::xdg::shell::client::xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wayland_protocols::xdg::shell::client::xdg_wm_base::Event::Ping { serial } =
                    event
                {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<XdgSurface, ()> for ShmWindowClient {
            fn event(
                state: &mut Self,
                xdg: &XdgSurface,
                event: wayland_protocols::xdg::shell::client::xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wayland_protocols::xdg::shell::client::xdg_surface::Event::Configure {
                    serial,
                } = event
                {
                    xdg.ack_configure(serial);
                    state.configured = true;
                }
            }
        }
        delegate_noop!(ShmWindowClient: ignore WlCompositor);
        delegate_noop!(ShmWindowClient: ignore WlShm);
        delegate_noop!(ShmWindowClient: ignore wayland_client::protocol::wl_shm_pool::WlShmPool);
        delegate_noop!(ShmWindowClient: ignore wayland_client::protocol::wl_buffer::WlBuffer);
        delegate_noop!(ShmWindowClient: ignore wayland_client::protocol::wl_surface::WlSurface);
        delegate_noop!(ShmWindowClient: ignore XdgToplevel);

        let pump_client = |display: &mut Display<KylverState>,
                           state: &mut KylverState,
                           conn: &Connection,
                           eq: &mut wayland_client::EventQueue<ShmWindowClient>,
                           cstate: &mut ShmWindowClient| {
            for _ in 0..4 {
                conn.flush().expect("flush shm client connection");
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush");
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                eq.dispatch_pending(cstate)
                    .expect("dispatch client pending");
            }
        };

        let assert_pixels_close = |actual: &[u8], expected: &[u8], w: u32, h: u32, label: &str| {
            assert_eq!(
                actual.len(),
                expected.len(),
                "{label}: buffer length mismatch"
            );
            let mut max_diff = 0_u8;
            let mut worst = (0_u32, 0_u32, [0_u8; 4], [0_u8; 4]);
            for y in 0..h {
                for x in 0..w {
                    let a = pixel_at(actual, w, x, y);
                    let b = pixel_at(expected, w, x, y);
                    for c in 0..4 {
                        let d = a[c].abs_diff(b[c]);
                        if d > max_diff {
                            max_diff = d;
                            worst = (x, y, a, b);
                        }
                    }
                }
            }
            assert!(
                max_diff <= 1,
                "{label}: pixel diverged by {max_diff} LSB at ({}, {}): actual={:?} vs fresh_uncached={:?}",
                worst.0,
                worst.1,
                worst.2,
                worst.3,
            );
        };

        let out_w = 320_u32;
        let out_h = 240_u32;
        let mut display: Display<KylverState> = Display::new().expect("display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.frosted_glass = true;
        tokens.transparency.surface_opacity = 0.72;
        let theme_store = ThemeStore::new(tokens);
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-backdrop-cache-e2e".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            theme_store,
        )
        .expect("init KylverState");

        // Mount frosted top bar (`y = 0..24`, `blur_px = 12` -> logical halo reaches `y ≈ 43`).
        let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
        let shell_qh = shell_queue.handle();
        let _bar_panel = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &shell_conn,
            &shell_qh,
            &shell_client,
            MockPanelSpec {
                panel_key: "bar:DP-1",
                layer: PanelLayer::Bar,
                role: PanelRole::Bar,
                geom: (0, 0, out_w, 24),
                bg: Color {
                    r: 0.08,
                    g: 0.12,
                    b: 0.18,
                    a: 0.35,
                },
                label: "BAR",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 200,
                },
            },
        );

        // Connect a real Wayland `wl_shm` client window positioned initially DISJOINT from the
        // bar's blur halo (`y = 120..200`, well past `y = 43`).
        let (s_sock, c_sock) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        display
            .handle()
            .insert_client(s_sock, std::sync::Arc::new(ClientState::default()))
            .expect("insert wl_shm client");
        let w_conn = Connection::from_socket(c_sock).expect("client conn");
        let mut w_eq: wayland_client::EventQueue<ShmWindowClient> = w_conn.new_event_queue();
        let w_qh = w_eq.handle();
        let mut w_client = ShmWindowClient::default();
        let _reg = w_conn.display().get_registry(&w_qh, ());
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);

        let w_comp = w_client.compositor.clone().expect("wl_compositor");
        let w_shm = w_client.shm.clone().expect("wl_shm");
        let w_wm = w_client.wm_base.clone().expect("xdg_wm_base");

        let win_w = 140_i32;
        let win_h = 70_i32;
        let pixel_bytes_len = (win_w * win_h * 4) as usize;
        let make_argb_fill = |b: u8, g: u8, r: u8| -> Vec<u8> {
            let mut v = Vec::with_capacity(pixel_bytes_len);
            for _ in 0..(win_w * win_h) {
                v.extend_from_slice(&[b, g, r, 255]);
            }
            v
        };
        let memfd = memfd_create(c"kylver-cache-win-shm", MemfdFlags::CLOEXEC).expect("memfd");
        let mut pool_file = std::fs::File::from(memfd);
        pool_file
            .write_all(&make_argb_fill(20, 40, 230))
            .expect("write initial red");
        let pool = w_shm.create_pool(pool_file.as_fd(), pixel_bytes_len as i32, &w_qh, ());
        let buf_1 = pool.create_buffer(0, win_w, win_h, win_w * 4, ShmFormat::Argb8888, &w_qh, ());

        let win_surf = w_comp.create_surface(&w_qh, ());
        let win_xdg = w_wm.get_xdg_surface(&win_surf, &w_qh, ());
        let _win_toplevel = win_xdg.get_toplevel(&w_qh, ());
        // Initial empty commit per XDG-shell protocol so we receive and ack configure before
        // attaching buffers.
        win_surf.commit();
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);
        assert!(
            w_client.configured,
            "xdg_toplevel must receive initial configure"
        );

        win_surf.attach(Some(&buf_1), 0, 0);
        win_surf.damage_buffer(0, 0, win_w, win_h);
        win_surf.commit();
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);

        let win_id = state.core.window_order()[0];
        if let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) {
            with_states(tl.wl_surface(), |states| {
                if let Some(mutex) = states
                    .data_map
                    .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                    && let Ok(mut data) = mutex.lock()
                {
                    data.current.decoration_mode = Some(
                        smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
                    );
                }
            });
        }
        let place_window = |state: &mut KylverState, rect: Rect| {
            state.dispatch(Action::SetFloatingRect { id: win_id, rect });
            for _ in 0..180 {
                if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                    break;
                }
            }
        };
        place_window(
            &mut state,
            Rect::new(40.0, 130.0, win_w as f32, win_h as f32),
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        // Honor the test client's ClientSide decoration mode so its `wl_shm` content quad starts
        // at exact `pose.rect.y` (zero SSD titlebar inset) when testing halo-margin commits.
        scene_host.set_ssd_negotiation(SsdNegotiationPolicy::new(
            kylver_ssd::SsdNegotiationMode::AllowCsd,
        ));

        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let (non_sample_tex, non_sample_view) = create_offscreen_target(
            panel_host.context(),
            out_w,
            out_h,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );

        let render_and_read = |host: &mut StageBSceneHost,
                               state: &mut KylverState,
                               ph: &mut MemfdPanelHost,
                               tex: &wgpu::Texture,
                               view: &wgpu::TextureView| {
            // Keep the test window in ClientSide decoration mode across `xdg_surface::ack_configure`
            // commits so its `wl_shm` content quad starts at exact `pose.rect.y` (zero 30px SSD
            // titlebar inset) when testing blur-halo margin commits at `y = 32`.
            if let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) {
                with_states(tl.wl_surface(), |states| {
                    if let Some(mutex) = states
                        .data_map
                        .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>(
                    ) && let Ok(mut data) = mutex.lock()
                    {
                        data.current.decoration_mode = Some(
                            smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
                        );
                    }
                });
            }
            let report = host
                .render_frame_into_view(
                    state,
                    ph,
                    view,
                    Some(tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render Stage B frame");
            let rgba = readback_texture_rgba(ph.context(), tex, out_w, out_h).expect("readback");
            (report, rgba)
        };

        // --- 1. Cold frame (cache MISS): executes blur passes and populates cache ---
        let (r_cold, _) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(r_cold.blur_stats.blur_passes_executed, 2);
        assert_eq!(r_cold.blur_stats.backdrop_cache_misses, 1);
        assert_eq!(r_cold.blur_stats.backdrop_cache_hits, 0);
        assert_eq!(r_cold.scene_passes_encoded, 2);
        assert_eq!(scene_host.backdrop_blur.cached_backdrop_count(), 1);

        // --- 2. Disjoint window commits NEW pixels AND moves outside bar halo (`y = 110..180`) ---
        // Must be a CACHE HIT with 0 blur passes, 1 single SceneCompositor pass, AND zero
        // intermediate blur target even on a non-sampleable target texture!
        pool_file.rewind().expect("rewind shm");
        pool_file
            .write_all(&make_argb_fill(230, 220, 20))
            .expect("write bright cyan");
        win_surf.attach(Some(&buf_1), 0, 0);
        win_surf.damage_buffer(0, 0, win_w, win_h);
        win_surf.commit();
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);
        place_window(
            &mut state,
            Rect::new(90.0, 110.0, win_w as f32, win_h as f32),
        );

        let (r_hit, rgba_hit) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &non_sample_tex,
            &non_sample_view,
        );
        assert_eq!(
            r_hit.blur_stats.blur_passes_executed, 0,
            "disjoint window commit+move must execute ZERO blur passes"
        );
        assert_eq!(r_hit.blur_stats.backdrop_cache_hits, 1);
        assert_eq!(r_hit.blur_stats.backdrop_cache_misses, 0);
        assert_eq!(
            r_hit.scene_passes_encoded, 1,
            "all-clean cached backdrop must keep SceneCompositor in ONE single pass"
        );
        assert!(
            !r_hit.used_intermediate_blur_target,
            "all-clean cached backdrop must skip intermediate blur target even without TEXTURE_BINDING"
        );

        // Compare against fresh invalidated uncached render of exact same state!
        scene_host.backdrop_blur.invalidate();
        let (r_ref_disjoint, rgba_ref_disjoint) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(r_ref_disjoint.blur_stats.backdrop_cache_misses, 1);
        assert_pixels_close(
            &rgba_hit,
            &rgba_ref_disjoint,
            out_w,
            out_h,
            "disjoint_window_cache_hit_vs_uncached",
        );

        // --- 3. Window moves into bar's BLUR HALO margin (`y = 32`, strictly OUTSIDE bar rect
        //        `0..24`, strictly INSIDE bar halo `0..43`!) -> MUST MISS and update blur! ---
        place_window(
            &mut state,
            Rect::new(40.0, 32.0, win_w as f32, win_h as f32),
        );
        let (r_halo_move, rgba_halo_move) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(
            r_halo_move.blur_stats.backdrop_cache_misses, 1,
            "window entering blur halo margin outside panel rect must invalidate cache"
        );
        assert_eq!(r_halo_move.blur_stats.blur_passes_executed, 2);

        // Now keep window at `y = 32` inside the halo and commit bright green pixels -> MUST MISS!
        pool_file.rewind().expect("rewind shm");
        pool_file
            .write_all(&make_argb_fill(20, 245, 30))
            .expect("write bright green");
        win_surf.attach(Some(&buf_1), 0, 0);
        win_surf.damage_buffer(0, 0, win_w, win_h);
        win_surf.commit();
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);

        let (r_halo_commit, rgba_halo_commit) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(
            r_halo_commit.blur_stats.backdrop_cache_misses, 1,
            "commit inside blur halo margin must invalidate cache"
        );
        assert_eq!(r_halo_commit.blur_stats.blur_passes_executed, 2);
        assert_ne!(
            rgba_halo_move, rgba_halo_commit,
            "halo commit must visually update blurred bar edge"
        );

        // Theme base color change must ALSO invalidate cache cleanly!
        let mut updated_tokens = state.theme_store.snapshot().tokens.clone();
        updated_tokens.surface.base = kylver_tokens::Rgba {
            r: 0.75,
            g: 0.15,
            b: 0.55,
            a: 1.0,
        };
        let _ = state.theme_store.replace(updated_tokens);
        let (r_theme, rgba_theme) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(
            r_theme.blur_stats.backdrop_cache_misses, 1,
            "theme clear-color change must invalidate frosted bar cache"
        );
        scene_host.backdrop_blur.invalidate();
        let (_, rgba_theme_ref) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_pixels_close(
            &rgba_theme,
            &rgba_theme_ref,
            out_w,
            out_h,
            "theme_change_cache_miss_vs_fresh",
        );

        // --- 4. Partial hit: TWO frosted panels (top bar CLEAN, floating Top panel DIRTY) ---
        // Move window back to `y = 120..190` (disjoint from top bar, intersecting floating panel).
        place_window(
            &mut state,
            Rect::new(40.0, 120.0, win_w as f32, win_h as f32),
        );
        let floating_panel = mount_mock_shell_panel(
            &mut display,
            &mut state,
            &shell_conn,
            &shell_qh,
            &shell_client,
            MockPanelSpec {
                panel_key: "quick-settings",
                layer: PanelLayer::Top,
                role: PanelRole::Panel,
                geom: (80, 110, 140, 80),
                bg: Color {
                    r: 0.12,
                    g: 0.16,
                    b: 0.24,
                    a: 0.40,
                },
                label: "QS",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 210,
                },
            },
        );
        // Warm both panels' caches.
        let (r_warm_both, _) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(r_warm_both.blur_stats.backdrop_cache_misses, 2);
        assert_eq!(scene_host.backdrop_blur.cached_backdrop_count(), 2);

        // Now commit bright magenta pixels into the window at `y = 120..190`:
        // - Top bar (`y = 0..24`, halo `0..43`) is CLEAN -> CACHE HIT!
        // - Floating panel (`y = 110..190`) intersects window -> CACHE MISS (re-blurs)!
        pool_file.rewind().expect("rewind shm");
        pool_file
            .write_all(&make_argb_fill(230, 30, 240))
            .expect("write bright magenta");
        win_surf.attach(Some(&buf_1), 0, 0);
        win_surf.damage_buffer(0, 0, win_w, win_h);
        win_surf.commit();
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);

        let (r_partial, rgba_partial) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(
            r_partial.blur_stats.backdrop_cache_hits, 1,
            "clean top bar must hit cache while dirty floating panel re-blurs"
        );
        assert_eq!(
            r_partial.blur_stats.backdrop_cache_misses, 1,
            "dirty floating panel must miss cache"
        );
        assert_eq!(
            r_partial.blur_stats.blur_passes_executed, 2,
            "only the dirty panel should run 2 blur passes"
        );
        assert_eq!(
            r_partial.scene_passes_encoded, 2,
            "only one split pass needed for the single dirty panel"
        );

        scene_host.backdrop_blur.invalidate();
        let (_, rgba_partial_ref) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_pixels_close(
            &rgba_partial,
            &rgba_partial_ref,
            out_w,
            out_h,
            "partial_hit_two_panels_vs_fresh",
        );

        // --- 5a. Hiding the floating panel evicts its cached backdrop texture cleanly (no leak) ---
        floating_panel._panel.set_visible(0);
        let _ = shell_conn.flush();
        display.dispatch_clients(&mut state).expect("dispatch hide");
        display.flush_clients().expect("flush hide");

        let (r_after_hide, _) = render_and_read(
            &mut scene_host,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
        );
        assert_eq!(
            scene_host.backdrop_blur.cached_backdrop_count(),
            1,
            "hidden floating panel must be evicted from BackdropBlurPipeline cache"
        );
        assert_eq!(r_after_hide.blur_stats.backdrop_cache_hits, 1);
        assert_eq!(r_after_hide.blur_stats.blur_passes_executed, 0);
        assert_eq!(r_after_hide.scene_passes_encoded, 1);

        // --- 5b. Rotated (`Rotate90`) + fractional-scale (`1.5x`) output hits cache on disjoint
        //         commit in 1 single pass AND matches fresh uncached pixels! ---
        let rot_phys = (360_u32, 480_u32); // swapped 320x240 @ 1.5x
        let rot_spec = OutputRenderTargetSpec {
            output_id: OutputId(7),
            logical_rect: Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
            physical_size: rot_phys,
            scale: 1.5,
            transform: OutputTransform::Rotate90,
            mirror_source: None,
            color_matrix: None,
        };
        let (rot_tex, rot_view) = create_offscreen_target(
            panel_host.context(),
            rot_phys.0,
            rot_phys.1,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let r_rot_cold = scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &rot_view,
                Some(&rot_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                rot_spec,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render rotated cold");
        assert_eq!(r_rot_cold.blur_stats.backdrop_cache_misses, 1);

        // Disjoint window commit under Rotate90 @ 1.5x -> cache HIT, 1 single pass!
        pool_file.rewind().expect("rewind shm");
        pool_file
            .write_all(&make_argb_fill(25, 190, 250))
            .expect("write bright orange");
        win_surf.attach(Some(&buf_1), 0, 0);
        win_surf.damage_buffer(0, 0, win_w, win_h);
        win_surf.commit();
        pump_client(&mut display, &mut state, &w_conn, &mut w_eq, &mut w_client);

        let r_rot_hit = scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &rot_view,
                Some(&rot_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                rot_spec,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render rotated hit");
        assert_eq!(r_rot_hit.blur_stats.backdrop_cache_hits, 1);
        assert_eq!(r_rot_hit.blur_stats.blur_passes_executed, 0);
        assert_eq!(r_rot_hit.scene_passes_encoded, 1);
        let rgba_rot_hit =
            readback_texture_rgba(panel_host.context(), &rot_tex, rot_phys.0, rot_phys.1)
                .expect("readback rotated hit");

        scene_host.backdrop_blur.invalidate();
        let r_rot_ref = scene_host
            .render_output_frame_into_view(
                &mut state,
                &mut panel_host,
                &rot_view,
                Some(&rot_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                rot_spec,
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect("render rotated fresh ref");
        assert_eq!(r_rot_ref.blur_stats.backdrop_cache_misses, 1);
        let rgba_rot_ref =
            readback_texture_rgba(panel_host.context(), &rot_tex, rot_phys.0, rot_phys.1)
                .expect("readback rotated ref");
        assert_pixels_close(
            &rgba_rot_hit,
            &rgba_rot_ref,
            rot_phys.0,
            rot_phys.1,
            "rotate90_1_5x_cached_hit_vs_fresh",
        );

        drop((
            floating_panel,
            _bar_panel,
            shell_conn,
            shell_queue,
            shell_client,
            _win_toplevel,
            win_xdg,
            win_surf,
            buf_1,
            pool,
            pool_file,
            w_conn,
            w_eq,
            w_client,
            display,
        ));
    }

    #[test]
    fn stage_b_damage_hook_partial_compositing_matches_full_frame_for_client_damage_buffer() {
        use std::io::{Seek as _, SeekFrom, Write as _};
        use std::os::fd::AsFd as _;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_gpu::readback_texture_rgba;
        use wayland_client::{
            Connection, Dispatch, EventQueue, QueueHandle,
            protocol::{wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        use super::{
            OutputDamageTracker, OutputFrameDamagePlan, OutputRenderTargetSpec, StageBDamageHook,
            StageBRenderOptions, StageBScanoutSubmission, StageBSceneHost,
        };
        use crate::state::ClientState;

        #[derive(Default)]
        struct DamageClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            configured: bool,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for DamageClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for DamageClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for DamageClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for DamageClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for DamageClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for DamageClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for DamageClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for DamageClient {
            fn event(
                state: &mut Self,
                xdg: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    xdg.ack_configure(serial);
                    state.configured = true;
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for DamageClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut EventQueue<DamageClient>,
                    client: &mut DamageClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch clients");
                display.flush_clients().expect("flush clients");
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        let (out_w, out_h) = (200_u32, 160_u32);
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-damage-hook-test".to_owned(),
            Size::new(out_w as i32, out_h as i32),
            true,
            None,
            None,
            None,
            kylver_tokens::ThemeStore::new(SemanticTokens::dark_default()),
        )
        .expect("init state");
        state.headless_mode = true;

        let (server_sock, client_sock) = UnixStream::pair().expect("pair");
        let _sc = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let mut queue = conn.new_event_queue::<DamageClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = DamageClient::default();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let comp = client.compositor.as_ref().expect("compositor").clone();
        let shm = client.shm.as_ref().expect("wl_shm").clone();
        let wm = client.wm_base.as_ref().expect("xdg_wm_base").clone();

        let surf = comp.create_surface(&qh, ());
        let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.configured);

        let (buf_w, buf_h) = (out_w as i32, out_h as i32);
        let stride = buf_w * 4;
        let buf_bytes = (stride * buf_h) as usize;
        let mut pixels = vec![0_u8; buf_bytes];
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = [200, 40, 20, 255]; // BGRA blue-ish base
        }
        let mut shm_file = tempfile::tempfile().expect("shm tempfile");
        shm_file.write_all(&pixels).expect("write shm");
        shm_file.flush().expect("flush shm");
        let pool = shm.create_pool(shm_file.as_fd(), buf_bytes as i32, &qh, ());
        let buffer = pool.create_buffer(0, buf_w, buf_h, stride, wl_shm::Format::Xrgb8888, &qh, ());

        surf.attach(Some(&buffer), 0, 0);
        surf.damage_buffer(0, 0, buf_w, buf_h);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        // Settle spring animations deterministically so steady-state partial compositing is eligible.
        for _ in 0..240 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }
        assert!(
            !state.reconciler.is_animating(),
            "springs must be settled before steady-state partial compositing"
        );

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        let focused = state.core.focused_output();
        let format = wgpu::TextureFormat::Rgba8Unorm;

        let make_target = |label: &str| {
            let tex = panel_host
                .context()
                .device()
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: out_w,
                        height: out_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };

        let (slot_a_tex, slot_a_view) = make_target("stageb-slot-a");
        let (slot_b_tex, slot_b_view) = make_target("stageb-slot-b");
        let (ref_tex, ref_view) = make_target("stageb-ref");

        let mut tracker = OutputDamageTracker::new();
        let spec = OutputRenderTargetSpec::unscaled(focused, (out_w, out_h));
        let opts = StageBRenderOptions {
            include_cursor: false,
            ..StageBRenderOptions::display()
        };

        // Frame 1 -> slot A (age 0, full render).
        let mut plan1: Option<OutputFrameDamagePlan> = None;
        let _r1 = host
            .render_output_frame_into_view_with_scanout(
                &mut state,
                &mut panel_host,
                &slot_a_view,
                Some(&slot_a_tex),
                format,
                spec,
                opts,
                StageBScanoutSubmission {
                    damage: Some(StageBDamageHook {
                        tracker: &tracker,
                        slot_key: 1,
                        plan_out: &mut plan1,
                    }),
                    ..StageBScanoutSubmission::default()
                },
            )
            .expect("render frame 1");
        let plan1 = plan1.expect("plan1");
        assert_eq!(plan1.buffer_age, 0);
        assert_eq!(plan1.scanout_damage_clips, None);
        assert_eq!(plan1.render_damage_rects, None);
        tracker.commit(plan1.pending_commit);

        // Frame 2 -> slot B (age 0): paint a green 20x20 patch at (24, 24) with damage_buffer.
        for y in 24..44_usize {
            for x in 24..44_usize {
                let p = y * (stride as usize) + x * 4;
                pixels[p..p + 4].copy_from_slice(&[20, 230, 30, 255]);
            }
        }
        shm_file.seek(SeekFrom::Start(0)).expect("seek");
        shm_file.write_all(&pixels).expect("write f2");
        shm_file.flush().expect("flush f2");
        surf.attach(Some(&buffer), 0, 0);
        surf.damage_buffer(24, 24, 20, 20);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let mut plan2: Option<OutputFrameDamagePlan> = None;
        let _r2 = host
            .render_output_frame_into_view_with_scanout(
                &mut state,
                &mut panel_host,
                &slot_b_view,
                Some(&slot_b_tex),
                format,
                spec,
                opts,
                StageBScanoutSubmission {
                    damage: Some(StageBDamageHook {
                        tracker: &tracker,
                        slot_key: 2,
                        plan_out: &mut plan2,
                    }),
                    ..StageBScanoutSubmission::default()
                },
            )
            .expect("render frame 2");
        let plan2 = plan2.expect("plan2");
        assert_eq!(plan2.buffer_age, 0);
        assert!(
            plan2
                .scanout_damage_clips
                .as_ref()
                .is_some_and(|c| c.len() == 1 && c[0].width < out_w && c[0].height < out_h),
            "Frame 2 scanout clips must be strictly partial, got {:?}",
            plan2.scanout_damage_clips
        );
        assert_eq!(plan2.render_damage_rects, None);
        tracker.commit(plan2.pending_commit);

        // Frame 3 -> slot A (age 2!): paint a red 16x16 patch at (120, 90) with damage_buffer.
        for y in 90..106_usize {
            for x in 120..136_usize {
                let p = y * (stride as usize) + x * 4;
                pixels[p..p + 4].copy_from_slice(&[10, 20, 240, 255]);
            }
        }
        shm_file.seek(SeekFrom::Start(0)).expect("seek");
        shm_file.write_all(&pixels).expect("write f3");
        shm_file.flush().expect("flush f3");
        surf.attach(Some(&buffer), 0, 0);
        surf.damage_buffer(120, 90, 16, 16);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let mut plan3: Option<OutputFrameDamagePlan> = None;
        let r3 = host
            .render_output_frame_into_view_with_scanout(
                &mut state,
                &mut panel_host,
                &slot_a_view,
                Some(&slot_a_tex),
                format,
                spec,
                opts,
                StageBScanoutSubmission {
                    damage: Some(StageBDamageHook {
                        tracker: &tracker,
                        slot_key: 1,
                        plan_out: &mut plan3,
                    }),
                    ..StageBScanoutSubmission::default()
                },
            )
            .expect("render frame 3");
        let plan3 = plan3.expect("plan3");
        assert_eq!(plan3.buffer_age, 2);
        assert_eq!(
            plan3.scanout_damage_clips.as_ref().map(Vec::len),
            Some(1),
            "scanout FB_DAMAGE_CLIPS must carry ONLY Frame 3's single patch"
        );
        assert_eq!(
            plan3.render_damage_rects.as_ref().map(Vec::len),
            Some(2),
            "age-2 render damage must union BOTH Frame 2's and Frame 3's disjoint patches"
        );
        assert_eq!(r3.compositor_stats.partial_passes_last_frame, 1);
        assert_eq!(r3.compositor_stats.scissor_rects_last_frame, 2);
        tracker.commit(plan3.pending_commit);

        // Full-frame reference render of Frame 3 (no damage hook -> LoadOp::Clear full pass).
        let _r_ref = host
            .render_output_frame_into_view_with_scanout(
                &mut state,
                &mut panel_host,
                &ref_view,
                Some(&ref_tex),
                format,
                spec,
                opts,
                StageBScanoutSubmission::default(),
            )
            .expect("render full-frame reference");

        let partial_rgba = readback_texture_rgba(panel_host.context(), &slot_a_tex, out_w, out_h)
            .expect("readback partial slot A");
        let ref_rgba = readback_texture_rgba(panel_host.context(), &ref_tex, out_w, out_h)
            .expect("readback ref");
        assert_eq!(
            partial_rgba, ref_rgba,
            "end-to-end Stage B age-2 partial compositing must match full-frame compositing bit-for-bit"
        );
    }
}
