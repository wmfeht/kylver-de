// SPDX-License-Identifier: MIT

//! Shared per-output viewport geometry resolution and intermediate-target post-processing blits
//! (mirror letterboxing, CTM color-matrix post-pass, and direct intermediate blit).

use kylver_core::{OutputCoreState, OutputId, Rect};
use kylver_gpu::{
    ExternalTextureRef, GpuError, OutputTransform, SceneCompositor, SceneFrame, SceneItem,
    SceneLoadOp, SceneQuad, SceneResources, SceneTextureKey, VulkanHostContext,
    is_identity_color_matrix,
};
use smithay::utils::{Logical, Point};

use crate::state::KylverState;

use super::{
    quads::screen_pose,
    targets::PooledRenderTarget,
    types::{
        INTERMEDIATE_SCENE_VIEW_ID, MirrorLetterboxTransform, OutputRenderTargetSpec,
        compute_mirror_letterbox_viewport,
    },
};

/// Resolved logical/physical viewport parameters for rendering one Stage B output frame.
pub(super) struct OutputSceneViewport {
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) effective_scale: f32,
    pub(super) target_logical: [f32; 2],
    pub(super) scene_output_id: OutputId,
    pub(super) core_output_snap: Option<OutputCoreState>,
    pub(super) multi_output: bool,
    pub(super) src_origin: (f32, f32),
    pub(super) src_logical_size: [f32; 2],
    pub(super) mirror_letterbox: Option<MirrorLetterboxTransform>,
    pub(super) active_color_matrix: Option<[f32; 9]>,
    pub(super) scene_phys_size: (u32, u32),
    pub(super) scene_scale: f32,
    pub(super) scene_transform: OutputTransform,
}

impl OutputSceneViewport {
    pub(super) fn resolve(
        state: &KylverState,
        spec: OutputRenderTargetSpec,
        max_tex_dim: u32,
    ) -> Self {
        let (out_w, out_h) = spec.physical_size;
        let effective_scale = spec.effective_scale();
        let target_logical = spec.effective_logical_size();
        let scene_output_id = spec.mirror_source.unwrap_or(spec.output_id);
        let core_output_snap = state.core.output(scene_output_id).cloned();
        let multi_output = state.core.outputs().len() > 1;

        let fallback_rect = Rect::new(
            spec.logical_rect.x,
            spec.logical_rect.y,
            target_logical[0],
            target_logical[1],
        );
        let source_logical_rect = if spec.mirror_source.is_some() {
            core_output_snap
                .as_ref()
                .map_or(fallback_rect, |o| o.logical_rect)
        } else {
            fallback_rect
        };
        let src_logical_w = source_logical_rect.width.max(1.0);
        let src_logical_h = source_logical_rect.height.max(1.0);
        let src_logical_size = [src_logical_w, src_logical_h];

        let mirror_letterbox = spec
            .mirror_source
            .map(|_| compute_mirror_letterbox_viewport(src_logical_size, target_logical));
        let active_color_matrix = spec
            .color_matrix
            .filter(|&matrix| !is_identity_color_matrix(matrix));

        let (scene_phys_size, scene_scale, scene_transform) =
            if let Some(letterbox) = mirror_letterbox {
                let mir_w = (letterbox.dst_rect.width * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_h = (letterbox.dst_rect.height * effective_scale)
                    .ceil()
                    .clamp(1.0, max_tex_dim as f32) as u32;
                let mir_scale = ((mir_w as f32) / src_logical_w).clamp(0.5, 4.0);
                ((mir_w, mir_h), mir_scale, OutputTransform::Normal)
            } else {
                ((out_w, out_h), effective_scale, spec.transform)
            };

        Self {
            spec,
            effective_scale,
            target_logical,
            scene_output_id,
            core_output_snap,
            multi_output,
            src_origin: (source_logical_rect.x, source_logical_rect.y),
            src_logical_size,
            mirror_letterbox,
            active_color_matrix,
            scene_phys_size,
            scene_scale,
            scene_transform,
        }
    }

    pub(super) fn local_pointer(&self, global_pointer: Point<f64, Logical>) -> Point<f64, Logical> {
        Point::<f64, Logical>::from((
            global_pointer.x - f64::from(self.src_origin.0),
            global_pointer.y - f64::from(self.src_origin.1),
        ))
    }

    pub(super) fn pointer_on_output(&self, local_pointer: Point<f64, Logical>) -> bool {
        if !self.multi_output {
            return true;
        }
        let in_x = local_pointer.x >= -64.0
            && local_pointer.x <= f64::from(self.src_logical_size[0]) + 64.0;
        let in_y = local_pointer.y >= -64.0
            && local_pointer.y <= f64::from(self.src_logical_size[1]) + 64.0;
        in_x && in_y
    }
}

/// Target surface and clear color for resolving an intermediate render target to the final view.
pub(super) struct IntermediateResolveTarget<'a> {
    pub(super) view: &'a wgpu::TextureView,
    pub(super) format: wgpu::TextureFormat,
    pub(super) clear_color: [f32; 4],
}

fn encode_intermediate_blit(
    compositor: &mut SceneCompositor,
    ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
    inter: &PooledRenderTarget,
    target_and_frame: (&IntermediateResolveTarget<'_>, &SceneFrame<'_>),
) -> Result<(), GpuError> {
    let (ctx, encoder) = ctx_and_enc;
    let (target, blit_frame) = target_and_frame;
    let external = [(
        INTERMEDIATE_SCENE_VIEW_ID,
        ExternalTextureRef {
            view: &inter.view,
            generation: inter.generation,
        },
    )];
    let mut blit_resources = SceneResources {
        external_views: &external,
        ..SceneResources::default()
    };
    compositor.encode_pass(
        ctx,
        encoder,
        target.view,
        target.format,
        blit_frame,
        &mut blit_resources,
        SceneLoadOp::Clear,
    )
}

/// Encodes the final intermediate-to-target resolve pass (mirror letterbox blit, software CTM
/// post-pass, or 1:1 fullscreen blit).
pub(super) fn encode_intermediate_to_target_pass(
    compositor: &mut SceneCompositor,
    ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
    viewport: &OutputSceneViewport,
    inter_and_target: (&PooledRenderTarget, &IntermediateResolveTarget<'_>),
) -> Result<(), GpuError> {
    let (ctx, encoder) = ctx_and_enc;
    let (inter, target) = inter_and_target;
    let (out_w, out_h) = viewport.spec.physical_size;

    if let Some(letterbox) = viewport.mirror_letterbox {
        let blit_item = [SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
            quad: SceneQuad::new(screen_pose(letterbox.dst_rect, 1.0)),
        }];
        let blit_frame = SceneFrame {
            output_width: out_w,
            output_height: out_h,
            logical_size: viewport.target_logical,
            output_scale: viewport.effective_scale,
            output_transform: viewport.spec.transform,
            color_matrix: viewport.active_color_matrix,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            hdr_chrome: None,
            items: &blit_item,
        };
        return encode_intermediate_blit(compositor, (ctx, encoder), inter, (target, &blit_frame));
    }

    if let Some(ctm) = viewport.active_color_matrix {
        return compositor
            .encode_color_matrix_pass(ctx, encoder, &inter.view, target.view, target.format, ctm)
            .map(|_| ());
    }

    let blit_item = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(INTERMEDIATE_SCENE_VIEW_ID),
        quad: SceneQuad::new(screen_pose(
            Rect::new(0.0, 0.0, out_w as f32, out_h as f32),
            1.0,
        )),
    }];
    let blit_frame = SceneFrame::new(out_w, out_h, target.clear_color, &blit_item);
    encode_intermediate_blit(compositor, (ctx, encoder), inter, (target, &blit_frame))
}
