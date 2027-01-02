// SPDX-License-Identifier: MIT

mod backdrop;
mod capture;
mod client_blur;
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
pub(super) mod layer_surfaces;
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
pub(crate) use surface_extract::{
    ShmCursorSurfaceKey, inspect_shm_cursor_surface, read_shm_cursor_argb8888_premul,
};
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
pub(crate) use self::render_overlays::{OverviewStripPlacement, overview_target_strip_rect};
#[cfg(test)]
pub(crate) use self::tests::scene_gpu_guard;
#[cfg(test)]
pub(crate) use self::window_layout::visible_window_ids_on_output;

use std::collections::{HashMap, HashSet};

use kylver_core::{OutputId, WindowId, WindowPose};
use kylver_gpu::{
    AsyncCaptureReadback, BackdropBlurPipeline, ClientBufferId, DecorationRenderHost,
    DecorationSurfaceId, DesktopMeshHost, DirectScanoutDecision, DirectScanoutFallbackReason,
    DirectScanoutStats, DmabufCaptureBlitter, DmabufImportCache, GpuError, HdrOutputEncodePass,
    MemfdPanelHost, OverlayBlocker, ScanoutCandidateSurface, SceneCompositor, SceneTextureKey,
    ShmTextureCache, SinglePixelTextureCache, VulkanCaptureContext, VulkanHostContext,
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
pub(crate) use self::damage::DamageProjection;
use self::ghost_icons::GhostIconCache;
use self::output_wallpapers::OutputWallpapers;
use self::targets::FrozenOutputFrame;
pub(crate) use self::targets::{HdrSceneRing, HdrSceneSlot, PooledRenderTarget};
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
pub use self::layer_surfaces::layer_tree_blocker_opacity;
pub(crate) use self::scanout::non_scanout_occluder_blocker;
pub(crate) use self::scanout::{
    OutputCaptureScanoutInput, OutputCaptureScanoutMode, classify_output_capture_scanout_mode,
    output_has_non_tap_capture_blocker,
};
pub use self::scanout::{ScanoutRequest, resolve_scanout_window_opacity};
pub(crate) use self::targets::has_visible_capture_ui;
pub use self::types::{
    CURSOR_HEIGHT, CURSOR_WIDTH, MirrorLetterboxTransform, OutputRenderTargetSpec,
    RESIZE_CROSSFADE_DURATION, ResolvedSurfaceBuffer, StageBDamageHook, StageBExplicitSyncBatch,
    StageBExplicitSyncOutcome, StageBFrameReport, StageBRenderOptions, StageBScanoutSubmission,
    SyncedSurfaceBuffers, compute_mirror_letterbox_viewport,
};
pub(crate) use self::window_layout::resolve_isolated_window_pose;
pub use kylver_gpu::OutputTargetEncoding;

#[derive(Default)]
struct BackdropPruneScratch {
    live_ids: HashSet<WindowId>,
    live_ids_fresh: bool,
    active_keys: HashSet<kylver_gpu::BackdropCacheKey>,
    active_keys_output: Option<u32>,
    removed_panels: Vec<kylver_gpu::PanelId>,
}

pub struct StageBSceneHost {
    pub compositor: SceneCompositor,
    pub backdrop_blur: BackdropBlurPipeline,
    pub decoration_host: DecorationRenderHost,
    pub desktop_mesh: DesktopMeshHost,
    capture_ctx: Option<VulkanCaptureContext>,
    capture_ctx_init_attempted: bool,
    wallpapers: OutputWallpapers,
    wallpaper_blurs: OutputWallpaperBlurs,
    pub dmabuf_cache: DmabufImportCache,
    pub shm_cache: ShmTextureCache,
    pub single_pixel_cache: SinglePixelTextureCache,
    pub capture_readback: AsyncCaptureReadback,
    pub shm_capture_readback: AsyncCaptureReadback,
    pub dmabuf_capture_blitter: DmabufCaptureBlitter,
    pub ssd_builder: SsdSceneBuilder,
    pub ssd_hover: SsdHoverState,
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
    window_icon_cache: GhostIconCache,
    window_icon_paths: HashMap<WindowId, String>,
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
    backdrop_prune_scratch: BackdropPruneScratch,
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
    queued_tap_acquire_fd: Option<std::os::fd::OwnedFd>,
}

impl StageBSceneHost {
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Ok(Self {
            compositor: SceneCompositor::new(ctx)?,
            backdrop_blur: BackdropBlurPipeline::new(),
            decoration_host: DecorationRenderHost::new_internal_texture(ctx)?,
            desktop_mesh: DesktopMeshHost::new(ctx)?,
            capture_ctx: None,
            capture_ctx_init_attempted: false,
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
            window_icon_cache: GhostIconCache::with_limits(
                ghost_icons::MAX_WINDOW_ICON_CACHE_ENTRIES,
                ghost_icons::MAX_ICON_CACHE_BYTES,
            ),
            window_icon_paths: HashMap::new(),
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
            backdrop_prune_scratch: BackdropPruneScratch::default(),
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
            queued_tap_acquire_fd: None,
        })
    }

    #[must_use]
    pub fn has_capture_context(&self) -> bool {
        self.capture_ctx
            .as_ref()
            .is_some_and(|ctx| !ctx.is_device_lost())
    }

    pub fn ensure_capture_context(&mut self, host: &VulkanHostContext) -> bool {
        if self.has_capture_context() {
            return true;
        }
        if self.capture_ctx_init_attempted {
            return false;
        }
        self.capture_ctx_init_attempted = true;
        match VulkanCaptureContext::from_host_lazy(host) {
            Ok(ctx) => {
                self.capture_ctx = Some(ctx);
                true
            }
            Err(err) => {
                tracing::debug!(
                    error = %err,
                    "VulkanCaptureContext unavailable; falling back to host capture path"
                );
                false
            }
        }
    }

    pub fn reclaim_capture_context(&mut self) -> usize {
        self.capture_ctx
            .as_mut()
            .map_or(0, VulkanCaptureContext::reclaim_completed)
    }

    #[cfg(test)]
    pub(crate) fn set_capture_context_for_test(&mut self, ctx: Option<VulkanCaptureContext>) {
        self.capture_ctx = ctx;
        self.capture_ctx_init_attempted = true;
    }

    #[cfg(test)]
    pub(crate) fn capture_context_cache_counts(&self) -> Option<(usize, usize)> {
        self.capture_ctx
            .as_ref()
            .map(VulkanCaptureContext::cache_counts)
    }

    pub(crate) fn set_pending_tap_acquire_fd(&mut self, fd: Option<std::os::fd::OwnedFd>) {
        self.queued_tap_acquire_fd = fd;
    }

    pub(crate) fn dup_pending_tap_acquire_fd(&self) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::AsFd as _;
        self.queued_tap_acquire_fd
            .as_ref()
            .and_then(|fd| smithay::reexports::rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 0).ok())
    }

    pub(crate) fn take_pending_tap_acquire_fd(&mut self) -> Option<std::os::fd::OwnedFd> {
        self.queued_tap_acquire_fd.take()
    }

    #[must_use]
    pub const fn ssd_negotiation(&self) -> SsdNegotiationPolicy {
        self.ssd_negotiation
    }

    pub fn set_ssd_negotiation(&mut self, policy: SsdNegotiationPolicy) {
        self.ssd_negotiation = policy;
    }

    #[must_use]
    pub fn has_active_crossfades(&self) -> bool {
        !self.crossfades.is_empty()
    }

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

    #[must_use]
    pub fn has_active_wallpaper_animation(&self) -> bool {
        self.wallpapers.is_animating()
    }

    #[must_use]
    pub fn span_debounce_deadline(&self) -> Option<std::time::Instant> {
        self.wallpapers.span_debounce_deadline()
    }

    pub fn clear_hdr_source_bind_groups(&mut self) {
        if let Some(pass) = self.hdr_output_pass.as_mut() {
            pass.clear_source_bind_groups();
        }
    }

    pub(crate) fn clear_hdr_scene_ring(&mut self, ring: &mut Option<HdrSceneRing>) {
        if let Some(old) = ring.take() {
            self.evict_hdr_source_bind_groups(old.slot_generations());
        }
    }

    fn clear_hdr_scene_ring_if_unused(
        &mut self,
        hdr_ctx: &hdr_resolve::OutputHdrFrameState,
        ring: Option<&mut Option<HdrSceneRing>>,
    ) {
        if !hdr_ctx.is_offscreen_capture
            && let Some(slot_ring) = ring
        {
            self.clear_hdr_scene_ring(slot_ring);
        }
    }

    pub fn evict_output_hdr_lut(&mut self, output_id: u32) {
        if let Some(pass) = self.hdr_output_pass.as_mut() {
            let _ = pass.remove_output_lut(output_id);
        }
    }

    pub fn evict_output_backdrops(&mut self, output_id: u32) {
        let base_id = output_id & !kylver_gpu::BackdropCacheKey::OFFSCREEN_OUTPUT_BIT;
        let _ = self
            .backdrop_blur
            .retain_cached_panels(|key| key.base_output_id() != base_id);
        let _ = self.compositor.evict_cached_backdrops_for_output(base_id);
    }

    pub(crate) fn render_frame_with_scanout_backdrop(
        &mut self,
        hosts: (&mut KylverState, &mut MemfdPanelHost),
        scanout_backdrop: &mut BackdropBlurPipeline,
        req: FrameRenderRequest<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        let (state, panel_host) = hosts;
        let output_id_raw = req.spec.output_id.0;
        let can_prune_output = req.options.only_window.is_none() && !req.options.exclude_capture_ui;
        self.backdrop_prune_scratch.live_ids_fresh = false;
        self.backdrop_prune_scratch.active_keys_output = None;
        self.backdrop_prune_scratch.removed_panels.clear();
        std::mem::swap(&mut self.backdrop_blur, scanout_backdrop);
        let res = self.render_frame(state, panel_host, req);
        std::mem::swap(&mut self.backdrop_blur, scanout_backdrop);
        self.prune_offscreen_backdrops_after_scanout(
            output_id_raw,
            res.is_ok() && can_prune_output,
        );
        res
    }

    fn prune_offscreen_backdrops_after_scanout(
        &mut self,
        output_id_raw: u32,
        prune_output_keys: bool,
    ) {
        let scratch = &self.backdrop_prune_scratch;
        let prune_windows = scratch.live_ids_fresh;
        let prune_active = prune_output_keys && scratch.active_keys_output == Some(output_id_raw);
        let any_fresh_set = prune_windows || prune_active;
        if !any_fresh_set && scratch.removed_panels.is_empty() {
            return;
        }
        let evicted = self.backdrop_blur.retain_cached_panels(|key| {
            offscreen_backdrop_key_is_live(
                key,
                output_id_raw,
                scratch,
                (prune_windows, prune_active),
            )
        });
        for key in evicted {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::CachedBackdrop(key));
        }
        self.backdrop_prune_scratch.removed_panels.clear();
    }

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
        for view_id in self
            .ghost_icon_cache
            .clear()
            .into_iter()
            .chain(self.window_icon_cache.clear())
        {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
        self.window_icon_paths.clear();
        self.last_deco_sync_key = None;
    }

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
        let _ = self.dmabuf_capture_blitter.evict_targets(ids);
        if let Some(capture_ctx) = self.capture_ctx.as_mut() {
            let _ = capture_ctx.evict_client_buffers(ids);
            let source_keys: Vec<u64> = ids.iter().map(|id| id.0).collect();
            let _ = capture_ctx.evict_sources(&source_keys);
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
        let evicted_backdrops = self.backdrop_blur.retain_cached_panels(|key| {
            if (key.panel_id & types::WINDOW_BACKDROP_ID_BIT) == 0 {
                return true;
            }
            let win_id = WindowId(key.panel_id & !types::WINDOW_BACKDROP_ID_BIT);
            live_ids.contains(&win_id)
        });
        for key in evicted_backdrops {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::CachedBackdrop(key));
        }
    }

    pub fn reset_for_gpu_lost(&mut self, panel_host: &mut MemfdPanelHost) -> Result<(), GpuError> {
        self.dmabuf_cache.clear();
        self.shm_cache.clear();
        self.single_pixel_cache.clear();
        self.backdrop_blur.invalidate();
        self.capture_readback.reset_for_gpu_lost();
        self.shm_capture_readback.reset_for_gpu_lost();
        self.dmabuf_capture_blitter.reset_for_gpu_lost();
        // Tear down `VulkanCaptureContext` strictly before `panel_host.handle_gpu_reset()` drops
        // the old `VulkanHostContext` / `VkDevice`.
        if let Some(mut capture_ctx) = self.capture_ctx.take() {
            capture_ctx.reset_for_gpu_lost();
        }
        self.capture_ctx_init_attempted = false;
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
        // Drop all GPU backing textures owned by `decoration_host` and `desktop_mesh` BEFORE
        // `panel_host` tears down the old `VulkanHostContext` / `VkDevice`.
        self.decoration_host.clear();
        self.desktop_mesh.clear();
        self.intermediate_target = None;
        self.capture_target = None;
        self.capture_bgra_target = None;
        self.capture_hdr_target = None;
        self.capture_pq10_target = None;
        self.hdr_output_pass = None;
        self.frozen_outputs.clear();
        self.frozen_hdr_outputs.clear();
        self.queued_tap_acquire_fd = None;

        panel_host.handle_gpu_reset()?;
        self.compositor.reset_for_gpu_lost(panel_host.context())?;
        self.decoration_host
            .handle_gpu_reset(panel_host.context())?;
        self.desktop_mesh.reset_for_gpu_lost(panel_host.context())?;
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

fn offscreen_backdrop_key_is_live(
    key: kylver_gpu::BackdropCacheKey,
    output_id_raw: u32,
    scratch: &BackdropPruneScratch,
    prune_flags: (bool, bool),
) -> bool {
    let (prune_windows, prune_active) = prune_flags;
    if scratch.removed_panels.iter().any(|p| p.0 == key.panel_id) {
        return false;
    }
    if prune_windows && window_backdrop_is_closed(key.panel_id, &scratch.live_ids) {
        return false;
    }
    if !prune_active || key.base_output_id() != output_id_raw {
        return true;
    }
    let scanout_key =
        kylver_gpu::BackdropCacheKey::with_region(output_id_raw, key.panel_id, key.region_index);
    scratch.active_keys.contains(&scanout_key)
}

fn window_backdrop_is_closed(panel_id: u64, live_ids: &HashSet<WindowId>) -> bool {
    (panel_id & types::WINDOW_BACKDROP_ID_BIT) != 0
        && !live_ids.contains(&WindowId(panel_id & !types::WINDOW_BACKDROP_ID_BIT))
}

#[cfg(test)]
mod backdrop_prune_tests {
    use super::*;
    use kylver_gpu::{BackdropCacheKey, PanelId};

    #[test]
    fn offscreen_backdrop_prune_ignores_stale_scratch_on_locked_or_frozen_frames() {
        let out2_offscreen = 2 | BackdropCacheKey::OFFSCREEN_OUTPUT_BIT;
        let panel_key = BackdropCacheKey::with_region(out2_offscreen, 42, 0);
        let removed_key = BackdropCacheKey::with_region(out2_offscreen, 99, 0);
        let win_key = BackdropCacheKey::with_region(
            out2_offscreen,
            types::window_backdrop_panel_id(WindowId(7)),
            0,
        );

        let mut scratch = BackdropPruneScratch::default();
        scratch
            .active_keys
            .insert(BackdropCacheKey::with_region(1, 42, 0));
        scratch.removed_panels.push(PanelId(99));

        // Frozen/locked frame on output 2: neither live_ids nor output 2 active_keys are fresh.
        // Live panel/window backdrops stay cached; explicitly removed panels are still evicted.
        assert!(offscreen_backdrop_key_is_live(
            panel_key,
            2,
            &scratch,
            (false, false)
        ));
        assert!(offscreen_backdrop_key_is_live(
            win_key,
            2,
            &scratch,
            (false, false)
        ));
        assert!(!offscreen_backdrop_key_is_live(
            removed_key,
            2,
            &scratch,
            (false, false)
        ));

        // Normal scanout frame on output 2 with fresh sets prunes both closed window and stale panel.
        assert!(!offscreen_backdrop_key_is_live(
            panel_key,
            2,
            &scratch,
            (true, true)
        ));
        assert!(!offscreen_backdrop_key_is_live(
            win_key,
            2,
            &scratch,
            (true, true)
        ));
    }
}
