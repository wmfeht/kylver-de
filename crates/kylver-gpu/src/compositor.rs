// SPDX-License-Identifier: MIT

use crate::wgpu;
mod brushed_metal;
mod color_matrix;
mod draws;
mod geometry;
mod gpu_state;
mod hdr_output;
mod hdr_uniforms;
mod icc_cache;
mod pass_encoder;
mod pipelines;
mod readback;
mod scene;
mod ssd_host;

#[cfg(test)]
mod tests;

use std::fmt;

use kylver_core::WindowId;

use crate::{GpuError, OutputTransform, VulkanHostContext};
use color_matrix::ColorMatrixScratch;
#[cfg(test)]
use color_matrix::IDENTITY_COLOR_MATRIX;
use draws::PreparedDraw;
use gpu_state::{BindGroupKey, GpuState};
use pass_encoder::EncodePassCtx;
use ssd_host::SsdGpuHost;

pub use brushed_metal::BRUSHED_METAL_WGSL;
pub use color_matrix::{
    COLOR_MATRIX_WGSL, ColorMatrixPass, ColorMatrixUniforms, is_identity_color_matrix,
};
pub use geometry::{OutputNdcBasis, PhysicalRect, hidpi_ssd_surface_size, sanitize_scissor_rects};
pub use hdr_output::{
    CalibrationPatchParams, FLAG_CALIBRATION_LUT_ACTIVE, FLAG_LUT_OUTPUT_IS_ENCODED,
    FLAG_LUT_TETRAHEDRAL, FLAG_RAW_PATCH_BYPASS, HDR_OUTPUT_WGSL, HdrOutputCalibration,
    HdrOutputEncodeOptions, HdrOutputEncodeParams, HdrOutputEncodePass, HdrOutputEncodeTarget,
    HdrOutputUniforms, LUT_SHAPER_MODE_MASK, LUT_SHAPER_MODE_SHIFT, LutShaperMode,
    OutputLutDescriptor, OutputLutUpload, OutputTargetEncoding, compute_calibration_patch_rect,
};
pub(crate) use hdr_uniforms::sanitize_positive;
pub use hdr_uniforms::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_PREMULTIPLIED_OPTICAL, ALPHA_MODE_STRAIGHT,
    COLOR_FLAG_ALPHA_MODE_MASK, COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020,
    COLOR_FLAG_GAMUT_INTENT_RELATIVE, COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED,
    COLOR_FLAG_LIMITED_RANGE, COLOR_FLAG_OUTPUT_IS_SDR, COLOR_FLAG_TARGET_IS_SRGB_FORMAT,
    DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS, HDR_TONE_MAP_BT2390_EETF, HDR_TONE_MAP_HARD_CLIP,
    HDR_TONE_MAP_PASSTHROUGH, HDR_TONE_MAP_SPLINE_ROLLOFF, HdrQuadUniforms,
    INPUT_KIND_DESKTOP_CHROME_SDR, INPUT_KIND_EXT_LINEAR, INPUT_KIND_HLG, INPUT_KIND_ICC_LUT_3D,
    INPUT_KIND_ICC_MATRIX_TRC, INPUT_KIND_LINEAR_BT2020_PASSTHROUGH, INPUT_KIND_PQ, INPUT_KIND_SDR,
    ITM_MODE_AUTO_HDR, ITM_MODE_HIGHLIGHT_ROLLOUT, ITM_MODE_OFF, LIMITED_RANGE_8BIT_OFFSET,
    LIMITED_RANGE_8BIT_SCALE, LIMITED_RANGE_10BIT_OFFSET, LIMITED_RANGE_10BIT_SCALE,
    QuadColorUniforms, SDR_EOTF_BT1886, SDR_EOTF_GAMMA22, SDR_EOTF_GAMMA24, SDR_EOTF_POWER,
    SDR_EOTF_SRGB_PIECEWISE, ScenePipelineMode, linearize_clear_color,
};
pub use icc_cache::{
    ICC_CACHE_CAPACITY, ICC_LUT_3D_SIZE, ICC_TRC_TABLE_LEN, IccCacheStats, IccProfilePayload,
    IccProfileUpload,
};
pub use readback::{
    f16_to_f32, readback_texture_rgb10a2, readback_texture_rgba, readback_texture_rgba_f32,
    unpack_rgb10a2,
};
pub use scene::{
    BrushedMetalDrawItem, BrushedMetalKind, ExternalTextureRef, RoundedClipRect,
    SceneCompositorStats, SceneFrame, SceneItem, SceneLoadOp, SceneQuad, SceneQuadFlags,
    SceneResources, SceneTextureKey, SsdDrawItem,
};

pub const SCENE_WGSL: &str = include_str!("shaders/scene.wgsl");

pub const SCENE_HDR_WGSL: &str = concat!(
    include_str!("shaders/hdr_common.wgsl"),
    include_str!("shaders/scene_hdr.wgsl"),
);

struct PassTarget<'a> {
    ctx: &'a VulkanHostContext,
    encoder: &'a mut wgpu::CommandEncoder,
    target_view: &'a wgpu::TextureView,
    target_format: wgpu::TextureFormat,
}

impl<'a> PassTarget<'a> {
    fn new(
        ctx: &'a VulkanHostContext,
        encoder: &'a mut wgpu::CommandEncoder,
        target_view: &'a wgpu::TextureView,
        target_format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            ctx,
            encoder,
            target_view,
            target_format,
        }
    }

    fn scene<'r>(
        self,
        frame: &'a SceneFrame<'a>,
        resources: &'a mut SceneResources<'r>,
        load_op: SceneLoadOp,
    ) -> EncodePassCtx<'a, 'r> {
        EncodePassCtx {
            target: self,
            frame,
            resources,
            load_op,
        }
    }
}

impl ColorMatrixPass {
    pub fn encode(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        matrix: [f32; 9],
    ) -> Result<bool, GpuError> {
        self.encode_into(
            PassTarget::new(ctx, encoder, target_view, target_format),
            source_view,
            matrix,
        )
    }
}

#[must_use]
pub fn compute_output_ndc_basis(
    output_width: u32,
    output_height: u32,
    logical_size: [f32; 2],
    output_scale: f32,
    transform: OutputTransform,
) -> OutputNdcBasis {
    OutputNdcBasis::for_output(
        geometry::PhysicalSize {
            width: output_width,
            height: output_height,
        },
        logical_size,
        output_scale.into(),
        transform,
    )
}

pub struct SceneCompositor {
    gpu: GpuState,
    ssd: SsdGpuHost,
    color_matrix_pass: Option<ColorMatrixPass>,
    color_matrix_scratch: Option<ColorMatrixScratch>,
    uniform_staging: Vec<u8>,
    prepared_draws: Vec<PreparedDraw>,
    slot_cursor: usize,
    frame_index: u64,
    stats: SceneCompositorStats,
}

impl fmt::Debug for SceneCompositor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneCompositor")
            .field("pipelines", &self.gpu.pipelines.len())
            .field("uniform_capacity", &self.gpu.uniform_capacity)
            .field("cached_bind_groups", &self.gpu.cached_bind_groups.len())
            .field("ssd_surfaces", &self.ssd.len())
            .field("has_color_matrix_pass", &self.color_matrix_pass.is_some())
            .field("frame_index", &self.frame_index)
            .field("stats", &self.stats)
            .finish()
    }
}

impl SceneCompositor {
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        let gpu = GpuState::new(ctx)?;
        let initial_cap = gpu.uniform_capacity;
        let initial_stride = gpu.uniform_stride() as usize;
        Ok(Self {
            gpu,
            ssd: SsdGpuHost::new(),
            color_matrix_pass: None,
            color_matrix_scratch: None,
            uniform_staging: Vec::with_capacity(initial_cap * initial_stride),
            prepared_draws: Vec::with_capacity(initial_cap),
            slot_cursor: 0,
            frame_index: 0,
            stats: SceneCompositorStats {
                uniform_slab_capacity: initial_cap,
                ..SceneCompositorStats::default()
            },
        })
    }

    #[must_use]
    pub const fn stats(&self) -> SceneCompositorStats {
        self.stats
    }

    pub fn begin_frame(&mut self) {
        self.frame_index = self.frame_index.wrapping_add(1);
        self.slot_cursor = 0;
        self.ssd.begin_frame();
        if let Some(cm) = self.color_matrix_pass.as_mut() {
            cm.begin_frame();
        }
        self.stats = SceneCompositorStats {
            cached_bind_groups: self.gpu.cached_bind_groups.len(),
            uniform_slab_capacity: self.gpu.uniform_capacity,
            ..SceneCompositorStats::default()
        };
    }

    pub fn encode_color_matrix_pass(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        matrix: [f32; 9],
    ) -> Result<bool, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if is_identity_color_matrix(matrix) {
            return Ok(false);
        }
        let pass = match self.color_matrix_pass.as_mut() {
            Some(existing) => existing,
            None => self.color_matrix_pass.insert(ColorMatrixPass::new(ctx)?),
        };
        let encoded = pass.encode(
            ctx,
            encoder,
            source_view,
            target_view,
            target_format,
            matrix,
        )?;
        if encoded {
            self.stats.color_matrix_passes_last_frame =
                self.stats.color_matrix_passes_last_frame.saturating_add(1);
        }
        Ok(encoded)
    }

    pub fn take_pending_submit_guards(&mut self) -> Vec<rune::render::ExternalSubmitGuard> {
        self.ssd.take_pending_submit_guards()
    }

    pub fn encode_scene_pass(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
    ) -> Result<(), GpuError> {
        self.begin_frame();
        self.encode_pass(
            ctx,
            encoder,
            target_view,
            target_format,
            frame,
            resources,
            SceneLoadOp::Clear,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "encode_pass explicitly takes the host context, shared encoder, target view/format, scene frame, resources, and load op without hidden state"
    )]
    pub fn encode_pass(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
        load_op: SceneLoadOp,
    ) -> Result<(), GpuError> {
        let target = PassTarget::new(ctx, encoder, target_view, target_format);
        self.record_pass(target.scene(frame, resources, load_op), None)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "encode_pass_with_damage extends encode_pass with optional physical damage scissor rects"
    )]
    pub fn encode_pass_with_damage(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
        load_op: SceneLoadOp,
        damage_rects: Option<&[PhysicalRect]>,
    ) -> Result<(), GpuError> {
        let target = PassTarget::new(ctx, encoder, target_view, target_format);
        self.record_pass(target.scene(frame, resources, load_op), damage_rects)
    }

    fn record_pass(
        &mut self,
        mut pass: EncodePassCtx<'_, '_>,
        damage_rects: Option<&[PhysicalRect]>,
    ) -> Result<(), GpuError> {
        pass.frame.physical_size().validate(pass.target.ctx)?;
        let target_view = pass.target.target_view;
        match (pass.load_op, pass.frame.color_matrix) {
            // The post-composite transform reads the entire intermediate texture.
            (SceneLoadOp::Clear, Some(matrix)) if !is_identity_color_matrix(matrix) => {
                pass.encode_color_corrected(self, matrix)
            }
            _ => pass.encode_direct(self, target_view, damage_rects),
        }
    }

    pub fn evict_texture(&mut self, key: SceneTextureKey) -> bool {
        let removed = self
            .gpu
            .cached_bind_groups
            .remove(&BindGroupKey::SceneTexture(key));
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        removed
    }

    pub fn evict_cached_backdrops_for_output(&mut self, output_id: u32) -> usize {
        let before = self.gpu.cached_bind_groups.len();
        self.gpu.cached_bind_groups.retain(|key, _| {
            !matches!(
                key,
                BindGroupKey::SceneTexture(SceneTextureKey::CachedBackdrop(bk))
                    if bk.output_id == output_id
            )
        });
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        before.saturating_sub(self.stats.cached_bind_groups)
    }

    pub fn evict_ssd_window(&mut self, window_id: WindowId) -> bool {
        let tex_removed = self.ssd.evict(window_id);
        let bg_removed = self
            .gpu
            .cached_bind_groups
            .remove(&BindGroupKey::SsdSurface(window_id));
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        tex_removed || bg_removed
    }

    pub fn retain_ssd_windows<F>(&mut self, mut predicate: F)
    where
        F: FnMut(WindowId) -> bool,
    {
        self.ssd.retain(&mut predicate);
        self.gpu.cached_bind_groups.retain(|key, _| match *key {
            BindGroupKey::SsdSurface(id) => predicate(id),
            BindGroupKey::SceneTexture(_) => true,
        });
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
    }

    pub fn clear_icc_cache(&mut self) {
        self.gpu.clear_icc_cache();
    }

    pub fn upload_icc_profile(
        &mut self,
        ctx: &VulkanHostContext,
        upload: IccProfileUpload<'_>,
    ) -> Result<bool, GpuError> {
        self.gpu.upload_icc_profile(ctx, upload)
    }

    #[must_use]
    pub fn has_icc_profile(&self, digest: [u8; 32]) -> bool {
        self.gpu.has_icc_profile(digest)
    }

    #[must_use]
    pub fn icc_cache_stats(&self) -> IccCacheStats {
        self.gpu.icc_cache_stats()
    }

    pub fn invalidate_bind_groups(&mut self) {
        self.gpu.cached_bind_groups.clear();
        self.stats.cached_bind_groups = 0;
    }

    pub fn prune_stale_bind_groups(&mut self, max_age_frames: u64) -> usize {
        let before = self.gpu.cached_bind_groups.len();
        let current = self.frame_index;
        self.gpu
            .cached_bind_groups
            .retain(|_, entry| current.wrapping_sub(entry.last_used_frame) <= max_age_frames);
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        before.saturating_sub(self.stats.cached_bind_groups)
    }

    pub fn reset_for_gpu_lost(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        let next_gpu = GpuState::new(ctx)?;
        self.gpu = next_gpu;
        self.ssd.reset();
        self.color_matrix_scratch = None;
        if let Some(cm) = self.color_matrix_pass.as_mut() {
            cm.reset_for_gpu_lost(ctx)?;
        }
        self.slot_cursor = 0;
        self.stats = SceneCompositorStats {
            uniform_slab_capacity: self.gpu.uniform_capacity,
            ..SceneCompositorStats::default()
        };
        Ok(())
    }
}
