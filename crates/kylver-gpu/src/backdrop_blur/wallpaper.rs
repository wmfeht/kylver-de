// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::sync::atomic::{AtomicU64, Ordering};

use super::passes::FullscreenPass;
use super::plan::BlurUniforms;
use super::resources::{ScratchTargets, SharedResources};
use super::{BackdropBlurPipeline, BlurPassStats, GpuError, MAX_BLUR_RADIUS_PX, VulkanHostContext};

static NEXT_BLURRED_TEX_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    let generation = NEXT_BLURRED_TEX_GENERATION.fetch_add(1, Ordering::Relaxed);
    if generation == 0 {
        NEXT_BLURRED_TEX_GENERATION
            .fetch_add(1, Ordering::Relaxed)
            .max(1)
    } else {
        generation
    }
}

pub struct CachedBlurredTexture {
    // Field order is load-bearing: `view` must drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    generation: u64,
}

impl CachedBlurredTexture {
    fn new(
        device: &wgpu::Device,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-blurred-wallpaper"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            _texture: texture,
            width: width.max(1),
            height: height.max(1),
            format,
            generation: next_generation(),
        }
    }

    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width.max(1) && self.height == height.max(1) && self.format == format
    }
}

impl BackdropBlurPipeline {
    #[expect(
        clippy::too_many_arguments,
        reason = "encodes a two-pass separable full-texture blur directly into caller's CommandEncoder"
    )]
    pub fn encode_full_texture_blur(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        blur_px: u32,
        destination: &mut Option<CachedBlurredTexture>,
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }
        let clamped_blur = blur_px.min(MAX_BLUR_RADIUS_PX);
        let stats = BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        };
        if clamped_blur == 0 {
            return Ok(stats);
        }

        let half_w = out_w.div_ceil(2).max(1);
        let half_h = out_h.div_ceil(2).max(1);
        self.encode_blur_into_size(
            ctx,
            encoder,
            source_view,
            target_format,
            (half_w, half_h),
            clamped_blur,
            destination,
            stats,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "encodes a two-pass separable blur at exact target dimensions into caller's CommandEncoder"
    )]
    pub fn encode_exact_texture_blur(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        target_size: (u32, u32),
        blur_px: u32,
        destination: &mut Option<CachedBlurredTexture>,
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (target_w, target_h) = target_size;
        if target_w == 0 || target_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: target_w,
                height: target_h,
            });
        }
        let clamped_blur = blur_px.min(MAX_BLUR_RADIUS_PX);
        let stats = BlurPassStats {
            output_pixels: u64::from(target_w) * u64::from(target_h),
            ..BlurPassStats::default()
        };
        if clamped_blur == 0 {
            return Ok(stats);
        }
        self.encode_blur_into_size(
            ctx,
            encoder,
            source_view,
            target_format,
            (target_w, target_h),
            clamped_blur,
            destination,
            stats,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared separable two-pass blur helper for full-output and light-map targets"
    )]
    fn encode_blur_into_size(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        (blur_w, blur_h): (u32, u32),
        clamped_blur: u32,
        destination: &mut Option<CachedBlurredTexture>,
        mut stats: BlurPassStats,
    ) -> Result<BlurPassStats, GpuError> {
        let color_target = self.color_target;
        let shared = self.shared.get_or_insert_with(|| SharedResources::new(ctx));
        shared.ensure_format_pipelines(ctx.device(), target_format);
        let need_scratch = self
            .scratch
            .as_ref()
            .is_none_or(|s| !s.matches(blur_w, blur_h, target_format));
        if need_scratch {
            self.scratch = Some(ScratchTargets::new(
                ctx.device(),
                shared,
                (blur_w, blur_h),
                target_format,
            ));
            self.scratch_allocation_count = self.scratch_allocation_count.saturating_add(1);
        }
        let need_dest = destination
            .as_ref()
            .is_none_or(|d| !d.matches(blur_w, blur_h, target_format));
        if need_dest {
            *destination = Some(CachedBlurredTexture::new(
                ctx.device(),
                (blur_w, blur_h),
                target_format,
            ));
        }

        let uniforms = BlurUniforms::separable_pair((blur_w, blur_h), clamped_blur, color_target);
        let base_offset = shared.write_uniform_batch(ctx.device(), ctx.queue(), &uniforms);
        let source_bg =
            shared.create_texture_bind_group(ctx.device(), source_view, "kylver-wallpaper-src-bg");
        shared.source_bind_group_allocations =
            shared.source_bind_group_allocations.saturating_add(1);
        let Some(pipes) = shared.pipelines.get(&target_format) else {
            return Err(GpuError::ShaderCompile(
                "blur pipeline missing after ensure_format_pipelines".to_owned(),
            ));
        };
        let Some(scratch) = self.scratch.as_ref() else {
            return Err(GpuError::ShaderCompile(
                "blur scratch targets missing after allocation".to_owned(),
            ));
        };
        let Some(dest) = destination.as_ref() else {
            return Err(GpuError::ShaderCompile(
                "blurred wallpaper target missing after allocation".to_owned(),
            ));
        };
        let scissor = [0, 0, blur_w, blur_h];
        FullscreenPass {
            label: "kylver-wallpaper-blur-h",
            color_view: &scratch.view_a,
            pipeline: &pipes.blur_pipeline,
            uniform_bind_group: &shared.uniform_bind_group,
            uniform_offset: base_offset,
            texture_bind_group: Some(&source_bg),
            scissor,
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        }
        .encode(encoder);
        FullscreenPass {
            label: "kylver-wallpaper-blur-v",
            color_view: &dest.view,
            pipeline: &pipes.blur_pipeline,
            uniform_bind_group: &shared.uniform_bind_group,
            uniform_offset: base_offset + shared.uniform_stride,
            texture_bind_group: Some(&scratch.bind_group_a),
            scissor,
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
        }
        .encode(encoder);

        stats.blur_passes_executed = 2;
        stats.total_blur_pixels = u64::from(blur_w) * u64::from(blur_h);
        Ok(stats)
    }
}
