// SPDX-License-Identifier: MIT

//! Single-pass `wgpu` scene compositor (`SceneCompositor`), Smithay-free scene IR, analytical
//! rounded-rectangle SDF clipping, full 2D [`kylver_core::WindowPose`] transforms, and integrated in-compositor
//! Rune SSD rendering.
//!
//! This module is 100% safe Rust (zero `unsafe` blocks) and strictly free of Smithay and
//! `kylver-ssd` dependencies so crate layering invariants hold cleanly. Callers supply pure
//! [`kylver_core`] poses, [`crate::client_import`] texture caches, [`crate::MemfdPanelHost`]
//! panels, and optional `&[rune::render::Instance]` + `&mut rune::text::Atlas` streams for
//! in-compositor SSD overlays.
//!
//! All passes (dirty SSD rasterization + base/overlay scene compositing) encode into a
//! caller-provided `&mut wgpu::CommandEncoder` without submitting, enabling `WP-B6` backdrop blur
//! and `WP-B9`/`WP-B10` presentation backends to batch an entire output VSync into **one**
//! `wgpu::Queue::submit`.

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
    IccProfileUpload, IccUniformKey,
};
pub use readback::{
    f16_to_f32, readback_texture_rgb10a2, readback_texture_rgba, readback_texture_rgba_f32,
    unpack_rgb10a2,
};
pub use scene::{
    ExternalTextureRef, RoundedClipRect, SceneCompositorStats, SceneFrame, SceneItem, SceneLoadOp,
    SceneQuad, SceneQuadFlags, SceneResources, SceneTextureKey, SsdDrawItem,
};

/// WGSL source for the unified textured + solid-fill scene compositor shader.
pub const SCENE_WGSL: &str = include_str!("shaders/scene.wgsl");

/// WGSL source for the linear optical BT.2020 HDR and color-managed SDR scene shader.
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
    /// Encodes a fullscreen post-composite 3×3 RGB color-matrix pass from `source_view` into
    /// `target_view`.
    ///
    /// Returns `Ok(false)` and records **zero** GPU passes when `is_identity_color_matrix(matrix)`
    /// is `true`; otherwise records one fullscreen render pass and returns `Ok(true)`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`, or
    /// [`GpuError::ShaderCompile`] if dynamic uniform offsets overflow `u32`.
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

/// Computes the [`OutputNdcBasis`] mapping output-local logical coordinates (`0..logical_size`)
/// onto the physical `(output_width, output_height)` framebuffer under `output_scale` and all 8
/// Wayland `wl_output::Transform` (counter-clockwise) [`OutputTransform`] orientations.
///
/// When either component of `logical_size` is non-positive or non-finite, derives logical
/// dimensions from `(output_width, output_height)` divided by `output_scale` (swapping axes for
/// `90°`/`270°` transforms).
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

/// Single-pass `wgpu` scene compositor with pre-allocated dynamic uniform slab, cached texture
/// bind groups, lazy per-format pipeline cache, integrated Rune SSD rendering, and optional
/// post-composite [`ColorMatrixPass`].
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
    /// Creates a new [`SceneCompositor`] on the shared [`VulkanHostContext`] device, pre-allocating
    /// its dynamic uniform slab, shader module, bind-group layouts, sampler, and 1×1 solid-fill
    /// dummy texture.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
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

    /// Returns per-frame and cache diagnostics from the most recent frame.
    #[must_use]
    pub const fn stats(&self) -> SceneCompositorStats {
        self.stats
    }

    /// Resets per-frame uniform slab cursor and frame counters before recording one or more
    /// [`Self::encode_pass`] calls into a single `wgpu::CommandEncoder`.
    ///
    /// Calling [`Self::encode_scene_pass`] calls `begin_frame()` automatically; multi-pass
    /// callers (e.g. base scene → `WP-B6` backdrop blur → overlay scene) should call
    /// `begin_frame()` once at the start of the frame and then call [`Self::encode_pass`] for each
    /// pass so later passes advance the uniform slab offset without clobbering earlier passes in
    /// the same `CommandEncoder`.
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

    /// Encodes an optional post-composite 3×3 RGB [`ColorMatrixPass`] from `source_view` onto
    /// `target_view` inside `encoder`, lazily initializing [`ColorMatrixPass`] only when `matrix`
    /// is non-identity.
    ///
    /// Returns `Ok(false)` with **zero** GPU passes and **zero** shader allocations when
    /// `is_identity_color_matrix(matrix)` is `true`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::ShaderCompile`].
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

    /// Encodes a complete single-pass scene (including any dirty [`SceneItem::SsdOverlay`] Rune
    /// passes and optional post-composite [`ColorMatrixPass`] when `frame.color_matrix` is
    /// non-identity) into `encoder`, clearing `target_view` to `frame.clear_color`.
    ///
    /// Does **not** submit `encoder` to the GPU queue so callers can combine dirty
    /// [`crate::MemfdPanelHost`] updates, capture copies, and explicit-sync barriers into **one**
    /// `wgpu::Queue::submit`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()`, [`GpuError::InvalidDimensions`] if
    /// `frame.output_width == 0 || frame.output_height == 0`, or [`GpuError::RendererInit`] if
    /// lazily initializing the Rune SSD renderer fails.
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

    /// Encodes a scene pass into `encoder` using the requested [`SceneLoadOp`], appending uniforms
    /// starting at the current frame's dynamic-offset cursor so multiple passes in one
    /// `CommandEncoder` (e.g. before and after `WP-B6` backdrop blur) never overwrite each other's
    /// uniforms.
    ///
    /// When `load_op == SceneLoadOp::Clear` and `frame.color_matrix` is `Some(m)` with
    /// `!is_identity_color_matrix(m)`, renders into an internal pooled scratch texture and appends
    /// a post-composite [`ColorMatrixPass`] onto `target_view` in the same `CommandEncoder`.
    /// Multi-pass callers (with backdrop blur between passes) should pass `color_matrix: None` to
    /// intermediate passes and call [`Self::encode_color_matrix_pass`] once at the end of the frame.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()`, [`GpuError::InvalidDimensions`] if
    /// `frame.output_width == 0 || frame.output_height == 0`, or [`GpuError::RendererInit`] if
    /// lazily initializing the Rune SSD renderer fails.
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

    /// Encodes a scene pass into `encoder` with optional physical-pixel scissor-clipped partial
    /// compositing (`damage_rects`).
    ///
    /// - When `damage_rects` is `None` (or when `damage_rects` covers the entire output, or when a
    ///   non-identity `frame.color_matrix` post-composite pass is active), falls back transparently
    ///   to full-frame compositing identical to [`Self::encode_pass`].
    /// - When `damage_rects` is `Some(rects)` and strictly smaller than the full framebuffer:
    ///   - Opens the render pass with `wgpu::LoadOp::Load` so untouched swapchain pixels are
    ///     preserved.
    ///   - Sanitizes `rects` into pairwise-disjoint, framebuffer-clamped scissor regions so
    ///     `wgpu::RenderPass::set_scissor_rect` never panics and semi-transparent draws never
    ///     double-blend.
    ///   - Inside each scissor rect, emits a `BlendState::REPLACE` background clear quad when
    ///     `load_op == SceneLoadOp::Clear`, then draws only scene items whose conservative
    ///     physical bounding box intersects that scissor rect.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()`, [`GpuError::InvalidDimensions`] if
    /// `frame.output_width == 0 || frame.output_height == 0`, or [`GpuError::RendererInit`] if
    /// lazily initializing the Rune SSD renderer fails.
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

    /// Evicts a cached texture `wgpu::BindGroup` for `key` (for example when a client destroys a
    /// `wl_buffer` or a panel is unregistered).
    pub fn evict_texture(&mut self, key: SceneTextureKey) -> bool {
        let removed = self
            .gpu
            .cached_bind_groups
            .remove(&BindGroupKey::SceneTexture(key));
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        removed
    }

    /// Evicts all cached [`SceneTextureKey::CachedBackdrop`] bind groups belonging to `output_id`
    /// (for example when a DRM output disconnects or invalidates its [`crate::BackdropBlurPipeline`]).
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

    /// Evicts cached SSD offscreen texture and bind group for a closed window `window_id`.
    pub fn evict_ssd_window(&mut self, window_id: WindowId) -> bool {
        let tex_removed = self.ssd.evict(window_id);
        let bg_removed = self
            .gpu
            .cached_bind_groups
            .remove(&BindGroupKey::SsdSurface(window_id));
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        tex_removed || bg_removed
    }

    /// Retains only cached SSD surfaces for live windows satisfying `predicate`.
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

    /// Drops all cached texture bind groups (for example when external textures are recreated).
    pub fn invalidate_bind_groups(&mut self) {
        self.gpu.cached_bind_groups.clear();
        self.stats.cached_bind_groups = 0;
    }

    /// Drops cached texture bind groups not referenced within the last `max_age_frames` frames.
    pub fn prune_stale_bind_groups(&mut self, max_age_frames: u64) -> usize {
        let before = self.gpu.cached_bind_groups.len();
        let current = self.frame_index;
        self.gpu
            .cached_bind_groups
            .retain(|_, entry| current.wrapping_sub(entry.last_used_frame) <= max_age_frames);
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        before.saturating_sub(self.stats.cached_bind_groups)
    }

    /// Rebuilds all GPU resources (pipelines, shader module, uniform slab, sampler, dummy texture,
    /// cached bind groups, SSD surfaces, and optional [`ColorMatrixPass`]) against a freshly
    /// recreated [`VulkanHostContext`] after `GPU_LOST`.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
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
