// SPDX-License-Identifier: MIT

//! Out-of-process `memfd`-backed Rune panel host (`MemfdPanelHost` & `MemfdPanelSurface`).
//!
//! Receives `FrameCommitMeta` notifications from `kylver-compositor`'s `kylver_shell_panel_v1`
//! handler, decodes raw 128-byte [`rune::render::Instance`] slices from each panel's
//! [`ShmRingReader`] without `unsafe`, synchronizes dirty `R8` glyph rows into [`MirrorAtlas`],
//! renders via [`rune::render::Renderer`], and publishes [`PanelRenderOutput`] (zero-copy DMA-BUF
//! or cached RGBA8 pixels) alongside [`PanelGlassSpec`].

use std::collections::BTreeMap;
use std::fmt;
use std::mem::size_of;

use bytemuck::Zeroable;
use kylver_protocol::shm_ring::{
    FrameCommitMeta, INSTANCE_BYTE_SIZE, PanelGlassSpec, ShmRingError, ShmRingReader,
};
use kylver_tokens::Rgba;
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use tracing::{debug, info};

use crate::atlas_mirror::MirrorAtlas;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::PanelRenderOutput;
use crate::error::GpuError;
use crate::image_atlas_mirror::MirrorImageAtlas;

mod backing;
mod surface;

use backing::PanelBackingTarget;

// Compile-time ABI guard: the `memfd` ring wire format packs 128-byte `rune::render::Instance`
// records directly with zero per-field marshaling.
const _: () = {
    assert!(size_of::<Instance>() == INSTANCE_BYTE_SIZE);
};

/// Default maximum number of warm [`rune::render::Renderer`] instances retained in
/// [`MemfdPanelHost`]'s shared idle pool to bound host VRAM across many panels, popups, and
/// toasts.
pub const DEFAULT_MAX_IDLE_RENDERERS: usize = 4;

/// Host-side GPU and CPU memory footprint diagnostics for [`MemfdPanelHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelHostMemoryStats {
    /// Total number of currently registered panels.
    pub panel_count: usize,
    /// Number of registered panels that currently hold a checked-out Rune [`Renderer`].
    pub attached_renderers: usize,
    /// Number of warm Rune [`Renderer`]s currently sitting in the shared idle pool.
    pub idle_pooled_renderers: usize,
    /// Configured upper bound on [`Self::idle_pooled_renderers`].
    pub max_idle_renderers: usize,
    /// Combined CPU backing size (in bytes) of all registered panels' [`MirrorAtlas`] buffers.
    pub total_atlas_cpu_bytes: usize,
    /// Combined pixel buffer footprint (in bytes, `width * height * 4`) of all registered panels'
    /// GPU render targets.
    pub total_target_pixel_bytes: usize,
}

/// Unique compositor-assigned identifier for a registered out-of-process Rune panel surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PanelId(pub u64);

impl fmt::Display for PanelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "panel#{}", self.0)
    }
}

/// Target allocation strategy for [`MemfdPanelHost`] panel surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelTargetMode {
    /// Stage A default: allocate zero-copy Vulkan DMA-BUF targets when supported, falling back to
    /// `Offscreen` RGBA8 pixel readback otherwise.
    DmabufOrPixels,
    /// Always allocate `Offscreen` RGBA8 CPU-readback targets (headless testing / CPU fallback).
    OffscreenPixels,
    /// Stage B direct-texture mode: allocate `wgpu::Texture` targets (`RENDER_ATTACHMENT |
    /// TEXTURE_BINDING | COPY_SRC`) directly on the shared [`VulkanHostContext`] device so dirty
    /// Rune panels render and composite inside one `wgpu::CommandEncoder` with zero DMA-BUF
    /// export/re-import or CPU readback.
    InternalTexture,
}

/// Host-side GPU state for a single out-of-process Rune panel backed by a `memfd` shm ring.
pub struct MemfdPanelSurface {
    id: PanelId,
    key: String,
    width: u32,
    height: u32,
    clear_color: [f32; 4],
    ring: Option<ShmRingReader>,
    atlas: MirrorAtlas,
    image_atlas: MirrorImageAtlas,
    renderer: Option<Renderer>,
    target: PanelBackingTarget,
    target_generation: u64,
    instances: Vec<Instance>,
    last_frame_seq: Option<u32>,
    last_glass: PanelGlassSpec,
    last_wants_next_frame: bool,
    last_output: Option<PanelRenderOutput>,
    pending_commit: Option<FrameCommitMeta>,
    last_active_frame: u64,
    render_count: u64,
    needs_rerender: bool,
}

/// Compositor-side host managing one shared [`VulkanHostContext`], a bounded pool of warm idle
/// Rune [`Renderer`]s, and all registered out-of-process `memfd` Rune panel surfaces.
pub struct MemfdPanelHost {
    // Field order is load-bearing: `panels` and `idle_renderers` hold GPU resources backed by
    // `ctx` and must drop before `ctx` tears down the `wgpu::Device` / `VkDevice`.
    panels: BTreeMap<PanelId, MemfdPanelSurface>,
    keys: BTreeMap<String, PanelId>,
    idle_renderers: Vec<Renderer>,
    max_idle_renderers: usize,
    frame_counter: u64,
    target_mode: PanelTargetMode,
    ctx_generation: u64,
    ctx: VulkanHostContext,
}

impl fmt::Debug for MemfdPanelHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemfdPanelHost")
            .field("ctx", &self.ctx)
            .field("target_mode", &self.target_mode)
            .field("panel_count", &self.panels.len())
            .field("idle_pooled_renderers", &self.idle_renderers.len())
            .field("max_idle_renderers", &self.max_idle_renderers)
            .field("frame_counter", &self.frame_counter)
            .finish()
    }
}

impl MemfdPanelHost {
    /// Creates a new panel host owning `ctx` and preferring zero-copy Vulkan DMA-BUF export when
    /// supported by `ctx`.
    #[must_use]
    pub fn new(ctx: VulkanHostContext) -> Self {
        Self::with_target_mode(ctx, PanelTargetMode::DmabufOrPixels)
    }

    /// Creates a new panel host owning `ctx` that always renders to `Offscreen` RGBA8 pixel
    /// buffers (useful for headless tests and CPU readback pipelines).
    #[must_use]
    pub fn new_offscreen(ctx: VulkanHostContext) -> Self {
        Self::with_target_mode(ctx, PanelTargetMode::OffscreenPixels)
    }

    /// Creates a new panel host owning `ctx` in Stage B [`PanelTargetMode::InternalTexture`] mode,
    /// rendering dirty Rune panels directly into `wgpu::Texture` targets on `ctx` for single-pass
    /// compositing in [`crate::SceneCompositor`].
    #[must_use]
    pub fn new_internal_texture(ctx: VulkanHostContext) -> Self {
        Self::with_target_mode(ctx, PanelTargetMode::InternalTexture)
    }

    /// Creates a new panel host with an explicit preference for zero-copy DMA-BUF vs `Offscreen`
    /// pixel readback targets.
    #[must_use]
    pub fn with_dmabuf_preference(ctx: VulkanHostContext, prefer_dmabuf: bool) -> Self {
        let mode = if prefer_dmabuf {
            PanelTargetMode::DmabufOrPixels
        } else {
            PanelTargetMode::OffscreenPixels
        };
        Self::with_target_mode(ctx, mode)
    }

    /// Creates a new panel host with the specified [`PanelTargetMode`].
    #[must_use]
    pub fn with_target_mode(ctx: VulkanHostContext, target_mode: PanelTargetMode) -> Self {
        Self {
            panels: BTreeMap::new(),
            keys: BTreeMap::new(),
            idle_renderers: Vec::new(),
            max_idle_renderers: DEFAULT_MAX_IDLE_RENDERERS,
            frame_counter: 0,
            target_mode,
            ctx_generation: 1,
            ctx,
        }
    }

    /// Returns the monotonic host frame counter used for idle renderer age tracking.
    #[must_use]
    pub const fn frame_counter(&self) -> u64 {
        self.frame_counter
    }

    /// Advances the host frame counter by 1 (typically called once per compositor VSync frame).
    pub fn advance_frame(&mut self) {
        self.frame_counter = self.frame_counter.saturating_add(1);
    }

    /// Returns the configured maximum number of warm idle [`Renderer`] instances retained in the
    /// shared pool.
    #[must_use]
    pub const fn max_idle_renderers(&self) -> usize {
        self.max_idle_renderers
    }

    /// Updates the maximum number of warm idle [`Renderer`] instances retained in the shared pool,
    /// immediately dropping any excess pooled renderers to bound VRAM.
    pub fn set_max_idle_renderers(&mut self, max_idle_renderers: usize) {
        self.max_idle_renderers = max_idle_renderers;
        self.idle_renderers.truncate(max_idle_renderers);
    }

    /// Returns a snapshot of host-side panel renderer pool and buffer memory statistics.
    #[must_use]
    pub fn memory_stats(&self) -> PanelHostMemoryStats {
        let mut attached_renderers = 0_usize;
        let mut total_atlas_cpu_bytes = 0_usize;
        let mut total_target_pixel_bytes = 0_usize;

        for panel in self.panels.values() {
            if panel.renderer.is_some() {
                attached_renderers += 1;
            }
            total_atlas_cpu_bytes =
                total_atlas_cpu_bytes.saturating_add(panel.atlas.atlas().data.len());
            let target_bytes = (panel.width as usize)
                .saturating_mul(panel.height as usize)
                .saturating_mul(4);
            total_target_pixel_bytes = total_target_pixel_bytes.saturating_add(target_bytes);
        }

        PanelHostMemoryStats {
            panel_count: self.panels.len(),
            attached_renderers,
            idle_pooled_renderers: self.idle_renderers.len(),
            max_idle_renderers: self.max_idle_renderers,
            total_atlas_cpu_bytes,
            total_target_pixel_bytes,
        }
    }

    /// Releases panel `id`'s checked-out Rune [`Renderer`] back into the bounded idle pool (or
    /// drops it if the pool is already at [`Self::max_idle_renderers`]).
    ///
    /// Preserves the panel's rendered [`PanelRenderOutput`] / `InternalTexture` and CPU
    /// [`MirrorAtlas`] intact so the panel keeps compositing cleanly at zero GPU cost and can
    /// seamlessly check out a warm [`Renderer`] again on its next commit.
    ///
    /// # Post-Submit Contract
    /// Callers MUST invoke this method only **after** submitting any `wgpu::CommandEncoder` that
    /// recorded draws via [`Self::encode_dirty_panels`] or [`Self::ingest_commit_into_encoder`].
    /// Never release a [`Renderer`] mid-encoder before `wgpu::Queue::submit`, because
    /// `Renderer::prepare_lists` writes shared uniform/instance buffers via `queue.write_buffer`
    /// and a recycled [`Renderer`] must never be checked out by another panel inside the same
    /// unsubmitted `CommandEncoder`.
    ///
    /// Returns `true` if panel `id` existed and held a [`Renderer`] that was released.
    pub fn release_panel_renderer(&mut self, id: PanelId) -> bool {
        let Some(panel) = self.panels.get_mut(&id) else {
            return false;
        };
        let Some(renderer) = panel.renderer.take() else {
            return false;
        };
        recycle_renderer(&mut self.idle_renderers, self.max_idle_renderers, renderer);
        true
    }

    /// Reclaims checked-out Rune [`Renderer`]s from panels that have been idle for at least
    /// `idle_frames_threshold.max(1)` frames (`frame_counter - last_active_frame >=
    /// idle_frames_threshold.max(1)`).
    ///
    /// Panels that rendered or queued a commit on the current frame (`last_active_frame ==
    /// frame_counter`) or currently hold an un-encoded `pending_commit` are **never** reclaimed.
    /// Reclaimed renderers are moved into the shared idle pool up to [`Self::max_idle_renderers`]
    /// and excess renderers are dropped immediately to cap host VRAM. Each panel's rendered target
    /// texture and CPU [`MirrorAtlas`] remain intact.
    ///
    /// # Post-Submit Contract
    /// Callers MUST invoke this method only **after** submitting the current frame's
    /// `wgpu::CommandEncoder` (and typically after [`Self::advance_frame`]). Never reclaim
    /// renderers mid-encoder before `wgpu::Queue::submit`, so no two panels encoded into the same
    /// `CommandEncoder` can ever share the same [`Renderer`].
    ///
    /// Returns the number of panels whose [`Renderer`] was reclaimed.
    pub fn reclaim_idle_renderers(&mut self, idle_frames_threshold: u64) -> usize {
        let now = self.frame_counter;
        let min_idle = idle_frames_threshold.max(1);
        let max_idle = self.max_idle_renderers;
        let idle_renderers = &mut self.idle_renderers;
        let mut reclaimed = 0_usize;

        for panel in self.panels.values_mut() {
            if panel.renderer.is_none() || panel.busy_in_frame(now) {
                continue;
            }
            if now.saturating_sub(panel.last_active_frame) >= min_idle
                && let Some(renderer) = panel.renderer.take()
            {
                recycle_renderer(idle_renderers, max_idle, renderer);
                reclaimed += 1;
            }
        }
        reclaimed
    }

    /// Returns a monotonic counter that advances whenever [`Self::context`] is recreated (e.g.
    /// after `GPU_LOST` recovery or offscreen fallback), allowing sibling GPU hosts such as
    /// [`crate::DecorationRenderHost`] to rebuild in lockstep.
    #[must_use]
    pub const fn context_generation(&self) -> u64 {
        self.ctx_generation
    }

    /// Sets the context generation counter to a strictly higher value (used when replacing a
    /// [`MemfdPanelHost`] with a freshly constructed offscreen host so sibling GPU hosts detect
    /// the device change).
    pub fn advance_context_generation_past(&mut self, previous: u64) {
        self.ctx_generation = previous.wrapping_add(1).max(1);
    }

    /// Returns a reference to the shared [`VulkanHostContext`].
    #[must_use]
    pub const fn context(&self) -> &VulkanHostContext {
        &self.ctx
    }

    /// Returns `true` if the underlying GPU device has reported loss.
    #[must_use]
    pub fn gpu_lost(&self) -> bool {
        self.ctx.gpu_lost()
    }

    /// Returns the active [`PanelTargetMode`] used for panel target allocations.
    #[must_use]
    pub const fn target_mode(&self) -> PanelTargetMode {
        self.target_mode
    }

    /// Returns `true` if newly created panels prefer zero-copy DMA-BUF targets when supported.
    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        matches!(self.target_mode, PanelTargetMode::DmabufOrPixels)
    }

    /// Registers a new panel surface with `id`, symbolic `key`, and initial pixel dimensions
    /// `(width, height)`.
    ///
    /// Panels start without an attached Rune [`Renderer`] (`renderer = None`) and lazily check out
    /// a warm [`Renderer`] from the shared idle pool (or allocate one on demand) on their first
    /// rendered commit so hidden or idle panels pin zero renderer VRAM.
    ///
    /// If `id` was already registered, its previous surface and key mapping are replaced cleanly
    /// and any previously attached [`Renderer`] is recycled into the bounded idle pool.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if the GPU device is lost, [`GpuError::InvalidDimensions`]
    /// if `width == 0 || height == 0`, or [`GpuError::DmabufExport`] if allocating the panel's
    /// render target fails.
    pub fn register_panel(
        &mut self,
        id: PanelId,
        key: impl Into<String>,
        width: u32,
        height: u32,
    ) -> Result<(), GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }

        let key = key.into();
        let target = PanelBackingTarget::new(&self.ctx, width, height, self.target_mode)?;

        let next_generation = self.panels.remove(&id).map_or(1, |mut old| {
            self.keys.remove(&old.key);
            if let Some(renderer) = old.renderer.take() {
                recycle_renderer(&mut self.idle_renderers, self.max_idle_renderers, renderer);
            }
            old.target_generation.wrapping_add(1).max(1)
        });
        if !key.is_empty() {
            self.keys.insert(key.clone(), id);
        }

        let surface = MemfdPanelSurface {
            id,
            key,
            width,
            height,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            ring: None,
            atlas: MirrorAtlas::new(),
            image_atlas: MirrorImageAtlas::new(),
            renderer: None,
            target,
            target_generation: next_generation,
            instances: Vec::new(),
            last_frame_seq: None,
            last_glass: PanelGlassSpec::default(),
            last_wants_next_frame: false,
            last_output: None,
            pending_commit: None,
            last_active_frame: self.frame_counter,
            render_count: 0,
            needs_rerender: true,
        };
        self.panels.insert(id, surface);
        Ok(())
    }

    /// Unregisters panel `id`, recycling any attached Rune [`Renderer`] back into the bounded idle
    /// pool (up to [`Self::max_idle_renderers`]) instead of discarding it, and returns the removed
    /// surface.
    pub fn unregister_panel(&mut self, id: PanelId) -> Option<MemfdPanelSurface> {
        let mut removed = self.panels.remove(&id)?;
        self.keys.remove(&removed.key);
        if let Some(renderer) = removed.renderer.take() {
            recycle_renderer(&mut self.idle_renderers, self.max_idle_renderers, renderer);
        }
        Some(removed)
    }

    /// Looks up a registered panel's [`PanelId`] by its symbolic string `key`.
    #[must_use]
    pub fn panel_id_by_key(&self, key: &str) -> Option<PanelId> {
        self.keys.get(key).copied()
    }

    /// Returns a reference to panel `id`, if registered.
    #[must_use]
    pub fn panel(&self, id: PanelId) -> Option<&MemfdPanelSurface> {
        self.panels.get(&id)
    }

    /// Returns an iterator over all registered [`PanelId`]s in deterministic order.
    pub fn panel_ids(&self) -> impl Iterator<Item = PanelId> + '_ {
        self.panels.keys().copied()
    }

    /// Returns the number of currently registered panels.
    #[must_use]
    pub fn panel_count(&self) -> usize {
        self.panels.len()
    }

    /// Attaches or replaces the `memfd` [`ShmRingReader`] for panel `id`.
    ///
    /// Resets the panel's [`MirrorAtlas`] and frame sequence tracking so the next commit uploads
    /// fresh glyph atlas rows cleanly.
    ///
    /// # Errors
    /// Returns [`GpuError::PanelNotFound`] if `id` is not registered.
    pub fn attach_ring(&mut self, id: PanelId, reader: ShmRingReader) -> Result<(), GpuError> {
        let panel = self
            .panels
            .get_mut(&id)
            .ok_or(GpuError::PanelNotFound(id))?;
        panel.ring = Some(reader);
        panel.atlas.reset();
        panel.image_atlas.reset();
        panel.last_frame_seq = None;
        panel.pending_commit = None;
        panel.needs_rerender = true;
        Ok(())
    }

    /// Resizes panel `id`'s GPU render target to `(width, height)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or
    /// [`GpuError::PanelNotFound`].
    pub fn resize(&mut self, id: PanelId, width: u32, height: u32) -> Result<(), GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }

        let panel = self
            .panels
            .get_mut(&id)
            .ok_or(GpuError::PanelNotFound(id))?;
        if panel.width == width && panel.height == height {
            return Ok(());
        }

        panel.target = PanelBackingTarget::new(&self.ctx, width, height, self.target_mode)?;
        panel.target_generation = panel.target_generation.wrapping_add(1).max(1);
        panel.width = width;
        panel.height = height;
        panel.last_output = None;
        panel.needs_rerender = true;
        Ok(())
    }

    /// Sets the clear color used before drawing panel `id` (defaults to transparent black
    /// `[0.0, 0.0, 0.0, 0.0]`).
    ///
    /// # Errors
    /// Returns [`GpuError::PanelNotFound`] if `id` is not registered.
    pub fn set_clear_color(&mut self, id: PanelId, clear_color: [f32; 4]) -> Result<(), GpuError> {
        let panel = self
            .panels
            .get_mut(&id)
            .ok_or(GpuError::PanelNotFound(id))?;
        panel.clear_color = clear_color;
        Ok(())
    }

    /// Sets panel `id`'s clear color from a [`kylver_tokens::Rgba`] design token color.
    ///
    /// # Errors
    /// Returns [`GpuError::PanelNotFound`] if `id` is not registered.
    pub fn set_clear_color_rgba(&mut self, id: PanelId, color: Rgba) -> Result<(), GpuError> {
        self.set_clear_color(id, [color.r, color.g, color.b, color.a])
    }

    /// Queues a `kylver_shell_panel_v1.commit_frame` notification for `panel_id` to be rasterized
    /// on the next [`Self::encode_dirty_panels`] call.
    ///
    /// Immediately updates the panel's cached [`PanelGlassSpec`] and `wants_next_frame` metadata.
    /// If an earlier un-encoded commit is already queued and carries incremental dirty `R8` glyph
    /// atlas rows, those rows are copied into [`MirrorAtlas`] on CPU (`pread`, zero GPU work)
    /// before being superseded so coalesced commits never drop newly rasterized glyphs.
    ///
    /// # Errors
    /// Returns [`GpuError::PanelNotFound`] if `panel_id` is not registered, or
    /// [`GpuError::ShmRing`] / [`GpuError::AtlasWidthUnsupported`] /
    /// [`GpuError::AtlasHeightExceeded`] if syncing a superseded pending commit's dirty atlas rows
    /// fails.
    pub fn queue_commit(
        &mut self,
        panel_id: PanelId,
        commit: FrameCommitMeta,
    ) -> Result<(), GpuError> {
        let panel = self
            .panels
            .get_mut(&panel_id)
            .ok_or(GpuError::PanelNotFound(panel_id))?;
        sync_superseded_pending_commit(panel)?;
        panel.last_glass = commit.glass;
        panel.last_wants_next_frame = commit.wants_next_frame;
        panel.last_active_frame = self.frame_counter;
        panel.pending_commit = Some(commit);
        Ok(())
    }

    /// Decodes and encodes all queued dirty panel commits (registered via [`Self::queue_commit`])
    /// directly into the caller's shared `encoder` without submitting to the GPU queue.
    ///
    /// Panels whose queued `frame_seq` matches their last rendered frame and have not been
    /// invalidated perform **zero** `memfd` reads and **zero** GPU work. Panels without an
    /// attached [`Renderer`] lazily check out a warm [`Renderer`] from the shared idle pool (or
    /// allocate a fresh one) and invalidate their [`MirrorAtlas`] so `0..max_seen_row` uploads
    /// cleanly before drawing. Returns the number of panels that actually encoded a Rune render
    /// pass into `encoder`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::RingNotAttached`], [`GpuError::ShmRing`],
    /// [`GpuError::RendererInit`], [`GpuError::AtlasWidthUnsupported`], or
    /// [`GpuError::AtlasHeightExceeded`].
    pub fn encode_dirty_panels(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<usize, GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let mut encoded = 0_usize;
        let mut frame = PanelFrame {
            ctx: &self.ctx,
            idle_renderers: &mut self.idle_renderers,
            frame_counter: self.frame_counter,
        };
        for panel in self.panels.values_mut() {
            let Some(commit) = panel.pending_commit.take() else {
                continue;
            };
            if frame.encode_panel_commit(panel, &commit, encoder)? {
                encoded += 1;
            }
        }
        Ok(encoded)
    }

    /// Ingests a `kylver_shell_panel_v1.commit_frame` notification for `panel_id` and encodes its
    /// Rune render pass directly into the caller's shared `encoder` without submitting.
    ///
    /// Designed for Stage B [`PanelTargetMode::InternalTexture`] single-pass compositing so dirty
    /// panel updates and [`crate::SceneCompositor::encode_scene_pass`] share one
    /// `wgpu::CommandEncoder` and one `wgpu::Queue::submit`.
    ///
    /// - If a previously queued commit was awaiting [`Self::encode_dirty_panels`], its incremental
    ///   dirty `R8` atlas rows are first synced into [`MirrorAtlas`] so glyphs are never dropped.
    /// - If `commit.frame_seq` matches the previously rendered frame and the panel target has not
    ///   been invalidated, performs **zero** `memfd` reads and **zero** GPU work and returns
    ///   `Ok(false)`.
    /// - Otherwise, checks out a warm [`Renderer`] from the idle pool (if unattached), decodes
    ///   instances from [`ShmRingReader`], syncs dirty `R8` rows into [`MirrorAtlas`], prepares
    ///   and encodes Rune's render pass directly into `encoder`, and returns `Ok(true)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::PanelNotFound`],
    /// [`GpuError::RingNotAttached`], [`GpuError::ShmRing`], [`GpuError::RendererInit`],
    /// [`GpuError::AtlasWidthUnsupported`], or [`GpuError::AtlasHeightExceeded`].
    pub fn ingest_commit_into_encoder(
        &mut self,
        panel_id: PanelId,
        commit: &FrameCommitMeta,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<bool, GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let panel = self
            .panels
            .get_mut(&panel_id)
            .ok_or(GpuError::PanelNotFound(panel_id))?;
        sync_superseded_pending_commit(panel)?;
        PanelFrame {
            ctx: &self.ctx,
            idle_renderers: &mut self.idle_renderers,
            frame_counter: self.frame_counter,
        }
        .encode_panel_commit(panel, commit, encoder)
    }

    /// Ingests a `kylver_shell_panel_v1.commit_frame` notification for `panel_id`.
    ///
    /// - If a previously queued commit was awaiting [`Self::encode_dirty_panels`], its incremental
    ///   dirty `R8` atlas rows are first synced into [`MirrorAtlas`] so glyphs are never dropped.
    /// - If `commit.frame_seq` matches the previously rendered frame and the panel target has not
    ///   been invalidated by a resize, ring re-attach, or GPU reset, performs **zero** `memfd`
    ///   reads and **zero** GPU work and returns `Ok(false)`.
    /// - Otherwise, checks out a warm [`Renderer`] from the idle pool (if unattached), decodes the
    ///   128-byte [`Instance`] stream safely from the attached [`ShmRingReader`], syncs dirty `R8`
    ///   glyph atlas rows via [`MirrorAtlas::sync_from_ring`], renders with Rune's [`Renderer`],
    ///   updates [`MemfdPanelSurface::output`] (for Stage A `Dmabuf`/`Offscreen` modes) and
    ///   [`MemfdPanelSurface::glass_spec`], and returns `Ok(true)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::PanelNotFound`],
    /// [`GpuError::RingNotAttached`], [`GpuError::ShmRing`], [`GpuError::RendererInit`],
    /// [`GpuError::AtlasWidthUnsupported`], [`GpuError::AtlasHeightExceeded`], [`GpuError::Poll`],
    /// or [`GpuError::DmabufExport`].
    pub fn ingest_commit(
        &mut self,
        panel_id: PanelId,
        commit: &FrameCommitMeta,
    ) -> Result<bool, GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let panel = self
            .panels
            .get_mut(&panel_id)
            .ok_or(GpuError::PanelNotFound(panel_id))?;
        sync_superseded_pending_commit(panel)?;

        if panel.reuse_frame(commit) {
            return Ok(false);
        }

        let mut encoder =
            self.ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-memfd-panel-pass"),
                });
        let encoded = PanelFrame {
            ctx: &self.ctx,
            idle_renderers: &mut self.idle_renderers,
            frame_counter: self.frame_counter,
        }
        .encode_panel_commit(panel, commit, &mut encoder)?;
        if !encoded {
            return Ok(false);
        }

        panel.submit_frame(&self.ctx, encoder)?;
        Ok(true)
    }

    /// Recreates the shared [`VulkanHostContext`] and every registered panel's backing render
    /// target atomically, draining pooled idle renderers and detaching stale per-panel renderers
    /// cleanly before old `VkDevice` teardown (`GPU_LOST` / `gpu_reset` recovery).
    ///
    /// Each panel's [`MirrorAtlas`] is invalidated so its next commit lazily checks out a fresh
    /// [`Renderer`] on the recreated device and repopulates its GPU glyph texture cleanly. If
    /// recreating the context or any panel target fails, registered panels remain intact so panels
    /// never hold mixed old/new `wgpu::Device` handles.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] or [`GpuError::DmabufExport`] if rebuilding the device or
    /// any panel target fails.
    pub fn handle_gpu_reset(&mut self) -> Result<(), GpuError> {
        info!(
            panels = self.panels.len(),
            idle_renderers = self.idle_renderers.len(),
            mode = ?self.target_mode,
            "recreating VulkanHostContext and panel targets after GPU_LOST"
        );
        // Clear pooled idle renderers before recreating VulkanHostContext so their GPU resources
        // release cleanly on the old VkDevice ahead of device teardown.
        self.idle_renderers.clear();

        let next_ctx = VulkanHostContext::new_for_drm_node(self.ctx.preferred_drm_node())?;
        let mut replacements = Vec::with_capacity(self.panels.len());
        for (&id, panel) in &self.panels {
            let target =
                PanelBackingTarget::new(&next_ctx, panel.width, panel.height, self.target_mode)?;
            replacements.push((id, target));
        }

        // Drop all old per-panel renderers, targets, and outputs before replacing `self.ctx` so
        // every old-device resource drops before the old `VkDevice` tears down.
        for (id, target) in replacements {
            if let Some(panel) = self.panels.get_mut(&id) {
                panel.renderer = None;
                panel.target = target;
                panel.target_generation = panel.target_generation.wrapping_add(1).max(1);
                panel.atlas.invalidate();
                panel.image_atlas.invalidate();
                panel.last_frame_seq = None;
                panel.last_output = None;
                panel.pending_commit = None;
                panel.needs_rerender = true;
            }
        }
        self.ctx = next_ctx;
        self.ctx_generation = self.ctx_generation.wrapping_add(1).max(1);
        Ok(())
    }
}

/// Returns `renderer` to `idle_renderers` if below `max_idle_renderers`, or drops it immediately
/// to strictly bound idle VRAM.
fn recycle_renderer(
    idle_renderers: &mut Vec<Renderer>,
    max_idle_renderers: usize,
    renderer: Renderer,
) {
    if idle_renderers.len() < max_idle_renderers {
        idle_renderers.push(renderer);
    }
}

/// Copies any un-synced incremental dirty `R8` glyph atlas rows from a superseded pending commit
/// into `panel.atlas` via CPU `pread` (zero GPU work) so coalesced commits between VSyncs never
/// drop newly rasterized glyphs.
fn sync_superseded_pending_commit(panel: &mut MemfdPanelSurface) -> Result<(), GpuError> {
    let Some(prev) = panel.pending_commit.take() else {
        return Ok(());
    };
    if let Some(ring) = panel.ring.as_ref() {
        ring.layout().validate_commit(&prev)?;
        let _dirty = panel.atlas.sync_from_ring(ring, &prev)?;
        let _img_dirty = panel.image_atlas.sync_from_ring(ring, &prev)?;
    }
    Ok(())
}

/// Resources shared by panel passes in a single host frame.
struct PanelFrame<'a> {
    ctx: &'a VulkanHostContext,
    idle_renderers: &'a mut Vec<Renderer>,
    frame_counter: u64,
}

impl PanelFrame<'_> {
    fn checkout_renderer(&mut self) -> Result<Renderer, GpuError> {
        if let Some(warm) = self.idle_renderers.pop() {
            return Ok(warm);
        }
        Renderer::try_new(self.ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)
    }

    /// Validates and decodes a panel commit from its `ShmRingReader`, lazily checks out a Rune
    /// `Renderer` from `idle_renderers` when needed (invalidating `MirrorAtlas` and `MirrorImageAtlas`
    /// on checkout so stale glyphs or image pages from another panel can never bleed through), syncs
    /// `MirrorAtlas` and `MirrorImageAtlas`, prepares Rune's `Renderer`, uploads RGBA8 image pages,
    /// and encodes its render pass directly into `encoder`.
    fn encode_panel_commit(
        &mut self,
        panel: &mut MemfdPanelSurface,
        commit: &FrameCommitMeta,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<bool, GpuError> {
        if panel.reuse_frame(commit) {
            return Ok(false);
        }

        let ring = panel
            .ring
            .as_ref()
            .ok_or(GpuError::RingNotAttached(panel.id))?;

        read_instances(ring, commit, &mut panel.instances)?;

        if panel.renderer.is_none() {
            let renderer = self.checkout_renderer()?;
            // A recycled or freshly created Renderer does not hold this panel's cached R8 glyph atlas
            // rows or RGBA8 image atlas pages. Invalidating both mirrors before sync forces a full
            // re-upload into the checked-out Renderer even when `commit` carries zero incremental diffs.
            panel.atlas.invalidate();
            panel.image_atlas.invalidate();
            panel.renderer = Some(renderer);
        }

        let _atlas_dirty = panel.atlas.sync_from_ring(ring, commit)?;
        let _images_dirty = panel.image_atlas.sync_from_ring(ring, commit)?;

        let Some(renderer) = panel.renderer.as_mut() else {
            return Err(GpuError::RendererInit(
                "panel renderer unexpectedly absent after checkout".to_owned(),
            ));
        };

        let device = self.ctx.device();
        let queue = self.ctx.queue();
        let viewport = (panel.width, panel.height);
        let _ranges = renderer.prepare_lists(
            device,
            queue,
            panel.atlas.atlas_mut(),
            &[panel.instances.as_slice()],
            viewport,
        );
        renderer.upload_images(device, queue, panel.image_atlas.prepare_for_upload());

        renderer.draw(encoder, panel.target.render_view(), panel.clear_color);

        panel.last_frame_seq = Some(commit.frame_seq);
        panel.last_glass = commit.glass;
        panel.last_wants_next_frame = commit.wants_next_frame;
        panel.last_active_frame = self.frame_counter;
        panel.render_count = panel.render_count.saturating_add(1);
        panel.needs_rerender = false;

        debug!(
            panel = %panel.id,
            key = %panel.key,
            frame_seq = commit.frame_seq,
            instances = commit.instance_count,
            atlas_height = panel.atlas.gpu_atlas_height(),
            dmabuf = panel.target.is_dmabuf(),
            internal_texture = panel.target.is_internal_texture(),
            "encoded out-of-process memfd panel frame"
        );

        Ok(true)
    }
}

fn read_instances(
    ring: &ShmRingReader,
    commit: &FrameCommitMeta,
    instances: &mut Vec<Instance>,
) -> Result<(), GpuError> {
    ring.layout().validate_commit(commit)?;

    let slot_idx = usize::try_from(commit.slot_idx).map_err(|_| ShmRingError::Overflow)?;
    let instance_count =
        usize::try_from(commit.instance_count).map_err(|_| ShmRingError::Overflow)?;
    instances.resize(instance_count, Instance::zeroed());
    if instance_count > 0 {
        let raw_bytes: &mut [u8] = bytemuck::cast_slice_mut(instances.as_mut_slice());
        ring.read_slot_instances_into(slot_idx, commit.instance_count, raw_bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
