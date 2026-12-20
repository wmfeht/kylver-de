// SPDX-License-Identifier: MIT

//! Optional fullscreen color correction and its pooled input texture.

use std::collections::HashMap;
use std::fmt;

use bytemuck::{Pod, Zeroable};

use super::PassTarget;
use super::geometry::PhysicalSize;
use super::pipelines::{COLOR_MATRIX, PipelineBindings, PipelineKind};
use crate::{GpuError, VulkanHostContext};

/// WGSL source for the lightweight fullscreen post-composite 3×3 RGB [`ColorMatrixPass`] shader
/// (Night Light / color-temperature fallback when hardware DRM CRTC `CTM` is unavailable).
pub const COLOR_MATRIX_WGSL: &str = r#"
struct ColorMatrixUniforms {
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> cm: ColorMatrixUniforms;

@group(1) @binding(0)
var src_tex: texture_2d<f32>;

@group(1) @binding(1)
var src_sampler: sampler;

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_color_matrix(@builtin(vertex_index) vid: u32) -> VertexOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let pos = positions[vid];
    var out: VertexOut;
    out.clip_pos = vec4<f32>(pos, 0.0, 1.0);
    out.uv = vec2<f32>((pos.x + 1.0) * 0.5, (1.0 - pos.y) * 0.5);
    return out;
}

@fragment
fn fs_color_matrix(in: VertexOut) -> @location(0) vec4<f32> {
    let sampled = textureSample(src_tex, src_sampler, in.uv);
    let limit = clamp(sampled.a, 0.0, 1.0);
    let mapped = vec3<f32>(
        dot(cm.row0.xyz, sampled.rgb),
        dot(cm.row1.xyz, sampled.rgb),
        dot(cm.row2.xyz, sampled.rgb),
    );
    return vec4<f32>(clamp(mapped, vec3<f32>(0.0), vec3<f32>(limit)), limit);
}
"#;

/// Tolerance used by [`is_identity_color_matrix`] to skip redundant color-matrix passes.
const COLOR_MATRIX_IDENTITY_EPSILON: f32 = 1e-6;

/// Exact 3×3 row-major RGB identity matrix.
pub(super) const IDENTITY_COLOR_MATRIX: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// Returns `true` when `matrix` is finite and matches the 3×3 identity matrix within `1e-6` on
/// every element (allowing [`super::SceneCompositor`] and [`ColorMatrixPass`] to execute zero extra
/// passes).
#[must_use]
pub fn is_identity_color_matrix(matrix: [f32; 9]) -> bool {
    matrix
        .iter()
        .zip(IDENTITY_COLOR_MATRIX.iter())
        .all(|(&val, &id)| val.is_finite() && (val - id).abs() <= COLOR_MATRIX_IDENTITY_EPSILON)
}

/// Uniform payload for [`ColorMatrixPass`] storing a 3×3 row-major RGB matrix padded to three
/// 16-byte `vec4<f32>` rows (48 bytes total, strict 16-byte WGSL uniform alignment).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct ColorMatrixUniforms {
    /// Matrix row 0: `[m00, m01, m02, 0.0]` (`R_out = dot(row0.xyz, rgb)`).
    pub row0: [f32; 4],
    /// Matrix row 1: `[m10, m11, m12, 0.0]` (`G_out = dot(row1.xyz, rgb)`).
    pub row1: [f32; 4],
    /// Matrix row 2: `[m20, m21, m22, 0.0]` (`B_out = dot(row2.xyz, rgb)`).
    pub row2: [f32; 4],
}

const _: () = {
    assert!(size_of::<ColorMatrixUniforms>() == 48);
    assert!(size_of::<ColorMatrixUniforms>().is_multiple_of(16));
};

impl ColorMatrixUniforms {
    /// Packs a row-major 3×3 RGB matrix `[r_r, r_g, r_b, g_r, g_g, g_b, b_r, b_g, b_b]` into
    /// 16-byte aligned uniform rows. Falls back to the exact identity matrix if any element is
    /// non-finite (`NaN` or `±Inf`).
    #[must_use]
    pub fn from_row_major(matrix: [f32; 9]) -> Self {
        let m = if matrix.iter().all(|v| v.is_finite()) {
            matrix
        } else {
            IDENTITY_COLOR_MATRIX
        };
        Self {
            row0: [m[0], m[1], m[2], 0.0],
            row1: [m[3], m[4], m[5], 0.0],
            row2: [m[6], m[7], m[8], 0.0],
        }
    }
}

/// Initial number of dynamic uniform slots pre-allocated by [`ColorMatrixPass`].
const INITIAL_COLOR_MATRIX_SLOTS: usize = 16;

/// Lightweight fullscreen post-composite 3×3 RGB color transformation pass used when hardware DRM
/// CRTC `CTM` is unavailable (Night Light / color-temperature shader fallback).
///
/// Applying the 3×3 matrix as a final post-composite pass guarantees that windows, decorations,
/// shell panels, and frosted-glass blurred backdrops are color-corrected identically to hardware
/// CRTC `CTM`. When `matrix` is identity (checked via [`is_identity_color_matrix`]), [`Self::encode`]
/// executes **zero** render passes.
pub struct ColorMatrixPass {
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,

    bindings: PipelineBindings,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,

    uniform_capacity: usize,
    slot_cursor: usize,
}

impl fmt::Debug for ColorMatrixPass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColorMatrixPass")
            .field("pipelines", &self.pipelines.len())
            .field("uniform_capacity", &self.uniform_capacity)
            .field("slot_cursor", &self.slot_cursor)
            .finish()
    }
}

impl ColorMatrixPass {
    /// Creates a new [`ColorMatrixPass`] on `ctx`'s shared Vulkan/`wgpu` device.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = ctx.device();

        let uniform_capacity = INITIAL_COLOR_MATRIX_SLOTS;
        let bindings = COLOR_MATRIX.bindings(device);
        let (uniform_buffer, uniform_bind_group) = bindings.uniform_slab(device, uniform_capacity);
        Ok(Self {
            pipelines: HashMap::new(),
            bindings,
            uniform_buffer,
            uniform_bind_group,
            uniform_capacity,
            slot_cursor: 0,
        })
    }

    /// Resets the dynamic uniform slot cursor at the start of a new frame.
    pub fn begin_frame(&mut self) {
        self.slot_cursor = 0;
    }

    fn write_matrix(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        matrix: [f32; 9],
    ) -> Result<u32, GpuError> {
        if self.slot_cursor >= self.uniform_capacity {
            let next_cap = self
                .uniform_capacity
                .saturating_mul(2)
                .max(INITIAL_COLOR_MATRIX_SLOTS);

            let (buf, bg) = self.bindings.uniform_slab(device, next_cap);
            self.uniform_buffer = buf;
            self.uniform_bind_group = bg;
            self.uniform_capacity = next_cap;
            self.slot_cursor = 0;
        }

        let slot = self.slot_cursor;
        self.slot_cursor = self.slot_cursor.saturating_add(1);
        let byte_offset = (slot as u64).saturating_mul(self.bindings.stride);
        let dynamic_offset = u32::try_from(byte_offset).map_err(|_| {
            GpuError::ShaderCompile("color matrix uniform buffer offset overflowed u32".to_owned())
        })?;

        let uniforms = ColorMatrixUniforms::from_row_major(matrix);
        queue.write_buffer(
            &self.uniform_buffer,
            byte_offset,
            bytemuck::bytes_of(&uniforms),
        );

        Ok(dynamic_offset)
    }

    pub(super) fn encode_into(
        &mut self,
        target: PassTarget<'_>,
        source_view: &wgpu::TextureView,
        matrix: [f32; 9],
    ) -> Result<bool, GpuError> {
        let PassTarget {
            ctx,
            encoder,
            target_view,
            target_format,
        } = target;
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if is_identity_color_matrix(matrix) {
            return Ok(false);
        }

        let device = ctx.device();
        let queue = ctx.queue();

        self.pipelines.entry(target_format).or_insert_with(|| {
            self.bindings
                .create_pipeline(device, target_format, PipelineKind::ColorMatrix)
        });
        let dynamic_offset = self.write_matrix(device, queue, matrix)?;
        let tex_bg = self.bindings.texture_group(device, source_view);
        let Some(pipeline) = self.pipelines.get(&target_format) else {
            return Err(GpuError::ShaderCompile(format!(
                "color matrix pipeline missing for format {target_format:?}"
            )));
        };

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-color-matrix-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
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
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[dynamic_offset]);
        pass.set_bind_group(1, &tex_bg, &[]);
        pass.draw(0..3, 0..1);
        Ok(true)
    }

    /// Rebuilds all GPU resources for [`ColorMatrixPass`] after `GPU_LOST`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        *self = Self::new(ctx)?;
        Ok(())
    }
}

/// Lazily allocated offscreen render target used by [`super::SceneCompositor`] only when a single-pass
/// [`super::SceneFrame`] requests a non-identity `color_matrix`.
pub(super) struct ColorMatrixScratch {
    // Field order is load-bearing: `view` MUST drop before `_texture`.
    pub(super) view: wgpu::TextureView,
    _texture: wgpu::Texture,
    size: PhysicalSize,
    format: wgpu::TextureFormat,
}

impl ColorMatrixScratch {
    pub(super) fn acquire(
        pool: &mut Option<Self>,
        device: &wgpu::Device,
        size: PhysicalSize,
        format: wgpu::TextureFormat,
    ) -> Self {
        if let Some(existing) = pool.take()
            && (existing.size, existing.format) == (size, format)
        {
            return existing;
        }
        let PhysicalSize { width, height } = size;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-scene-color-matrix-scratch"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            _texture: texture,
            size,
            format,
        }
    }
}
