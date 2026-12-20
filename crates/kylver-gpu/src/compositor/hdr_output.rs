// SPDX-License-Identifier: MIT

//! Final HDR output encode pass (`HdrOutputEncodePass`) converting linear optical BT.2020
//! (`Rgba16Float`, `1.0 = 1.0 cd/m²`) into 10-bit ST 2084 PQ scanout, mirrored linear BT.2020
//! offscreen targets, or inverse-matched SDR capture/preview targets.

use std::collections::HashMap;
use std::fmt;

use bytemuck::{Pod, Zeroable};
use kylver_core::hdr::{Mat3, identity_mat3};
use kylver_tokens::hdr::{
    DEFAULT_DISPLAY_PEAK_NITS, DEFAULT_SDR_WHITE_NITS, MAX_GLOBAL_HDR_SCALE, MIN_GLOBAL_HDR_SCALE,
    SdrEotfMode,
};

use super::geometry::{PhysicalRect, sanitize_scissor_rects};
use super::hdr_uniforms::{QuadColorUniforms, sanitize_positive};
use super::pipelines::{HDR_OUTPUT, PipelineBindings, PipelineKind};
use crate::{GpuError, OutputTransform, VulkanHostContext};

/// Embedded WGSL source for [`HdrOutputEncodePass`].
pub const HDR_OUTPUT_WGSL: &str = concat!(
    include_str!("../shaders/hdr_common.wgsl"),
    include_str!("../shaders/hdr_output.wgsl"),
);

/// Encode mode `0`: ST 2084 PQ scanout / HDR10 recording.
const ENCODE_MODE_HDR_PQ: u32 = 0;
/// Encode mode `1`: linear BT.2020 passthrough (mirrored offscreen resolve).
const ENCODE_MODE_HDR_LINEAR: u32 = 1;
/// Encode mode `2`: scene-peak BT.2390 -> Rec.709 SDR with inverse-matched OETF.
const ENCODE_MODE_SDR_SRGB: u32 = 2;

/// Flag indicating hardware `*Srgb` target encoding compensation is active.
const FLAG_TARGET_IS_SRGB: u32 = 1;
/// Flag swapping red and blue output channels (`XR30`/`AR30` scanout targets).
const FLAG_SWAP_RB: u32 = 2;
/// Flag enabling mirror letterboxing and `transform` UV remapping.
const FLAG_HAS_LETTERBOX: u32 = 4;

/// Initial number of dynamic uniform slots allocated by [`HdrOutputEncodePass`].
const INITIAL_HDR_OUTPUT_SLOTS: usize = 16;

/// Explicit target encoding contract distinguishing raw linear BT.2020, 10-bit PQ scanout,
/// tone-mapped SDR, and direct SDR single-window bypass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OutputTargetEncoding {
    /// Encode linear optical BT.2020 into ST 2084 PQ (`Rgb10a2Unorm` scanout or HDR10 recording).
    HdrPqScanout,
    /// Preserve linear optical BT.2020 nits (`Rgba16Float` frozen/capture target, applying mirror
    /// letterboxing and orientation transform only when mirrored).
    ///
    /// Callers preserving unclipped `Passthrough` highlights above `1000.0` cd/m² MUST override
    /// [`HdrOutputEncodeParams::effective_peak_nits`] (for example to `output_peak` or `10_000.0`)
    /// rather than leaving it at the `1000.0` cd/m² default.
    HdrLinearBt2020,
    /// Resolve to SDR Rec.709 using scene-peak BT.2390 and inverse-matched SDR OETF (or native
    /// SDR output when `hdr_enabled == false`).
    #[default]
    SdrSrgb,
    /// Bypass HDR scene scaling and encode completely for isolated SDR single-window captures.
    SdrDirectBypass,
}

/// 112-byte uniform block matching `HdrOutputUniforms` in `shaders/hdr_output.wgsl`.
///
/// Every 4-component field is declared as `vec4<f32>` or `vec4<u32>` on the WGSL side.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct HdrOutputUniforms {
    /// Row 0 of the white-normalized linear BT.2020 Night Light matrix (`w = 0.0`).
    pub night_light_row0: [f32; 4],
    /// Row 1 of the white-normalized linear BT.2020 Night Light matrix (`w = 0.0`).
    pub night_light_row1: [f32; 4],
    /// Row 2 of the white-normalized linear BT.2020 Night Light matrix (`w = 0.0`).
    pub night_light_row2: [f32; 4],
    /// Destination rect `[x, y, width, height]` in target physical pixels.
    pub dst_rect: [f32; 4],
    /// `[out_width, out_height, global_hdr_luminance_scale, effective_peak_nits]`.
    pub output_and_scale: [f32; 4],
    /// `[capture_sdr_white_nits, source_max_nits, sdr_oetf_gamma, dither_scale]`.
    pub sdr_and_dither: [f32; 4],
    /// `[encode_mode, flags, sdr_oetf_mode, mirror_transform]`.
    pub params_u: [u32; 4],
}

const _: () = {
    assert!(size_of::<HdrOutputUniforms>() == 112);
    assert!(size_of::<HdrOutputUniforms>().is_multiple_of(16));
};

/// Parameters controlling one [`HdrOutputEncodePass::encode`] invocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrOutputEncodeParams {
    /// Explicit output encoding branch.
    pub encoding: OutputTargetEncoding,
    /// Destination render target dimensions `(width, height)` in physical pixels.
    pub output_size: (u32, u32),
    /// Optional mirror letterbox destination rectangle `[x, y, width, height]` in physical px.
    ///
    /// When `Some`, [`Self::transform`] is applied inside `hdr_output.wgsl` and pixels outside
    /// the rectangle emit pure black `vec4(0, 0, 0, 1)`. When `None`, `transform` is ignored so
    /// non-mirrored outputs are never double-rotated.
    pub mirror_letterbox: Option<[f32; 4]>,
    /// Output orientation transform (applied strictly when `mirror_letterbox.is_some()`).
    pub transform: OutputTransform,
    /// Global software HDR dimmer clamped strictly to `0.25..=1.00`.
    pub global_hdr_luminance_scale: f32,
    /// Output peak luminance ceiling in cd/m² (lower bound is always strictly `0.0`).
    ///
    /// Defaults to `1000.0` cd/m²; callers using [`OutputTargetEncoding::HdrLinearBt2020`] to
    /// preserve `Passthrough` highlights above `1000.0` cd/m² MUST set this explicitly (e.g. to
    /// `output_peak` or `10_000.0`) so Step 4 does not clip highlights at the default ceiling.
    pub effective_peak_nits: f32,
    /// White-normalized row-major 3×3 linear BT.2020 Night Light matrix.
    pub night_light_matrix: Mat3,
    /// Reference SDR white luminance in cd/m² used by [`OutputTargetEncoding::SdrSrgb`].
    pub capture_sdr_white_nits: f32,
    /// Scene-derived source peak luminance in cd/m² used by [`OutputTargetEncoding::SdrSrgb`].
    pub source_max_nits: f32,
    /// Inverse-matched SDR OETF matching the output's active default SDR decode curve.
    pub sdr_oetf: SdrEotfMode,
    /// Triangular PDF dither amplitude (`1.0 / 1023.0` for live 10-bit PQ scanout, `0.0` disabled).
    pub dither_scale: f32,
    /// Swap red and blue output channels (set `true` for `XR30`/`AR30` scanout targets).
    pub swap_rb: bool,
}

impl Default for HdrOutputEncodeParams {
    fn default() -> Self {
        Self {
            encoding: OutputTargetEncoding::HdrPqScanout,
            output_size: (0, 0),
            mirror_letterbox: None,
            transform: OutputTransform::Normal,
            global_hdr_luminance_scale: 1.0,
            effective_peak_nits: DEFAULT_DISPLAY_PEAK_NITS,
            night_light_matrix: identity_mat3(),
            capture_sdr_white_nits: DEFAULT_SDR_WHITE_NITS,
            source_max_nits: DEFAULT_SDR_WHITE_NITS,
            sdr_oetf: SdrEotfMode::Gamma22,
            dither_scale: 0.0,
            swap_rb: false,
        }
    }
}

impl HdrOutputEncodeParams {
    /// Builds [`HdrOutputUniforms`] for `target_format`, clamping dimmer scale to `0.25..=1.00`
    /// and forcing identity/1.0 transforms on [`OutputTargetEncoding::HdrLinearBt2020`].
    #[must_use]
    pub fn to_uniforms(&self, target_format: wgpu::TextureFormat) -> HdrOutputUniforms {
        let (out_w, out_h) = self.output_size;
        let (encode_mode, is_linear) = match self.encoding {
            OutputTargetEncoding::HdrPqScanout => (ENCODE_MODE_HDR_PQ, false),
            OutputTargetEncoding::HdrLinearBt2020 => (ENCODE_MODE_HDR_LINEAR, true),
            OutputTargetEncoding::SdrSrgb | OutputTargetEncoding::SdrDirectBypass => {
                (ENCODE_MODE_SDR_SRGB, false)
            }
        };
        let matrix = if is_linear {
            identity_mat3()
        } else {
            self.night_light_matrix
        };
        let [r0, r1, r2] = QuadColorUniforms::mat3_to_rows(matrix);
        let dimmer = if is_linear || !self.global_hdr_luminance_scale.is_finite() {
            1.0
        } else {
            self.global_hdr_luminance_scale
                .clamp(MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE)
        };
        let peak = sanitize_positive(self.effective_peak_nits, DEFAULT_DISPLAY_PEAK_NITS);
        let sdr_white = sanitize_positive(self.capture_sdr_white_nits, DEFAULT_SDR_WHITE_NITS);
        let source_max = sanitize_positive(self.source_max_nits, sdr_white);
        let (oetf_mode, oetf_gamma) = QuadColorUniforms::sdr_eotf_params(self.sdr_oetf);
        let dither = if self.dither_scale.is_finite() && self.dither_scale > 0.0 {
            self.dither_scale
        } else {
            0.0
        };
        let mut flags = 0_u32;
        if target_format.is_srgb() {
            flags |= FLAG_TARGET_IS_SRGB;
        }
        if self.swap_rb && encode_mode == ENCODE_MODE_HDR_PQ {
            flags |= FLAG_SWAP_RB;
        }
        let (dst_rect, mirror_transform) = match self.mirror_letterbox {
            Some(rect) => {
                flags |= FLAG_HAS_LETTERBOX;
                (rect, transform_code(self.transform))
            }
            None => ([0.0, 0.0, out_w as f32, out_h as f32], 0_u32),
        };
        HdrOutputUniforms {
            night_light_row0: r0,
            night_light_row1: r1,
            night_light_row2: r2,
            dst_rect,
            output_and_scale: [out_w as f32, out_h as f32, dimmer, peak],
            sdr_and_dither: [sdr_white, source_max, oetf_gamma, dither],
            params_u: [encode_mode, flags, oetf_mode, mirror_transform],
        }
    }
}

/// Damage-scoped fullscreen post-composite pass replacing SDR [`super::ColorMatrixPass`] on HDR
/// outputs.
pub struct HdrOutputEncodePass {
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    bindings: PipelineBindings,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    uniform_capacity: usize,
    slot_cursor: usize,
}

impl fmt::Debug for HdrOutputEncodePass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HdrOutputEncodePass")
            .field("pipelines", &self.pipelines.len())
            .field("uniform_capacity", &self.uniform_capacity)
            .field("slot_cursor", &self.slot_cursor)
            .finish()
    }
}

impl HdrOutputEncodePass {
    /// Creates a new [`HdrOutputEncodePass`] on `ctx`'s shared Vulkan/`wgpu` device.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = ctx.device();
        let uniform_capacity = INITIAL_HDR_OUTPUT_SLOTS;
        let bindings = HDR_OUTPUT.bindings(device);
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

    /// Encodes the HDR output pass from linear BT.2020 `source_view` into `target_view`.
    ///
    /// When `damage_rects` is `Some(rects)` on a non-mirrored output and strictly smaller than the
    /// full target, opens the render pass with `wgpu::LoadOp::Load` and scissors draw commands to
    /// the sanitized disjoint damage rectangles. Returns `Ok(false)` when no pass is encoded
    /// (for [`OutputTargetEncoding::SdrDirectBypass`] or empty sanitized damage).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or
    /// [`GpuError::ShaderCompile`].
    #[expect(
        clippy::too_many_arguments,
        reason = "encode explicitly accepts host context, encoder, source/target views, format, params, and optional damage rects"
    )]
    pub fn encode(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        params: &HdrOutputEncodeParams,
        damage_rects: Option<&[PhysicalRect]>,
    ) -> Result<bool, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if params.encoding == OutputTargetEncoding::SdrDirectBypass {
            return Ok(false);
        }
        let (out_w, out_h) = params.output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }
        let scissors = resolve_scissors(
            damage_rects,
            (out_w, out_h),
            params.mirror_letterbox.is_some(),
        );
        if scissors.as_ref().is_some_and(Vec::is_empty) {
            return Ok(false);
        }

        let device = ctx.device();
        self.pipelines.entry(target_format).or_insert_with(|| {
            self.bindings
                .create_pipeline(device, target_format, PipelineKind::HdrOutput)
        });
        let dynamic_offset =
            self.write_uniforms(device, ctx.queue(), &params.to_uniforms(target_format))?;
        let tex_bg = self.bindings.texture_group(device, source_view);
        let Some(pipeline) = self.pipelines.get(&target_format) else {
            return Err(GpuError::ShaderCompile(format!(
                "HDR output pipeline missing for format {target_format:?}"
            )));
        };
        let load = if scissors.is_some() {
            wgpu::LoadOp::Load
        } else {
            wgpu::LoadOp::Clear(wgpu::Color::BLACK)
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-hdr-output-encode-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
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
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.uniform_bind_group, &[dynamic_offset]);
        pass.set_bind_group(1, &tex_bg, &[]);
        if let Some(rects) = scissors {
            for rect in rects {
                pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
                pass.draw(0..3, 0..1);
            }
        } else {
            pass.draw(0..3, 0..1);
        }
        Ok(true)
    }

    /// Rebuilds all GPU resources after `GPU_LOST`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        *self = Self::new(ctx)?;
        Ok(())
    }

    fn write_uniforms(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        uniforms: &HdrOutputUniforms,
    ) -> Result<u32, GpuError> {
        if self.slot_cursor >= self.uniform_capacity {
            let next_cap = self
                .uniform_capacity
                .saturating_mul(2)
                .max(INITIAL_HDR_OUTPUT_SLOTS);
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
            GpuError::ShaderCompile("HDR output uniform buffer offset overflowed u32".to_owned())
        })?;
        queue.write_buffer(
            &self.uniform_buffer,
            byte_offset,
            bytemuck::bytes_of(uniforms),
        );
        Ok(dynamic_offset)
    }
}

fn resolve_scissors(
    damage_rects: Option<&[PhysicalRect]>,
    (out_w, out_h): (u32, u32),
    has_letterbox: bool,
) -> Option<Vec<PhysicalRect>> {
    if has_letterbox {
        return None;
    }
    let raw = damage_rects?;
    let sanitized = sanitize_scissor_rects(raw, out_w, out_h);
    match sanitized.as_slice() {
        [only] if *only == PhysicalRect::full(out_w, out_h) => None,
        _ => Some(sanitized),
    }
}

const fn transform_code(transform: OutputTransform) -> u32 {
    match transform {
        OutputTransform::Normal => 0,
        OutputTransform::Rotate90 => 1,
        OutputTransform::Rotate180 => 2,
        OutputTransform::Rotate270 => 3,
        OutputTransform::Flipped => 4,
        OutputTransform::Flipped90 => 5,
        OutputTransform::Flipped180 => 6,
        OutputTransform::Flipped270 => 7,
    }
}
