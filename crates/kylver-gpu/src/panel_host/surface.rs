// SPDX-License-Identifier: MIT

//! Per-surface frame reuse, submission and compositor accessors.

use std::fmt;

use kylver_core::Size;
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};

use super::{MemfdPanelSurface, PanelBackingTarget, PanelId};
use crate::atlas_mirror::MirrorAtlas;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{ExportedDmabuf, PanelRenderOutput};
use crate::error::GpuError;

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
    pub(super) fn busy_in_frame(&self, now: u64) -> bool {
        self.pending_commit.is_some() || self.last_active_frame == now
    }

    pub(super) fn reuse_frame(&mut self, commit: &FrameCommitMeta) -> bool {
        if !self.needs_rerender && self.last_frame_seq == Some(commit.frame_seq) {
            self.last_glass = commit.glass;
            self.last_wants_next_frame = commit.wants_next_frame;
            return true;
        }
        false
    }

    pub(super) fn submit_frame(
        &mut self,
        ctx: &VulkanHostContext,
        mut encoder: wgpu::CommandEncoder,
    ) -> Result<(), GpuError> {
        let Some(renderer) = self.renderer.as_mut() else {
            return Err(GpuError::RendererInit(
                "panel renderer unexpectedly absent after encode_panel_commit".to_owned(),
            ));
        };

        match &self.target {
            PanelBackingTarget::Legacy(legacy) => {
                legacy.encode_post_draw(&mut encoder);
                let submission = renderer.submit(ctx.queue(), encoder);
                if legacy.is_dmabuf() && self.last_output.is_some() {
                    // The backing Vulkan DMA-BUF image is unchanged for this `target_generation`;
                    // wait for GPU completion without duplicating the DMA-BUF FD on every frame.
                    legacy.wait_for_submission(ctx, submission)?;
                } else {
                    let output = legacy.finish_output(ctx, submission)?;
                    self.last_output = Some(output);
                }
            }
            PanelBackingTarget::InternalTexture(_) => {
                let _submission = renderer.submit(ctx.queue(), encoder);
            }
        }
        Ok(())
    }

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

    /// Returns `true` if a `memfd` [`super::ShmRingReader`] is currently attached.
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
    /// ([`super::PanelTargetMode::InternalTexture`]).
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
    /// [`super::PanelTargetMode::InternalTexture`] mode.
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

    /// Returns `true` if a commit has been queued via [`super::MemfdPanelHost::queue_commit`] and is
    /// waiting for [`super::MemfdPanelHost::encode_dirty_panels`].
    #[must_use]
    pub const fn has_pending_commit(&self) -> bool {
        self.pending_commit.is_some()
    }

    /// Returns `true` if this panel currently holds a checked-out Rune [`rune::render::Renderer`].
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
