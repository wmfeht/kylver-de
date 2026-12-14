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
use kylver_core::Size;
use kylver_protocol::shm_ring::{
    FrameCommitMeta, INSTANCE_BYTE_SIZE, PanelGlassSpec, ShmRingError, ShmRingReader,
};
use kylver_tokens::Rgba;
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use tracing::{debug, info};

use crate::atlas_mirror::MirrorAtlas;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{ExportedDmabuf, PanelRenderOutput, PanelRenderTarget};
use crate::error::GpuError;
use crate::image_atlas_mirror::MirrorImageAtlas;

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

/// Direct `wgpu::Texture` backing a panel in [`PanelTargetMode::InternalTexture`] mode.
struct InternalPanelTexture {
    // Field order is load-bearing: `view` MUST drop before `texture` so the `wgpu::TextureView`
    // is always released before its parent `wgpu::Texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl fmt::Debug for InternalPanelTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InternalPanelTexture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl InternalPanelTexture {
    fn new(ctx: &VulkanHostContext, width: u32, height: u32) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let format = OFFSCREEN_FORMAT;
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-panel-internal-tex"),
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
        Ok(Self {
            view,
            texture,
            width,
            height,
            format,
        })
    }
}

/// Internal panel backing target supporting both Stage A (`PanelRenderTarget`) and Stage B
/// (`InternalTexture`) allocation modes without altering `dmabuf_bridge`.
#[derive(Debug)]
enum PanelBackingTarget {
    Legacy(PanelRenderTarget),
    InternalTexture(InternalPanelTexture),
}

impl PanelBackingTarget {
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
            PanelTargetMode::InternalTexture => Ok(Self::InternalTexture(
                InternalPanelTexture::new(ctx, width, height)?,
            )),
        }
    }

    const fn render_view(&self) -> &wgpu::TextureView {
        match self {
            Self::Legacy(target) => target.view(),
            Self::InternalTexture(target) => &target.view,
        }
    }

    const fn sampleable_view(&self) -> Option<&wgpu::TextureView> {
        match self {
            Self::InternalTexture(target) => Some(&target.view),
            Self::Legacy(PanelRenderTarget::Dmabuf(target)) => Some(target.view()),
            Self::Legacy(PanelRenderTarget::Offscreen(_)) => None,
        }
    }

    const fn internal_texture(&self) -> Option<&wgpu::Texture> {
        match self {
            Self::InternalTexture(target) => Some(&target.texture),
            Self::Legacy(_) => None,
        }
    }

    const fn format(&self) -> wgpu::TextureFormat {
        match self {
            Self::InternalTexture(target) => target.format,
            Self::Legacy(_) => OFFSCREEN_FORMAT,
        }
    }

    const fn is_dmabuf(&self) -> bool {
        match self {
            Self::Legacy(target) => target.is_dmabuf(),
            Self::InternalTexture(_) => false,
        }
    }

    const fn exported_dmabuf(&self) -> Option<&ExportedDmabuf> {
        match self {
            Self::Legacy(PanelRenderTarget::Dmabuf(target)) => Some(target.dmabuf()),
            Self::Legacy(PanelRenderTarget::Offscreen(_)) | Self::InternalTexture(_) => None,
        }
    }

    const fn is_internal_texture(&self) -> bool {
        matches!(self, Self::InternalTexture(_))
    }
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

impl fmt::Debug for MemfdPanelSurface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemfdPanelSurface")
            .field("id", &self.id)
            .field("key", &self.key)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("has_ring", &self.ring.is_some())
            .field("has_renderer", &self.renderer.is_some())
            .field("atlas", &self.atlas)
            .field("image_atlas", &self.image_atlas)
            .field("target", &self.target)
            .field("target_generation", &self.target_generation)
            .field("last_frame_seq", &self.last_frame_seq)
            .field("last_glass", &self.last_glass)
            .field("last_wants_next_frame", &self.last_wants_next_frame)
            .field("has_pending_commit", &self.pending_commit.is_some())
            .field("last_active_frame", &self.last_active_frame)
            .field("render_count", &self.render_count)
            .finish_non_exhaustive()
    }
}

impl MemfdPanelSurface {
    /// Returns this panel's numeric identifier.
    #[must_use]
    pub const fn id(&self) -> PanelId {
        self.id
    }

    /// Returns this panel's symbolic string key (e.g. `"bar-HDMI-A-1"` or `"start-menu"`).
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Returns the panel render target width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the panel render target height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns the panel dimensions as a compositor [`kylver_core::Size`].
    #[must_use]
    pub fn size(&self) -> Size {
        Size::new(
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.height).unwrap_or(i32::MAX),
        )
    }

    /// Returns the RGBA clear color used before drawing this panel's Rune instances.
    #[must_use]
    pub const fn clear_color(&self) -> [f32; 4] {
        self.clear_color
    }

    /// Returns `true` if a `memfd` [`ShmRingReader`] is currently attached.
    #[must_use]
    pub const fn has_ring(&self) -> bool {
        self.ring.is_some()
    }

    /// Returns `true` if this panel renders into a zero-copy Vulkan DMA-BUF target.
    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        self.target.is_dmabuf()
    }

    /// Returns the live [`ExportedDmabuf`] backing this panel when allocated as a zero-copy Vulkan
    /// DMA-BUF target (`PanelTargetMode::DmabufOrPixels` on DMA-BUF-capable drivers), independent
    /// of [`Self::output`].
    ///
    /// Allows bare-metal DRM backends to export the panel's scanout framebuffer for KMS hardware
    /// overlay promotion while still sampling [`Self::texture_view`] inside single-pass
    /// compositing.
    #[must_use]
    pub const fn exported_dmabuf(&self) -> Option<&ExportedDmabuf> {
        self.target.exported_dmabuf()
    }

    /// Returns `true` if this panel renders directly into an internal `wgpu::Texture`
    /// ([`PanelTargetMode::InternalTexture`]).
    #[must_use]
    pub const fn is_internal_texture(&self) -> bool {
        self.target.is_internal_texture()
    }

    /// Returns the sampleable `wgpu::TextureView` for direct single-pass compositing when the
    /// backing target supports `TEXTURE_BINDING` (`InternalTexture` or `Dmabuf`), or `None` for
    /// `Offscreen` CPU-readback targets.
    #[must_use]
    pub const fn texture_view(&self) -> Option<&wgpu::TextureView> {
        self.target.sampleable_view()
    }

    /// Returns the underlying `wgpu::Texture` when this panel is in
    /// [`PanelTargetMode::InternalTexture`] mode.
    #[must_use]
    pub const fn texture(&self) -> Option<&wgpu::Texture> {
        self.target.internal_texture()
    }

    /// Returns the `wgpu::TextureFormat` of this panel's render target
    /// (`rune::render::OFFSCREEN_FORMAT`, i.e. `Rgba8Unorm`).
    #[must_use]
    pub const fn texture_format(&self) -> wgpu::TextureFormat {
        self.target.format()
    }

    /// Returns a monotonic non-zero generation counter that advances only when the underlying GPU
    /// render target allocation is replaced (on initial registration, resize, or `GPU_LOST`
    /// recovery).
    ///
    /// Compositors can key cached `wgpu::BindGroup` (or Stage A `EGLImage` / `GlesTexture`)
    /// handles on `(PanelId, target_generation)` to avoid per-frame re-import or bind-group churn.
    #[must_use]
    pub const fn target_generation(&self) -> u64 {
        self.target_generation
    }

    /// Returns the most recently rendered `frame_seq`, if any frame has been rendered.
    #[must_use]
    pub const fn last_frame_seq(&self) -> Option<u32> {
        self.last_frame_seq
    }

    /// Returns the frosted-glass backdrop blur and opacity metadata from the latest commit.
    #[must_use]
    pub const fn glass_spec(&self) -> PanelGlassSpec {
        self.last_glass
    }

    /// Returns whether the panel requested another frame tick on its latest commit.
    #[must_use]
    pub const fn wants_next_frame(&self) -> bool {
        self.last_wants_next_frame
    }

    /// Returns `true` if a commit has been queued via [`MemfdPanelHost::queue_commit`] and is
    /// waiting for [`MemfdPanelHost::encode_dirty_panels`].
    #[must_use]
    pub const fn has_pending_commit(&self) -> bool {
        self.pending_commit.is_some()
    }

    /// Returns `true` if this panel currently holds a checked-out Rune [`Renderer`].
    #[must_use]
    pub const fn has_renderer(&self) -> bool {
        self.renderer.is_some()
    }

    /// Returns the host frame counter value from this panel's most recent commit or render.
    #[must_use]
    pub const fn last_active_frame(&self) -> u64 {
        self.last_active_frame
    }

    /// Returns the total number of GPU frames rendered for this panel.
    #[must_use]
    pub const fn render_count(&self) -> u64 {
        self.render_count
    }

    /// Returns the most recent [`PanelRenderOutput`] produced for this panel, if any.
    #[must_use]
    pub const fn output(&self) -> Option<&PanelRenderOutput> {
        self.last_output.as_ref()
    }

    /// Returns a reference to this panel's host-side [`MirrorAtlas`].
    #[must_use]
    pub const fn atlas(&self) -> &MirrorAtlas {
        &self.atlas
    }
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
            if panel.renderer.is_none()
                || panel.pending_commit.is_some()
                || panel.last_active_frame == now
            {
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
        let ctx = &self.ctx;
        let idle_renderers = &mut self.idle_renderers;
        let frame_counter = self.frame_counter;
        for panel in self.panels.values_mut() {
            let Some(commit) = panel.pending_commit.take() else {
                continue;
            };
            if encode_panel_commit(ctx, idle_renderers, frame_counter, panel, &commit, encoder)? {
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
        encode_panel_commit(
            &self.ctx,
            &mut self.idle_renderers,
            self.frame_counter,
            panel,
            commit,
            encoder,
        )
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

        if !panel.needs_rerender && panel.last_frame_seq == Some(commit.frame_seq) {
            panel.last_glass = commit.glass;
            panel.last_wants_next_frame = commit.wants_next_frame;
            return Ok(false);
        }

        let mut encoder =
            self.ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-memfd-panel-pass"),
                });
        let encoded = encode_panel_commit(
            &self.ctx,
            &mut self.idle_renderers,
            self.frame_counter,
            panel,
            commit,
            &mut encoder,
        )?;
        if !encoded {
            return Ok(false);
        }

        let Some(renderer) = panel.renderer.as_mut() else {
            return Err(GpuError::RendererInit(
                "panel renderer unexpectedly absent after encode_panel_commit".to_owned(),
            ));
        };

        match &panel.target {
            PanelBackingTarget::Legacy(legacy) => {
                legacy.encode_post_draw(&mut encoder);
                let submission = renderer.submit(self.ctx.queue(), encoder);
                if legacy.is_dmabuf() && panel.last_output.is_some() {
                    // The backing Vulkan DMA-BUF image is unchanged for this `target_generation`;
                    // wait for GPU completion without duplicating the DMA-BUF FD on every frame.
                    legacy.wait_for_submission(&self.ctx, submission)?;
                } else {
                    let output = legacy.finish_output(&self.ctx, submission)?;
                    panel.last_output = Some(output);
                }
            }
            PanelBackingTarget::InternalTexture(_) => {
                let _submission = renderer.submit(self.ctx.queue(), encoder);
            }
        }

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

/// Validates and decodes a panel commit from its `ShmRingReader`, lazily checks out a Rune
/// `Renderer` from `idle_renderers` when needed (invalidating `MirrorAtlas` and `MirrorImageAtlas`
/// on checkout so stale glyphs or image pages from another panel can never bleed through), syncs
/// `MirrorAtlas` and `MirrorImageAtlas`, prepares Rune's `Renderer`, uploads RGBA8 image pages,
/// and encodes its render pass directly into `encoder`.
fn encode_panel_commit(
    ctx: &VulkanHostContext,
    idle_renderers: &mut Vec<Renderer>,
    frame_counter: u64,
    panel: &mut MemfdPanelSurface,
    commit: &FrameCommitMeta,
    encoder: &mut wgpu::CommandEncoder,
) -> Result<bool, GpuError> {
    if !panel.needs_rerender && panel.last_frame_seq == Some(commit.frame_seq) {
        panel.last_glass = commit.glass;
        panel.last_wants_next_frame = commit.wants_next_frame;
        return Ok(false);
    }

    let ring = panel
        .ring
        .as_ref()
        .ok_or(GpuError::RingNotAttached(panel.id))?;

    ring.layout().validate_commit(commit)?;

    let slot_idx = usize::try_from(commit.slot_idx).map_err(|_| ShmRingError::Overflow)?;
    let instance_count =
        usize::try_from(commit.instance_count).map_err(|_| ShmRingError::Overflow)?;
    panel.instances.resize(instance_count, Instance::zeroed());
    if instance_count > 0 {
        let raw_bytes: &mut [u8] = bytemuck::cast_slice_mut(panel.instances.as_mut_slice());
        ring.read_slot_instances_into(slot_idx, commit.instance_count, raw_bytes)?;
    }

    if panel.renderer.is_none() {
        let renderer = if let Some(warm) = idle_renderers.pop() {
            warm
        } else {
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?
        };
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

    let device = ctx.device();
    let queue = ctx.queue();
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
    panel.last_active_frame = frame_counter;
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

#[cfg(test)]
mod tests {
    use kylver_protocol::shm_ring::{
        FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
    };
    use rune::text::ATLAS_SIZE;
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};

    use super::{DEFAULT_MAX_IDLE_RENDERERS, MemfdPanelHost, PanelId};
    use crate::atlas_mirror::ATLAS_START_ROWS;
    use crate::device::VulkanHostContext;
    use crate::dmabuf_bridge::PanelRenderOutput;

    #[derive(Clone)]
    struct LabelScene {
        label: &'static str,
        accent: Color,
    }

    fn label_scene_view(state: &LabelScene, _: &mut Cx<LabelScene>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.06,
                g: 0.08,
                b: 0.12,
                a: 1.0,
            })
            .child(el().w_full().h(10.0).fill(state.accent))
            .child(
                el().w_full().h(54.0).child(
                    text(state.label)
                        .font(TextStyle::new(28.0, 600.0))
                        .color(Color::WHITE),
                ),
            )
    }

    fn make_ring_pair(name: &str) -> (ShmRingWriter, ShmRingReader) {
        let layout = RingLayout::new(8192, ATLAS_SIZE, ATLAS_SIZE).expect("valid ring layout");
        let writer = ShmRingWriter::create(name, layout).expect("create memfd ring");
        let reader = ShmRingReader::from_fd(
            writer.try_clone_fd().expect("clone memfd"),
            writer.byte_size(),
        )
        .expect("open ShmRingReader");
        (writer, reader)
    }

    fn write_runtime_commit<S: 'static>(
        rt: &mut Runtime<S>,
        writer: &ShmRingWriter,
        slot_idx: usize,
        frame_seq: u32,
    ) -> FrameCommitMeta {
        let instance_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
        let instance_count = writer
            .write_slot_instances(slot_idx, instance_bytes)
            .expect("write instances to ring");

        let atlas_height = u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize))
            .expect("atlas height fits in u32");

        let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
            let y1 = y1.min(atlas_height);
            if y0 < y1 {
                let start = (y0 as usize) * (ATLAS_SIZE as usize);
                let end = (y1 as usize) * (ATLAS_SIZE as usize);
                writer
                    .write_slot_atlas_rows(slot_idx, y0, y1, &rt.text.atlas.data[start..end])
                    .expect("write dirty atlas rows");
                (y0, y1)
            } else {
                (0, 0)
            }
        } else {
            (0, 0)
        };

        FrameCommitMeta {
            slot_idx: u32::try_from(slot_idx).expect("slot index fits in u32"),
            frame_seq,
            instance_count,
            atlas_dirty_y_start: dirty_y0,
            atlas_dirty_y_end: dirty_y1,
            atlas_width: ATLAS_SIZE,
            atlas_height,
            glass: PanelGlassSpec::default(),
            wants_next_frame: false,
        }
    }

    fn count_bright_pixels(rgba: &[u8], width: u32, y0: u32, y1: u32, threshold: u8) -> usize {
        let mut lit = 0;
        for y in y0..y1 {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                if rgba[idx + 3] > 200
                    && (rgba[idx] >= threshold
                        || rgba[idx + 1] >= threshold
                        || rgba[idx + 2] >= threshold)
                {
                    lit += 1;
                }
            }
        }
        lit
    }

    #[test]
    fn twelve_mounted_panels_bound_renderer_vram_via_lazy_checkout_and_idle_reclamation() {
        let width = 160_u32;
        let height = 64_u32;
        let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        assert_eq!(host.max_idle_renderers(), DEFAULT_MAX_IDLE_RENDERERS);
        assert_eq!(host.frame_counter(), 0);

        let mut writers = Vec::new();
        for idx in 1..=12_u64 {
            let id = PanelId(idx);
            host.register_panel(id, format!("panel-{idx}"), width, height)
                .expect("register panel");
            let (writer, reader) = make_ring_pair(&format!("kylver-pool-{idx}"));
            host.attach_ring(id, reader).expect("attach ring");
            writers.push((id, writer));
        }

        // Mounting 12 panels must attach 0 Renderers eagerly!
        let stats0 = host.memory_stats();
        assert_eq!(stats0.panel_count, 12);
        assert_eq!(stats0.attached_renderers, 0);
        assert_eq!(stats0.idle_pooled_renderers, 0);
        assert_eq!(stats0.max_idle_renderers, DEFAULT_MAX_IDLE_RENDERERS);
        assert_eq!(
            stats0.total_target_pixel_bytes,
            12 * (width as usize) * (height as usize) * 4
        );

        let mut rt = Runtime::new(
            LabelScene {
                label: "ACTIVE",
                accent: Color {
                    r: 0.2,
                    g: 0.6,
                    b: 0.95,
                    a: 1.0,
                },
            },
            label_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        // Render only 2 active panels (#1 and #2).
        let commit_1 = write_runtime_commit(&mut rt, &writers[0].1, 0, 1);
        assert!(
            host.ingest_commit(PanelId(1), &commit_1)
                .expect("render #1")
        );
        // Re-mark full atlas dirty for panel #2's independent ring.
        let atlas_rows =
            u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize)).expect("atlas rows");
        rt.text.atlas.dirty = Some((0, atlas_rows));
        let commit_2 = write_runtime_commit(&mut rt, &writers[1].1, 0, 1);
        assert!(
            host.ingest_commit(PanelId(2), &commit_2)
                .expect("render #2")
        );

        let stats_active = host.memory_stats();
        assert_eq!(stats_active.attached_renderers, 2);
        assert_eq!(stats_active.idle_pooled_renderers, 0);
        assert!(stats_active.total_atlas_cpu_bytes > 0);
        assert!(host.panel(PanelId(1)).expect("p1").has_renderer());
        assert!(host.panel(PanelId(2)).expect("p2").has_renderer());
        assert!(!host.panel(PanelId(3)).expect("p3").has_renderer());

        // Advance 5 frames; touch panel #1 on frame 4 while panel #2 stays idle since frame 0.
        for _ in 0..4 {
            host.advance_frame();
        }
        let commit_1b = FrameCommitMeta {
            frame_seq: 2,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            ..commit_1
        };
        assert!(
            host.ingest_commit(PanelId(1), &commit_1b)
                .expect("render #1 frame 2")
        );
        host.advance_frame();
        assert_eq!(host.frame_counter(), 5);

        // Reclaiming panels idle >= 3 frames must reclaim panel #2 only, keeping panel #1 attached
        // and preserving panel #2's rendered output intact!
        let reclaimed = host.reclaim_idle_renderers(3);
        assert_eq!(reclaimed, 1);
        assert!(host.panel(PanelId(1)).expect("p1").has_renderer());
        assert!(!host.panel(PanelId(2)).expect("p2").has_renderer());
        assert!(
            host.panel(PanelId(2))
                .expect("p2")
                .output()
                .and_then(PanelRenderOutput::as_pixels)
                .is_some(),
            "reclaiming an idle Renderer must keep the panel's rendered output intact"
        );
        let stats_after_reclaim = host.memory_stats();
        assert_eq!(stats_after_reclaim.attached_renderers, 1);
        assert_eq!(stats_after_reclaim.idle_pooled_renderers, 1);

        // Explicit release on panel #1 moves its Renderer into the idle pool too.
        assert!(host.release_panel_renderer(PanelId(1)));
        assert!(!host.release_panel_renderer(PanelId(1)));
        assert_eq!(host.memory_stats().attached_renderers, 0);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 2);

        // Render 6 panels concurrently on the current frame.
        let mut last_commit_1 = None;
        for (id, writer) in writers.iter().take(6) {
            rt.text.atlas.dirty = Some((0, atlas_rows));
            let commit = write_runtime_commit(&mut rt, writer, 1, 10);
            assert!(host.ingest_commit(*id, &commit).expect("render batch"));
            if *id == PanelId(1) {
                last_commit_1 = Some(commit);
            }
        }
        assert_eq!(host.memory_stats().attached_renderers, 6);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);

        // Panels active on the current frame MUST NEVER be reclaimed even when threshold == 0.
        assert_eq!(host.reclaim_idle_renderers(0), 0);
        assert_eq!(host.memory_stats().attached_renderers, 6);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);

        // Queue a pending commit on panel #1, then advance a frame: panel #1 has a pending commit
        // and must NOT be reclaimed, while the other 5 idle panels reclaim cleanly (capped at 4).
        let pending_1 = FrameCommitMeta {
            frame_seq: 11,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            ..last_commit_1.expect("panel #1 commit recorded")
        };
        host.queue_commit(PanelId(1), pending_1)
            .expect("queue pending commit on #1");
        host.advance_frame();
        assert_eq!(host.reclaim_idle_renderers(1), 5);
        assert!(
            host.panel(PanelId(1)).expect("p1").has_renderer(),
            "panel with pending_commit must not be reclaimed"
        );
        assert_eq!(host.memory_stats().attached_renderers, 1);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 4);

        // After encoding panel #1's pending commit and advancing another frame, panel #1 reclaims
        // too while idle_pooled_renderers stays strictly capped at max_idle_renderers (4).
        let mut enc =
            host.context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-test-pending-drain"),
                });
        assert_eq!(
            host.encode_dirty_panels(&mut enc)
                .expect("encode pending #1"),
            1
        );
        host.context().queue().submit(Some(enc.finish()));
        // Still on the current frame -> must not reclaim yet.
        assert_eq!(host.reclaim_idle_renderers(1), 0);
        host.advance_frame();
        assert_eq!(host.reclaim_idle_renderers(1), 1);

        let stats_capped = host.memory_stats();
        assert_eq!(stats_capped.attached_renderers, 0);
        assert_eq!(stats_capped.idle_pooled_renderers, 4);
        assert!(
            stats_capped.attached_renderers + stats_capped.idle_pooled_renderers
                <= stats_capped.max_idle_renderers
        );

        // Lowering max_idle_renderers immediately trims pooled renderers.
        host.set_max_idle_renderers(2);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 2);
        assert_eq!(host.memory_stats().max_idle_renderers, 2);
    }

    #[test]
    fn recycled_renderer_reuploads_full_mirror_atlas_preventing_stale_glyph_corruption() {
        let width = 200_u32;
        let height = 72_u32;

        // Two completely independent CPU-only Rune runtimes with distinct glyph sets ("ALPHA" vs
        // "OMEGA") occupying overlapping top atlas rows `0..N`.
        let mut rt_alpha = Runtime::new(
            LabelScene {
                label: "ALPHA",
                accent: Color {
                    r: 0.10,
                    g: 0.45,
                    b: 0.95,
                    a: 1.0,
                },
            },
            label_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt_alpha.set_font_smoothing(FontSmoothing::Off);
        let _ = rt_alpha.frame(0.0);

        let mut rt_omega = Runtime::new(
            LabelScene {
                label: "OMEGA",
                accent: Color {
                    r: 0.95,
                    g: 0.55,
                    b: 0.10,
                    a: 1.0,
                },
            },
            label_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt_omega.set_font_smoothing(FontSmoothing::Off);
        let _ = rt_omega.frame(0.0);

        let (writer_a, reader_a) = make_ring_pair("kylver-recycle-alpha");
        let (writer_b, reader_b) = make_ring_pair("kylver-recycle-omega");

        let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        // Restrict idle pool to 1 so Panel A and Panel B are guaranteed to share the exact same
        // physical Rune Renderer instance across handoffs.
        host.set_max_idle_renderers(1);

        let panel_a = PanelId(10);
        let panel_b = PanelId(20);
        host.register_panel(panel_a, "alpha", width, height)
            .expect("register alpha");
        host.register_panel(panel_b, "omega", width, height)
            .expect("register omega");
        host.attach_ring(panel_a, reader_a).expect("attach alpha");
        host.attach_ring(panel_b, reader_b).expect("attach omega");

        // 1. Render Panel B ("OMEGA") and capture exact baseline pixels.
        let commit_b1 = write_runtime_commit(&mut rt_omega, &writer_b, 0, 1);
        assert!(commit_b1.atlas_dirty_y_end > 0);
        assert!(host.ingest_commit(panel_b, &commit_b1).expect("render B1"));
        let expected_omega_rgba = host
            .panel(panel_b)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("B1 pixels")
            .to_vec();
        assert!(
            count_bright_pixels(&expected_omega_rgba, width, 10, height, 180) > 30,
            "expected visible OMEGA glyph pixels"
        );

        // 2. Release Panel B's Renderer into the 1-slot idle pool.
        assert!(host.release_panel_renderer(panel_b));
        assert_eq!(host.memory_stats().attached_renderers, 0);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 1);

        // 3. Render Panel A ("ALPHA") — checks out Panel B's recycled Renderer and overwrites its
        //    GPU glyph atlas rows with "ALPHA" glyphs!
        let commit_a1 = write_runtime_commit(&mut rt_alpha, &writer_a, 0, 1);
        assert!(commit_a1.atlas_dirty_y_end > 0);
        assert!(host.ingest_commit(panel_a, &commit_a1).expect("render A1"));
        assert_eq!(host.memory_stats().attached_renderers, 1);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
        let alpha_rgba = host
            .panel(panel_a)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("A1 pixels")
            .to_vec();
        assert_ne!(
            alpha_rgba, expected_omega_rgba,
            "ALPHA and OMEGA must render distinct pixels"
        );

        // 4. Release Panel A's Renderer (now holding ALPHA glyphs in GPU VRAM) back to the pool.
        assert!(host.release_panel_renderer(panel_a));
        assert_eq!(host.memory_stats().attached_renderers, 0);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 1);

        // 5. Render Panel B again with `atlas_dirty == 0..0` (zero incremental glyph rows in the
        //    commit). Checkout MUST invalidate Panel B's MirrorAtlas and re-upload Panel B's
        //    cached OMEGA rows onto the recycled Renderer so pixels match OMEGA byte-for-byte!
        let commit_b2 = FrameCommitMeta {
            frame_seq: 2,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            ..commit_b1
        };
        assert!(host.ingest_commit(panel_b, &commit_b2).expect("render B2"));
        assert_eq!(host.memory_stats().attached_renderers, 1);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);

        let actual_b2_rgba = host
            .panel(panel_b)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("B2 pixels");
        assert_eq!(
            actual_b2_rgba,
            expected_omega_rgba.as_slice(),
            "recycled Renderer must re-upload Panel B's MirrorAtlas rows cleanly with zero ALPHA glyph bleed"
        );
    }

    #[test]
    fn unregister_recycles_up_to_cap_and_gpu_reset_drains_idle_pool_cleanly() {
        let width = 128_u32;
        let height = 64_u32;
        let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        host.set_max_idle_renderers(2);

        let mut rt = Runtime::new(
            LabelScene {
                label: "RESET",
                accent: Color {
                    r: 0.3,
                    g: 0.8,
                    b: 0.4,
                    a: 1.0,
                },
            },
            label_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        let atlas_rows =
            u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize)).expect("atlas rows");

        for idx in 1..=3_u64 {
            let id = PanelId(idx);
            host.register_panel(id, format!("unreg-{idx}"), width, height)
                .expect("register");
            let (writer, reader) = make_ring_pair(&format!("kylver-unreg-{idx}"));
            host.attach_ring(id, reader).expect("attach");
            rt.text.atlas.dirty = Some((0, atlas_rows));
            let commit = write_runtime_commit(&mut rt, &writer, 0, 1);
            assert!(host.ingest_commit(id, &commit).expect("render"));
        }
        assert_eq!(host.memory_stats().attached_renderers, 3);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);

        // Unregistering recycles warm Renderers into idle_renderers up to max_idle_renderers (2).
        let removed_1 = host.unregister_panel(PanelId(1)).expect("unregister #1");
        assert!(!removed_1.has_renderer());
        assert_eq!(host.memory_stats().idle_pooled_renderers, 1);

        let _ = host.unregister_panel(PanelId(2)).expect("unregister #2");
        assert_eq!(host.memory_stats().idle_pooled_renderers, 2);

        // Third unregister exceeds cap (2), so excess Renderer is dropped instead of growing pool.
        let _ = host.unregister_panel(PanelId(3)).expect("unregister #3");
        assert_eq!(host.memory_stats().idle_pooled_renderers, 2);
        assert_eq!(host.memory_stats().panel_count, 0);

        // Register panel #4, render it (pops 1 warm Renderer, leaving 1 in idle_renderers).
        let p4 = PanelId(4);
        host.register_panel(p4, "survivor", width, height)
            .expect("register #4");
        let (writer_4, reader_4) = make_ring_pair("kylver-survivor-4");
        host.attach_ring(p4, reader_4).expect("attach #4");
        rt.text.atlas.dirty = Some((0, atlas_rows));
        let commit_4 = write_runtime_commit(&mut rt, &writer_4, 0, 1);
        assert!(host.ingest_commit(p4, &commit_4).expect("render #4"));
        let before_rgba = host
            .panel(p4)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("p4 before reset")
            .to_vec();
        assert_eq!(host.memory_stats().attached_renderers, 1);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 1);

        // Simulate GPU_LOST + handle_gpu_reset: must drain idle_renderers AND detach old per-panel
        // renderers cleanly before old VkDevice teardown.
        host.context().mark_lost();
        let prev_gen = host.context_generation();
        host.handle_gpu_reset().expect("handle_gpu_reset");
        assert_eq!(host.context_generation(), prev_gen + 1);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
        assert_eq!(host.memory_stats().attached_renderers, 0);

        // Subsequent commit with `0..0` dirty rows must lazily allocate a fresh Renderer on the new
        // VkDevice and reproduce the exact pixels cleanly.
        let commit_4_after = FrameCommitMeta {
            frame_seq: 2,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            ..commit_4
        };
        assert!(
            host.ingest_commit(p4, &commit_4_after)
                .expect("render #4 after reset")
        );
        let after_rgba = host
            .panel(p4)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("p4 after reset");
        assert_eq!(after_rgba, before_rgba.as_slice());
        assert_eq!(host.memory_stats().attached_renderers, 1);
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
    }

    #[derive(Clone)]
    struct GrownAtlasScene {
        phase: u8,
    }

    fn grown_atlas_scene_view(state: &GrownAtlasScene, _: &mut Cx<GrownAtlasScene>) -> El {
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
                // Upper band glyphs placed in rows < 256 of the R8 glyph atlas.
                el().w_full().h(40.0).child(
                    text("TOP BAND 0123")
                        .font(TextStyle::new(22.0, 600.0))
                        .color(Color::WHITE),
                ),
            );

        let sample =
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()_+-=[]{}";
        if state.phase >= 1 {
            // Rasterize large glyph sets so the shelf allocator grows past ATLAS_START_ROWS (256)
            // into rows 256..512+.
            for &sz in &[
                18.0_f32, 24.0, 28.0, 36.0, 42.0, 48.0, 54.0, 60.0, 66.0, 72.0,
            ] {
                root = root.child(
                    el().w_full().h(10.0).child(
                        text(sample)
                            .font(TextStyle::new(sz, 400.0))
                            .color(Color::WHITE),
                    ),
                );
            }
            // Lower visible marker rendered from glyphs allocated above row 256.
            root = root.child(
                el().w_full().h(48.0).child(
                    text("OMEGA-512")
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

    #[test]
    fn recycled_renderer_preserves_grown_atlas_past_256_rows_on_zero_dirty_commit() {
        let width = 380_u32;
        let height = 240_u32;

        // Panel B starts with rows < 256, then grows its glyph atlas past ATLAS_START_ROWS (256).
        let mut rt_grown = Runtime::new(
            GrownAtlasScene { phase: 0 },
            grown_atlas_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt_grown.set_font_smoothing(FontSmoothing::Off);
        let _ = rt_grown.frame(0.0);

        let mut rt_alpha = Runtime::new(
            LabelScene {
                label: "ALPHA",
                accent: Color {
                    r: 0.10,
                    g: 0.45,
                    b: 0.95,
                    a: 1.0,
                },
            },
            label_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt_alpha.set_font_smoothing(FontSmoothing::Off);
        let _ = rt_alpha.frame(0.0);

        let (writer_a, reader_a) = make_ring_pair("kylver-grown-alpha");
        let (writer_b, reader_b) = make_ring_pair("kylver-grown-omega");

        let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        host.set_max_idle_renderers(1);

        let panel_a = PanelId(100);
        let panel_b = PanelId(200);
        host.register_panel(panel_a, "alpha-small", width, height)
            .expect("register A");
        host.register_panel(panel_b, "omega-grown", width, height)
            .expect("register B");
        host.attach_ring(panel_a, reader_a).expect("attach A");
        host.attach_ring(panel_b, reader_b).expect("attach B");

        // 1. Panel B initial frame (< 256 rows), then phase 1 growing past 256 rows.
        let commit_b1 = write_runtime_commit(&mut rt_grown, &writer_b, 0, 1);
        assert!(commit_b1.atlas_dirty_y_end <= ATLAS_START_ROWS);
        assert!(host.ingest_commit(panel_b, &commit_b1).expect("render B1"));

        let _ = rt_grown.update_if(|s, tx| {
            s.phase = 1;
            tx.settle();
            true
        });
        let _ = rt_grown.frame(0.016);
        let commit_b2 = write_runtime_commit(&mut rt_grown, &writer_b, 1, 2);
        assert!(
            commit_b2.atlas_height > ATLAS_START_ROWS
                && commit_b2.atlas_dirty_y_end > ATLAS_START_ROWS,
            "Panel B must grow glyph atlas past 256 rows, got height={} dirty={}..{}",
            commit_b2.atlas_height,
            commit_b2.atlas_dirty_y_start,
            commit_b2.atlas_dirty_y_end,
        );
        assert!(host.ingest_commit(panel_b, &commit_b2).expect("render B2"));

        let expected_grown_rgba = {
            let panel = host.panel(panel_b).expect("panel B");
            assert!(panel.atlas().gpu_atlas_height() >= 512);
            assert!(panel.atlas().max_seen_row() > ATLAS_START_ROWS);
            let rgba = panel
                .output()
                .and_then(PanelRenderOutput::as_pixels)
                .expect("B2 pixels")
                .to_vec();
            assert!(
                count_bright_pixels(&rgba, width, 0, 40, 180) > 30,
                "expected bright glyphs in upper band (< 256 atlas rows)"
            );
            assert!(
                count_bright_pixels(&rgba, width, 140, height, 180) > 40,
                "expected bright glyphs in lower band (> 256 atlas rows)"
            );
            rgba
        };

        // 2. Release Panel B's grown Renderer to the 1-slot idle pool, let Panel A render with
        //    that recycled Renderer (overwriting top GPU atlas rows with ALPHA), then release A.
        assert!(host.release_panel_renderer(panel_b));
        let commit_a1 = write_runtime_commit(&mut rt_alpha, &writer_a, 0, 1);
        assert!(host.ingest_commit(panel_a, &commit_a1).expect("render A1"));
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
        assert!(host.release_panel_renderer(panel_a));
        assert_eq!(host.memory_stats().idle_pooled_renderers, 1);

        // 3. Panel B renders a `0..0` dirty-row commit on that recycled Renderer: both upper
        //    (< 256) and lower (> 256) glyphs must match byte-for-byte with zero ALPHA bleed!
        let commit_b3 = FrameCommitMeta {
            frame_seq: 3,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            ..commit_b2
        };
        assert!(host.ingest_commit(panel_b, &commit_b3).expect("render B3"));
        let actual_b3_rgba = host
            .panel(panel_b)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("B3 pixels");
        assert_eq!(
            actual_b3_rgba,
            expected_grown_rgba.as_slice(),
            "recycled Renderer must re-upload both <256 and >256 atlas rows cleanly on 0..0 dirty commit"
        );

        // 4. Also verify checking out a brand-new 256-row Renderer (empty idle pool) onto grown
        //    Panel B with `0..0` dirty rows grows the fresh Renderer's GPU atlas to >= 512 and
        //    reproduces every pixel byte-for-byte!
        host.set_max_idle_renderers(0);
        assert!(host.release_panel_renderer(panel_b));
        assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
        let commit_b4 = FrameCommitMeta {
            frame_seq: 4,
            atlas_dirty_y_start: 0,
            atlas_dirty_y_end: 0,
            ..commit_b2
        };
        assert!(host.ingest_commit(panel_b, &commit_b4).expect("render B4"));
        let actual_b4_rgba = host
            .panel(panel_b)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("B4 pixels");
        assert_eq!(
            actual_b4_rgba,
            expected_grown_rgba.as_slice(),
            "fresh 256-row Renderer checked out onto >256-row panel must grow and upload all rows cleanly on 0..0 dirty commit"
        );
    }

    #[test]
    fn memfd_panel_host_renders_kind_image_textures_and_survives_renderer_recycling_and_gpu_reset()
    {
        use kylver_protocol::shm_ring::ImagePageUpdate;
        use rune::{Pixels, SurfaceFit};

        let ctx = VulkanHostContext::new().expect("create VulkanHostContext");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        host.set_max_idle_renderers(1);

        let (width, height) = (160_u32, 90_u32);
        let panel_a = PanelId(201);
        let panel_b = PanelId(202);
        host.register_panel(panel_a, "wallpaper-a", width, height)
            .expect("register A");
        host.register_panel(panel_b, "wallpaper-b", width, height)
            .expect("register B");

        #[derive(Clone)]
        struct ImgScene {
            pixels: Option<Pixels>,
        }
        fn img_view(s: &ImgScene, _: &mut Cx<ImgScene>) -> El {
            let mut root = el().w_full().h_full().fill(Color {
                r: 0.05,
                g: 0.05,
                b: 0.08,
                a: 1.0,
            });
            if let Some(px) = s.pixels.as_ref() {
                root = root.child(
                    el().size(120.0, 68.0)
                        .absolute(20.0, 11.0)
                        .pixels_fit(px, SurfaceFit::Fill),
                );
            }
            root
        }

        let make_solid_pixels = |rgba: [u8; 4]| -> Pixels {
            let mut buf = Vec::with_capacity(64 * 36 * 4);
            for _ in 0..(64 * 36) {
                buf.extend_from_slice(&rgba);
            }
            Pixels::from_rgba(64, 36, buf)
        };

        let mut rt_a = Runtime::new(
            ImgScene {
                pixels: Some(make_solid_pixels([230, 35, 195, 255])),
            },
            img_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt_a.set_font_smoothing(FontSmoothing::Off);
        rt_a.set_transparent(true);
        let _ = rt_a.frame(0.0);

        let mut rt_b = Runtime::new(
            ImgScene {
                pixels: Some(make_solid_pixels([25, 215, 235, 255])),
            },
            img_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt_b.set_font_smoothing(FontSmoothing::Off);
        rt_b.set_transparent(true);
        let _ = rt_b.frame(0.0);

        let layout =
            RingLayout::with_image_region(256, ATLAS_SIZE, 256, 4 * 1024 * 1024).expect("v2");
        let writer_a = ShmRingWriter::create("img-panel-a", layout).expect("writer A");
        let writer_b = ShmRingWriter::create("img-panel-b", layout).expect("writer B");
        host.attach_ring(
            panel_a,
            ShmRingReader::from_fd(writer_a.try_clone_fd().expect("fd A"), writer_a.byte_size())
                .expect("reader A"),
        )
        .expect("attach A");
        host.attach_ring(
            panel_b,
            ShmRingReader::from_fd(writer_b.try_clone_fd().expect("fd B"), writer_b.byte_size())
                .expect("reader B"),
        )
        .expect("attach B");

        let write_img_commit = |rt: &mut Runtime<ImgScene>,
                                writer: &ShmRingWriter,
                                slot_idx: usize,
                                frame_seq: u32,
                                send_full_images: bool|
         -> FrameCommitMeta {
            let meta = write_runtime_commit(rt, writer, slot_idx, frame_seq);
            let page_count = rt.images.pages.len() as u32;
            let updates: Vec<ImagePageUpdate<'_>> = if send_full_images {
                rt.images
                    .pages
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.is_active())
                    .map(|(idx, p)| ImagePageUpdate {
                        page_idx: idx as u32,
                        active: true,
                        width: p.width,
                        height: p.height,
                        dirty_y_start: 0,
                        dirty_y_end: p.height,
                        rgba: &p.data,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            writer
                .write_slot_image_delta(slot_idx, send_full_images, page_count, &updates)
                .expect("write image delta");
            meta
        };

        // 1. Render Panel A (magenta image): center pixel must be vivid magenta, NOT dark bg!
        let c_a1 = write_img_commit(&mut rt_a, &writer_a, 0, 1, true);
        assert!(host.ingest_commit(panel_a, &c_a1).expect("ingest A1"));
        let a1_rgba = host
            .panel(panel_a)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("A1 pixels")
            .to_vec();
        let center_idx = ((height / 2) * width + (width / 2)) as usize * 4;
        assert!(
            a1_rgba[center_idx] > 180
                && a1_rgba[center_idx + 1] < 80
                && a1_rgba[center_idx + 2] > 150
                && a1_rgba[center_idx + 3] > 240,
            "expected vivid magenta wallpaper pixels at center of Panel A, got {:?}",
            &a1_rgba[center_idx..center_idx + 4]
        );

        // 2. Release Panel A's Renderer, let Panel B (cyan) borrow that recycled Renderer, then release B.
        assert!(host.release_panel_renderer(panel_a));
        let c_b1 = write_img_commit(&mut rt_b, &writer_b, 0, 1, true);
        assert!(host.ingest_commit(panel_b, &c_b1).expect("ingest B1"));
        let b1_rgba = host
            .panel(panel_b)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("B1 pixels")
            .to_vec();
        assert!(
            b1_rgba[center_idx] < 80
                && b1_rgba[center_idx + 1] > 170
                && b1_rgba[center_idx + 2] > 180,
            "expected vivid cyan wallpaper pixels at center of Panel B, got {:?}",
            &b1_rgba[center_idx..center_idx + 4]
        );
        assert!(host.release_panel_renderer(panel_b));

        // 3. Re-render Panel A with 0 incremental image updates on the recycled Renderer (which
        //    previously held Panel B's cyan texture): Panel A must still paint exact magenta!
        let c_a2 = write_img_commit(&mut rt_a, &writer_a, 1, 2, false);
        assert!(host.ingest_commit(panel_a, &c_a2).expect("ingest A2"));
        let a2_rgba = host
            .panel(panel_a)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("A2 pixels");
        assert_eq!(
            a2_rgba,
            a1_rgba.as_slice(),
            "recycled Renderer must re-upload Panel A's mirrored ImageAtlas pages with zero cyan bleed"
        );

        // 4. GPU reset recovery: re-rendering Panel A with 0 incremental image updates must
        //    reproduce the exact magenta image on the recreated VkDevice.
        host.handle_gpu_reset().expect("handle gpu reset");
        let c_a3 = write_img_commit(&mut rt_a, &writer_a, 0, 3, false);
        assert!(host.ingest_commit(panel_a, &c_a3).expect("ingest A3"));
        let a3_rgba = host
            .panel(panel_a)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("A3 pixels");
        assert_eq!(
            a3_rgba,
            a1_rgba.as_slice(),
            "GPU reset recovery must re-upload mirrored ImageAtlas pages cleanly"
        );
    }
}
