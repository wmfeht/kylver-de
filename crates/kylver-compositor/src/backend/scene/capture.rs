//! Synchronous CPU readback, asynchronous staging-ring recording, and zero-copy DMA-BUF capture.

use kylver_core::OutputId;
use kylver_gpu::{
    CaptureBlitReport, CaptureCropRect, CaptureReadbackResult, CaptureSlotTicket, GpuError,
    MemfdPanelHost, ScanoutDmabufDesc,
};

use crate::state::KylverState;

use super::{
    FrameRenderTarget, OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost,
    targets::{CaptureReuseQuery, can_reuse_rendered_output, can_reuse_rendered_output_for_dmabuf},
    types::StageBSubmitHooks,
};

type CaptureTexture<'a> = (&'a wgpu::Texture, wgpu::TextureFormat, (u32, u32));

/// A capture-filtered output and the region to copy from it.
#[derive(Clone, Copy)]
pub(crate) struct CaptureTarget {
    pub spec: OutputRenderTargetSpec,
    pub crop: CaptureCropRect,
    pub options: StageBRenderOptions,
}

/// Inputs for one readback or blit, including the presentation texture eligible for reuse.
pub(crate) struct CaptureRequest<'a> {
    pub state: &'a mut KylverState,
    pub panel_host: &'a mut MemfdPanelHost,
    pub rendered_output: Option<CaptureTexture<'a>>,
    pub rendered_output_id: Option<OutputId>,
    pub rendered_has_cursor: bool,
    pub target: CaptureTarget,
}

impl CaptureRequest<'_> {
    fn reuse_query(&self) -> CaptureReuseQuery<'_> {
        CaptureReuseQuery {
            state: self.state,
            rendered_output: self
                .rendered_output
                .filter(|_| self.rendered_output_id == Some(self.target.spec.output_id)),
            output_size: self.target.spec.physical_size,
            options: self.target.options,
            rendered_has_cursor: self.rendered_has_cursor,
        }
    }

    fn readback_source(&self) -> Option<CaptureTexture<'_>> {
        let query = self.reuse_query();
        query
            .rendered_output
            .filter(|_| can_reuse_rendered_output(&query))
    }
}

impl StageBSceneHost {
    /// Return the pooled texture even if the render or the subsequent copy fails.
    fn with_offscreen_capture<T>(
        &mut self,
        request: CaptureRequest<'_>,
        hooks: StageBSubmitHooks<'_>,
        copy: impl FnOnce(&mut Self, &MemfdPanelHost, CaptureTexture<'_>) -> Result<T, GpuError>,
    ) -> Result<T, GpuError> {
        let (width, height) = request.target.spec.physical_size;
        let panel_host = request.panel_host;
        let target = self.take_or_create_capture_target(panel_host.context(), width, height)?;
        let mut frame =
            FrameRenderTarget::from(&target).output(request.target.spec, request.target.options);
        frame.hooks = hooks;
        let result = self
            .render_frame(request.state, panel_host, frame)
            .and_then(|_| {
                copy(
                    self,
                    panel_host,
                    (&target.texture, target.format, (width, height)),
                )
            });
        self.capture_target = Some(target);
        result
    }

    /// Read from the matching presentation texture or a filtered offscreen render.
    pub(crate) fn capture_region_sync_for_output(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let crop = request.target.crop;
        let read =
            |host: &mut Self, panels: &MemfdPanelHost, (tex, fmt, size): CaptureTexture<'_>| {
                host.capture_readback
                    .read_region_sync(panels.context(), tex, fmt, size, crop)
            };
        if let Some(src) = request.readback_source() {
            return read(self, request.panel_host, src);
        }
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            read,
        )
    }

    /// Blit to a client DMA-BUF without CPU readback. A non-sampleable source can require a
    /// second attempt from the pooled target, but device loss must always propagate.
    pub(crate) fn capture_dmabuf_for_output(
        &mut self,
        request: CaptureRequest<'_>,
        dst: &ScanoutDmabufDesc<'_>,
    ) -> Result<CaptureBlitReport, GpuError> {
        let crop = request.target.crop;
        let blit =
            |host: &mut Self, panels: &MemfdPanelHost, (tex, fmt, size): CaptureTexture<'_>| {
                host.dmabuf_capture_blitter.blit_to_dmabuf(
                    panels.context(),
                    tex,
                    fmt,
                    size,
                    crop,
                    dst,
                    None,
                )
            };
        let query = request.reuse_query();
        if let Some(src) = query.rendered_output
            && can_reuse_rendered_output_for_dmabuf(&query, dst.fourcc)
        {
            match blit(self, request.panel_host, src) {
                Ok(report) => return Ok(report),
                Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
                Err(_) if !src.0.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) => {}
                Err(err) => return Err(err),
            }
        }
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            blit,
        )
    }

    /// Queue a recording frame, returning `Ok(None)` without rendering when the ring is full.
    pub(crate) fn start_capture_region_async_for_state(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }
        let crop = request.target.crop;
        if let Some(src) = request.readback_source() {
            return self
                .encode_and_begin_async_copy(
                    request.panel_host,
                    src,
                    (crop, "kylver-capture-async-copy"),
                )
                .map(Some);
        }
        let hooks = StageBSubmitHooks::CommandBuffers {
            pre: None,
            post: None,
        };
        self.with_offscreen_capture(request, hooks, |host, panels, src| {
            host.encode_and_begin_async_copy(
                panels,
                src,
                (crop, "kylver-capture-async-copy-offscreen"),
            )
        })
        .map(Some)
    }

    fn encode_and_begin_async_copy(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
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
}
