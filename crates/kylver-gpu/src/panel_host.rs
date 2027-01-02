// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::collections::BTreeMap;
use std::fmt;
use std::mem::size_of;

use kylver_protocol::shm_ring::{
    FrameCommitMeta, INSTANCE_BYTE_SIZE, PanelGlassSpec, ShmRingReader,
};
use kylver_tokens::Rgba;
use rune::render::{Instance, Renderer};
use tracing::info;

use crate::atlas_mirror::MirrorAtlas;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::PanelRenderOutput;
use crate::error::GpuError;
use crate::image_atlas_mirror::MirrorImageAtlas;

mod backing;
mod damage;
mod frame;
mod surface;

use backing::PanelBackingTarget;
use damage::PanelDamageHistory;
use frame::PanelFrame;

// Compile-time ABI guard: the `memfd` ring wire format packs 128-byte `rune::render::Instance`
// records directly with zero per-field marshaling.
const _: () = {
    assert!(size_of::<Instance>() == INSTANCE_BYTE_SIZE);
};

pub const DEFAULT_MAX_IDLE_RENDERERS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelHostMemoryStats {
    pub panel_count: usize,
    pub attached_renderers: usize,
    pub idle_pooled_renderers: usize,
    pub max_idle_renderers: usize,
    pub total_atlas_cpu_bytes: usize,
    pub total_target_pixel_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PanelId(pub u64);

impl fmt::Display for PanelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "panel#{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelTargetMode {
    DmabufOrPixels,
    OffscreenPixels,
    InternalTexture,
}

pub struct DesktopPanelEncodeReq<'a> {
    pub panel_id: PanelId,
    pub commit: Option<&'a FrameCommitMeta>,
    pub plane: &'a crate::desktop_mesh::RetainedDesktopPlane,
}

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
    prev_instances: Vec<Instance>,
    has_rendered_instances: bool,
    pending_full_damage: bool,
    damage_history: PanelDamageHistory,
    last_frame_seq: Option<u32>,
    last_glass: PanelGlassSpec,
    last_wants_next_frame: bool,
    last_output: Option<PanelRenderOutput>,
    pending_commit: Option<FrameCommitMeta>,
    last_active_frame: u64,
    render_count: u64,
    needs_rerender: bool,
}

pub struct MemfdPanelHost {
    // Field order is load-bearing: `panels`, `idle_renderers`, and `pending_submit_guards` hold
    // GPU resources backed by `ctx` and must drop before `ctx` tears down the `VkDevice`.
    panels: BTreeMap<PanelId, MemfdPanelSurface>,
    keys: BTreeMap<String, PanelId>,
    idle_renderers: Vec<Renderer>,
    pending_submit_guards: Vec<rune::render::ExternalSubmitGuard>,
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
    #[must_use]
    pub fn new(ctx: VulkanHostContext) -> Self {
        Self::with_target_mode(ctx, PanelTargetMode::DmabufOrPixels)
    }

    #[must_use]
    pub fn new_offscreen(ctx: VulkanHostContext) -> Self {
        Self::with_target_mode(ctx, PanelTargetMode::OffscreenPixels)
    }

    #[must_use]
    pub fn new_internal_texture(ctx: VulkanHostContext) -> Self {
        Self::with_target_mode(ctx, PanelTargetMode::InternalTexture)
    }

    #[must_use]
    pub fn with_dmabuf_preference(ctx: VulkanHostContext, prefer_dmabuf: bool) -> Self {
        let mode = if prefer_dmabuf {
            PanelTargetMode::DmabufOrPixels
        } else {
            PanelTargetMode::OffscreenPixels
        };
        Self::with_target_mode(ctx, mode)
    }

    #[must_use]
    pub fn with_target_mode(ctx: VulkanHostContext, target_mode: PanelTargetMode) -> Self {
        Self {
            panels: BTreeMap::new(),
            keys: BTreeMap::new(),
            idle_renderers: Vec::new(),
            pending_submit_guards: Vec::new(),
            max_idle_renderers: DEFAULT_MAX_IDLE_RENDERERS,
            frame_counter: 0,
            target_mode,
            ctx_generation: 1,
            ctx,
        }
    }

    pub fn take_pending_submit_guards(&mut self) -> Vec<rune::render::ExternalSubmitGuard> {
        std::mem::take(&mut self.pending_submit_guards)
    }

    #[must_use]
    pub const fn frame_counter(&self) -> u64 {
        self.frame_counter
    }

    pub fn advance_frame(&mut self) {
        self.frame_counter = self.frame_counter.saturating_add(1);
    }

    #[must_use]
    pub const fn max_idle_renderers(&self) -> usize {
        self.max_idle_renderers
    }

    pub fn set_max_idle_renderers(&mut self, max_idle_renderers: usize) {
        self.max_idle_renderers = max_idle_renderers;
        self.idle_renderers.truncate(max_idle_renderers);
    }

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

    #[must_use]
    pub const fn context_generation(&self) -> u64 {
        self.ctx_generation
    }

    pub fn advance_context_generation_past(&mut self, previous: u64) {
        self.ctx_generation = previous.wrapping_add(1).max(1);
    }

    #[must_use]
    pub const fn context(&self) -> &VulkanHostContext {
        &self.ctx
    }

    #[must_use]
    pub fn gpu_lost(&self) -> bool {
        self.ctx.gpu_lost()
    }

    #[must_use]
    pub const fn target_mode(&self) -> PanelTargetMode {
        self.target_mode
    }

    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        matches!(self.target_mode, PanelTargetMode::DmabufOrPixels)
    }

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
            remove_key_if_owner(&mut self.keys, &old.key, id);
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
            prev_instances: Vec::new(),
            has_rendered_instances: false,
            pending_full_damage: false,
            damage_history: PanelDamageHistory::default(),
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

    pub fn unregister_panel(&mut self, id: PanelId) -> Option<MemfdPanelSurface> {
        let mut removed = self.panels.remove(&id)?;
        remove_key_if_owner(&mut self.keys, &removed.key, id);
        if let Some(renderer) = removed.renderer.take() {
            recycle_renderer(&mut self.idle_renderers, self.max_idle_renderers, renderer);
        }
        Some(removed)
    }

    #[must_use]
    pub fn panel_id_by_key(&self, key: &str) -> Option<PanelId> {
        self.keys.get(key).copied()
    }

    #[must_use]
    pub fn panel(&self, id: PanelId) -> Option<&MemfdPanelSurface> {
        self.panels.get(&id)
    }

    pub fn panel_ids(&self) -> impl Iterator<Item = PanelId> + '_ {
        self.panels.keys().copied()
    }

    #[must_use]
    pub fn panel_count(&self) -> usize {
        self.panels.len()
    }

    pub fn attach_ring(&mut self, id: PanelId, reader: ShmRingReader) -> Result<(), GpuError> {
        let panel = self
            .panels
            .get_mut(&id)
            .ok_or(GpuError::PanelNotFound(id))?;
        panel.ring = Some(reader);
        panel.atlas.reset();
        panel.image_atlas.reset();
        panel.reset_damage_tracking();
        panel.last_frame_seq = None;
        panel.pending_commit = None;
        panel.needs_rerender = true;
        Ok(())
    }

    pub fn invalidate_panel_atlases(&mut self, id: PanelId) -> bool {
        let Some(panel) = self.panels.get_mut(&id) else {
            return false;
        };
        panel.atlas.invalidate();
        panel.image_atlas.invalidate();
        panel.pending_full_damage = true;
        panel.needs_rerender = true;
        true
    }

    #[must_use]
    pub fn panel_render_view(&self, id: PanelId) -> Option<(&wgpu::TextureView, (u32, u32))> {
        let panel = self.panels.get(&id)?;
        Some((panel.target.render_view(), (panel.width, panel.height)))
    }

    pub fn clear_panel_backing(&mut self, id: PanelId, encoder: &mut wgpu::CommandEncoder) -> bool {
        let Some(panel) = self.panels.get_mut(&id) else {
            return false;
        };
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-panel-clear-backing"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: panel.target.render_view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        panel.reset_damage_tracking();
        panel.last_frame_seq = None;
        panel.pending_commit = None;
        panel.needs_rerender = true;
        true
    }

    pub fn encode_desktop_panel(
        &mut self,
        req: DesktopPanelEncodeReq<'_>,
        mesh_host: &mut crate::desktop_mesh::DesktopMeshHost,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<bool, GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let panel = self
            .panels
            .get_mut(&req.panel_id)
            .ok_or(GpuError::PanelNotFound(req.panel_id))?;
        sync_superseded_pending_commit(panel)?;
        let mut frame = PanelFrame {
            ctx: &self.ctx,
            idle_renderers: &mut self.idle_renderers,
            frame_counter: self.frame_counter,
        };
        if let Some(guard) = frame.encode_desktop_interleaved(panel, req, (mesh_host, encoder))? {
            self.pending_submit_guards.push(guard);
        }
        Ok(true)
    }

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
        panel.reset_damage_tracking();
        panel.last_output = None;
        panel.needs_rerender = true;
        Ok(())
    }

    pub fn set_clear_color(&mut self, id: PanelId, clear_color: [f32; 4]) -> Result<(), GpuError> {
        let panel = self
            .panels
            .get_mut(&id)
            .ok_or(GpuError::PanelNotFound(id))?;
        if panel.clear_color != clear_color {
            panel.clear_color = clear_color;
            panel.reset_damage_tracking();
        }
        Ok(())
    }

    pub fn set_clear_color_rgba(&mut self, id: PanelId, color: Rgba) -> Result<(), GpuError> {
        self.set_clear_color(id, [color.r, color.g, color.b, color.a])
    }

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
            if let Some(guard) = frame.encode_panel_commit(panel, &commit, encoder)? {
                self.pending_submit_guards.push(guard);
                encoded += 1;
            }
        }
        Ok(encoded)
    }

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
        let guard = PanelFrame {
            ctx: &self.ctx,
            idle_renderers: &mut self.idle_renderers,
            frame_counter: self.frame_counter,
        }
        .encode_panel_commit(panel, commit, encoder)?;
        if let Some(guard) = guard {
            self.pending_submit_guards.push(guard);
            Ok(true)
        } else {
            Ok(false)
        }
    }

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
        let Some(guard) = PanelFrame {
            ctx: &self.ctx,
            idle_renderers: &mut self.idle_renderers,
            frame_counter: self.frame_counter,
        }
        .encode_panel_commit(panel, commit, &mut encoder)?
        else {
            return Ok(false);
        };

        panel.submit_frame(&self.ctx, encoder)?;
        guard.settle_submitted();
        Ok(true)
    }

    pub fn handle_gpu_reset(&mut self) -> Result<(), GpuError> {
        info!(
            panels = self.panels.len(),
            idle_renderers = self.idle_renderers.len(),
            mode = ?self.target_mode,
            "recreating VulkanHostContext and panel targets after GPU_LOST"
        );
        self.pending_submit_guards.clear();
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
                panel.reset_damage_tracking();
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

fn recycle_renderer(
    idle_renderers: &mut Vec<Renderer>,
    max_idle_renderers: usize,
    renderer: Renderer,
) {
    if idle_renderers.len() < max_idle_renderers {
        idle_renderers.push(renderer);
    }
}

fn sync_superseded_pending_commit(panel: &mut MemfdPanelSurface) -> Result<(), GpuError> {
    let Some(prev) = panel.pending_commit.take() else {
        return Ok(());
    };
    panel.sync_commit_atlases(&prev)
}

fn remove_key_if_owner(keys: &mut BTreeMap<String, PanelId>, key: &str, owner: PanelId) {
    if keys.get(key) == Some(&owner) {
        keys.remove(key);
    }
}

#[cfg(test)]
mod tests;
