// SPDX-License-Identifier: MIT

use bytemuck::Zeroable;
use kylver_protocol::shm_ring::{FrameCommitMeta, ShmRingError, ShmRingReader};
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use tracing::debug;

use super::MemfdPanelSurface;
use crate::device::VulkanHostContext;
use crate::error::GpuError;
use crate::wgpu;

pub(super) struct PanelFrame<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) idle_renderers: &'a mut Vec<Renderer>,
    pub(super) frame_counter: u64,
}

impl PanelFrame<'_> {
    fn checkout_renderer(&mut self) -> Result<Renderer, GpuError> {
        if let Some(warm) = self.idle_renderers.pop() {
            return Ok(warm);
        }
        Renderer::try_new(self.ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)
    }

    pub(super) fn encode_panel_commit(
        &mut self,
        panel: &mut MemfdPanelSurface,
        commit: &FrameCommitMeta,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<Option<rune::render::ExternalSubmitGuard>, GpuError> {
        if panel.reuse_frame(commit) {
            return Ok(None);
        }

        self.ensure_panel_renderer(panel)?;
        let ring = panel
            .ring
            .as_ref()
            .ok_or(GpuError::RingNotAttached(panel.id))?;

        std::mem::swap(&mut panel.prev_instances, &mut panel.instances);
        if let Err(err) = read_instances(ring, commit, &mut panel.instances) {
            std::mem::swap(&mut panel.prev_instances, &mut panel.instances);
            return Err(err);
        }

        panel.sync_commit_atlases(commit)?;
        panel.record_commit_damage(commit.frame_seq);

        let guard = self.encode_panel_draw(panel, encoder)?;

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

        Ok(Some(guard))
    }

    fn ensure_panel_renderer(&mut self, panel: &mut MemfdPanelSurface) -> Result<(), GpuError> {
        if panel.renderer.is_some() {
            return Ok(());
        }
        let renderer = self.checkout_renderer()?;
        // A recycled or freshly created Renderer does not hold this panel's cached R8 glyph atlas
        // rows or RGBA8 image atlas pages. Invalidating both mirrors before sync forces a full
        // re-upload into the checked-out Renderer even when `commit` carries zero incremental diffs.
        panel.atlas.invalidate();
        panel.image_atlas.invalidate();
        panel.renderer = Some(renderer);
        Ok(())
    }

    fn encode_panel_draw(
        &self,
        panel: &mut MemfdPanelSurface,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<rune::render::ExternalSubmitGuard, GpuError> {
        let device = self.ctx.device();
        let queue = self.ctx.queue();
        let viewport = (panel.width, panel.height);
        let clear_color = panel.clear_color;
        let Some(renderer) = panel.renderer.as_mut() else {
            return Err(GpuError::RendererInit(
                "panel renderer unexpectedly absent after checkout".to_owned(),
            ));
        };
        let _ranges = renderer.prepare_lists(
            device,
            queue,
            panel.atlas.atlas_mut(),
            &[panel.instances.as_slice()],
            viewport,
        );
        renderer.upload_images(device, queue, panel.image_atlas.prepare_for_upload());
        renderer.draw(encoder, panel.target.render_view(), clear_color);
        let guard = renderer.prepare_external_submit(encoder);
        panel.has_rendered_instances = true;
        Ok(guard)
    }

    fn prepare_desktop_renderer(
        &mut self,
        panel: &mut MemfdPanelSurface,
        has_commit: bool,
    ) -> Result<(), GpuError> {
        let needs_prepare = has_commit
            || (!panel.instances.is_empty() && (panel.needs_rerender || panel.renderer.is_none()));
        if !needs_prepare {
            return Ok(());
        }
        if !has_commit {
            self.ensure_panel_renderer(panel)?;
        }
        let Some(renderer) = panel.renderer.as_mut() else {
            return Ok(());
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
        Ok(())
    }

    pub(super) fn encode_desktop_interleaved(
        &mut self,
        panel: &mut MemfdPanelSurface,
        req: super::DesktopPanelEncodeReq<'_>,
        target: (
            &mut crate::desktop_mesh::DesktopMeshHost,
            &mut wgpu::CommandEncoder,
        ),
    ) -> Result<Option<rune::render::ExternalSubmitGuard>, GpuError> {
        let (mesh_host, encoder) = target;
        let has_commit = req.commit.is_some();
        if let Some(commit) = req.commit {
            self.ensure_panel_renderer(panel)?;
            let ring = panel
                .ring
                .as_ref()
                .ok_or(GpuError::RingNotAttached(panel.id))?;
            std::mem::swap(&mut panel.prev_instances, &mut panel.instances);
            if let Err(err) = read_instances(ring, commit, &mut panel.instances) {
                std::mem::swap(&mut panel.prev_instances, &mut panel.instances);
                return Err(err);
            }
            panel.sync_commit_atlases(commit)?;
            panel.record_commit_damage(commit.frame_seq);
            panel.last_frame_seq = Some(commit.frame_seq);
            panel.last_glass = commit.glass;
            panel.last_wants_next_frame = commit.wants_next_frame;
        }
        self.prepare_desktop_renderer(panel, has_commit)?;
        let instance_count = u32::try_from(panel.instances.len()).unwrap_or(u32::MAX);
        mesh_host.render_desktop_panel(
            crate::desktop_mesh::DesktopPanelDrawTarget {
                ctx: self.ctx,
                encoder,
                target_view: panel.target.render_view(),
                viewport: (panel.width, panel.height),
                renderer: panel.renderer.as_ref(),
                instance_count,
                clear_root: true,
            },
            req.plane,
        );
        panel.last_active_frame = self.frame_counter;
        panel.render_count = panel.render_count.saturating_add(1);
        panel.needs_rerender = false;
        panel.has_rendered_instances = true;
        let guard = panel
            .renderer
            .as_ref()
            .map(|r| r.prepare_external_submit(encoder));
        Ok(guard)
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
