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
use crate::dmabuf_bridge::{PanelRenderOutput, PanelRenderTarget};
use crate::error::GpuError;

// Compile-time ABI guard: the `memfd` ring wire format packs 128-byte `rune::render::Instance`
// records directly with zero per-field marshaling.
const _: () = {
    assert!(size_of::<Instance>() == INSTANCE_BYTE_SIZE);
};

/// Unique compositor-assigned identifier for a registered out-of-process Rune panel surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PanelId(pub u64);

impl fmt::Display for PanelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "panel#{}", self.0)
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
    renderer: Renderer,
    target: PanelRenderTarget,
    target_generation: u64,
    instances: Vec<Instance>,
    last_frame_seq: Option<u32>,
    last_glass: PanelGlassSpec,
    last_wants_next_frame: bool,
    last_output: Option<PanelRenderOutput>,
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
            .field("atlas", &self.atlas)
            .field("target", &self.target)
            .field("target_generation", &self.target_generation)
            .field("last_frame_seq", &self.last_frame_seq)
            .field("last_glass", &self.last_glass)
            .field("last_wants_next_frame", &self.last_wants_next_frame)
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

    /// Returns a monotonic non-zero generation counter that advances only when the underlying GPU
    /// render target allocation is replaced (on initial registration, resize, or `GPU_LOST`
    /// recovery).
    ///
    /// Compositors can key imported `EGLImage` / `GlesTexture` handles on `(PanelId,
    /// target_generation)` to avoid per-frame DMA-BUF re-import churn.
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

/// Compositor-side host managing one shared [`VulkanHostContext`] and all registered out-of-process
/// `memfd` Rune panel surfaces.
pub struct MemfdPanelHost {
    ctx: VulkanHostContext,
    ctx_generation: u64,
    prefer_dmabuf: bool,
    panels: BTreeMap<PanelId, MemfdPanelSurface>,
    keys: BTreeMap<String, PanelId>,
}

impl fmt::Debug for MemfdPanelHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemfdPanelHost")
            .field("ctx", &self.ctx)
            .field("prefer_dmabuf", &self.prefer_dmabuf)
            .field("panel_count", &self.panels.len())
            .finish()
    }
}

impl MemfdPanelHost {
    /// Creates a new panel host owning `ctx` and preferring zero-copy Vulkan DMA-BUF export when
    /// supported by `ctx`.
    #[must_use]
    pub fn new(ctx: VulkanHostContext) -> Self {
        Self::with_dmabuf_preference(ctx, true)
    }

    /// Creates a new panel host owning `ctx` that always renders to `Offscreen` RGBA8 pixel
    /// buffers (useful for headless tests and CPU readback pipelines).
    #[must_use]
    pub fn new_offscreen(ctx: VulkanHostContext) -> Self {
        Self::with_dmabuf_preference(ctx, false)
    }

    /// Creates a new panel host with an explicit preference for zero-copy DMA-BUF vs `Offscreen`
    /// pixel readback targets.
    #[must_use]
    pub fn with_dmabuf_preference(ctx: VulkanHostContext, prefer_dmabuf: bool) -> Self {
        Self {
            ctx,
            ctx_generation: 1,
            prefer_dmabuf,
            panels: BTreeMap::new(),
            keys: BTreeMap::new(),
        }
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

    /// Returns `true` if newly created panels prefer zero-copy DMA-BUF targets when supported.
    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        self.prefer_dmabuf
    }

    /// Registers a new panel surface with `id`, symbolic `key`, and initial pixel dimensions
    /// `(width, height)`.
    ///
    /// If `id` was already registered, its previous surface and key mapping are replaced cleanly.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if the GPU device is lost, [`GpuError::InvalidDimensions`]
    /// if `width == 0 || height == 0`, or [`GpuError::RendererInit`] if creating Rune's renderer
    /// fails.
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
        let renderer = Renderer::try_new(self.ctx.device(), OFFSCREEN_FORMAT)
            .map_err(GpuError::RendererInit)?;
        let target = PanelRenderTarget::new(&self.ctx, width, height, self.prefer_dmabuf)?;

        let next_generation = self.panels.remove(&id).map_or(1, |old| {
            self.keys.remove(&old.key);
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
            renderer,
            target,
            target_generation: next_generation,
            instances: Vec::new(),
            last_frame_seq: None,
            last_glass: PanelGlassSpec::default(),
            last_wants_next_frame: false,
            last_output: None,
            render_count: 0,
            needs_rerender: true,
        };
        self.panels.insert(id, surface);
        Ok(())
    }

    /// Unregisters panel `id`, dropping its GPU renderer, target, and `memfd` ring reader.
    pub fn unregister_panel(&mut self, id: PanelId) -> Option<MemfdPanelSurface> {
        let removed = self.panels.remove(&id)?;
        self.keys.remove(&removed.key);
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
        panel.last_frame_seq = None;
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

        panel.target = PanelRenderTarget::new(&self.ctx, width, height, self.prefer_dmabuf)?;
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

    /// Ingests a `kylver_shell_panel_v1.commit_frame` notification for `panel_id`.
    ///
    /// - If `commit.frame_seq` matches the previously rendered frame and the panel target has not
    ///   been invalidated by a resize, ring re-attach, or GPU reset, performs **zero** `memfd`
    ///   reads and **zero** GPU work and returns `Ok(false)`.
    /// - Otherwise, decodes the 128-byte [`Instance`] stream safely from the attached
    ///   [`ShmRingReader`], syncs dirty `R8` glyph atlas rows via [`MirrorAtlas::sync_from_ring`],
    ///   renders with Rune's [`Renderer`], updates [`MemfdPanelSurface::output`] and
    ///   [`MemfdPanelSurface::glass_spec`], and returns `Ok(true)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::PanelNotFound`],
    /// [`GpuError::RingNotAttached`], [`GpuError::ShmRing`], [`GpuError::AtlasWidthUnsupported`],
    /// [`GpuError::AtlasHeightExceeded`], [`GpuError::Poll`], or [`GpuError::DmabufExport`].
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

        if !panel.needs_rerender && panel.last_frame_seq == Some(commit.frame_seq) {
            panel.last_glass = commit.glass;
            panel.last_wants_next_frame = commit.wants_next_frame;
            return Ok(false);
        }

        let ring = panel
            .ring
            .as_ref()
            .ok_or(GpuError::RingNotAttached(panel_id))?;

        ring.layout().validate_commit(commit)?;

        let slot_idx = usize::try_from(commit.slot_idx).map_err(|_| ShmRingError::Overflow)?;
        let instance_count =
            usize::try_from(commit.instance_count).map_err(|_| ShmRingError::Overflow)?;
        panel.instances.resize(instance_count, Instance::zeroed());
        if instance_count > 0 {
            let raw_bytes: &mut [u8] = bytemuck::cast_slice_mut(panel.instances.as_mut_slice());
            ring.read_slot_instances_into(slot_idx, commit.instance_count, raw_bytes)?;
        }

        let _atlas_dirty = panel.atlas.sync_from_ring(ring, commit)?;

        let device = self.ctx.device();
        let queue = self.ctx.queue();
        let viewport = (panel.width, panel.height);
        let _ranges = panel.renderer.prepare_lists(
            device,
            queue,
            panel.atlas.atlas_mut(),
            &[panel.instances.as_slice()],
            viewport,
        );

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-memfd-panel-pass"),
        });
        panel
            .renderer
            .draw(&mut encoder, panel.target.view(), panel.clear_color);
        panel.target.encode_post_draw(&mut encoder);
        let submission = panel.renderer.submit(queue, encoder);
        if panel.target.is_dmabuf() && panel.last_output.is_some() {
            // The backing Vulkan DMA-BUF image is unchanged for this `target_generation`; wait for
            // GPU completion without duplicating the DMA-BUF FD on every frame.
            panel.target.wait_for_submission(&self.ctx, submission)?;
        } else {
            let output = panel.target.finish_output(&self.ctx, submission)?;
            panel.last_output = Some(output);
        }
        panel.last_frame_seq = Some(commit.frame_seq);
        panel.last_glass = commit.glass;
        panel.last_wants_next_frame = commit.wants_next_frame;
        panel.render_count = panel.render_count.saturating_add(1);
        panel.needs_rerender = false;

        debug!(
            panel = %panel_id,
            key = %panel.key,
            frame_seq = commit.frame_seq,
            instances = commit.instance_count,
            atlas_height = panel.atlas.gpu_atlas_height(),
            dmabuf = panel.target.is_dmabuf(),
            "rendered out-of-process memfd panel frame"
        );

        Ok(true)
    }

    /// Recreates the shared [`VulkanHostContext`] and every registered panel's [`Renderer`] and
    /// [`PanelRenderTarget`] atomically, invalidating each panel's [`MirrorAtlas`] so the next
    /// frame repopulates the fresh GPU textures cleanly (`GPU_LOST` / `gpu_reset` recovery).
    ///
    /// If recreating the context or any panel renderer/target fails, `self` is left untouched so
    /// panels never hold mixed old/new `wgpu::Device` handles.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceInit`] or [`GpuError::RendererInit`] if rebuilding the device or
    /// any panel renderer fails.
    pub fn handle_gpu_reset(&mut self) -> Result<(), GpuError> {
        info!(
            panels = self.panels.len(),
            "recreating VulkanHostContext and panel renderers after GPU_LOST"
        );
        let next_ctx = VulkanHostContext::new()?;
        let mut replacements = Vec::with_capacity(self.panels.len());
        for (&id, panel) in &self.panels {
            let renderer = Renderer::try_new(next_ctx.device(), OFFSCREEN_FORMAT)
                .map_err(GpuError::RendererInit)?;
            let target =
                PanelRenderTarget::new(&next_ctx, panel.width, panel.height, self.prefer_dmabuf)?;
            replacements.push((id, renderer, target));
        }

        self.ctx = next_ctx;
        self.ctx_generation = self.ctx_generation.wrapping_add(1).max(1);
        for (id, renderer, target) in replacements {
            if let Some(panel) = self.panels.get_mut(&id) {
                panel.renderer = renderer;
                panel.target = target;
                panel.target_generation = panel.target_generation.wrapping_add(1).max(1);
                panel.atlas.invalidate();
                panel.last_frame_seq = None;
                panel.last_output = None;
                panel.needs_rerender = true;
            }
        }
        Ok(())
    }
}
