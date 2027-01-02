// SPDX-License-Identifier: MIT

use kylver_protocol::desktop_widgets::{
    DesktopDrawRangeRecord, DesktopWidgetRecord, DrawRangeKind, WIDGET_FLAG_VISIBLE, WireRect,
};
use rune::render::{OFFSCREEN_FORMAT, Renderer};

use super::isolation::{
    GroupCompositePipeline, GroupDrawContext, GroupDrawParams, GroupScissorRect,
    IsolatedGroupTargetPool, compute_group_scissor,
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
    pub renderer: Option<&'a Renderer>,
    pub instance_count: u32,
    pub clear_root: bool,
}

#[derive(Clone, Copy)]
struct GroupFrame {
    slot: usize,
    dst_rect: WireRect,
    offset: (f32, f32),
    scissor: Option<GroupScissorRect>,
    opacity: f32,
}

struct RangeDrawCtx<'a> {
    widget_opacity: f32,
    rec: &'a DesktopDrawRangeRecord,
    remaining_in_widget: &'a [DesktopDrawRangeRecord],
    meshes: &'a [RetainedMeshEntry],
}

struct MeshDrawCtx<'a> {
    view: &'a wgpu::TextureView,
    viewport: (u32, u32),
    offset: (f32, f32),
    scissor: Option<GroupScissorRect>,
    opacity: f32,
    entry: &'a RetainedMeshEntry,
}

#[derive(Default)]
struct GroupDispatchState {
    stack: Vec<GroupFrame>,
    skip_depth: usize,
}

fn consume_skipped_range(skip_depth: &mut usize, kind: DrawRangeKind) -> bool {
    if *skip_depth == 0 {
        return false;
    }
    match kind {
        DrawRangeKind::GroupPush => *skip_depth += 1,
        DrawRangeKind::GroupPop => *skip_depth -= 1,
        DrawRangeKind::Mesh | DrawRangeKind::RuneRange => {}
    }
    true
}

#[cfg(test)]
fn step_group_skip(depths: &mut (usize, usize), kind: DrawRangeKind, skip: bool) {
    if consume_skipped_range(&mut depths.1, kind) {
        return;
    }
    match kind {
        DrawRangeKind::GroupPush if skip => depths.1 += 1,
        DrawRangeKind::GroupPush => depths.0 += 1,
        DrawRangeKind::GroupPop => depths.0 = depths.0.saturating_sub(1),
        DrawRangeKind::Mesh | DrawRangeKind::RuneRange => {}
    }
}

#[cfg(test)]
#[must_use]
pub(super) fn simulate_group_skip_depth(
    kinds: &[DrawRangeKind],
    skip_at: &[usize],
) -> (usize, usize) {
    let mut depths = (0_usize, 0_usize);
    for (idx, &kind) in kinds.iter().enumerate() {
        step_group_skip(&mut depths, kind, skip_at.contains(&idx));
    }
    depths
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
        if target.viewport.0 == 0 || target.viewport.1 == 0 {
            return;
        }
        if target.clear_root {
            clear_texture_view(target.encoder, target.target_view, "kylver-desktop-clear");
        }
        if plane.draw_ranges().is_empty() {
            self.draw_flat_meshes_then_rune(&mut target, plane);
            return;
        }
        let mut dispatch = GroupDispatchState::default();
        for widget in plane.widgets() {
            let slice = widget_draw_slice(widget, plane);
            self.draw_widget_ranges(&mut target, (widget, slice, plane.meshes()), &mut dispatch);
        }
        while let Some(frame) = dispatch.stack.pop() {
            self.composite_group_to_parent(&mut target, &dispatch.stack, frame);
        }
    }

    fn draw_flat_meshes_then_rune(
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
                    scissor: None,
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
        draw_rune_slice(target, target.target_view, None, 0..target.instance_count);
    }

    fn draw_widget_ranges(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        args: (
            &DesktopWidgetRecord,
            &[DesktopDrawRangeRecord],
            &[RetainedMeshEntry],
        ),
        dispatch: &mut GroupDispatchState,
    ) {
        let (widget, slice, meshes) = args;
        if (widget.flags & WIDGET_FLAG_VISIBLE) == 0 {
            return;
        }
        for (idx, rec) in slice.iter().enumerate() {
            let ctx = RangeDrawCtx {
                widget_opacity: widget.opacity,
                rec,
                remaining_in_widget: &slice[idx + 1..],
                meshes,
            };
            self.dispatch_draw_range(target, ctx, dispatch);
        }
    }

    fn dispatch_draw_range(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        ctx: RangeDrawCtx<'_>,
        dispatch: &mut GroupDispatchState,
    ) {
        if consume_skipped_range(&mut dispatch.skip_depth, ctx.rec.kind) {
            return;
        }
        match ctx.rec.kind {
            DrawRangeKind::GroupPush => self.push_group_range(target, &ctx, dispatch),
            DrawRangeKind::GroupPop => {
                if let Some(frame) = dispatch.stack.pop() {
                    self.composite_group_to_parent(target, &dispatch.stack, frame);
                }
            }
            DrawRangeKind::Mesh => self.draw_mesh_range(target, &ctx, &dispatch.stack),
            DrawRangeKind::RuneRange => self.draw_rune_range(target, &ctx, &dispatch.stack),
        }
    }

    fn push_group_range(
        &mut self,
        target: &mut DesktopPanelDrawTarget<'_>,
        ctx: &RangeDrawCtx<'_>,
        dispatch: &mut GroupDispatchState,
    ) {
        let Some(scissor) = compute_group_scissor(ctx.rec.clip_rect, target.viewport) else {
            dispatch.skip_depth += 1;
            return;
        };
        let contains_rune = group_contains_rune_range(ctx.remaining_in_widget);
        let geom = resolve_group_geometry(scissor, target.viewport, contains_rune);
        let Some(slot) =
            self.group_pool
                .acquire_slot(target.ctx.device(), geom.alloc_size.0, geom.alloc_size.1)
        else {
            dispatch.skip_depth += 1;
            return;
        };
        if let Some(group_target) = self.group_pool.get(slot) {
            clear_texture_view(
                target.encoder,
                &group_target.view,
                "kylver-desktop-group-clear",
            );
        }
        dispatch.stack.push(GroupFrame {
            slot,
            dst_rect: geom.dst_rect,
            offset: geom.offset,
            scissor: geom.scissor,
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
                offset: top.offset,
                scissor: top.scissor,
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
                scissor: None,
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

    fn draw_rune_range(
        &self,
        target: &mut DesktopPanelDrawTarget<'_>,
        ctx: &RangeDrawCtx<'_>,
        stack: &[GroupFrame],
    ) {
        let Some(range) = clamp_rune_range(ctx.rec, target.instance_count) else {
            return;
        };
        if let Some(top) = stack.last()
            && let Some(group_target) = self.group_pool.get(top.slot)
        {
            draw_rune_slice(target, &group_target.view, top.scissor, range);
        } else {
            draw_rune_slice(target, target.target_view, None, range);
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

#[derive(Clone, Copy)]
struct GroupGeometry {
    alloc_size: (u32, u32),
    dst_rect: WireRect,
    offset: (f32, f32),
    scissor: Option<GroupScissorRect>,
}

#[cfg(test)]
#[must_use]
pub(super) fn resolve_clamped_group_geometry(
    clip_rect: WireRect,
    viewport: (u32, u32),
    contains_rune: bool,
) -> Option<(WireRect, (f32, f32), Option<GroupScissorRect>)> {
    let scissor = compute_group_scissor(clip_rect, viewport)?;
    let geom = resolve_group_geometry(scissor, viewport, contains_rune);
    Some((geom.dst_rect, geom.offset, geom.scissor))
}

fn resolve_group_geometry(
    scissor: GroupScissorRect,
    viewport: (u32, u32),
    contains_rune: bool,
) -> GroupGeometry {
    if contains_rune {
        return GroupGeometry {
            alloc_size: viewport,
            dst_rect: WireRect::new(0.0, 0.0, viewport.0 as f32, viewport.1 as f32),
            offset: (0.0, 0.0),
            scissor: Some(scissor),
        };
    }
    let clamped = WireRect::new(
        scissor.x as f32,
        scissor.y as f32,
        scissor.width as f32,
        scissor.height as f32,
    );
    GroupGeometry {
        alloc_size: (scissor.width, scissor.height),
        dst_rect: clamped,
        offset: (clamped.x, clamped.y),
        scissor: None,
    }
}

fn group_contains_rune_range(remaining: &[DesktopDrawRangeRecord]) -> bool {
    let mut depth = 1_usize;
    for rec in remaining {
        match rec.kind {
            DrawRangeKind::GroupPush => depth += 1,
            DrawRangeKind::GroupPop => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return false;
                }
            }
            DrawRangeKind::RuneRange => return true,
            DrawRangeKind::Mesh => {}
        }
    }
    false
}

fn clamp_rune_range(
    rec: &DesktopDrawRangeRecord,
    instance_count: u32,
) -> Option<std::ops::Range<u32>> {
    let start = rec.start_index.min(instance_count);
    let end = start.saturating_add(rec.count).min(instance_count);
    (start < end).then_some(start..end)
}

fn draw_rune_slice(
    target: &mut DesktopPanelDrawTarget<'_>,
    view: &wgpu::TextureView,
    scissor: Option<GroupScissorRect>,
    range: std::ops::Range<u32>,
) {
    let Some(renderer) = target.renderer else {
        return;
    };
    if range.is_empty() {
        return;
    }
    let mut pass = begin_color_pass(
        target.encoder,
        view,
        "kylver-desktop-rune-range",
        wgpu::LoadOp::Load,
    );
    apply_optional_scissor(&mut pass, scissor);
    renderer.draw_range(&mut pass, OFFSCREEN_FORMAT, range);
}

fn widget_draw_slice<'a>(
    widget: &DesktopWidgetRecord,
    plane: &'a RetainedDesktopPlane,
) -> &'a [DesktopDrawRangeRecord] {
    let start = widget.draw_range_start as usize;
    let end = start.saturating_add(widget.draw_range_len as usize);
    plane.draw_ranges().get(start..end).unwrap_or(&[])
}

fn offset_wire_rect(rect: WireRect, offset: (f32, f32)) -> WireRect {
    WireRect::new(
        rect.x - offset.0,
        rect.y - offset.1,
        rect.width,
        rect.height,
    )
}

fn apply_optional_scissor(pass: &mut wgpu::RenderPass<'_>, scissor: Option<GroupScissorRect>) {
    if let Some(s) = scissor {
        pass.set_scissor_rect(s.x, s.y, s.width, s.height);
    }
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
    if slots.is_empty() {
        return;
    }
    let mut pass = begin_color_pass(
        encoder,
        draw.view,
        "kylver-desktop-mesh-pass",
        wgpu::LoadOp::Load,
    );
    apply_optional_scissor(&mut pass, draw.scissor);
    pipeline.draw_range(&mut pass, slots);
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

fn clear_texture_view(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    label: &'static str,
) {
    let _pass = begin_color_pass(
        encoder,
        view,
        label,
        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
    );
}
