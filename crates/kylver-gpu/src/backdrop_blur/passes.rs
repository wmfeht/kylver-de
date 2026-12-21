// SPDX-License-Identifier: MIT

//! Upload once per region, then record the two scratch passes, shadow and composite in order.
use super::plan::{BlurPlan, PassBatch, RegionPlan};
use super::resources::FormatPipelines;
use super::{
    BackdropBlurPipeline, BackdropBlurRegion, BackdropCacheKey, BlurPassStats, CachedBackdropQuad,
    GpuError, RenderInput, ScratchTargets, SharedResources, geometry,
};

pub(super) struct FullscreenPass<'a> {
    pub(super) label: &'static str,
    pub(super) color_view: &'a wgpu::TextureView,
    pub(super) pipeline: &'a wgpu::RenderPipeline,
    pub(super) uniform_bind_group: &'a wgpu::BindGroup,
    pub(super) uniform_offset: u32,
    pub(super) texture_bind_group: Option<&'a wgpu::BindGroup>,
    pub(super) scissor: [u32; 4],
    pub(super) load: wgpu::LoadOp<wgpu::Color>,
}

impl FullscreenPass<'_> {
    pub(super) fn encode(self, encoder: &mut wgpu::CommandEncoder) {
        let Self {
            label,
            color_view,
            pipeline,
            uniform_bind_group,
            uniform_offset,
            texture_bind_group,
            scissor,
            load,
        } = self;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
        pass.set_bind_group(0, uniform_bind_group, &[uniform_offset]);
        if let Some(tex_bg) = texture_bind_group {
            pass.set_bind_group(1, tex_bg, &[]);
        }
        pass.draw(0..3, 0..1);
    }
}

struct PassEncoder<'a> {
    encoder: &'a mut wgpu::CommandEncoder,
    shared: &'a SharedResources,
    pipes: &'a FormatPipelines,
    base_offset: u32,
    scratch: Option<&'a ScratchTargets>,
}

impl PassEncoder<'_> {
    fn blur(&mut self, plan: &BlurPlan) -> Result<(), GpuError> {
        let shared = self.shared;
        let Some(scratch) = self.scratch else {
            return Err(GpuError::ShaderCompile(
                "backdrop blur scratch targets missing after allocation".to_owned(),
            ));
        };
        let scene_bg = match (plan.cached_source_idx, plan.transient_source_bg.as_ref()) {
            (Some(idx), _) => &shared.source_bind_groups[idx].bind_group,
            (None, Some(bg)) => bg,
            (None, None) => {
                return Err(GpuError::ShaderCompile(
                    "backdrop blur scene source bind group missing".to_owned(),
                ));
            }
        };
        FullscreenPass {
            label: "kylver-backdrop-blur-h",
            color_view: &scratch.view_a,
            pipeline: &self.pipes.blur_pipeline,
            uniform_bind_group: &shared.uniform_bind_group,
            uniform_offset: self.base_offset + plan.h_slot * shared.uniform_stride,
            texture_bind_group: Some(scene_bg),
            scissor: plan.scissor_h_half,
            load: wgpu::LoadOp::Load,
        }
        .encode(self.encoder);
        FullscreenPass {
            label: "kylver-backdrop-blur-v",
            color_view: &scratch.view_b,
            pipeline: &self.pipes.blur_pipeline,
            uniform_bind_group: &shared.uniform_bind_group,
            uniform_offset: self.base_offset + plan.v_slot * shared.uniform_stride,
            texture_bind_group: Some(&scratch.bind_group_a),
            scissor: plan.scissor_v_half,
            load: wgpu::LoadOp::Load,
        }
        .encode(self.encoder);
        Ok(())
    }

    fn finish(
        &mut self,
        batch: &PassBatch,
        view: &wgpu::TextureView,
        crop: Option<geometry::Crop>,
    ) -> Result<usize, GpuError> {
        let (shadow_label, composite_label) = if crop.is_some() {
            (
                "kylver-backdrop-cached-shadow",
                "kylver-backdrop-cached-composite",
            )
        } else {
            (
                "kylver-backdrop-drop-shadow",
                "kylver-backdrop-blur-composite",
            )
        };
        let mut load = if crop.is_some() {
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
        } else {
            wgpu::LoadOp::Load
        };
        if let Some((scissor, slot)) = batch.shadow {
            FullscreenPass {
                label: shadow_label,
                color_view: view,
                pipeline: &self.pipes.shadow_pipeline,
                uniform_bind_group: &self.shared.uniform_bind_group,
                uniform_offset: self.base_offset + slot * self.shared.uniform_stride,
                texture_bind_group: None,
                scissor: crop.map_or(scissor, |c| c.local(scissor)),
                load,
            }
            .encode(self.encoder);
            load = wgpu::LoadOp::Load;
        }
        if let Some(plan) = &batch.blur {
            let Some(scratch) = self.scratch else {
                let message = if crop.is_some() {
                    "backdrop blur scratch targets missing during cached composite"
                } else {
                    "backdrop blur scratch targets missing during composite"
                };
                return Err(GpuError::ShaderCompile(message.to_owned()));
            };
            FullscreenPass {
                label: composite_label,
                color_view: view,
                pipeline: &self.pipes.composite_pipeline,
                uniform_bind_group: &self.shared.uniform_bind_group,
                uniform_offset: self.base_offset + plan.c_slot * self.shared.uniform_stride,
                texture_bind_group: Some(&scratch.bind_group_b),
                scissor: plan.composite,
                load,
            }
            .encode(self.encoder);
        }
        Ok(usize::from(batch.shadow.is_some()))
    }
}

pub(super) enum Destination<'a> {
    Output(&'a wgpu::TextureView),
    Panel(BackdropCacheKey, geometry::Crop),
}

impl BackdropBlurPipeline {
    pub(super) fn render(
        &mut self,
        input: &mut RenderInput<'_>,
        batch: &PassBatch,
        destination: Destination<'_>,
    ) -> Result<(usize, Option<CachedBackdropQuad>), GpuError> {
        let target_format = input.target_format;
        let missing_pipelines = || {
            GpuError::ShaderCompile(format!(
                "backdrop blur pipelines missing for format {target_format:?}"
            ))
        };
        let shared = self.shared.as_mut().ok_or_else(missing_pipelines)?;
        let base_offset =
            shared.write_uniform_batch(input.ctx.device(), input.ctx.queue(), batch.uniforms());
        let pipes = shared
            .pipelines
            .get(&target_format)
            .ok_or_else(missing_pipelines)?;
        let mut passes = PassEncoder {
            encoder: input.encoder,
            shared,
            pipes,
            base_offset,
            scratch: self.scratch.as_ref(),
        };
        if let Some(plan) = &batch.blur {
            passes.blur(plan)?;
        }
        match destination {
            Destination::Output(view) => Ok((passes.finish(batch, view, None)?, None)),
            Destination::Panel(key, crop) => {
                let Some(cached_entry) = self.cached_panels.get(&key) else {
                    return Err(GpuError::ShaderCompile(
                        "cached panel backdrop entry missing after allocation".to_owned(),
                    ));
                };
                let shadows = passes.finish(batch, &cached_entry.view, Some(crop))?;
                Ok((shadows, Some(cached_entry.quad(key))))
            }
        }
    }
}

impl RenderInput<'_> {
    pub(super) fn validate(&self) -> Result<BlurPassStats, GpuError> {
        if self.ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let (out_w, out_h) = self.output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        Ok(BlurPassStats {
            output_pixels: u64::from(out_w) * u64::from(out_h),
            ..BlurPassStats::default()
        })
    }

    pub(super) fn encode(
        &mut self,
        pipeline: &mut BackdropBlurPipeline,
        target: &wgpu::TextureView,
        region: &BackdropBlurRegion,
    ) -> Result<BlurPassStats, GpuError> {
        let mut stats = self.validate()?;
        let Some(effects) = region.visible_effects(self.output_size) else {
            return Ok(stats);
        };
        let batch = pipeline.prepare(
            self,
            RegionPlan {
                region,
                effects,
                crop: None,
            },
            &mut stats,
        );
        if !batch.uniforms().is_empty() {
            stats.shadow_passes_executed = pipeline
                .render(self, &batch, Destination::Output(target))?
                .0;
        }
        Ok(stats)
    }

    pub(super) fn encode_all(
        &mut self,
        pipeline: &mut BackdropBlurPipeline,
        target: &wgpu::TextureView,
        regions: impl Iterator<Item = BackdropBlurRegion>,
    ) -> Result<BlurPassStats, GpuError> {
        let mut total = self.validate()?;
        for region in regions {
            total.accumulate(self.encode(pipeline, target, &region)?);
        }
        Ok(total)
    }
}
