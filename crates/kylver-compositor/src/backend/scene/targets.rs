// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use kylver_gpu::{
    CapturePixelFormat, GpuError, ImportedClientTexture, VulkanHostContext,
    encode_foreign_queue_acquire, fourcc_to_client_format, record_composited_release_barriers,
    record_foreign_queue_release, select_capture_blit_plan,
};

use crate::{
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    state::KylverState,
};

use super::{
    StageBSceneHost,
    types::{
        StageBExplicitSyncBatch, StageBExplicitSyncOutcome, StageBRenderOptions, StageBSubmitHooks,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RenderTargetDesc {
    pub(super) label: &'static str,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: wgpu::TextureFormat,
    pub(super) generation: u64,
}

pub(crate) struct PooledRenderTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    pub(crate) view: wgpu::TextureView,
    pub(crate) texture: wgpu::Texture,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) generation: u64,
}

impl PooledRenderTarget {
    pub(super) fn new(device: &wgpu::Device, desc: RenderTargetDesc) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(desc.label),
            size: wgpu::Extent3d {
                width: desc.width,
                height: desc.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: desc.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            texture,
            width: desc.width,
            height: desc.height,
            format: desc.format,
            generation: desc.generation,
        }
    }

    pub(super) fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

pub(super) struct FrozenOutputFrame {
    pub(super) base: PooledRenderTarget,
    pub(super) with_cursor: Option<PooledRenderTarget>,
    pub(super) scale: f32,
    pub(super) source_max_nits: f32,
}

impl StageBSceneHost {
    pub(super) fn take_or_create_capture_target_for_format(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<PooledRenderTarget, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        let (slot, label) = match format {
            wgpu::TextureFormat::Rgba8Unorm => {
                (&mut self.capture_target, "kylver-stage-b-capture-target")
            }
            wgpu::TextureFormat::Bgra8Unorm => (
                &mut self.capture_bgra_target,
                "kylver-stage-b-capture-bgra-target",
            ),
            wgpu::TextureFormat::Rgba16Float => (
                &mut self.capture_hdr_target,
                "kylver-stage-b-capture-hdr-target",
            ),
            wgpu::TextureFormat::Rgb10a2Unorm => (
                &mut self.capture_pq10_target,
                "kylver-stage-b-capture-pq10-target",
            ),
            other => {
                return Err(GpuError::SurfacePresent(format!(
                    "unsupported offscreen capture target format {other:?}"
                )));
            }
        };
        if let Some(existing) = slot.take()
            && existing.matches(width, height, format)
        {
            return Ok(existing);
        }
        let generation = self.next_target_generation;
        self.next_target_generation = self.next_target_generation.wrapping_add(1).max(1);
        Ok(PooledRenderTarget::new(
            ctx.device(),
            RenderTargetDesc {
                label,
                width,
                height,
                format,
                generation,
            },
        ))
    }

    pub(super) fn return_capture_target(&mut self, target: PooledRenderTarget) {
        match target.format {
            wgpu::TextureFormat::Rgba8Unorm => self.capture_target = Some(target),
            wgpu::TextureFormat::Bgra8Unorm => self.capture_bgra_target = Some(target),
            wgpu::TextureFormat::Rgba16Float => self.capture_hdr_target = Some(target),
            wgpu::TextureFormat::Rgb10a2Unorm => self.capture_pq10_target = Some(target),
            _ => {}
        }
    }

    pub(super) fn take_or_create_intermediate_target(
        &mut self,
        ctx: &VulkanHostContext,
        size: (u32, u32),
        format: wgpu::TextureFormat,
    ) -> PooledRenderTarget {
        take_or_create_intermediate_target_fields(
            &mut self.intermediate_target,
            &mut self.next_target_generation,
            ctx,
            (size.0, size.1, format),
        )
    }

    pub(super) fn allocate_target_generation(&mut self) -> u64 {
        let generation = self.next_target_generation;
        self.next_target_generation = self.next_target_generation.wrapping_add(1).max(1);
        generation
    }
}

pub(super) fn take_or_create_intermediate_target_fields(
    slot: &mut Option<PooledRenderTarget>,
    next_target_generation: &mut u64,
    ctx: &VulkanHostContext,
    dims_and_format: (u32, u32, wgpu::TextureFormat),
) -> PooledRenderTarget {
    let (width, height, format) = dims_and_format;
    if let Some(existing) = slot.take()
        && existing.matches(width, height, format)
    {
        return existing;
    }
    let generation = *next_target_generation;
    *next_target_generation = next_target_generation.wrapping_add(1).max(1);
    PooledRenderTarget::new(
        ctx.device(),
        RenderTargetDesc {
            label: "kylver-stage-b-intermediate-blur-target",
            width,
            height,
            format,
            generation,
        },
    )
}

pub(super) struct Stage2HdrTargetSelection {
    pub(super) scene_format: wgpu::TextureFormat,
    pub(super) use_intermediate: bool,
    pub(super) use_slot_hdr: bool,
    pub(super) just_allocated: bool,
    pub(super) taken: Option<PooledRenderTarget>,
}

pub(super) fn select_stage2_hdr_target(
    shared_intermediate: &mut Option<PooledRenderTarget>,
    slot_target: Option<&mut Option<PooledRenderTarget>>,
    next_target_generation: &mut u64,
    ctx: &VulkanHostContext,
    vp: &super::output_viewport::OutputSceneViewport,
    target_format: wgpu::TextureFormat,
    allow_direct_linear: bool,
) -> Stage2HdrTargetSelection {
    let direct_linear = allow_direct_linear
        && vp.spec.target_encoding == kylver_gpu::OutputTargetEncoding::HdrLinearBt2020
        && vp.mirror_letterbox.is_none()
        && target_format == wgpu::TextureFormat::Rgba16Float;
    if direct_linear {
        return Stage2HdrTargetSelection {
            scene_format: wgpu::TextureFormat::Rgba16Float,
            use_intermediate: false,
            use_slot_hdr: false,
            just_allocated: false,
            taken: None,
        };
    }
    let dims_fmt = (
        vp.scene_phys_size.0,
        vp.scene_phys_size.1,
        wgpu::TextureFormat::Rgba16Float,
    );
    if vp.mirror_letterbox.is_none()
        && let Some(slot_opt) = slot_target
    {
        let just_allocated = slot_opt
            .as_ref()
            .is_none_or(|t| !t.matches(dims_fmt.0, dims_fmt.1, dims_fmt.2));
        let taken = take_or_create_intermediate_target_fields(
            slot_opt,
            next_target_generation,
            ctx,
            dims_fmt,
        );
        return Stage2HdrTargetSelection {
            scene_format: wgpu::TextureFormat::Rgba16Float,
            use_intermediate: false,
            use_slot_hdr: true,
            just_allocated,
            taken: Some(taken),
        };
    }
    let taken = take_or_create_intermediate_target_fields(
        shared_intermediate,
        next_target_generation,
        ctx,
        dims_fmt,
    );
    Stage2HdrTargetSelection {
        scene_format: wgpu::TextureFormat::Rgba16Float,
        use_intermediate: true,
        use_slot_hdr: false,
        just_allocated: true,
        taken: Some(taken),
    }
}

pub(super) fn return_stage2_hdr_target(
    shared_intermediate: &mut Option<PooledRenderTarget>,
    slot_target: Option<&mut Option<PooledRenderTarget>>,
    use_slot_hdr: bool,
    target: PooledRenderTarget,
) {
    if use_slot_hdr && let Some(slot_opt) = slot_target {
        *slot_opt = Some(target);
    } else {
        *shared_intermediate = Some(target);
    }
}

fn sync_output_lut_to_pass(
    pass: &mut kylver_gpu::HdrOutputEncodePass,
    ctx: &VulkanHostContext,
    hdr_ctx: &super::hdr_resolve::OutputHdrFrameState,
) -> Result<(), GpuError> {
    if hdr_ctx.is_offscreen_capture {
        return Ok(());
    }
    let output_id_u32 = hdr_ctx.output_id.0;
    if let Some(ref lut) = hdr_ctx.calibration_lut {
        if pass.output_lut_generation(output_id_u32) != Some(lut.generation) {
            pass.upload_cube_lut(
                ctx,
                kylver_gpu::OutputLutUpload {
                    output_id: output_id_u32,
                    generation: lut.generation,
                    lut: &lut.lut,
                    shaper_mode: lut.shaper_mode,
                    tetrahedral: lut.tetrahedral,
                    output_is_encoded: lut.output_is_encoded,
                },
            )?;
        }
    } else {
        let _ = pass.remove_output_lut(output_id_u32);
    }
    Ok(())
}

pub(super) fn encode_hdr_resolve_pass_inner(
    hdr_output_pass: &mut Option<kylver_gpu::HdrOutputEncodePass>,
    ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
    hdr_and_vp: (
        &super::hdr_resolve::OutputHdrFrameState,
        &super::output_viewport::OutputSceneViewport,
        f32,
    ),
    source_and_target: (
        &wgpu::TextureView,
        &wgpu::TextureView,
        wgpu::TextureFormat,
        Option<&[kylver_gpu::PhysicalRect]>,
    ),
) -> Result<usize, GpuError> {
    let (ctx, encoder) = ctx_and_enc;
    let (hdr_ctx, vp, source_max_nits) = hdr_and_vp;
    let (source_view, dst_view, dst_format, damage_rects) = source_and_target;
    let mirror_lb_phys = vp.mirror_letterbox.map(|lb| {
        let phys = kylver_gpu::logical_rect_to_physical_transformed(
            lb.dst_rect,
            vp.target_logical,
            vp.spec.physical_size,
            vp.effective_scale,
            vp.spec.transform,
        );
        [phys.x, phys.y, phys.width, phys.height]
    });
    let params = hdr_ctx.encode_params(vp.spec, mirror_lb_phys, vp.spec.transform, source_max_nits);
    if hdr_output_pass.is_none() {
        *hdr_output_pass = Some(kylver_gpu::HdrOutputEncodePass::new(ctx)?);
    }
    let Some(pass) = hdr_output_pass.as_mut() else {
        return Ok(0);
    };
    sync_output_lut_to_pass(pass, ctx, hdr_ctx)?;
    let calibration = hdr_ctx.hdr_output_calibration();
    pass.begin_frame();
    let encoded = pass.encode_calibrated(
        ctx,
        kylver_gpu::HdrOutputEncodeTarget {
            encoder,
            source_view,
            target_view: dst_view,
            target_format: dst_format,
        },
        kylver_gpu::HdrOutputEncodeOptions {
            params: &params,
            damage_rects,
            calibration: calibration.as_ref(),
        },
    )?;
    Ok(usize::from(encoded))
}

fn submit_with_explicit_sync(
    ctx: &VulkanHostContext,
    submit_cmds: [Option<wgpu::CommandBuffer>; 2],
    mut sync: StageBExplicitSyncBatch<'_>,
) -> Result<(), GpuError> {
    let waits = std::mem::take(&mut sync.waits);
    let signal = sync.signal.take();
    let requested_signal = signal.as_ref().is_some_and(|s| !s.is_noop());
    let res =
        sync.pool
            .submit_wgpu_with_sync(ctx, submit_cmds.into_iter().flatten(), waits, signal)?;
    *sync.outcome = match res.release_sync_fd {
        Some(fd) => StageBExplicitSyncOutcome::SyncFd(fd),
        None if requested_signal => StageBExplicitSyncOutcome::AlreadySignaled,
        None => StageBExplicitSyncOutcome::NotSignaled,
    };
    Ok(())
}

pub(super) fn submit_stage_b_commands(
    ctx: &VulkanHostContext,
    mut scene_encoder: wgpu::CommandEncoder,
    active_dmabuf_textures: &[&ImportedClientTexture],
    hooks: StageBSubmitHooks<'_>,
) -> Result<usize, GpuError> {
    match hooks {
        StageBSubmitHooks::CommandBuffers { pre, post } => {
            let acquire_cmd = encode_foreign_queue_acquire(ctx, active_dmabuf_textures);
            let _ = record_foreign_queue_release(ctx, &mut scene_encoder, active_dmabuf_textures);
            let submit_cmds = [
                pre.map(|cmd| *cmd),
                acquire_cmd,
                Some(scene_encoder.finish()),
                post.map(|cmd| *cmd),
            ];
            let submitted_count = submit_cmds.iter().filter(|cmd| cmd.is_some()).count();
            let _submission = ctx.queue().submit(submit_cmds.into_iter().flatten());
            Ok(submitted_count)
        }
        StageBSubmitHooks::Scanout(mut scanout) => {
            let pre_barrier_cmd = encode_foreign_queue_acquire(ctx, active_dmabuf_textures);
            let release_was_defined = scanout
                .release_slot
                .map(kylver_gpu::ScanoutSlot::has_defined_contents);
            let _ = record_composited_release_barriers(
                ctx,
                &mut scene_encoder,
                scanout.release_slot,
                active_dmabuf_textures,
            );
            let submit_cmds = [pre_barrier_cmd, Some(scene_encoder.finish())];
            let submitted_count = submit_cmds.iter().filter(|cmd| cmd.is_some()).count();

            if let Some(sync) = scanout.explicit_sync.take() {
                if let Err(err) = submit_with_explicit_sync(ctx, submit_cmds, sync) {
                    if let (Some(slot), Some(was_defined)) =
                        (scanout.release_slot, release_was_defined)
                    {
                        slot.rollback_contents_defined(was_defined);
                    }
                    return Err(err);
                }
            } else {
                let _submission = ctx.queue().submit(submit_cmds.into_iter().flatten());
            }

            Ok(submitted_count)
        }
    }
}

pub(super) struct CaptureReuseQuery<'a> {
    pub(super) state: &'a KylverState,
    pub(super) rendered_output: Option<(&'a wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    pub(super) output_size: (u32, u32),
    pub(super) options: StageBRenderOptions,
    pub(super) rendered_has_cursor: bool,
}

fn common_reuse_preconditions_ignoring_cursor<'a>(
    query: &CaptureReuseQuery<'a>,
) -> Option<(&'a wgpu::Texture, wgpu::TextureFormat)> {
    let (tex, fmt, size) = query.rendered_output?;
    let compatible = !query.state.capture_blocked()
        && size == query.output_size
        && query.options.only_window.is_none()
        && !(query.options.exclude_capture_ui && super::has_visible_capture_ui(query.state));
    compatible.then_some((tex, fmt))
}

fn common_reuse_preconditions<'a>(
    query: &CaptureReuseQuery<'a>,
) -> Option<(&'a wgpu::Texture, wgpu::TextureFormat)> {
    let (tex, fmt) = common_reuse_preconditions_ignoring_cursor(query)?;
    (query.options.include_cursor == query.rendered_has_cursor).then_some((tex, fmt))
}

pub(super) fn can_reuse_rendered_output_with_cursor_overlay(query: &CaptureReuseQuery<'_>) -> bool {
    let Some((tex, fmt)) = common_reuse_preconditions_ignoring_cursor(query) else {
        return false;
    };
    if !query.options.include_cursor || query.rendered_has_cursor {
        return false;
    }
    if !matches!(
        fmt,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
    ) {
        let format_ok = fmt == wgpu::TextureFormat::Rgba16Float
            || CapturePixelFormat::from_wgpu_format(fmt).is_ok();
        return format_ok
            && tex
                .usage()
                .contains(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
    }
    tex.usage().contains(wgpu::TextureUsages::COPY_SRC)
}

pub(super) fn can_reuse_rendered_output(query: &CaptureReuseQuery<'_>) -> bool {
    let Some((tex, fmt)) = common_reuse_preconditions(query) else {
        return false;
    };
    if fmt == wgpu::TextureFormat::Rgba16Float {
        return tex
            .usage()
            .contains(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC);
    }
    tex.usage().contains(wgpu::TextureUsages::COPY_SRC)
        && CapturePixelFormat::from_wgpu_format(fmt).is_ok()
}

pub(super) fn can_reuse_rendered_output_for_dmabuf(
    query: &CaptureReuseQuery<'_>,
    dst_fourcc: u32,
) -> bool {
    let Some((tex, fmt)) = common_reuse_preconditions(query) else {
        return false;
    };
    let Some(dst_format) = fourcc_to_client_format(dst_fourcc) else {
        return false;
    };
    // Verify the rendered texture has the usages (`COPY_SRC` or `TEXTURE_BINDING`) needed to blit
    // directly into `dst_fourcc` without falling back to an offscreen capture render target.
    select_capture_blit_plan(fmt, tex.usage(), dst_format, true, true).is_ok()
}

#[must_use]
pub(crate) fn has_visible_capture_ui(state: &KylverState) -> bool {
    state.shell.panels().any(|panel| {
        panel.visible
            && matches!(
                panel.panel_key.as_str(),
                CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY
            )
    })
}
