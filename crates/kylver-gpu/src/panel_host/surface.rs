// SPDX-License-Identifier: MIT

use std::fmt;

use kylver_core::Size;
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};

use super::damage::diff_instance_damage;
use super::{MemfdPanelSurface, PanelBackingTarget, PanelId};
use crate::PhysicalRect;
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
    pub(super) fn reset_damage_tracking(&mut self) {
        self.prev_instances.clear();
        self.has_rendered_instances = false;
        self.pending_full_damage = false;
        self.damage_history.clear();
    }

    pub(super) fn sync_commit_atlases(&mut self, commit: &FrameCommitMeta) -> Result<(), GpuError> {
        let Some(ring) = self.ring.as_ref() else {
            return Ok(());
        };
        ring.layout().validate_commit(commit)?;
        let prev_max_row = self.atlas.max_seen_row();
        let _atlas_dirty = self.atlas.sync_from_ring(ring, commit)?;
        let images_dirty = self.image_atlas.sync_from_ring(ring, commit)?;
        let glyph_overwritten = commit.atlas_dirty_y_start < commit.atlas_dirty_y_end
            && commit.atlas_dirty_y_start < prev_max_row;
        if images_dirty || glyph_overwritten {
            self.pending_full_damage = true;
        }
        Ok(())
    }

    pub(super) fn record_commit_damage(&mut self, frame_seq: u32) {
        let force_full = std::mem::take(&mut self.pending_full_damage);
        let panel_damage = (self.has_rendered_instances && !force_full)
            .then(|| {
                diff_instance_damage(
                    &self.prev_instances,
                    &self.instances,
                    (self.width, self.height),
                )
            })
            .flatten();
        self.damage_history.record(frame_seq, panel_damage);
    }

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

    #[must_use]
    pub const fn id(&self) -> PanelId {
        self.id
    }

    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn size(&self) -> Size {
        Size::new(
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.height).unwrap_or(i32::MAX),
        )
    }

    #[must_use]
    pub const fn clear_color(&self) -> [f32; 4] {
        self.clear_color
    }

    #[must_use]
    pub const fn has_ring(&self) -> bool {
        self.ring.is_some()
    }

    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        self.target.is_dmabuf()
    }

    #[must_use]
    pub const fn exported_dmabuf(&self) -> Option<&ExportedDmabuf> {
        self.target.exported_dmabuf()
    }

    #[must_use]
    pub const fn is_internal_texture(&self) -> bool {
        self.target.is_internal_texture()
    }

    #[must_use]
    pub const fn texture_view(&self) -> Option<&wgpu::TextureView> {
        self.target.sampleable_view()
    }

    #[must_use]
    pub const fn texture(&self) -> Option<&wgpu::Texture> {
        self.target.internal_texture()
    }

    #[must_use]
    pub const fn texture_format(&self) -> wgpu::TextureFormat {
        self.target.format()
    }

    #[must_use]
    pub const fn target_generation(&self) -> u64 {
        self.target_generation
    }

    #[must_use]
    pub const fn last_frame_seq(&self) -> Option<u32> {
        self.last_frame_seq
    }

    #[must_use]
    pub fn damage_since(&self, prev_frame_seq: u32) -> Option<Vec<PhysicalRect>> {
        let current_seq = self.last_frame_seq?;
        self.damage_history
            .damage_since(prev_frame_seq, current_seq, (self.width, self.height))
    }

    #[must_use]
    pub const fn glass_spec(&self) -> PanelGlassSpec {
        self.last_glass
    }

    #[must_use]
    pub const fn wants_next_frame(&self) -> bool {
        self.last_wants_next_frame
    }

    #[must_use]
    pub const fn has_pending_commit(&self) -> bool {
        self.pending_commit.is_some()
    }

    #[must_use]
    pub const fn has_renderer(&self) -> bool {
        self.renderer.is_some()
    }

    #[must_use]
    pub const fn last_active_frame(&self) -> u64 {
        self.last_active_frame
    }

    #[must_use]
    pub const fn render_count(&self) -> u64 {
        self.render_count
    }

    #[must_use]
    pub const fn output(&self) -> Option<&PanelRenderOutput> {
        self.last_output.as_ref()
    }

    #[must_use]
    pub const fn atlas(&self) -> &MirrorAtlas {
        &self.atlas
    }
}
