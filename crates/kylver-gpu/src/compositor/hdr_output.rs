// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::collections::HashMap;
use std::fmt;

use bytemuck::{Pod, Zeroable};
use kylver_core::hdr::{CubeLut, Mat3, identity_mat3};
use kylver_protocol::ipc::CalibrationPatchEncoding;
use kylver_tokens::hdr::{
    DEFAULT_DISPLAY_PEAK_NITS, DEFAULT_SDR_WHITE_NITS, MAX_GLOBAL_HDR_SCALE, MIN_GLOBAL_HDR_SCALE,
    SdrEotfMode,
};

use super::geometry::{PhysicalRect, sanitize_scissor_rects};
use super::hdr_uniforms::{QuadColorUniforms, sanitize_positive};
use super::pipelines::{HDR_OUTPUT, PipelineBindings, PipelineKind};
use crate::{GpuError, OutputTransform, VulkanHostContext};

pub const HDR_OUTPUT_WGSL: &str = concat!(
    include_str!("../shaders/hdr_common.wgsl"),
    include_str!("../shaders/hdr_output.wgsl"),
);

const ENCODE_MODE_HDR_PQ: u32 = 0;
const ENCODE_MODE_HDR_LINEAR: u32 = 1;
const ENCODE_MODE_SDR_SRGB: u32 = 2;

const FLAG_TARGET_IS_SRGB: u32 = 1;
const FLAG_SWAP_RB: u32 = 2;
const FLAG_HAS_LETTERBOX: u32 = 4;
pub const FLAG_CALIBRATION_LUT_ACTIVE: u32 = 1 << 3;
pub const FLAG_LUT_OUTPUT_IS_ENCODED: u32 = 1 << 4;
pub const FLAG_LUT_TETRAHEDRAL: u32 = 1 << 5;
pub const FLAG_RAW_PATCH_BYPASS: u32 = 1 << 6;
pub const LUT_SHAPER_MODE_SHIFT: u32 = 7;
pub const LUT_SHAPER_MODE_MASK: u32 = 0b11 << LUT_SHAPER_MODE_SHIFT;

const INITIAL_HDR_OUTPUT_SLOTS: usize = 16;
const MAX_CACHED_SOURCE_BIND_GROUPS: usize = 16;

const SOURCE_BIND_GROUP_IDLE_FRAMES: u64 = 64;

struct CachedSourceBindGroup {
    bind_group: wgpu::BindGroup,
    last_used_frame: u64,
}
const DUMMY_TEXEL_RGBA16F: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c];
const MIN_PATCH_SIDE_PX: f32 = 64.0;
const MIN_PATCH_AREA_FRACTION: f32 = 0.02;
const DEFAULT_PATCH_AREA_FRACTION: f32 = 0.10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum LutShaperMode {
    Linear = 0,
    #[default]
    Pq = 1,
    SdrElectrical = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OutputTargetEncoding {
    HdrPqScanout,
    HdrLinearBt2020,
    #[default]
    SdrSrgb,
    SdrDirectBypass,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputLutDescriptor {
    pub domain_min: [f32; 3],
    pub domain_span: [f32; 3],
    pub lut_size: u32,
    pub shaper_size: u32,
    pub shaper_mode: LutShaperMode,
    pub tetrahedral: bool,
    pub output_is_encoded: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct OutputLutUpload<'a> {
    pub output_id: u32,
    pub generation: u64,
    pub lut: &'a CubeLut,
    pub shaper_mode: LutShaperMode,
    pub tetrahedral: bool,
    pub output_is_encoded: bool,
}

impl OutputLutUpload<'_> {
    fn descriptor(&self) -> Result<OutputLutDescriptor, GpuError> {
        let lut_size = u32::try_from(self.lut.lut_3d_size())
            .map_err(|_| GpuError::ShaderCompile("3D LUT dimension overflowed u32".to_owned()))?;
        let shaper_size = u32::try_from(self.lut.shaper_1d_size()).map_err(|_| {
            GpuError::ShaderCompile("1D shaper dimension overflowed u32".to_owned())
        })?;
        if lut_size == 0 {
            return Err(GpuError::ShaderCompile(
                "3D LUT dimension must be non-zero".to_owned(),
            ));
        }
        Ok(OutputLutDescriptor {
            domain_min: self.lut.domain_min(),
            domain_span: self.lut.domain_span(),
            lut_size,
            shaper_size,
            shaper_mode: self.shaper_mode,
            tetrahedral: self.tetrahedral,
            output_is_encoded: self.output_is_encoded,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalibrationPatchParams {
    pub rect_px: [f32; 4],
    pub rgb: [f32; 3],
    pub surround_rgb: [f32; 3],
    pub encoding: CalibrationPatchEncoding,
    pub apply_calibration_lut: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrOutputCalibration {
    pub output_id: u32,
    pub apply_lut: bool,
    pub patch: Option<CalibrationPatchParams>,
}

pub struct HdrOutputEncodeTarget<'a> {
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub source_view: &'a wgpu::TextureView,
    pub source_key: Option<u64>,
    pub target_view: &'a wgpu::TextureView,
    pub target_format: wgpu::TextureFormat,
}

#[derive(Debug, Clone, Copy)]
pub struct HdrOutputEncodeOptions<'a> {
    pub params: &'a HdrOutputEncodeParams,
    pub damage_rects: Option<&'a [PhysicalRect]>,
    pub calibration: Option<&'a HdrOutputCalibration>,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct HdrOutputUniforms {
    pub night_light_row0: [f32; 4],
    pub night_light_row1: [f32; 4],
    pub night_light_row2: [f32; 4],
    pub dst_rect: [f32; 4],
    pub output_and_scale: [f32; 4],
    pub sdr_and_dither: [f32; 4],
    pub params_u: [u32; 4],
    pub lut_domain_min: [f32; 4],
    pub lut_domain_span: [f32; 4],
    pub patch_rect_px: [f32; 4],
    pub patch_rgb: [f32; 4],
    pub patch_surround: [f32; 4],
}

const _: () = {
    assert!(size_of::<HdrOutputUniforms>() == 192);
    assert!(size_of::<HdrOutputUniforms>().is_multiple_of(16));
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrOutputEncodeParams {
    pub encoding: OutputTargetEncoding,
    pub output_size: (u32, u32),
    pub mirror_letterbox: Option<[f32; 4]>,
    pub transform: OutputTransform,
    pub global_hdr_luminance_scale: f32,
    pub effective_peak_nits: f32,
    pub night_light_matrix: Mat3,
    pub capture_sdr_white_nits: f32,
    pub source_max_nits: f32,
    pub sdr_oetf: SdrEotfMode,
    pub dither_scale: f32,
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
    #[must_use]
    pub fn to_uniforms(&self, target_format: wgpu::TextureFormat) -> HdrOutputUniforms {
        self.to_uniforms_with_calibration(target_format, None, None)
    }

    #[must_use]
    pub fn to_uniforms_with_calibration(
        &self,
        target_format: wgpu::TextureFormat,
        lut: Option<&OutputLutDescriptor>,
        patch: Option<&CalibrationPatchParams>,
    ) -> HdrOutputUniforms {
        let (out_w, out_h) = self.output_size;
        let (encode_mode, is_linear) = encode_mode_for(self.encoding);
        let [r0, r1, r2] = QuadColorUniforms::mat3_to_rows(self.resolved_night_light(is_linear));
        let dimmer = self.resolved_dimmer(is_linear);
        let peak = sanitize_positive(self.effective_peak_nits, DEFAULT_DISPLAY_PEAK_NITS);
        let sdr_white = sanitize_positive(self.capture_sdr_white_nits, DEFAULT_SDR_WHITE_NITS);
        let source_max = sanitize_positive(self.source_max_nits, sdr_white);
        let (oetf_mode, oetf_gamma) = QuadColorUniforms::sdr_eotf_params(self.sdr_oetf);
        let raw_patch_active = patch.is_some();
        let dither = self.resolved_dither(raw_patch_active);
        let mut flags = base_flags(target_format, self.swap_rb, encode_mode, raw_patch_active);
        let (dst_rect, mirror_transform) = self.resolved_letterbox(&mut flags);
        let active_lut = select_active_lut(lut, patch, is_linear);
        let (lut_domain_min, lut_domain_span) = pack_lut_uniforms(active_lut, &mut flags);
        let (patch_rect_px, patch_rgb, patch_surround) = pack_patch_uniforms(patch, &mut flags);

        HdrOutputUniforms {
            night_light_row0: r0,
            night_light_row1: r1,
            night_light_row2: r2,
            dst_rect,
            output_and_scale: [out_w as f32, out_h as f32, dimmer, peak],
            sdr_and_dither: [sdr_white, source_max, oetf_gamma, dither],
            params_u: [encode_mode, flags, oetf_mode, mirror_transform],
            lut_domain_min,
            lut_domain_span,
            patch_rect_px,
            patch_rgb,
            patch_surround,
        }
    }

    fn resolved_night_light(&self, is_linear: bool) -> Mat3 {
        if is_linear {
            identity_mat3()
        } else {
            self.night_light_matrix
        }
    }

    fn resolved_dimmer(&self, is_linear: bool) -> f32 {
        if is_linear || !self.global_hdr_luminance_scale.is_finite() {
            1.0
        } else {
            self.global_hdr_luminance_scale
                .clamp(MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE)
        }
    }

    fn resolved_dither(&self, raw_patch_active: bool) -> f32 {
        if raw_patch_active || !self.dither_scale.is_finite() {
            return 0.0;
        }
        self.dither_scale.max(0.0)
    }

    fn resolved_letterbox(&self, flags: &mut u32) -> ([f32; 4], u32) {
        let (out_w, out_h) = self.output_size;
        match self.mirror_letterbox {
            Some(rect) => {
                *flags |= FLAG_HAS_LETTERBOX;
                (rect, transform_code(self.transform))
            }
            None => ([0.0, 0.0, out_w as f32, out_h as f32], 0_u32),
        }
    }
}

#[must_use]
pub fn compute_calibration_patch_rect(
    output_size: (u32, u32),
    window_area_fraction: f32,
) -> [f32; 4] {
    let w = output_size.0 as f32;
    let h = output_size.1 as f32;
    let min_dim = w.min(h);
    let fraction = if window_area_fraction.is_finite() {
        window_area_fraction.clamp(MIN_PATCH_AREA_FRACTION, 1.0)
    } else {
        DEFAULT_PATCH_AREA_FRACTION
    };
    let min_side = MIN_PATCH_SIDE_PX.min(min_dim);
    let side = (w * h * fraction).sqrt().round().clamp(min_side, min_dim);
    let x = ((w - side) * 0.5).round();
    let y = ((h - side) * 0.5).round();
    [x, y, side, side]
}

struct UploadedOutputLut {
    generation: u64,
    descriptor: OutputLutDescriptor,
    _lut_3d_tex: wgpu::Texture,
    _shaper_1d_tex: Option<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct OutputPassState {
    lut_active: bool,
    lut_generation: u64,
    lut_shaper_mode: LutShaperMode,
    lut_tetrahedral: bool,
    lut_output_is_encoded: bool,
    raw_patch_active: bool,
    patch_rect_px: [f32; 4],
    patch_rgb: [f32; 4],
    patch_surround: [f32; 4],
}

impl OutputPassState {
    fn from_uniforms(uniforms: &HdrOutputUniforms, lut_generation: u64) -> Self {
        let flags = uniforms.params_u[1];
        let shaper_mode = match (flags & LUT_SHAPER_MODE_MASK) >> LUT_SHAPER_MODE_SHIFT {
            0 => LutShaperMode::Linear,
            2 => LutShaperMode::SdrElectrical,
            _ => LutShaperMode::Pq,
        };
        Self {
            lut_active: (flags & FLAG_CALIBRATION_LUT_ACTIVE) != 0,
            lut_generation,
            lut_shaper_mode: shaper_mode,
            lut_tetrahedral: (flags & FLAG_LUT_TETRAHEDRAL) != 0,
            lut_output_is_encoded: (flags & FLAG_LUT_OUTPUT_IS_ENCODED) != 0,
            raw_patch_active: (flags & FLAG_RAW_PATCH_BYPASS) != 0,
            patch_rect_px: uniforms.patch_rect_px,
            patch_rgb: uniforms.patch_rgb,
            patch_surround: uniforms.patch_surround,
        }
    }

    fn requires_full_output(&self, previous: Option<Self>) -> bool {
        match previous {
            Some(prev) => prev != *self,
            None => self.lut_active || self.raw_patch_active,
        }
    }
}

struct PreparedPass {
    uniforms: HdrOutputUniforms,
    pass_state: OutputPassState,
    lut_output_id: Option<u32>,
    scissors: Option<Vec<PhysicalRect>>,
}

struct PassDrawRefs<'a> {
    pipeline: &'a wgpu::RenderPipeline,
    uniform_bg: &'a wgpu::BindGroup,
    dynamic_offset: u32,
    texture_bg: &'a wgpu::BindGroup,
    lut_bg: &'a wgpu::BindGroup,
    target_view: &'a wgpu::TextureView,
    scissors: Option<&'a [PhysicalRect]>,
}

struct LutTextureUpload<'a> {
    extent: wgpu::Extent3d,
    dimension: wgpu::TextureDimension,
    bytes: &'a [u8],
    bytes_per_row: u32,
    rows_per_image: u32,
    label: &'static str,
}

pub struct HdrOutputEncodePass {
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    bindings: PipelineBindings,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    uniform_capacity: usize,
    slot_cursor: usize,
    _dummy_lut_3d_tex: wgpu::Texture,
    _dummy_shaper_1d_tex: wgpu::Texture,
    dummy_shaper_1d_view: wgpu::TextureView,
    dummy_lut_bind_group: wgpu::BindGroup,
    output_luts: HashMap<u32, UploadedOutputLut>,
    last_output_state: HashMap<u32, OutputPassState>,
    source_bind_groups: HashMap<u64, CachedSourceBindGroup>,
    frame_counter: u64,
}

impl fmt::Debug for HdrOutputEncodePass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HdrOutputEncodePass")
            .field("pipelines", &self.pipelines.len())
            .field("uniform_capacity", &self.uniform_capacity)
            .field("slot_cursor", &self.slot_cursor)
            .field("output_luts", &self.output_luts.len())
            .finish()
    }
}

impl HdrOutputEncodePass {
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = ctx.device();
        let queue = ctx.queue();
        let uniform_capacity = INITIAL_HDR_OUTPUT_SLOTS;
        let bindings = HDR_OUTPUT.bindings(device);
        let (uniform_buffer, uniform_bind_group) = bindings.uniform_slab(device, uniform_capacity);
        let dummy_lut_3d_tex = upload_lut_texture(
            device,
            queue,
            lut_3d_spec(1, &DUMMY_TEXEL_RGBA16F, "dummy-lut-3d"),
        );
        let dummy_lut_3d_view =
            dummy_lut_3d_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_shaper_1d_tex = upload_lut_texture(
            device,
            queue,
            shaper_1d_spec(1, &DUMMY_TEXEL_RGBA16F, "dummy-shaper-1d"),
        );
        let dummy_shaper_1d_view =
            dummy_shaper_1d_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_lut_bind_group = bindings
            .lut_group(device, &dummy_lut_3d_view, &dummy_shaper_1d_view)
            .ok_or_else(|| {
                GpuError::ShaderCompile("HDR output LUT bind group layout missing".to_owned())
            })?;

        Ok(Self {
            pipelines: HashMap::new(),
            bindings,
            uniform_buffer,
            uniform_bind_group,
            uniform_capacity,
            slot_cursor: 0,
            _dummy_lut_3d_tex: dummy_lut_3d_tex,
            _dummy_shaper_1d_tex: dummy_shaper_1d_tex,
            dummy_shaper_1d_view,
            dummy_lut_bind_group,
            output_luts: HashMap::new(),
            last_output_state: HashMap::new(),
            source_bind_groups: HashMap::new(),
            frame_counter: 0,
        })
    }

    pub fn begin_frame(&mut self) {
        self.slot_cursor = 0;
        self.tick_source_bind_group_gc();
    }

    pub fn tick_source_bind_group_gc(&mut self) {
        self.frame_counter = self.frame_counter.wrapping_add(1);
        let now = self.frame_counter;
        self.source_bind_groups.retain(|_, entry| {
            now.saturating_sub(entry.last_used_frame) <= SOURCE_BIND_GROUP_IDLE_FRAMES
        });
    }

    pub fn evict_source_bind_group(&mut self, key: u64) -> bool {
        self.source_bind_groups.remove(&key).is_some()
    }

    pub fn clear_source_bind_groups(&mut self) {
        self.source_bind_groups.clear();
    }

    pub fn upload_cube_lut(
        &mut self,
        ctx: &VulkanHostContext,
        upload: OutputLutUpload<'_>,
    ) -> Result<(), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let descriptor = upload.descriptor()?;
        if let Some(existing) = self.output_luts.get_mut(&upload.output_id)
            && existing.generation == upload.generation
        {
            existing.descriptor = descriptor;
            return Ok(());
        }
        let entry = self.build_uploaded_lut(ctx, upload, descriptor)?;
        self.output_luts.insert(upload.output_id, entry);
        Ok(())
    }

    pub fn remove_output_lut(&mut self, output_id: u32) -> bool {
        self.output_luts.remove(&output_id).is_some()
    }

    pub fn clear_output_luts(&mut self) {
        self.output_luts.clear();
    }

    #[must_use]
    pub fn output_lut_generation(&self, output_id: u32) -> Option<u64> {
        self.output_luts.get(&output_id).map(|e| e.generation)
    }

    #[must_use]
    pub fn output_lut_descriptor(&self, output_id: u32) -> Option<OutputLutDescriptor> {
        self.output_luts.get(&output_id).map(|e| e.descriptor)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "encode preserves the existing caller signature across compositor and tests"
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
        let target = HdrOutputEncodeTarget {
            encoder,
            source_view,
            source_key: None,
            target_view,
            target_format,
        };
        let options = HdrOutputEncodeOptions {
            params,
            damage_rects,
            calibration: None,
        };
        self.encode_calibrated(ctx, target, options)
    }

    pub fn encode_calibrated(
        &mut self,
        ctx: &VulkanHostContext,
        target: HdrOutputEncodeTarget<'_>,
        options: HdrOutputEncodeOptions<'_>,
    ) -> Result<bool, GpuError> {
        let params = options.params;
        validate_encode_request(ctx, params)?;
        if params.encoding == OutputTargetEncoding::SdrDirectBypass {
            return Ok(false);
        }
        let prepared = self.prepare_pass(target.target_format, options);
        if prepared.scissors.as_ref().is_some_and(Vec::is_empty) {
            return Ok(false);
        }

        let device = ctx.device();
        self.ensure_pipeline(device, target.target_format);
        let dynamic_offset = self.write_uniforms(device, ctx.queue(), &prepared.uniforms)?;
        let source_key = target.source_key;
        let transient_bg = source_key
            .is_none()
            .then(|| self.bindings.texture_group(device, target.source_view));
        if let Some(key) = source_key {
            self.ensure_cached_source_bind_group(device, key, target.source_view);
        }
        let tex_bg = match (source_key, transient_bg.as_ref()) {
            (Some(key), _) => self
                .source_bind_groups
                .get(&key)
                .map(|entry| &entry.bind_group)
                .ok_or_else(|| missing_pipeline_err(target.target_format))?,
            (None, Some(bg)) => bg,
            (None, None) => return Err(missing_pipeline_err(target.target_format)),
        };
        let lut_bg = self.resolve_lut_bind_group(prepared.lut_output_id);
        let pipeline = self
            .pipelines
            .get(&target.target_format)
            .ok_or_else(|| missing_pipeline_err(target.target_format))?;
        let draw_refs = PassDrawRefs {
            pipeline,
            uniform_bg: &self.uniform_bind_group,
            dynamic_offset,
            texture_bg: tex_bg,
            lut_bg,
            target_view: target.target_view,
            scissors: prepared.scissors.as_deref(),
        };
        record_render_pass(target.encoder, draw_refs);
        if let Some(cal) = options.calibration {
            self.last_output_state
                .insert(cal.output_id, prepared.pass_state);
        }
        Ok(true)
    }

    fn ensure_cached_source_bind_group(
        &mut self,
        device: &wgpu::Device,
        key: u64,
        source_view: &wgpu::TextureView,
    ) {
        let now = self.frame_counter;
        if let Some(entry) = self.source_bind_groups.get_mut(&key) {
            entry.last_used_frame = now;
            return;
        }
        if self.source_bind_groups.len() >= MAX_CACHED_SOURCE_BIND_GROUPS {
            self.source_bind_groups.clear();
        }
        let bind_group = self.bindings.texture_group(device, source_view);
        self.source_bind_groups.insert(
            key,
            CachedSourceBindGroup {
                bind_group,
                last_used_frame: now,
            },
        );
    }

    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        *self = Self::new(ctx)?;
        Ok(())
    }

    fn build_uploaded_lut(
        &self,
        ctx: &VulkanHostContext,
        upload: OutputLutUpload<'_>,
        descriptor: OutputLutDescriptor,
    ) -> Result<UploadedOutputLut, GpuError> {
        let device = ctx.device();
        let queue = ctx.queue();
        let lut_bytes = upload.lut.pack_3d_rgba16f_bytes();
        let lut_3d_tex = upload_lut_texture(
            device,
            queue,
            lut_3d_spec(descriptor.lut_size, &lut_bytes, "kylver-hdr-cal-lut-3d"),
        );
        let lut_3d_view = lut_3d_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let (shaper_1d_tex, shaper_view_owned) =
            upload_optional_shaper(device, queue, upload.lut, descriptor.shaper_size);
        let shaper_view = shaper_view_owned
            .as_ref()
            .unwrap_or(&self.dummy_shaper_1d_view);
        let bind_group = self
            .bindings
            .lut_group(device, &lut_3d_view, shaper_view)
            .ok_or_else(|| {
                GpuError::ShaderCompile("HDR output LUT bind group layout missing".to_owned())
            })?;
        Ok(UploadedOutputLut {
            generation: upload.generation,
            descriptor,
            _lut_3d_tex: lut_3d_tex,
            _shaper_1d_tex: shaper_1d_tex,
            bind_group,
        })
    }

    fn prepare_pass(
        &self,
        target_format: wgpu::TextureFormat,
        options: HdrOutputEncodeOptions<'_>,
    ) -> PreparedPass {
        let params = options.params;
        let (lut_output_id, lut_entry, patch_ref) =
            resolve_calibration_inputs(&self.output_luts, options.calibration);
        let uniforms = params.to_uniforms_with_calibration(
            target_format,
            lut_entry.map(|entry| &entry.descriptor),
            patch_ref,
        );
        let lut_generation = lut_entry.map_or(0, |entry| entry.generation);
        let pass_state = OutputPassState::from_uniforms(&uniforms, lut_generation);
        let force_full = options.calibration.is_some_and(|cal| {
            let previous = self.last_output_state.get(&cal.output_id).copied();
            pass_state.requires_full_output(previous)
        });
        let scissors = resolve_scissors(
            options.damage_rects,
            params.output_size,
            params.mirror_letterbox.is_some(),
            force_full,
        );
        PreparedPass {
            uniforms,
            pass_state,
            lut_output_id,
            scissors,
        }
    }

    fn ensure_pipeline(&mut self, device: &wgpu::Device, target_format: wgpu::TextureFormat) {
        self.pipelines.entry(target_format).or_insert_with(|| {
            self.bindings
                .create_pipeline(device, target_format, PipelineKind::HdrOutput)
        });
    }

    fn resolve_lut_bind_group(&self, output_id: Option<u32>) -> &wgpu::BindGroup {
        output_id
            .and_then(|id| self.output_luts.get(&id))
            .map_or(&self.dummy_lut_bind_group, |entry| &entry.bind_group)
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

fn validate_encode_request(
    ctx: &VulkanHostContext,
    params: &HdrOutputEncodeParams,
) -> Result<(), GpuError> {
    if ctx.gpu_lost() {
        return Err(GpuError::DeviceLost);
    }
    if params.encoding == OutputTargetEncoding::SdrDirectBypass {
        return Ok(());
    }
    let (width, height) = params.output_size;
    if width == 0 || height == 0 {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    Ok(())
}

fn missing_pipeline_err(target_format: wgpu::TextureFormat) -> GpuError {
    GpuError::ShaderCompile(format!(
        "HDR output pipeline missing for format {target_format:?}"
    ))
}

fn record_render_pass(encoder: &mut wgpu::CommandEncoder, refs: PassDrawRefs<'_>) {
    let load = if refs.scissors.is_some() {
        wgpu::LoadOp::Load
    } else {
        wgpu::LoadOp::Clear(wgpu::Color::BLACK)
    };
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("kylver-hdr-output-encode-pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: refs.target_view,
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
    pass.set_pipeline(refs.pipeline);
    pass.set_bind_group(0, refs.uniform_bg, &[refs.dynamic_offset]);
    pass.set_bind_group(1, refs.texture_bg, &[]);
    pass.set_bind_group(2, refs.lut_bg, &[]);
    if let Some(rects) = refs.scissors {
        for rect in rects {
            pass.set_scissor_rect(rect.x, rect.y, rect.width, rect.height);
            pass.draw(0..3, 0..1);
        }
    } else {
        pass.draw(0..3, 0..1);
    }
}

fn encode_mode_for(encoding: OutputTargetEncoding) -> (u32, bool) {
    match encoding {
        OutputTargetEncoding::HdrPqScanout => (ENCODE_MODE_HDR_PQ, false),
        OutputTargetEncoding::HdrLinearBt2020 => (ENCODE_MODE_HDR_LINEAR, true),
        OutputTargetEncoding::SdrSrgb | OutputTargetEncoding::SdrDirectBypass => {
            (ENCODE_MODE_SDR_SRGB, false)
        }
    }
}

fn base_flags(
    target_format: wgpu::TextureFormat,
    swap_rb: bool,
    encode_mode: u32,
    raw_patch_active: bool,
) -> u32 {
    let mut flags = 0_u32;
    if target_format.is_srgb() {
        flags |= FLAG_TARGET_IS_SRGB;
    }
    // Raw patches require R/B swap on XR30/AR30 targets for every encoding, including SdrRgb.
    let swap_needed = encode_mode == ENCODE_MODE_HDR_PQ || raw_patch_active;
    if swap_rb && swap_needed {
        flags |= FLAG_SWAP_RB;
    }
    flags
}

fn select_active_lut<'a>(
    lut: Option<&'a OutputLutDescriptor>,
    patch: Option<&CalibrationPatchParams>,
    is_linear: bool,
) -> Option<&'a OutputLutDescriptor> {
    if let Some(p) = patch {
        return lut.filter(|_| p.apply_calibration_lut);
    }
    if is_linear { None } else { lut }
}

fn resolve_calibration_inputs<'a>(
    output_luts: &'a HashMap<u32, UploadedOutputLut>,
    calibration: Option<&'a HdrOutputCalibration>,
) -> (
    Option<u32>,
    Option<&'a UploadedOutputLut>,
    Option<&'a CalibrationPatchParams>,
) {
    let Some(cal) = calibration else {
        return (None, None, None);
    };
    let patch_ref = cal.patch.as_ref();
    let want_lut = patch_ref.map_or(cal.apply_lut, |p| p.apply_calibration_lut);
    let lut_entry = if want_lut {
        output_luts.get(&cal.output_id)
    } else {
        None
    };
    let lut_id = lut_entry.map(|_| cal.output_id);
    (lut_id, lut_entry, patch_ref)
}

fn pack_lut_uniforms(lut: Option<&OutputLutDescriptor>, flags: &mut u32) -> ([f32; 4], [f32; 4]) {
    let Some(desc) = lut else {
        return ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 0.0]);
    };
    *flags |= FLAG_CALIBRATION_LUT_ACTIVE;
    if desc.output_is_encoded {
        *flags |= FLAG_LUT_OUTPUT_IS_ENCODED;
    }
    if desc.tetrahedral {
        *flags |= FLAG_LUT_TETRAHEDRAL;
    }
    *flags |= ((desc.shaper_mode as u32) << LUT_SHAPER_MODE_SHIFT) & LUT_SHAPER_MODE_MASK;
    let dmin = desc.domain_min.map(sanitize_finite);
    let dspan = desc.domain_span.map(|v| sanitize_positive(v, 1.0));
    (
        [dmin[0], dmin[1], dmin[2], desc.lut_size as f32],
        [dspan[0], dspan[1], dspan[2], desc.shaper_size as f32],
    )
}

fn pack_patch_uniforms(
    patch: Option<&CalibrationPatchParams>,
    flags: &mut u32,
) -> ([f32; 4], [f32; 4], [f32; 4]) {
    let Some(p) = patch else {
        return ([0.0; 4], [0.0; 4], [0.0; 4]);
    };
    *flags |= FLAG_RAW_PATCH_BYPASS;
    let rect = p.rect_px.map(sanitize_finite);
    let rgb = p.rgb.map(sanitize_finite);
    let surround = p.surround_rgb.map(sanitize_finite);
    let enc_f32 = match p.encoding {
        CalibrationPatchEncoding::PqBt2020 => 0.0,
        CalibrationPatchEncoding::LinearBt2020Nits => 1.0,
        CalibrationPatchEncoding::SdrRgb => 2.0,
    };
    (
        rect,
        [rgb[0], rgb[1], rgb[2], surround[0]],
        [surround[1], surround[2], enc_f32, 0.0],
    )
}

fn sanitize_finite(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

fn lut_3d_spec<'a>(size: u32, bytes: &'a [u8], label: &'static str) -> LutTextureUpload<'a> {
    LutTextureUpload {
        extent: wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: size,
        },
        dimension: wgpu::TextureDimension::D3,
        bytes,
        bytes_per_row: size * 8,
        rows_per_image: size,
        label,
    }
}

fn shaper_1d_spec<'a>(width: u32, bytes: &'a [u8], label: &'static str) -> LutTextureUpload<'a> {
    LutTextureUpload {
        extent: wgpu::Extent3d {
            width,
            height: 1,
            depth_or_array_layers: 1,
        },
        dimension: wgpu::TextureDimension::D2,
        bytes,
        bytes_per_row: width * 8,
        rows_per_image: 1,
        label,
    }
}

fn upload_optional_shaper(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    lut: &CubeLut,
    shaper_size: u32,
) -> (Option<wgpu::Texture>, Option<wgpu::TextureView>) {
    if shaper_size == 0 {
        return (None, None);
    }
    let shaper_bytes = lut.pack_shaper_rgba16f_bytes();
    let tex = upload_lut_texture(
        device,
        queue,
        shaper_1d_spec(shaper_size, &shaper_bytes, "kylver-hdr-cal-shaper-1d"),
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (Some(tex), Some(view))
}

fn upload_lut_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    spec: LutTextureUpload<'_>,
) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(spec.label),
        size: spec.extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: spec.dimension,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        spec.bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(spec.bytes_per_row),
            rows_per_image: Some(spec.rows_per_image),
        },
        spec.extent,
    );
    texture
}

fn resolve_scissors(
    damage_rects: Option<&[PhysicalRect]>,
    (out_w, out_h): (u32, u32),
    has_letterbox: bool,
    force_full_output: bool,
) -> Option<Vec<PhysicalRect>> {
    if has_letterbox || force_full_output {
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
