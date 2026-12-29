// SPDX-License-Identifier: MIT

use crate::wgpu;
use tracing::trace;

use super::color_matrix::ColorMatrixScratch;
use super::draws::{DrawInputs, PreparedDraw, clamp_opacity};
use super::geometry::{PassGeometry, PhysicalSize};
use super::gpu_state::GpuState;
use super::hdr_uniforms::{QuadColorUniforms, ScenePipelineMode, linearize_clear_color};
use super::ssd_host::SsdPass;
use super::{
    PassTarget, PhysicalRect, SceneCompositor, SceneFrame, SceneItem, SceneLoadOp, SceneResources,
};
use crate::{GpuError, VulkanHostContext};

pub(super) struct EncodePassCtx<'a, 'r> {
    pub(super) target: PassTarget<'a>,
    pub(super) frame: &'a SceneFrame<'a>,
    pub(super) resources: &'a mut SceneResources<'r>,
    pub(super) load_op: SceneLoadOp,
}

impl EncodePassCtx<'_, '_> {
    pub(super) fn encode_color_corrected(
        mut self,
        scene: &mut SceneCompositor,
        matrix: [f32; 9],
    ) -> Result<(), GpuError> {
        let size = self.frame.physical_size();
        let ctx = self.target.ctx;
        let target_view = self.target.target_view;
        let format = self.target.target_format;
        let scratch = ColorMatrixScratch::acquire(
            &mut scene.color_matrix_scratch,
            ctx.device(),
            size,
            format,
        );
        let result = self
            .encode_direct(scene, &scratch.view, None)
            .and_then(|()| {
                scene.encode_color_matrix_pass(
                    ctx,
                    self.target.encoder,
                    &scratch.view,
                    target_view,
                    format,
                    matrix,
                )
            });
        // Restore the pooled scratch before propagating errors from either pass.
        scene.color_matrix_scratch = Some(scratch);
        result.map(|_| ())
    }

    pub(super) fn encode_direct(
        &mut self,
        scene: &mut SceneCompositor,
        target_view: &wgpu::TextureView,
        damage: Option<&[PhysicalRect]>,
    ) -> Result<(), GpuError> {
        let ctx = self.target.ctx;
        let device = ctx.device();
        let format = self.target.target_format;
        let geometry = PassGeometry::new(self.frame, damage);

        // Atlas fan-out and SSD rasterization precede even the zero-damage fast path.
        self.prepare_overlays(scene, geometry.basis.effective_output_scale)?;
        if geometry.scissors.as_ref().is_some_and(Vec::is_empty) {
            scene.record_partial_pass(0);
            scene.record_capacity();
            return Ok(());
        }

        let inputs = DrawInputs {
            device,
            target_format: format,
            geometry: &geometry,
            frame: self.frame,
            resources: self.resources,
        };
        let clear_info = scene.stage_draws(&inputs, self.load_op);
        let clear_slot = clear_info.map(|(slot, _)| slot);
        let clear_mode = clear_info.map(|(_, mode)| mode);
        ensure_used_pipelines(
            &mut scene.gpu,
            device,
            format,
            &scene.prepared_draws,
            clear_mode,
        );

        let base_slot = scene.upload_uniforms(ctx, clear_slot.is_some());
        let commands = RenderCommands {
            gpu: &scene.gpu,
            draws: &scene.prepared_draws,
            base_slot,
            format,
            output_size: geometry.size,
        };
        let load = self.attachment_load(&geometry);
        let mut pass = begin_pass(self.target.encoder, target_view, load);
        let count = if let Some(scissors) = geometry.scissors {
            let count = commands.draw_partial(&mut pass, &scissors, clear_info)?;
            scene.record_partial_pass(scissors.len());
            count
        } else {
            commands.draw_region(&mut pass, None)?
        };
        drop(pass);
        scene.stats.draws_last_frame = scene.stats.draws_last_frame.saturating_add(count);
        scene.stats.render_passes_last_frame =
            scene.stats.render_passes_last_frame.saturating_add(1);
        scene.record_capacity();
        Ok(())
    }

    fn prepare_overlays(
        &mut self,
        scene: &mut SceneCompositor,
        output_scale: f32,
    ) -> Result<(), GpuError> {
        if let Some(atlas) = self.resources.ssd_atlas.as_deref_mut() {
            scene.ssd.sync_shared_atlas_dirty(atlas);
        }
        for item in self.frame.items {
            let SceneItem::SsdOverlay(ssd_item) = item else {
                continue;
            };
            if !ssd_item.is_drawable() {
                continue;
            }
            let Some(atlas) = self.resources.ssd_atlas.as_deref_mut() else {
                trace!(
                    target: "kylver_gpu::compositor",
                    window = ?ssd_item.window_id,
                    "skipping SsdOverlay item: no ssd_atlas provided in SceneResources"
                );
                continue;
            };
            let pass = SsdPass {
                ctx: self.target.ctx,
                encoder: self.target.encoder,
                output_scale,
                atlas,
            };
            if scene.ssd.prepare_and_encode(pass, ssd_item)? {
                scene.stats.ssd_renders_last_frame += 1;
            }
        }
        Ok(())
    }

    fn attachment_load(&self, geometry: &PassGeometry) -> wgpu::LoadOp<wgpu::Color> {
        // A partial pass must preserve pixels outside the scissor regions.
        if geometry.scissors.is_some() || self.load_op == SceneLoadOp::Load {
            return wgpu::LoadOp::Load;
        }
        let frame = self.frame;
        if self.target.target_format == wgpu::TextureFormat::Rgba16Float {
            let (white_nits, eotf) = QuadColorUniforms::chrome_clear_params(frame.hdr_chrome);
            let [r, g, b, a] = linearize_clear_color(frame.clear_color, white_nits, eotf);
            return wgpu::LoadOp::Clear(wgpu::Color {
                r: f64::from(r),
                g: f64::from(g),
                b: f64::from(b),
                a: f64::from(a),
            });
        }
        // `frame.clear_color` is documented as straight RGBA; premultiply RGB by alpha
        // to match the premultiplied-alpha target and `PREMULTIPLIED_ALPHA_BLENDING`.
        let a = clamp_opacity(frame.clear_color[3]);
        wgpu::LoadOp::Clear(wgpu::Color {
            r: f64::from(frame.clear_color[0] * a),
            g: f64::from(frame.clear_color[1] * a),
            b: f64::from(frame.clear_color[2] * a),
            a: f64::from(a),
        })
    }
}

fn ensure_used_pipelines(
    gpu: &mut GpuState,
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    draws: &[PreparedDraw],
    clear_mode: Option<ScenePipelineMode>,
) {
    let mut seen_sdr_fast = false;
    let mut seen_hdr_scene = false;
    let mut seen_sdr_tonemap = false;
    let mut seen_brushed_metal = false;
    for draw in draws {
        match draw.pipeline_mode {
            ScenePipelineMode::SdrFast => seen_sdr_fast = true,
            ScenePipelineMode::HdrScene => seen_hdr_scene = true,
            ScenePipelineMode::SdrWithHdrTonemap => seen_sdr_tonemap = true,
            ScenePipelineMode::BrushedMetal => seen_brushed_metal = true,
        }
    }
    if seen_sdr_fast {
        gpu.ensure_pipeline_mode(device, format, ScenePipelineMode::SdrFast, false);
    }
    if seen_hdr_scene {
        gpu.ensure_pipeline_mode(device, format, ScenePipelineMode::HdrScene, false);
    }
    if seen_sdr_tonemap {
        gpu.ensure_pipeline_mode(device, format, ScenePipelineMode::SdrWithHdrTonemap, false);
    }
    if seen_brushed_metal {
        gpu.ensure_pipeline_mode(device, format, ScenePipelineMode::BrushedMetal, false);
    }
    if let Some(mode) = clear_mode {
        gpu.ensure_pipeline_mode(device, format, mode, true);
    }
}

impl SceneCompositor {
    fn record_capacity(&mut self) {
        self.stats.cached_bind_groups = self.gpu.cached_bind_groups.len();
        self.stats.uniform_slab_capacity = self.gpu.uniform_capacity;
    }

    fn record_partial_pass(&mut self, rect_count: usize) {
        self.stats.partial_passes_last_frame =
            self.stats.partial_passes_last_frame.saturating_add(1);
        self.stats.scissor_rects_last_frame = self
            .stats
            .scissor_rects_last_frame
            .saturating_add(rect_count);
    }

    fn upload_uniforms(&mut self, ctx: &VulkanHostContext, has_clear_slot: bool) -> usize {
        let device = ctx.device();
        let queue = ctx.queue();
        let staged_slot_count = self
            .prepared_draws
            .len()
            .saturating_add(usize::from(has_clear_slot));
        let mut base_slot = self.slot_cursor;
        if staged_slot_count > 0 {
            let needed = base_slot.saturating_add(staged_slot_count);
            if self.gpu.ensure_uniform_capacity(device, needed) {
                // Reallocating the uniform buffer gives a brand-new `wgpu::Buffer`; earlier passes
                // already bound the previous buffer in the encoder, so start writing at offset 0.
                base_slot = 0;
                self.stats.uniform_slab_grows_last_frame += 1;
            }
            let byte_offset = (base_slot as u64).saturating_mul(self.gpu.uniform_stride());
            queue.write_buffer(&self.gpu.uniform_buffer, byte_offset, &self.uniform_staging);
            self.slot_cursor = base_slot.saturating_add(staged_slot_count);
        }

        base_slot
    }
}

fn begin_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    target_view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("kylver-scene-compositor-pass"),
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
    })
}

struct RenderCommands<'a> {
    gpu: &'a GpuState,
    draws: &'a [PreparedDraw],
    base_slot: usize,
    format: wgpu::TextureFormat,
    output_size: PhysicalSize,
}

impl RenderCommands<'_> {
    fn offset(&self, index: usize) -> Result<u32, GpuError> {
        let slot = self.base_slot.saturating_add(index);
        u32::try_from((slot as u64) * self.gpu.uniform_stride()).map_err(|_| {
            GpuError::ShaderCompile("dynamic uniform buffer offset overflowed u32".to_owned())
        })
    }

    fn draw_partial(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        scissors: &[PhysicalRect],
        clear_info: Option<(usize, ScenePipelineMode)>,
    ) -> Result<usize, GpuError> {
        let clear_data = match clear_info {
            Some((idx, mode)) => Some((
                self.offset(idx)?,
                self.gpu.clear_pipelines.get(&(self.format, mode)),
            )),
            None => None,
        };
        let mut emitted = 0_usize;
        for scissor in scissors {
            pass.set_scissor_rect(scissor.x, scissor.y, scissor.width, scissor.height);

            if let Some((clear_off, Some(cp))) = clear_data {
                pass.set_pipeline(cp);
                pass.set_bind_group(0, &self.gpu.uniform_bind_group, &[clear_off]);
                pass.set_bind_group(1, &self.gpu.solid_bind_group, &[]);
                if clear_info.is_some_and(|(_, mode)| mode.uses_hdr_shader()) {
                    pass.set_bind_group(2, self.gpu.icc_cache.dummy_bind_group(), &[]);
                }
                pass.draw(0..4, 0..1);
            }

            emitted = emitted.saturating_add(self.draw_region(pass, Some(*scissor))?);
        }
        Ok(emitted)
    }

    fn apply_draw_scissor(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        scissors: (Option<PhysicalRect>, Option<PhysicalRect>),
        current_scissor: &mut Option<PhysicalRect>,
    ) -> bool {
        let (damage_scissor, draw_clip) = scissors;
        let effective = match (damage_scissor, draw_clip) {
            (Some(damage), Some(clip)) => {
                let Some(inter) = damage.intersect(clip) else {
                    return false;
                };
                Some(inter)
            }
            (damage, clip) => damage.or(clip),
        };
        if effective != *current_scissor {
            let target = effective.unwrap_or_else(|| {
                PhysicalRect::full(self.output_size.width, self.output_size.height)
            });
            pass.set_scissor_rect(target.x, target.y, target.width, target.height);
            *current_scissor = effective;
        }
        true
    }

    fn bind_draw_resources(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        draw: &PreparedDraw,
        state: (
            &mut Option<ScenePipelineMode>,
            &mut Option<Option<usize>>,
            &mut Option<Option<usize>>,
        ),
    ) -> bool {
        let (active_mode, last_bound_tex, last_bound_icc) = state;
        if *active_mode != Some(draw.pipeline_mode) {
            let Some(pipeline) = self.gpu.pipelines.get(&(self.format, draw.pipeline_mode)) else {
                return false;
            };
            pass.set_pipeline(pipeline);
            *active_mode = Some(draw.pipeline_mode);
            *last_bound_icc = None;
        }
        if *last_bound_tex != Some(draw.bind_group_index) {
            let bg = draw
                .bind_group_index
                .and_then(|idx| self.gpu.cached_bind_groups.get_by_index(idx))
                .unwrap_or(&self.gpu.solid_bind_group);
            pass.set_bind_group(1, bg, &[]);
            *last_bound_tex = Some(draw.bind_group_index);
        }
        if draw.pipeline_mode.uses_hdr_shader()
            && *last_bound_icc != Some(draw.icc_bind_group_index)
        {
            let icc_bg = draw
                .icc_bind_group_index
                .and_then(|idx| self.gpu.icc_cache.get_by_index(idx))
                .unwrap_or_else(|| self.gpu.icc_cache.dummy_bind_group());
            pass.set_bind_group(2, icc_bg, &[]);
            *last_bound_icc = Some(draw.icc_bind_group_index);
        }
        true
    }

    fn draw_region(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        scissor: Option<PhysicalRect>,
    ) -> Result<usize, GpuError> {
        let mut active_mode: Option<ScenePipelineMode> = None;
        let mut last_bound_tex = None;
        let mut last_bound_icc = None;
        let mut current_scissor = scissor;
        let mut emitted = 0_usize;
        for draw in self.draws {
            if let (Some(bounds), Some(rect)) = (draw.bounds, scissor)
                && !bounds.intersects(rect)
            {
                continue;
            }
            if !self.apply_draw_scissor(pass, (scissor, draw.screen_clip), &mut current_scissor) {
                continue;
            }
            if !self.bind_draw_resources(
                pass,
                draw,
                (&mut active_mode, &mut last_bound_tex, &mut last_bound_icc),
            ) {
                continue;
            }
            let offset = self.offset(draw.slot_index)?;
            pass.set_bind_group(0, &self.gpu.uniform_bind_group, &[offset]);
            pass.draw(0..4, 0..1);
            emitted = emitted.saturating_add(1);
        }
        Ok(emitted)
    }
}
