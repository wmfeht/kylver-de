// SPDX-License-Identifier: MIT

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

mod backdrop;
mod broker_badge;
mod capture;
mod crossfade;
mod cursor;
mod damage;
mod damage_snapshot;
mod decorations;
mod decorations_overview;
mod decorations_quads;
mod frame_request;
mod frozen_render;
mod ghost_icons;
mod hdr_helpers;
mod hdr_resolve;
mod headless_tree;
pub(crate) use headless_tree::{HeadlessFrame, headless_frame, headless_surface_tree};
mod headless_viewport;
pub(super) use headless_viewport::HeadlessViewport;
mod lock_render;
mod output_viewport;
mod output_wallpapers;
mod panels;
mod quads;
mod render_api;
mod render_backdrop;
mod render_frame;
mod render_frame_prep;
mod render_overlays;
mod render_windows;
mod scanout;
mod surface_extract;
mod surface_pixels;
pub(crate) use surface_pixels::headless_surface_pixels;
mod surface_sync;
mod targets;
mod types;
mod wallpaper_blur;
mod window_layout;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use self::decorations_overview::window_target_strip_spec;
#[cfg(test)]
pub(crate) use self::hdr_resolve::{
    IccProbeInputs, probe_calibration_frame_state, probe_icc_uniforms_and_hashes,
};
#[cfg(test)]
pub(crate) use self::lock_render::collect_lock_icc_digests;
#[cfg(test)]
pub(crate) use self::render_frame_prep::visible_surface_icc_digests;
#[cfg(test)]
pub(crate) use self::render_overlays::{OverviewStripPlacement, overview_target_strip_rect};
#[cfg(test)]
pub(crate) use self::tests::scene_gpu_guard;
#[cfg(test)]
pub(crate) use self::window_layout::visible_window_ids_on_output;

use std::collections::{HashMap, HashSet};

use kylver_core::{OutputId, WindowId, WindowPose};
use kylver_gpu::{
    AsyncCaptureReadback, BackdropBlurPipeline, ClientBufferId, DecorationRenderHost,
    DecorationSurfaceId, DirectScanoutDecision, DirectScanoutFallbackReason, DirectScanoutStats,
    DmabufCaptureBlitter, DmabufImportCache, GpuError, HdrOutputEncodePass, MemfdPanelHost,
    OverlayBlocker, ScanoutCandidateSurface, SceneCompositor, SceneTextureKey, ShmTextureCache,
    SinglePixelTextureCache, VulkanHostContext,
};
use kylver_ssd::{SsdMetrics, SsdNegotiationPolicy, SsdSceneBuilder, SsdWindowSpec};
use kylver_tokens::SemanticTokens;
use rune::render::Instance;
use smithay::{
    backend::renderer::utils::CommitCounter,
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface},
};

use crate::{cursor_theme::CursorThemeCache, ssd_input::SsdHoverState, state::KylverState};

use self::cursor::UploadedSoftwareCursor;
use self::ghost_icons::GhostIconCache;
use self::output_wallpapers::OutputWallpapers;
use self::targets::FrozenOutputFrame;
pub(crate) use self::targets::PooledRenderTarget;
use self::types::{
    ActiveCrossfadeDraw, DecorationSyncKey, FROZEN_CAPTURE_VIEW_ID, OverviewCardRenderPlan,
    OverviewSectionRenderPlan, PendingSsdDraw, StageBResizeCrossfade, StageBWindowSnapshot,
    WindowDecorationPlan,
};
use self::wallpaper_blur::OutputWallpaperBlurs;
use self::window_layout::OrderedVisibleWindow;

pub(crate) use self::capture::{CaptureRequest, CaptureTarget as SceneCaptureTarget};
pub use self::crossfade::{compute_pad_strips, crossfade_old_alpha};
pub use self::cursor::{default_cursor_rgba, rasterize_cursor_rgba};
pub use self::frame_request::{FrameRenderRequest, FrameRenderTarget};
pub(crate) use self::frozen_render::FrozenScreenshot;
pub(crate) use self::hdr_helpers::window_is_native_hdr;
pub(crate) use self::hdr_resolve::{output_id_is_hdr, resolve_output_hdr_calibration};
pub use self::scanout::ScanoutRequest;
pub(crate) use self::scanout::{non_scanout_occluder_blocker, resolve_scanout_window_opacity};
pub(crate) use self::targets::has_visible_capture_ui;
pub use self::types::{
    CURSOR_HEIGHT, CURSOR_WIDTH, MirrorLetterboxTransform, OutputRenderTargetSpec,
    RESIZE_CROSSFADE_DURATION, ResolvedSurfaceBuffer, StageBDamageHook, StageBExplicitSyncBatch,
    StageBExplicitSyncOutcome, StageBFrameReport, StageBRenderOptions, StageBScanoutSubmission,
    SyncedSurfaceBuffers, compute_mirror_letterbox_viewport,
};
pub(crate) use self::window_layout::resolve_isolated_window_pose;
pub use kylver_gpu::OutputTargetEncoding;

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
    /// Compositor-native async still-image wallpaper decoders and crossfades, one per output.
    wallpapers: OutputWallpapers,
    wallpaper_blurs: OutputWallpaperBlurs,
    /// Zero-copy imported client DMA-BUF texture cache.
    pub dmabuf_cache: DmabufImportCache,
    /// Uploaded `wl_shm` CPU-backed client texture cache (plus software pointer cursor & wallpaper).
    pub shm_cache: ShmTextureCache,
    /// Bounded 1×1 texture cache for `wp_single_pixel_buffer_v1` surfaces.
    pub single_pixel_cache: SinglePixelTextureCache,
    /// Pooled double-buffered async/sync offscreen capture readback ring.
    pub capture_readback: AsyncCaptureReadback,
    pub shm_capture_readback: AsyncCaptureReadback,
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
    window_decorations: HashMap<WindowId, WindowDecorationPlan>,
    overview_section_plans: Vec<OverviewSectionRenderPlan>,
    overview_card_plans: Vec<OverviewCardRenderPlan>,
    overview_filter_bar: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    overview_empty_state: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    overview_target_strip: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    deco_view_ids: HashMap<DecorationSurfaceId, (u64, u64)>,
    deco_content_revs: HashMap<u64, u64>,
    next_deco_content_rev: u64,
    ghost_icon_cache: GhostIconCache,
    next_deco_view_id: u64,
    deco_ctx_generation: u64,
    last_deco_sync_key: Option<DecorationSyncKey>,
    #[cfg(test)]
    pub(crate) deco_sync_full_runs: u64,
    intermediate_target: Option<PooledRenderTarget>,
    capture_target: Option<PooledRenderTarget>,
    capture_bgra_target: Option<PooledRenderTarget>,
    capture_hdr_target: Option<PooledRenderTarget>,
    capture_pq10_target: Option<PooledRenderTarget>,
    hdr_output_pass: Option<HdrOutputEncodePass>,
    frozen_outputs: HashMap<OutputId, FrozenOutputFrame>,
    frozen_hdr_outputs: HashMap<OutputId, FrozenOutputFrame>,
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
        Ok(Self {
            compositor: SceneCompositor::new(ctx)?,
            backdrop_blur: BackdropBlurPipeline::new(),
            decoration_host: DecorationRenderHost::new_internal_texture(ctx)?,
            wallpapers: OutputWallpapers::default(),
            wallpaper_blurs: OutputWallpaperBlurs::default(),
            dmabuf_cache: DmabufImportCache::new(),
            shm_cache: ShmTextureCache::new(),
            single_pixel_cache: SinglePixelTextureCache::new(),
            capture_readback: AsyncCaptureReadback::new(),
            shm_capture_readback: AsyncCaptureReadback::with_slot_count(3),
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
            window_decorations: HashMap::new(),
            overview_section_plans: Vec::new(),
            overview_card_plans: Vec::new(),
            overview_filter_bar: None,
            overview_empty_state: None,
            overview_target_strip: None,
            deco_view_ids: HashMap::new(),
            deco_content_revs: HashMap::new(),
            next_deco_content_rev: 1,
            ghost_icon_cache: GhostIconCache::new(),
            next_deco_view_id: FROZEN_CAPTURE_VIEW_ID + 1,
            deco_ctx_generation: 0,
            last_deco_sync_key: None,
            #[cfg(test)]
            deco_sync_full_runs: 0,
            intermediate_target: None,
            capture_target: None,
            capture_bgra_target: None,
            capture_hdr_target: None,
            capture_pq10_target: None,
            hdr_output_pass: None,
            frozen_outputs: HashMap::new(),
            frozen_hdr_outputs: HashMap::new(),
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

    /// Polls and synchronizes each output's compositor-native wallpaper decoder and crossfade
    /// against `state`'s active theme tokens and that output's physical size, evicting the
    /// textures of outputs that went away.
    ///
    /// Returns `true` if a newly decoded wallpaper or crossfade step requires a redraw.
    pub fn sync_wallpaper(&mut self, state: &KylverState) -> bool {
        let result = self.wallpapers.sync(state);
        for buf in result.retired_buffers {
            let _ = self.shm_cache.evict(buf);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShmBuffer(buf));
        }
        let evicted_blurs = self
            .wallpaper_blurs
            .retain_outputs(|oid| state.outputs.get(oid).is_some_and(|out| out.enabled));
        for view_id in evicted_blurs {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
        result.needs_redraw || self.wallpapers.is_animating()
    }

    /// Returns `true` while a wallpaper background decode or crossfade transition is active.
    #[must_use]
    pub fn has_active_wallpaper_animation(&self) -> bool {
        self.wallpapers.is_animating()
    }

    #[must_use]
    pub fn span_debounce_deadline(&self) -> Option<std::time::Instant> {
        self.wallpapers.span_debounce_deadline()
    }

    /// Clears all cached Luau decoration plans and external-view bindings (used on `GPU_LOST`).
    pub fn clear_decorations(&mut self) {
        self.window_decorations.clear();
        self.overview_section_plans.clear();
        self.overview_card_plans.clear();
        self.overview_filter_bar = None;
        self.overview_empty_state = None;
        self.overview_target_strip = None;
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

    fn upload_active_wallpaper_layers(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        output: OutputId,
    ) -> Vec<output_wallpapers::WallpaperDrawLayer> {
        let _ = self.sync_wallpaper(state);
        self.wallpapers
            .upload_layers(output, &mut self.shm_cache, ctx)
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
            .retain(|_, fade| !texture_key_in_set(fade.old_texture_key, &id_set));
        self.window_snapshots
            .retain(|_, snap| !texture_key_in_set(snap.texture_key, &id_set));
    }

    pub(super) fn prune_closed_windows(&mut self, live_ids: &HashSet<WindowId>) {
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
        self.shm_capture_readback.reset_for_gpu_lost();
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
        self.wallpapers.invalidate_gpu_slots();
        self.wallpaper_blurs.clear();
        self.clear_decorations();
        // Drop all GPU backing textures owned by `decoration_host` BEFORE `panel_host` tears down
        // the old `VulkanHostContext` / `VkDevice`.
        self.decoration_host.clear();
        self.intermediate_target = None;
        self.capture_target = None;
        self.capture_bgra_target = None;
        self.capture_hdr_target = None;
        self.capture_pq10_target = None;
        self.hdr_output_pass = None;
        self.frozen_outputs.clear();
        self.frozen_hdr_outputs.clear();

        panel_host.handle_gpu_reset()?;
        self.compositor.reset_for_gpu_lost(panel_host.context())?;
        self.decoration_host
            .handle_gpu_reset(panel_host.context())?;
        self.deco_ctx_generation = panel_host.context_generation();
        Ok(())
    }
}

fn texture_key_in_set(key: SceneTextureKey, id_set: &HashSet<ClientBufferId>) -> bool {
    match key {
        SceneTextureKey::ClientBuffer(id) | SceneTextureKey::ShmBuffer(id) => id_set.contains(&id),
        _ => false,
    }
}
