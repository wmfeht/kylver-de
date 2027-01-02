// SPDX-License-Identifier: MIT

use kylver_protocol::desktop_widgets::{
    DesktopDrawRangeRecord, DesktopWidgetRecord, DrawRangeKind, WIDGET_FLAG_VISIBLE, WireRect,
};

use super::isolation::{
    GroupCompositePipeline, GroupDrawContext, GroupDrawParams, IsolatedGroupTargetPool,
    compute_group_scissor,
};
use super::pipeline::DesktopMeshPipeline;
use super::retained::{RetainedDesktopPlane, RetainedMeshEntry};
use super::shader::{MeshDrawSpec, build_cell_uniforms};
use crate::device::VulkanHostContext;
use crate::error::GpuError;
use crate::wgpu;

pub struct DesktopMeshHost {
    mesh_pipeline: DesktopMeshPipeline,
    group_pipeline: GroupCompositePipeline,
    group_pool: IsolatedGroupTargetPool,
}

impl std::fmt::Debug for DesktopMeshHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopMeshHost")
            .field("mesh_pipeline", &self.mesh_pipeline)
            .field("group_pool", &self.group_pool)
            .finish_non_exhaustive()
    }
}

pub struct DesktopPanelDrawTarget<'a> {
    pub ctx: &'a VulkanHostContext,
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub target_view: &'a wgpu::TextureView,
    pub viewport: (u32, u32),
}

struct GroupFrame {
    slot: usize,
    dst_rect: WireRect,
    opacity: f32,
}

struct RangeDrawCtx<'a> {
    widget_opacity: f32,
    rec: &'a DesktopDrawRangeRecord,
    meshes: &'a [RetainedMeshEntry],
}

struct MeshDrawCtx<'a> {
    view: &'a wgpu::TextureView,
    viewport: (u32, u32),
    offset: (f32, f32),
    opacity: f32,
    entry: &'a RetainedMeshEntry,
}

impl DesktopMeshHost {
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        let device = ctx.device();
        Ok(Self {
            mesh_pipeline: DesktopMeshPipeline::new(device)?,
            group_pipeline: GroupCompositePipeline::new(device)?,
            group_pool: IsolatedGroupTargetPool::new(),
        })
    }

    pub fn clear(&mut self) {
        self.group_pool.clear_for_reset();
    }

    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        self.group_pool.clear_for_reset();
        let device = ctx.device();
        self.mesh_pipeline = DesktopMeshPipeline::new(device)?;
        self.group_pipeline = GroupCompositePipeline::new(device)?;
        Ok(())
    }

    pub fn begin_frame(&mut self) {
        self.mesh_pipeline.begin_frame();
        self.group_pool.begin_frame();
    }

    pub fn render_desktop_panel(
        &mut self,
        mut target: DesktopPanelDrawTarget<'_>,
        plane: &RetainedDesktopPlane,
    ) {
        if !can_render_panel(&target, plane) {
            return;
        }
        if plane.draw_ranges().is_empty() {
            self.draw_visible_meshes_flat(&mut target, plane);
            return;
        }
        let mut stack: Vec<GroupFrame> = Vec::new();
        for widget in plane.widgets() {
            let range_slice = widget_draw_slice(widget, plane);
            self.draw_widget_ranges(
                &mut target,
                (widget, range_slice, plane.meshes()),
                &mut stack,
            );
        }
        while let Some(frame) = stack.pop() {
            self.composite_group_to_parent(&mut target, &stack, frame);
        }
    }

    fn draw_widget_ranges(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        args: (
            &DesktopWidgetRecord,
            &[DesktopDrawRangeRecord],
            &[RetainedMeshEntry],
        ),
        stack: &mut Vec<GroupFrame>,
    ) {
        let (widget, slice, meshes) = args;
        if (widget.flags & WIDGET_FLAG_VISIBLE) == 0 {
            return;
        }
        for rec in slice {
            let ctx = RangeDrawCtx {
                widget_opacity: widget.opacity,
                rec,
                meshes,
            };
            self.dispatch_draw_range(target, ctx, stack);
        }
    }

    fn draw_visible_meshes_flat(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        plane: &RetainedDesktopPlane,
    ) {
        for widget in plane.widgets() {
            if (widget.flags & WIDGET_FLAG_VISIBLE) == 0 {
                continue;
            }
            for entry in plane
                .meshes()
                .iter()
                .filter(|m| m.record.widget_slot == widget.placement_slot)
            {
                let draw_ctx = MeshDrawCtx {
                    view: target.target_view,
                    viewport: target.viewport,
                    offset: (0.0, 0.0),
                    opacity: entry.record.opacity * widget.opacity,
                    entry,
                };
                encode_mesh_entry(
                    &mut self.mesh_pipeline,
                    target.ctx,
                    target.encoder,
                    draw_ctx,
                );
            }
        }
    }

    fn dispatch_draw_range(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        ctx: RangeDrawCtx<'_>,
        stack: &mut Vec<GroupFrame>,
    ) {
        match ctx.rec.kind {
            DrawRangeKind::GroupPush => self.push_group_range(target, &ctx, stack),
            DrawRangeKind::GroupPop => {
                if let Some(frame) = stack.pop() {
                    self.composite_group_to_parent(target, stack, frame);
                }
            }
            DrawRangeKind::Mesh => self.draw_mesh_range(target, &ctx, stack),
            DrawRangeKind::RuneRange => {}
        }
    }

    fn push_group_range(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        ctx: &RangeDrawCtx<'_>,
        stack: &mut Vec<GroupFrame>,
    ) {
        let Some(scissor) = compute_group_scissor(ctx.rec.clip_rect, target.viewport) else {
            return;
        };
        let Some(slot) =
            self.group_pool
                .acquire_slot(target.ctx.device(), scissor.width, scissor.height)
        else {
            return;
        };
        clear_group_slot(target.encoder, &self.group_pool, slot);
        stack.push(GroupFrame {
            slot,
            dst_rect: ctx.rec.clip_rect,
            opacity: ctx.rec.opacity * ctx.widget_opacity,
        });
    }

    fn draw_mesh_range(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        ctx: &RangeDrawCtx<'_>,
        stack: &[GroupFrame],
    ) {
        let Some(entry) = ctx.meshes.get(ctx.rec.start_index as usize) else {
            return;
        };
        let opacity = entry.record.opacity * ctx.rec.opacity * ctx.widget_opacity;
        if let Some(top) = stack.last()
            && let Some(group_target) = self.group_pool.get(top.slot)
        {
            let draw_ctx = MeshDrawCtx {
                view: &group_target.view,
                viewport: (group_target.width, group_target.height),
                offset: (top.dst_rect.x, top.dst_rect.y),
                opacity,
                entry,
            };
            encode_mesh_entry(
                &mut self.mesh_pipeline,
                target.ctx,
                target.encoder,
                draw_ctx,
            );
        } else {
            let draw_ctx = MeshDrawCtx {
                view: target.target_view,
                viewport: target.viewport,
                offset: (0.0, 0.0),
                opacity,
                entry,
            };
            encode_mesh_entry(
                &mut self.mesh_pipeline,
                target.ctx,
                target.encoder,
                draw_ctx,
            );
        }
    }

    fn composite_group_to_parent(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        stack: &[GroupFrame],
        frame: GroupFrame,
    ) {
        let Some(src) = self.group_pool.get(frame.slot) else {
            return;
        };
        let (dst_view, dst_vp) = match stack.last().and_then(|t| self.group_pool.get(t.slot)) {
            Some(parent) => (&parent.view, (parent.width, parent.height)),
            None => (target.target_view, target.viewport),
        };
        let mut pass = begin_color_pass(
            target.encoder,
            dst_view,
            "kylver-desktop-group-composite",
            wgpu::LoadOp::Load,
        );
        self.group_pipeline.draw(
            &mut pass,
            GroupDrawContext {
                device: target.ctx.device(),
                queue: target.ctx.queue(),
                src,
                params: GroupDrawParams {
                    viewport: dst_vp,
                    dst_rect: frame.dst_rect,
                    opacity: frame.opacity,
                },
            },
        );
        drop(pass);
        self.group_pool.release_slot(frame.slot);
    }
}

fn can_render_panel(target: &DesktopPanelDrawTarget<'_>, plane: &RetainedDesktopPlane) -> bool {
    !plane.meshes().is_empty() && target.viewport.0 > 0 && target.viewport.1 > 0
}

fn offset_wire_rect(rect: WireRect, offset: (f32, f32)) -> WireRect {
    WireRect::new(
        rect.x - offset.0,
        rect.y - offset.1,
        rect.width,
        rect.height,
    )
}

fn widget_draw_slice<'a>(
    widget: &DesktopWidgetRecord,
    plane: &'a RetainedDesktopPlane,
) -> &'a [DesktopDrawRangeRecord] {
    let start = widget.draw_range_start as usize;
    let end = start.saturating_add(widget.draw_range_len as usize);
    plane.draw_ranges().get(start..end).unwrap_or(&[])
}

fn encode_mesh_entry(
    pipeline: &mut DesktopMeshPipeline,
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    draw: MeshDrawCtx<'_>,
) {
    let bounds = offset_wire_rect(draw.entry.record.bounds, draw.offset);
    let clip_rect = offset_wire_rect(draw.entry.record.clip_rect, draw.offset);
    let cells = build_cell_uniforms(
        MeshDrawSpec {
            viewport: draw.viewport,
            bounds,
            clip_rect,
            clip_radius: draw.entry.record.clip_radius,
            opacity: draw.opacity,
            dither: true,
        },
        &draw.entry.grid,
    );
    let slots = pipeline.upload_cells(ctx, &cells);
    draw_cells_into_view(pipeline, encoder, draw.view, slots);
}

fn begin_color_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    view: &'a wgpu::TextureView,
    label: &'static str,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

fn clear_group_slot(
    encoder: &mut wgpu::CommandEncoder,
    pool: &IsolatedGroupTargetPool,
    slot: usize,
) {
    if let Some(target) = pool.get(slot) {
        let _pass = begin_color_pass(
            encoder,
            &target.view,
            "kylver-desktop-group-clear",
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        );
    }
}

fn draw_cells_into_view(
    pipeline: &DesktopMeshPipeline,
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    slots: std::ops::Range<usize>,
) {
    if slots.is_empty() {
        return;
    }
    let mut pass = begin_color_pass(
        encoder,
        view,
        "kylver-desktop-mesh-pass",
        wgpu::LoadOp::Load,
    );
    pipeline.draw_range(&mut pass, slots);
}
