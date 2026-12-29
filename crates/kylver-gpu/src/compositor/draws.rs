// SPDX-License-Identifier: MIT

use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use kylver_core::WindowPose;
use tracing::trace;

use super::geometry::{PassGeometry, PhysicalSize, drawable_rect};
use super::gpu_state::{BindGroupKey, TextureBinding};
use super::hdr_uniforms::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_STRAIGHT, HdrQuadUniforms,
    INPUT_KIND_ICC_LUT_3D, INPUT_KIND_ICC_MATRIX_TRC, QuadColorUniforms, ScenePipelineMode,
    resolve_color_uniforms, select_pipeline_mode,
};
use super::{
    OutputNdcBasis, PhysicalRect, RoundedClipRect, SceneCompositor, SceneFrame, SceneItem,
    SceneLoadOp, SceneQuad, SceneQuadFlags, SceneResources, SceneTextureKey,
};
use crate::client_import::ImportedClientTexture;

const FLAG_SOLID_COLOR: u32 = 1;

const FLAG_FORCE_OPAQUE: u32 = 2;

const FLAG_SWAP_RB: u32 = 4;

const FLAG_TEXTURE_IS_STRAIGHT_ALPHA: u32 = 8;

const FLAG_CLIP_RECT: u32 = 16;

const FLAG_EDGE_AA: u32 = 32;

const FLAG_SCREEN_SPACE_UV: u32 = 64;

pub(super) const fn output_transform_code(transform: crate::OutputTransform) -> u32 {
    match transform {
        crate::OutputTransform::Normal => 0,
        crate::OutputTransform::Rotate90 => 1,
        crate::OutputTransform::Rotate180 => 2,
        crate::OutputTransform::Rotate270 => 3,
        crate::OutputTransform::Flipped => 4,
        crate::OutputTransform::Flipped90 => 5,
        crate::OutputTransform::Flipped180 => 6,
        crate::OutputTransform::Flipped270 => 7,
    }
}

pub(super) struct LogicalBasis {
    pub(super) clip_row0: [f32; 4],
    pub(super) clip_row1: [f32; 4],
    pub(super) clip_row2: [f32; 4],
    pub(super) edge_aa: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct QuadUniforms {
    clip_row0: [f32; 4],
    clip_row1: [f32; 4],
    clip_row2: [f32; 4],
    rect_size: [f32; 2],
    corner_radius_px: f32,
    opacity: f32,
    uv_origin: [f32; 2],
    uv_size: [f32; 2],
    solid_color: [f32; 4],
    output_scale: f32,
    flags: u32,
    clip_corner_radius_px: f32,
    _pad0: u32,
    clip_rect: [f32; 4],
}

const _: () = {
    assert!(size_of::<QuadUniforms>() == 128);
    assert!(size_of::<QuadUniforms>().is_multiple_of(16));
};

impl SceneQuadFlags {
    const fn to_bitmask(self) -> u32 {
        let mut bits = 0_u32;
        if self.force_opaque {
            bits |= FLAG_FORCE_OPAQUE;
        }
        if self.swap_rb {
            bits |= FLAG_SWAP_RB;
        }
        if self.straight_alpha {
            bits |= FLAG_TEXTURE_IS_STRAIGHT_ALPHA;
        }
        if self.screen_space_uv {
            bits |= FLAG_SCREEN_SPACE_UV;
        }
        bits
    }
}

impl QuadUniforms {
    pub(super) fn logical_basis(pose: &WindowPose, basis: &OutputNdcBasis) -> Option<LogicalBasis> {
        let [lx, ly, lw] = pose.projection_basis_rows()?;
        let nx = basis.ndc_x_axis;
        let ny = basis.ndc_y_axis;
        let no = basis.ndc_origin;
        let non_axis_aligned = (2.0 * pose.rotation).sin().abs() > 1e-4
            || pose.rotate_x.abs() > 1e-4
            || pose.rotate_y.abs() > 1e-4;
        let (sx, sy) = pose.effective_scale();
        let px_scale_x = (sx * basis.effective_output_scale).max(1e-4);
        let px_scale_y = (sy * basis.effective_output_scale).max(1e-4);
        let (pad_x, pad_y) = if non_axis_aligned {
            ((1.0 / px_scale_x).min(4.0), (1.0 / px_scale_y).min(4.0))
        } else {
            (0.0, 0.0)
        };
        let uniform_axis_aligned =
            !pose.has_non_uniform_or_3d_transform() && (2.0 * pose.rotation).sin().abs() <= 1e-4;
        let aa_scale = if uniform_axis_aligned {
            px_scale_x
        } else {
            0.0
        };
        Some(LogicalBasis {
            clip_row0: [
                no[0] * lw[0] + lx[0] * nx[0] + ly[0] * ny[0],
                no[0] * lw[1] + lx[1] * nx[0] + ly[1] * ny[0],
                no[0] * lw[2] + lx[2] * nx[0] + ly[2] * ny[0],
                pad_x,
            ],
            clip_row1: [
                no[1] * lw[0] + lx[0] * nx[1] + ly[0] * ny[1],
                no[1] * lw[1] + lx[1] * nx[1] + ly[1] * ny[1],
                no[1] * lw[2] + lx[2] * nx[1] + ly[2] * ny[1],
                pad_y,
            ],
            clip_row2: [lw[0], lw[1], lw[2], aa_scale],
            edge_aa: non_axis_aligned,
        })
    }

    fn logical(pose: &WindowPose, basis: &OutputNdcBasis) -> Option<Self> {
        let lb = Self::logical_basis(pose, basis)?;
        let flags = if lb.edge_aa { FLAG_EDGE_AA } else { 0 };
        Some(Self {
            clip_row0: lb.clip_row0,
            clip_row1: lb.clip_row1,
            clip_row2: lb.clip_row2,
            rect_size: [pose.rect.width, pose.rect.height],
            corner_radius_px: 0.0,
            opacity: clamp_opacity(pose.opacity),
            uv_origin: [0.0, 0.0],
            uv_size: [1.0, 1.0],
            solid_color: [0.0; 4],
            output_scale: basis.effective_output_scale,
            flags,
            clip_corner_radius_px: 0.0,
            _pad0: 0,
            clip_rect: [0.0; 4],
        })
    }

    fn textured(quad: &SceneQuad, geometry: &PassGeometry) -> Option<Self> {
        let base = Self::logical(&quad.pose, &geometry.basis)?;
        let mut uniforms = Self {
            corner_radius_px: sanitize_radius(quad.corner_radius_px),
            opacity: quad.effective_opacity(),
            uv_origin: [quad.uv_rect.x, quad.uv_rect.y],
            uv_size: [quad.uv_rect.width, quad.uv_rect.height],
            flags: base.flags | quad.flags.to_bitmask(),
            ..base
        };
        if quad.flags.screen_space_uv {
            uniforms.uv_origin = [0.0, 0.0];
            uniforms.uv_size = [1.0, 1.0];
            // `solid_color` is unused for textured quads; carry inverse framebuffer size here.
            uniforms.solid_color = [
                1.0 / (geometry.size.width.max(1) as f32),
                1.0 / (geometry.size.height.max(1) as f32),
                0.0,
                0.0,
            ];
            uniforms._pad0 = output_transform_code(geometry.transform);
        }
        if let Some(clip) = quad.clip_rect
            && !uniforms.apply_clip_rect(&quad.pose, clip)
        {
            return None;
        }
        Some(uniforms)
    }

    fn apply_clip_rect(&mut self, pose: &WindowPose, clip: RoundedClipRect) -> bool {
        if !drawable_rect(&clip.rect) {
            return false;
        }
        self.flags |= FLAG_CLIP_RECT;
        self.clip_rect = [
            clip.rect.x - pose.rect.x,
            clip.rect.y - pose.rect.y,
            clip.rect.width,
            clip.rect.height,
        ];
        self.clip_corner_radius_px = sanitize_radius(clip.corner_radius_px);
        true
    }

    fn physical([px, py, pw, ph]: [u32; 4], size: PhysicalSize, fmt_flags: SceneQuadFlags) -> Self {
        let phys_dx = 2.0 / (size.width.max(1) as f32);
        let phys_dy = 2.0 / (size.height.max(1) as f32);
        Self {
            clip_row0: [phys_dx, 0.0, -1.0 + (px as f32) * phys_dx, 0.0],
            clip_row1: [0.0, -phys_dy, 1.0 - (py as f32) * phys_dy, 0.0],
            clip_row2: [0.0, 0.0, 1.0, 1.0],
            rect_size: [pw as f32, ph as f32],
            corner_radius_px: 0.0,
            opacity: 1.0,
            uv_origin: [0.0, 0.0],
            uv_size: [1.0, 1.0],
            solid_color: [0.0; 4],
            output_scale: 1.0,
            flags: fmt_flags.to_bitmask(),
            clip_corner_radius_px: 0.0,
            _pad0: 0,
            clip_rect: [0.0; 4],
        }
    }

    fn clear(frame: &SceneFrame<'_>, basis: &OutputNdcBasis) -> Self {
        Self {
            clip_row0: [
                basis.ndc_x_axis[0],
                basis.ndc_y_axis[0],
                basis.ndc_origin[0],
                0.0,
            ],
            clip_row1: [
                basis.ndc_x_axis[1],
                basis.ndc_y_axis[1],
                basis.ndc_origin[1],
                0.0,
            ],
            clip_row2: [0.0, 0.0, 1.0, basis.effective_output_scale],
            rect_size: basis.effective_logical_size,
            corner_radius_px: 0.0,
            opacity: 1.0,
            uv_origin: [0.0, 0.0],
            uv_size: [1.0, 1.0],
            solid_color: frame.clear_color,
            output_scale: basis.effective_output_scale,
            flags: FLAG_SOLID_COLOR,
            clip_corner_radius_px: 0.0,
            _pad0: 0,
            clip_rect: [0.0; 4],
        }
    }
}

impl SceneCompositor {
    pub(super) fn stage_draws(
        &mut self,
        pass: &DrawInputs<'_>,
        load_op: SceneLoadOp,
    ) -> Option<(usize, ScenePipelineMode)> {
        self.uniform_staging.clear();
        self.prepared_draws.clear();
        let mut active_screen_clip: Option<Option<PhysicalRect>> = None;
        for item in pass.frame.items {
            if let SceneItem::SetScreenClip(clip) = item {
                active_screen_clip = clip.map(|rect| pass.geometry.logical_rect_to_physical(rect));
                continue;
            }
            self.stage_item(pass, item, active_screen_clip);
        }
        if !pass.geometry.clear_scissors(load_op) {
            return None;
        }
        let clear_mode = if pass.target_format == wgpu::TextureFormat::Rgba16Float {
            ScenePipelineMode::HdrScene
        } else {
            ScenePipelineMode::SdrFast
        };
        let clear_color_uniforms = resolve_color_uniforms(
            pass.target_format,
            clear_mode,
            pass.frame.hdr_chrome,
            None,
            ALPHA_MODE_STRAIGHT,
            false,
        );
        self.push_uniform(
            &QuadUniforms::clear(pass.frame, &pass.geometry.basis),
            clear_color_uniforms,
        );
        Some((self.prepared_draws.len(), clear_mode))
    }

    fn stage_item(
        &mut self,
        pass: &DrawInputs<'_>,
        item: &SceneItem<'_>,
        active_screen_clip: Option<Option<PhysicalRect>>,
    ) {
        if !item.is_drawable() {
            return;
        }
        let screen_clip = match active_screen_clip {
            Some(None) => return,
            Some(Some(clip)) => Some(clip),
            None => None,
        };
        let bounds = if pass.geometry.scissors.is_some() {
            let Some(rect) = pass.geometry.bounds(item) else {
                return;
            };
            let Some(clipped) = screen_clip.map_or(Some(rect), |clip| rect.intersect(clip)) else {
                return;
            };
            Some(clipped)
        } else {
            None
        };
        let Some(StagedDrawResolved {
            payload,
            pipeline_mode,
            binding,
            icc_digest,
        }) = pass.resolve(item, &self.ssd)
        else {
            return;
        };
        let bind_group_index = binding.map(|binding| {
            let (index, created) =
                self.gpu
                    .ensure_texture_bind_group(pass.device, binding, self.frame_index);
            if created {
                self.stats.bind_groups_created_last_frame += 1;
            }
            index
        });
        let icc_bind_group_index = match &payload {
            StagedUniformPayload::Quad(_, color) if is_icc_input_kind(color.input_kind) => {
                icc_digest.and_then(|digest| self.gpu.touch_icc_digest(digest))
            }
            _ => None,
        };
        match payload {
            StagedUniformPayload::Quad(uniforms, color) => self.push_uniform(&uniforms, color),
            StagedUniformPayload::BrushedMetal(metal) => {
                self.push_uniform_bytes(bytemuck::bytes_of(&metal));
            }
        }
        self.prepared_draws.push(PreparedDraw {
            slot_index: self.prepared_draws.len(),
            bind_group_index,
            icc_bind_group_index,
            bounds,
            screen_clip,
            pipeline_mode,
        });
    }

    fn push_uniform(&mut self, uniforms: &QuadUniforms, color: QuadColorUniforms) {
        let packed = HdrQuadUniforms::new(*uniforms, color);
        self.push_uniform_bytes(bytemuck::bytes_of(&packed));
    }

    fn push_uniform_bytes(&mut self, bytes: &[u8]) {
        let stride = self.gpu.uniform_stride() as usize;
        let dst = &mut self.uniform_staging;
        let start = dst.len();
        dst.resize(start + stride, 0);
        dst[start..start + bytes.len()].copy_from_slice(bytes);
    }
}

pub(super) struct PreparedDraw {
    pub(super) slot_index: usize,
    pub(super) bind_group_index: Option<usize>,
    pub(super) icc_bind_group_index: Option<usize>,
    pub(super) bounds: Option<PhysicalRect>,
    pub(super) screen_clip: Option<PhysicalRect>,
    pub(super) pipeline_mode: ScenePipelineMode,
}

const fn is_icc_input_kind(input_kind: u32) -> bool {
    matches!(
        input_kind,
        INPUT_KIND_ICC_MATRIX_TRC | INPUT_KIND_ICC_LUT_3D
    )
}

enum StagedUniformPayload {
    Quad(QuadUniforms, QuadColorUniforms),
    BrushedMetal(super::brushed_metal::BrushedMetalUniforms),
}

struct StagedDrawResolved<'a> {
    payload: StagedUniformPayload,
    pipeline_mode: ScenePipelineMode,
    binding: Option<TextureBinding<'a>>,
    icc_digest: Option<[u8; 32]>,
}

pub(super) struct DrawInputs<'a> {
    pub(super) device: &'a wgpu::Device,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) geometry: &'a PassGeometry,
    pub(super) frame: &'a SceneFrame<'a>,
    pub(super) resources: &'a SceneResources<'a>,
}

impl DrawInputs<'_> {
    fn resolve_solid_rect(
        &self,
        pose: &WindowPose,
        style: (f32, [f32; 4]),
        extras: (Option<RoundedClipRect>, Option<QuadColorUniforms>),
    ) -> Option<(QuadUniforms, QuadColorUniforms, ScenePipelineMode)> {
        let (corner_radius_px, color) = style;
        let (clip_rect, color_uniforms) = extras;
        let base = QuadUniforms::logical(pose, &self.geometry.basis)?;
        let mut uniforms = QuadUniforms {
            corner_radius_px: sanitize_radius(corner_radius_px),
            solid_color: color,
            flags: base.flags | FLAG_SOLID_COLOR,
            ..base
        };
        if let Some(clip) = clip_rect
            && !uniforms.apply_clip_rect(pose, clip)
        {
            return None;
        }
        let mode = select_pipeline_mode(self.target_format, color_uniforms.as_ref());
        let resolved_color = resolve_color_uniforms(
            self.target_format,
            mode,
            self.frame.hdr_chrome,
            color_uniforms,
            ALPHA_MODE_STRAIGHT,
            false,
        );
        Some((uniforms, resolved_color, mode))
    }

    fn resolve_textured_quad<'a>(
        &'a self,
        texture: SceneTextureKey,
        quad: &SceneQuad,
    ) -> Option<StagedDrawResolved<'a>> {
        let mut uniforms = QuadUniforms::textured(quad, self.geometry)?;
        let Some((binding, flags)) = self.texture(texture) else {
            trace!(
                target: "kylver_gpu::compositor",
                ?texture,
                "skipping TexturedQuad: texture not found in caches"
            );
            return None;
        };
        uniforms.flags |= flags.to_bitmask();
        let pipeline_mode = select_pipeline_mode(self.target_format, quad.color_uniforms.as_ref());
        let color_uniforms = resolve_color_uniforms(
            self.target_format,
            pipeline_mode,
            self.frame.hdr_chrome,
            quad.color_uniforms,
            ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
            false,
        );
        Some(StagedDrawResolved {
            payload: StagedUniformPayload::Quad(uniforms, color_uniforms),
            pipeline_mode,
            binding: Some(binding),
            icc_digest: quad.icc_digest,
        })
    }

    fn resolve_ssd_overlay<'a>(
        &'a self,
        item: &super::SsdDrawItem<'_>,
        ssd: &'a super::SsdGpuHost,
    ) -> Option<StagedDrawResolved<'a>> {
        let (view, generation) = ssd.view(item.window_id)?;
        let binding = TextureBinding {
            key: BindGroupKey::SsdSurface(item.window_id),
            view,
            generation,
        };
        let pipeline_mode = select_pipeline_mode(self.target_format, item.color_uniforms.as_ref());
        let color_uniforms = resolve_color_uniforms(
            self.target_format,
            pipeline_mode,
            self.frame.hdr_chrome,
            item.color_uniforms,
            ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
            false,
        );
        Some(StagedDrawResolved {
            payload: StagedUniformPayload::Quad(
                QuadUniforms::logical(&item.pose, &self.geometry.basis)?,
                color_uniforms,
            ),
            pipeline_mode,
            binding: Some(binding),
            icc_digest: None,
        })
    }

    fn resolve_brushed_metal<'a>(
        &'a self,
        item: &super::BrushedMetalDrawItem,
    ) -> Option<StagedDrawResolved<'a>> {
        let binding = item
            .env_texture
            .and_then(|key| self.texture(key).map(|(b, _)| b));
        let uniforms = super::brushed_metal::BrushedMetalUniforms::from_item(
            item,
            self.geometry,
            self.target_format,
            binding.is_some(),
        )?;
        Some(StagedDrawResolved {
            payload: StagedUniformPayload::BrushedMetal(uniforms),
            pipeline_mode: ScenePipelineMode::BrushedMetal,
            binding,
            icc_digest: None,
        })
    }

    fn resolve_physical_quad<'a>(
        &'a self,
        texture: SceneTextureKey,
        phys_rect: [u32; 4],
        color_uniforms: Option<QuadColorUniforms>,
    ) -> Option<StagedDrawResolved<'a>> {
        let Some((binding, flags)) = self.texture(texture) else {
            trace!(
                target: "kylver_gpu::compositor",
                ?texture,
                "skipping PhysicalTexturedQuad: texture not found in caches"
            );
            return None;
        };
        let pipeline_mode = select_pipeline_mode(self.target_format, color_uniforms.as_ref());
        let resolved_color = resolve_color_uniforms(
            self.target_format,
            pipeline_mode,
            self.frame.hdr_chrome,
            color_uniforms,
            ALPHA_MODE_PREMULTIPLIED_ELECTRICAL,
            true,
        );
        Some(StagedDrawResolved {
            payload: StagedUniformPayload::Quad(
                QuadUniforms::physical(phys_rect, self.geometry.size, flags),
                resolved_color,
            ),
            pipeline_mode,
            binding: Some(binding),
            icc_digest: None,
        })
    }

    fn resolve<'a>(
        &'a self,
        item: &SceneItem<'_>,
        ssd: &'a super::SsdGpuHost,
    ) -> Option<StagedDrawResolved<'a>> {
        match item {
            SceneItem::SolidRect {
                pose,
                corner_radius_px,
                color,
                clip_rect,
                color_uniforms,
            } => {
                let (uniforms, color_uniforms, pipeline_mode) = self.resolve_solid_rect(
                    pose,
                    (*corner_radius_px, *color),
                    (*clip_rect, *color_uniforms),
                )?;
                Some(StagedDrawResolved {
                    payload: StagedUniformPayload::Quad(uniforms, color_uniforms),
                    pipeline_mode,
                    binding: None,
                    icc_digest: None,
                })
            }
            SceneItem::TexturedQuad { texture, quad } => self.resolve_textured_quad(*texture, quad),
            SceneItem::SsdOverlay(item) => self.resolve_ssd_overlay(item, ssd),
            SceneItem::BrushedMetal(item) => self.resolve_brushed_metal(item),
            SceneItem::PhysicalTexturedQuad {
                texture,
                phys_rect,
                color_uniforms,
            } => self.resolve_physical_quad(*texture, *phys_rect, *color_uniforms),
            SceneItem::SetScreenClip(_) => None,
        }
    }

    fn texture(&self, key: SceneTextureKey) -> Option<(TextureBinding<'_>, SceneQuadFlags)> {
        let (view, generation, flags) = resolve_scene_texture(key, self.resources)?;
        Some((
            TextureBinding {
                key: BindGroupKey::SceneTexture(key),
                view,
                generation,
            },
            flags,
        ))
    }
}

fn client_texture(tex: &ImportedClientTexture) -> (&wgpu::TextureView, u64, SceneQuadFlags) {
    (
        tex.view(),
        tex.generation(),
        SceneQuadFlags::from_client_format(tex.format()),
    )
}

fn resolve_scene_texture<'a>(
    key: SceneTextureKey,
    resources: &'a SceneResources<'_>,
) -> Option<(&'a wgpu::TextureView, u64, SceneQuadFlags)> {
    match key {
        SceneTextureKey::ClientBuffer(id) => Some(client_texture(resources.dmabufs?.get(id)?)),
        SceneTextureKey::ShmBuffer(id) => Some(client_texture(resources.shm?.get(id)?)),
        SceneTextureKey::SinglePixel(rgba) => {
            Some(client_texture(resources.single_pixel?.get(rgba)?))
        }
        SceneTextureKey::ShellPanel(panel_id) => {
            let panel = resources.panels?.panel(panel_id)?;
            let view = panel.texture_view()?;
            Some((view, panel.target_generation(), SceneQuadFlags::default()))
        }
        SceneTextureKey::ExternalView(ext_id) => resources
            .external_views
            .iter()
            .find(|(id, _)| *id == ext_id)
            .map(|(_, ext)| (ext.view, ext.generation, SceneQuadFlags::default())),
        SceneTextureKey::CachedBackdrop(cache_key) => {
            let blur = resources.backdrop_blur?;
            let (view, generation) = blur.cached_backdrop_view(cache_key)?;
            Some((view, generation, SceneQuadFlags::default()))
        }
    }
}

pub(super) fn clamp_opacity(opacity: f32) -> f32 {
    if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn sanitize_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.max(0.0)
    } else {
        0.0
    }
}
