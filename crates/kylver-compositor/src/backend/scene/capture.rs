//! Synchronous CPU readback, asynchronous staging-ring recording, and zero-copy DMA-BUF capture.

use kylver_core::OutputId;
use kylver_gpu::{
    CaptureBlitReport, CaptureCropRect, CaptureReadbackResult, CaptureSlotTicket, GpuError,
    MemfdPanelHost, ScanoutDmabufDesc,
};

use crate::state::KylverState;

use super::{
    StageBSceneHost,
    targets::{CaptureReuseQuery, can_reuse_rendered_output, can_reuse_rendered_output_for_dmabuf},
    types::{OutputRenderTargetSpec, StageBRenderOptions},
};

impl StageBSceneHost {
    fn encode_and_begin_async_copy(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: (&wgpu::Texture, wgpu::TextureFormat, (u32, u32)),
        crop_and_label: (CaptureCropRect, &'static str),
    ) -> Result<CaptureSlotTicket, GpuError> {
        let (tex, fmt, size) = src;
        let (crop, label) = crop_and_label;
        let ctx = panel_host.context();
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let ticket = self
            .capture_readback
            .encode_copy(ctx, &mut encoder, tex, fmt, size, crop)?;
        let _submission = ctx.queue().submit([encoder.finish()]);
        self.capture_readback.begin_map(ticket);
        Ok(ticket)
    }

    /// Synchronous offscreen capture helper used by [`crate::capture`] for screenshots and
    /// `zwlr_screencopy_v1`: reuses `rendered_output` directly when eligible (zero redundant
    /// full-scene re-render) or renders a capture-filtered frame into the pooled offscreen
    /// `Rgba8Unorm` capture texture.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or reading back the capture region fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "capture helper threads state, panel host, optional rendered output, size, crop, options, and cursor flag"
    )]
    pub(crate) fn capture_region_sync_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        output_size: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let target_id = state.core.focused_output();
        let target_spec = OutputRenderTargetSpec::unscaled(target_id, output_size);
        self.capture_region_sync_for_output(
            state,
            panel_host,
            rendered_output,
            rendered_output.map(|_| target_id),
            target_spec,
            crop,
            options,
            rendered_has_cursor,
        )
    }

    /// Per-output synchronous capture helper for multi-output `zwlr_screencopy_v1` `wl_shm`
    /// fulfillment: reuses `rendered_output` directly only when `rendered_output_id` matches
    /// `target_spec.output_id`, otherwise renders `target_spec` into the pooled offscreen capture
    /// texture before reading back.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or reading back the capture region fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "per-output capture helper threads state, panel host, optional rendered output, target spec, crop, options, and cursor flag"
    )]
    pub(crate) fn capture_region_sync_for_output(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        rendered_output_id: Option<OutputId>,
        target_spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let output_size = target_spec.physical_size;
        let query = CaptureReuseQuery {
            state,
            rendered_output,
            output_size,
            options,
            rendered_has_cursor,
        };
        let can_reuse =
            rendered_output_id == Some(target_spec.output_id) && can_reuse_rendered_output(&query);
        if can_reuse && let Some((tex, fmt, size)) = rendered_output {
            return self.capture_readback.read_region_sync(
                panel_host.context(),
                tex,
                fmt,
                size,
                crop,
            );
        }

        let target =
            self.take_or_create_capture_target(panel_host.context(), output_size.0, output_size.1)?;
        let render_res = self.render_output_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            target_spec,
            options,
        );
        let read_res = render_res.and_then(|_| {
            self.capture_readback.read_region_sync(
                panel_host.context(),
                &target.texture,
                target.format,
                (target.width, target.height),
                crop,
            )
        });
        self.capture_target = Some(target);
        read_res
    }

    /// Per-output zero-copy GPU-to-DMA-BUF capture blit helper for `zwlr_screencopy_v1` (v3+) and
    /// `ext-image-copy-capture-v1`: blits `crop` directly into a client-supplied destination
    /// [`ScanoutDmabufDesc`] via [`kylver_gpu::DmabufCaptureBlitter`] with zero CPU readback.
    ///
    /// Reuses `rendered_output` directly (zero re-render) when `rendered_output_id` matches
    /// `target_spec.output_id` and its texture usages satisfy the selected blit strategy;
    /// otherwise renders `target_spec` into the pooled offscreen capture target before blitting.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering, DMA-BUF validation/import, GPU blit, or synchronization
    /// fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "zero-copy DMA-BUF capture helper threads state, panel host, optional rendered output, target spec, crop, options, cursor flag, and client destination descriptor"
    )]
    pub(crate) fn capture_dmabuf_for_output(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        rendered_output_id: Option<OutputId>,
        target_spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
        dst: &ScanoutDmabufDesc<'_>,
    ) -> Result<CaptureBlitReport, GpuError> {
        let output_size = target_spec.physical_size;
        let query = CaptureReuseQuery {
            state,
            rendered_output,
            output_size,
            options,
            rendered_has_cursor,
        };
        let can_reuse = rendered_output_id == Some(target_spec.output_id)
            && can_reuse_rendered_output_for_dmabuf(&query, dst.fourcc);
        if can_reuse && let Some((tex, fmt, size)) = rendered_output {
            match self.dmabuf_capture_blitter.blit_to_dmabuf(
                panel_host.context(),
                tex,
                fmt,
                size,
                crop,
                dst,
            ) {
                Ok(report) => return Ok(report),
                Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
                Err(_) if !tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) => {}
                Err(err) => return Err(err),
            }
        }

        let target =
            self.take_or_create_capture_target(panel_host.context(), output_size.0, output_size.1)?;
        let render_res = self.render_output_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            target_spec,
            options,
        );
        let blit_res = render_res.and_then(|_| {
            self.dmabuf_capture_blitter.blit_to_dmabuf(
                panel_host.context(),
                &target.texture,
                target.format,
                (target.width, target.height),
                crop,
                dst,
            )
        });
        self.capture_target = Some(target);
        blit_res
    }

    /// Non-blocking asynchronous capture copy helper used by [`crate::capture`] for active video
    /// recordings. Reuses `rendered_output` when eligible or renders a filtered scene into the
    /// pooled capture target, encodes a staging copy, submits it, and begins async `MAP_READ`.
    ///
    /// Returns `Ok(None)` if all staging slots are currently busy (backpressure).
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering or encoding the staging copy fails.
    #[expect(
        clippy::too_many_arguments,
        reason = "async capture helper threads state, panel host, optional rendered output, size, crop, options, and cursor flag"
    )]
    pub(crate) fn start_capture_region_async_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        output_size: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
        rendered_has_cursor: bool,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }
        let query = CaptureReuseQuery {
            state,
            rendered_output,
            output_size,
            options,
            rendered_has_cursor,
        };
        if can_reuse_rendered_output(&query)
            && let Some(src) = rendered_output
        {
            return self
                .encode_and_begin_async_copy(panel_host, src, (crop, "kylver-capture-async-copy"))
                .map(Some);
        }

        let target =
            self.take_or_create_capture_target(panel_host.context(), output_size.0, output_size.1)?;
        let render_res = self.render_frame_into_view(
            state,
            panel_host,
            &target.view,
            Some(&target.texture),
            target.format,
            (target.width, target.height),
            options,
        );
        let encode_res = render_res.and_then(|_| {
            self.encode_and_begin_async_copy(
                panel_host,
                (
                    &target.texture,
                    target.format,
                    (target.width, target.height),
                ),
                (crop, "kylver-capture-async-copy-offscreen"),
            )
            .map(Some)
        });
        self.capture_target = Some(target);
        encode_res
    }
}
