// SPDX-License-Identifier: MIT

//! Public and internal data types, constants, and submission contracts for [`super::StageBSceneHost`].

use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    time::{Duration, Instant},
};

use kylver_core::{OutputId, Rect, Size, WindowId};
use kylver_gpu::{
    AcquireSyncHandle, BlurPassStats, ClientBufferId, DecorationSurfaceId, ExplicitSyncPool,
    OutputTargetEncoding, OutputTransform, ReleaseSyncHandle, ScanoutSlot, SceneCompositorStats,
    SceneTextureKey,
};
use kylver_ssd::RenderMode;
use smithay::{
    backend::renderer::utils::{Buffer as RendererBuffer, CommitCounter},
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
};

use crate::{
    backend::damage::{OutputDamageTracker, OutputFrameDamagePlan},
    color_management::{SurfaceColorDescription, SurfaceColorRepresentation},
};

/// Duration of the Niri-style ease-out crossfade when a client commits a newly resized frame.
pub const RESIZE_CROSSFADE_DURATION: Duration = Duration::from_millis(120);

/// Software pointer cursor sprite width in pixels.
pub const CURSOR_WIDTH: i32 = 16;
/// Software pointer cursor sprite height in pixels.
pub const CURSOR_HEIGHT: i32 = 22;

/// Reserved [`ClientBufferId`] for the software pointer arrow uploaded once into
/// [`kylver_gpu::ShmTextureCache`]. Client buffer IDs wrap before `u64::MAX - 16`.
pub(super) const SOFTWARE_CURSOR_BUFFER_ID: ClientBufferId = ClientBufferId(u64::MAX);

/// External texture ID reserved for the intermediate backdrop-blur render target when the output
/// target texture lacks [`wgpu::TextureUsages::TEXTURE_BINDING`].
pub(super) const INTERMEDIATE_SCENE_VIEW_ID: u64 = 1;

/// External texture ID reserved for the frozen-frame screenshot backdrop texture displayed beneath
/// `capture-overlay` while screenshot capture is active.
pub(super) const FROZEN_CAPTURE_VIEW_ID: u64 = 2;

/// Reserved [`kylver_gpu::BackdropBlurPipeline`] source ID for `StageBSceneHost`'s internal pooled
/// intermediate blur target. Caller-supplied [`StageBRenderOptions::target_source_key`] values
/// with `source_id == BLUR_INTERMEDIATE_SOURCE_ID` (`u64::MAX`) are filtered out to prevent any
/// bind-group namespace collision.
pub(super) const BLUR_INTERMEDIATE_SOURCE_ID: u64 = u64::MAX;

/// Reserved [`kylver_gpu::BackdropBlurPipeline`] source ID for persistent linear BT.2020
/// `Rgba16Float` HDR scene targets (`slot.hdr_scene_target`, nested simulated HDR target, or
/// internal `Rgba16Float` intermediate). Filtered out of caller-supplied `target_source_key`s.
pub(super) const BLUR_HDR_SCENE_SOURCE_ID: u64 = u64::MAX - 1;

/// High-bit namespace separating Tier-2 floating window backdrop cache keys from shell panel IDs.
pub(super) const WINDOW_BACKDROP_ID_BIT: u64 = 1_u64 << 63;

#[must_use]
pub(super) const fn window_backdrop_panel_id(win_id: WindowId) -> u64 {
    WINDOW_BACKDROP_ID_BIT | win_id.0
}

/// Semi-transparent backdrop scrim rendered behind managed windows while overview mode is active.
pub(super) const OVERVIEW_SCRIM_COLOR: [f32; 4] = [0.03, 0.04, 0.06, 0.38];

/// Subtle dim scrim rendered over a parent window that currently has an active `xdg_dialog_v1`
/// modal child raised above it.
pub(super) const MODAL_PARENT_SCRIM_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 0.25];

/// Peak alpha for the brief compositor visual bell flash overlay.
pub(super) const VISUAL_BELL_FLASH_MAX_ALPHA: f32 = 0.08;

/// Vertical top margin (px) below the top bar for the overview live-filter bar pill.
pub(super) const OVERVIEW_FILTER_BAR_TOP_MARGIN: i32 = 16;

/// Vertical bottom margin (px) above the output bottom edge for the fixed overview target strip.
pub(super) const OVERVIEW_TARGET_STRIP_BOTTOM_MARGIN: i32 = 8;

/// Alpha for scroll-drag drop-zone preview highlights.
pub(super) const DROP_PREVIEW_ALPHA: f32 = 0.22;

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
    /// [`kylver_gpu::BackdropBlurPipeline::encode_region_backdrop_cached`] to reuse its source
    /// `BindGroup` across steady-state frames with zero allocations.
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
/// matrix passed to [`super::StageBSceneHost::render_output_frame_into_view`].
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
    /// Final output encoding strategy (`SdrSrgb` for SDR outputs, `HdrPqScanout` /
    /// `HdrLinearBt2020` / `SdrDirectBypass` for HDR paths).
    pub target_encoding: OutputTargetEncoding,
    /// When `true` alongside [`OutputTargetEncoding::HdrPqScanout`], swaps red and blue channels
    /// during final PQ encode (for `XR30` / `AR30` scanout slots).
    pub hdr_swap_rb: bool,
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
            target_encoding: OutputTargetEncoding::SdrSrgb,
            hdr_swap_rb: false,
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
        let has_valid_logical = self.logical_rect.width.is_finite()
            && self.logical_rect.width > 0.0
            && self.logical_rect.height.is_finite()
            && self.logical_rect.height > 0.0;
        if has_valid_logical {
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

fn sanitize_positive_extent(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

/// Computes an aspect-preserving letterbox/pillarbox destination viewport mapping a source output
/// of logical dimensions `source_logical` onto a mirror target of logical dimensions
/// `target_logical`.
#[must_use]
pub fn compute_mirror_letterbox_viewport(
    source_logical: [f32; 2],
    target_logical: [f32; 2],
) -> MirrorLetterboxTransform {
    let sw = sanitize_positive_extent(source_logical[0], 1.0);
    let sh = sanitize_positive_extent(source_logical[1], 1.0);
    let tw = sanitize_positive_extent(target_logical[0], sw);
    let th = sanitize_positive_extent(target_logical[1], sh);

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

/// Per-frame telemetry returned by [`super::StageBSceneHost::render_frame_into_view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageBFrameReport {
    /// Number of dirty out-of-process `kylver-shell` panels rasterized in this frame.
    pub dirty_panels_encoded: usize,
    /// Number of [`kylver_gpu::SceneCompositor::encode_pass`] render passes encoded into the command encoder.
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

/// Explicit-sync wait/signal semaphore batch attached directly to [`super::StageBSceneHost`]'s single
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
/// merged into a single [`super::StageBSceneHost`] frame submission (at most `3` `CommandEncoder`s and
/// `1` `vkQueueSubmit`).
#[derive(Default)]
pub struct StageBScanoutSubmission<'a> {
    pub contents: Option<&'a mut crate::presentation::FrameContents>,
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
pub(super) enum StageBSubmitHooks<'a> {
    CommandBuffers {
        pre: Option<wgpu::CommandBuffer>,
        post: Option<wgpu::CommandBuffer>,
    },
    Scanout(StageBScanoutSubmission<'a>),
}

/// Resolved GPU texture metadata for a single committed Wayland surface after
/// [`super::StageBSceneHost::sync_surface_buffers`].
#[derive(Debug, Clone)]
pub struct ResolvedSurfaceBuffer {
    /// Texture lookup key in [`kylver_gpu::SceneCompositor`]'s caches.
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
    /// Full-precision RGBA components for `wp_single_pixel_buffer_v1` buffers so HDR scenes
    /// bypass 8-bit `SinglePixelTextureCache` quantization and damage hashing detects changes
    /// within the same 8-bit bucket.
    pub(super) single_pixel_u32: Option<[u32; 4]>,
    /// Retained Smithay `Buffer` (`Arc<InnerBuffer>`) handle for zero-copy DMA-BUF surfaces so
    /// resize crossfades keep the previous DMA-BUF alive (delaying `wl_buffer::release`) until the
    /// fade expires.
    pub(super) held_buffer: Option<RendererBuffer>,
}

/// Snapshot of synchronized client surface textures produced by
/// [`super::StageBSceneHost::sync_surface_buffers`].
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

#[derive(Debug, Clone)]
pub(super) struct StageBWindowSnapshot {
    pub(super) commit: Option<CommitCounter>,
    pub(super) committed_size: Size,
    pub(super) texture_key: SceneTextureKey,
    pub(super) surface_size: (i32, i32),
    pub(super) src_uv: Rect,
    pub(super) geo_offset: Point<i32, Logical>,
    pub(super) color_desc: Option<SurfaceColorDescription>,
    pub(super) color_repr: SurfaceColorRepresentation,
    pub(super) is_10bit_buffer: bool,
    pub(super) held_buffer: Option<RendererBuffer>,
}

#[derive(Debug, Clone)]
pub(super) struct StageBResizeCrossfade {
    pub(super) old_texture_key: SceneTextureKey,
    pub(super) old_surface_size: (i32, i32),
    pub(super) old_src_uv: Rect,
    pub(super) old_geo_offset: Point<i32, Logical>,
    pub(super) old_color_desc: Option<SurfaceColorDescription>,
    pub(super) old_color_repr: SurfaceColorRepresentation,
    pub(super) old_is_10bit_buffer: bool,
    pub(super) _held_buffer: Option<RendererBuffer>,
    pub(super) started_at: Instant,
    pub(super) duration: Duration,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ActiveCrossfadeDraw {
    pub(super) texture_key: SceneTextureKey,
    pub(super) surface_size: (i32, i32),
    pub(super) src_uv: Rect,
    pub(super) geo_offset: Point<i32, Logical>,
    pub(super) color_desc: Option<SurfaceColorDescription>,
    pub(super) color_repr: SurfaceColorRepresentation,
    pub(super) is_10bit_buffer: bool,
    pub(super) alpha: f32,
}

#[derive(Debug, Clone)]
pub(super) struct PendingSsdDraw {
    pub(super) window_id: WindowId,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) content_revision: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WindowDecorationPlan {
    pub(super) client_radii: [f32; 4],
    pub(super) underlay: Option<(DecorationSurfaceId, RenderMode, u32, u32)>,
    pub(super) overlay: Option<(DecorationSurfaceId, RenderMode, u32, u32)>,
    pub(super) label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) tab_indicator: Option<(DecorationSurfaceId, i32, i32, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverviewSectionRenderPlan {
    pub(super) header: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) empty_hint: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverviewCardRenderPlan {
    pub(super) frame: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    pub(super) ghost_icon_view: Option<(u64, u32, u32)>,
    pub(super) label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DecorationSyncKey {
    pub(super) ctx_gen: u64,
    pub(super) ssd_revision: u64,
    pub(super) geometry_revision: u64,
    pub(super) metadata_revision: u64,
    pub(super) theme_rev: u64,
    pub(super) animations_enabled: bool,
    pub(super) out_w: u32,
    pub(super) out_h: u32,
    pub(super) outputs_hash: u64,
    pub(super) live_window_count: usize,
    pub(super) overview_active: bool,
    pub(super) overview_selected_hash: u64,
    pub(super) overview_hovered_hash: u64,
    pub(super) overview_reveal_action: u8,
    pub(super) overview_selection_notice_hash: u64,
    pub(super) overview_workspace: u32,
    pub(super) overview_origin_workspace: u32,
    pub(super) overview_filter_hash: u64,
    pub(super) overview_matched_count: usize,
    pub(super) overview_ghost_count: usize,
    pub(super) overview_total_count: usize,
    pub(super) overview_sections_hash: u64,
    pub(super) overview_cards_hash: u64,
    pub(super) overview_scroll_x_bits: u32,
    pub(super) overview_scroll_y_bits: u32,
}
