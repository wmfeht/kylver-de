// SPDX-License-Identifier: MIT

//! Synchronous CPU readback, asynchronous staging-ring recording, and zero-copy DMA-BUF capture.

use kylver_core::OutputId;
use kylver_gpu::{
    CaptureBlitReport, CaptureCropRect, CaptureReadbackF16Result, CaptureReadbackResult,
    CaptureSlotTicket, DRM_FORMAT_ABGR8888, DRM_FORMAT_XBGR2101010, GpuError,
    HdrCaptureTonemapParams, MemfdPanelHost, OutputTargetEncoding, ScanoutDmabufDesc,
    fourcc_to_client_format, is_hdr_capture_dmabuf_fourcc,
};

use crate::state::KylverState;

use super::{
    FrameRenderTarget, OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost,
    hdr_resolve::{compute_output_capture_tonemap_params, output_id_is_hdr, window_is_native_hdr},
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

    fn should_bypass_sdr_window(&self) -> bool {
        let Some(win_id) = self.target.options.only_window else {
            return false;
        };
        if !self
            .state
            .hdr_store
            .capture()
            .bypass_sdr_to_hdr_on_window_capture
        {
            return false;
        }
        output_id_is_hdr(self.state, self.target.spec.output_id)
            && !window_is_native_hdr(self.state, win_id, self.target.spec.output_id)
    }

    fn tonemap_params(&self) -> Option<HdrCaptureTonemapParams> {
        compute_output_capture_tonemap_params(
            self.state,
            self.target.spec.output_id,
            self.target.options.only_window,
        )
    }
}

impl StageBSceneHost {
    /// Return the pooled texture even if the render or the subsequent copy fails.
    fn with_offscreen_capture<T>(
        &mut self,
        mut request: CaptureRequest<'_>,
        hooks: StageBSubmitHooks<'_>,
        target_format_and_encoding: (wgpu::TextureFormat, OutputTargetEncoding),
        copy: impl FnOnce(&mut Self, &MemfdPanelHost, CaptureTexture<'_>) -> Result<T, GpuError>,
    ) -> Result<T, GpuError> {
        let (format, encoding) = target_format_and_encoding;
        let (width, height) = request.target.spec.physical_size;
        request.target.spec.target_encoding = encoding;
        request.target.spec.hdr_swap_rb = false;
        let panel_host = request.panel_host;
        let target = self.take_or_create_capture_target_for_format(
            panel_host.context(),
            width,
            height,
            format,
        )?;
        let mut frame = FrameRenderTarget::from(&target)
            .output(request.target.spec, request.target.options)
            .with_offscreen_capture(true);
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
        self.return_capture_target(target);
        result
    }

    /// Read an 8-bit SDR region from the matching presentation texture (tone-mapping via
    /// `capture_target` when reusing an `Rgba16Float` HDR master) or a filtered offscreen render.
    pub(crate) fn capture_region_sync_for_output(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let crop = request.target.crop;
        let tonemap = request.tonemap_params();
        let read_sdr = |host: &mut Self,
                        panels: &MemfdPanelHost,
                        src: CaptureTexture<'_>|
         -> Result<CaptureReadbackResult, GpuError> {
            if src.1 == wgpu::TextureFormat::Rgba16Float {
                return host.tonemap_and_read_sdr_sync(panels, src, crop, tonemap);
            }
            host.capture_readback
                .read_region_sync(panels.context(), src.0, src.1, src.2, crop)
        };
        if !request.should_bypass_sdr_window()
            && let Some(src) = request.readback_source()
        {
            return read_sdr(self, request.panel_host, src);
        }
        let encoding = if request.should_bypass_sdr_window() {
            OutputTargetEncoding::SdrDirectBypass
        } else {
            OutputTargetEncoding::SdrSrgb
        };
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            (wgpu::TextureFormat::Rgba8Unorm, encoding),
            read_sdr,
        )
    }

    /// Read an isolated SDR window directly bypassing HDR scaling/tone-mapping (`SdrDirectBypass`).
    pub(crate) fn capture_sdr_bypass_window_sync(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let crop = request.target.crop;
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            (
                wgpu::TextureFormat::Rgba8Unorm,
                OutputTargetEncoding::SdrDirectBypass,
            ),
            |host, panels, (tex, fmt, size)| {
                host.capture_readback
                    .read_region_sync(panels.context(), tex, fmt, size, crop)
            },
        )
    }

    /// Read a linear optical BT.2020 `Rgba16Float` region for dual HDR+SDR native screenshots.
    pub(crate) fn capture_region_f16_sync_for_output(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<CaptureReadbackF16Result, GpuError> {
        let crop = request.target.crop;
        let read_f16 =
            |host: &mut Self, panels: &MemfdPanelHost, (tex, fmt, size): CaptureTexture<'_>| {
                host.capture_readback
                    .read_region_f16_sync(panels.context(), tex, fmt, size, crop)
            };
        if let Some(src) = request
            .readback_source()
            .filter(|src| src.1 == wgpu::TextureFormat::Rgba16Float)
        {
            return read_f16(self, request.panel_host, src);
        }
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            (
                wgpu::TextureFormat::Rgba16Float,
                OutputTargetEncoding::HdrLinearBt2020,
            ),
            read_f16,
        )
    }

    fn tonemap_and_read_sdr_sync(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        crop: CaptureCropRect,
        tonemap: Option<HdrCaptureTonemapParams>,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let ctx = panel_host.context();
        let dst_info = fourcc_to_client_format(DRM_FORMAT_ABGR8888)
            .ok_or_else(|| GpuError::DmabufImport("AB24 missing from format table".to_owned()))?;
        let dst_target = self.take_or_create_capture_target_for_format(
            ctx,
            crop.width,
            crop.height,
            wgpu::TextureFormat::Rgba8Unorm,
        )?;
        let res = self
            .dmabuf_capture_blitter
            .blit_to_texture(
                ctx,
                src.0,
                src.1,
                src.2,
                crop,
                &dst_target.texture,
                dst_info,
                tonemap,
            )
            .and_then(|_| {
                self.capture_readback.read_region_sync(
                    ctx,
                    &dst_target.texture,
                    dst_target.format,
                    (crop.width, crop.height),
                    CaptureCropRect::full(crop.width, crop.height),
                )
            });
        self.return_capture_target(dst_target);
        res
    }

    /// Blit to a client DMA-BUF without CPU readback. A non-sampleable source can require a
    /// second attempt from the pooled target, but device loss must always propagate.
    pub(crate) fn capture_dmabuf_for_output(
        &mut self,
        request: CaptureRequest<'_>,
        dst: &ScanoutDmabufDesc<'_>,
    ) -> Result<CaptureBlitReport, GpuError> {
        let crop = request.target.crop;
        let tonemap = request.tonemap_params();
        let blit =
            |host: &mut Self, panels: &MemfdPanelHost, (tex, fmt, size): CaptureTexture<'_>| {
                host.dmabuf_capture_blitter.blit_to_dmabuf(
                    panels.context(),
                    tex,
                    fmt,
                    size,
                    crop,
                    dst,
                    tonemap,
                )
            };
        let is_hdr_dst = is_hdr_capture_dmabuf_fourcc(dst.fourcc);
        let query = request.reuse_query();
        if !(!is_hdr_dst && request.should_bypass_sdr_window())
            && let Some(src) = query.rendered_output
            && can_reuse_rendered_output_for_dmabuf(&query, dst.fourcc)
        {
            match blit(self, request.panel_host, src) {
                Ok(report) => return Ok(report),
                Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
                Err(_) if !src.0.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) => {}
                Err(err) => return Err(err),
            }
        }
        let offscreen_cfg = if is_hdr_dst {
            (
                wgpu::TextureFormat::Rgba16Float,
                OutputTargetEncoding::HdrLinearBt2020,
            )
        } else if request.should_bypass_sdr_window() {
            (
                wgpu::TextureFormat::Rgba8Unorm,
                OutputTargetEncoding::SdrDirectBypass,
            )
        } else {
            (
                wgpu::TextureFormat::Rgba8Unorm,
                OutputTargetEncoding::SdrSrgb,
            )
        };
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            offscreen_cfg,
            blit,
        )
    }

    /// Queue an 8-bit SDR recording frame, returning `Ok(None)` without rendering when the ring
    /// is full. When reusing an `Rgba16Float` HDR master, encodes `HdrToSdrTonemap` + async copy
    /// into one non-blocking `CommandEncoder` submit.
    pub(crate) fn start_capture_region_async_for_state(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }
        let crop = request.target.crop;
        let tonemap = request.tonemap_params();
        if !request.should_bypass_sdr_window()
            && let Some(src) = request.readback_source()
        {
            if src.1 == wgpu::TextureFormat::Rgba16Float {
                return self
                    .encode_blit_and_begin_async_copy(
                        request.panel_host,
                        src,
                        (crop, tonemap, false, "kylver-capture-async-hdr-to-sdr"),
                    )
                    .map(Some);
            }
            return self
                .encode_and_begin_async_copy(
                    request.panel_host,
                    src,
                    (crop, false, "kylver-capture-async-copy"),
                )
                .map(Some);
        }
        let hooks = StageBSubmitHooks::CommandBuffers {
            pre: None,
            post: None,
        };
        let encoding = if request.should_bypass_sdr_window() {
            OutputTargetEncoding::SdrDirectBypass
        } else {
            OutputTargetEncoding::SdrSrgb
        };
        self.with_offscreen_capture(
            request,
            hooks,
            (wgpu::TextureFormat::Rgba8Unorm, encoding),
            |host, panels, src| {
                host.encode_and_begin_async_copy(
                    panels,
                    src,
                    (crop, false, "kylver-capture-async-copy-offscreen"),
                )
            },
        )
        .map(Some)
    }

    /// Queue a verbatim 10-bit PQ (`Rgb10a2Unorm`) HDR10 recording frame, returning `Ok(None)`
    /// without rendering when the ring is full.
    pub(crate) fn start_capture_region_hdr10_async_for_state(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }
        let crop = request.target.crop;
        if let Some(src) = request
            .readback_source()
            .filter(|src| src.1 == wgpu::TextureFormat::Rgba16Float)
        {
            return self
                .encode_blit_and_begin_async_copy(
                    request.panel_host,
                    src,
                    (crop, None, true, "kylver-capture-async-hdr-to-pq10"),
                )
                .map(Some);
        }
        let hooks = StageBSubmitHooks::CommandBuffers {
            pre: None,
            post: None,
        };
        self.with_offscreen_capture(
            request,
            hooks,
            (
                wgpu::TextureFormat::Rgb10a2Unorm,
                OutputTargetEncoding::HdrPqScanout,
            ),
            |host, panels, src| {
                host.encode_and_begin_async_copy(
                    panels,
                    src,
                    (crop, true, "kylver-capture-async-pq10-offscreen"),
                )
            },
        )
        .map(Some)
    }

    fn encode_blit_and_begin_async_copy(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        args: (
            CaptureCropRect,
            Option<HdrCaptureTonemapParams>,
            bool,
            &'static str,
        ),
    ) -> Result<CaptureSlotTicket, GpuError> {
        let (crop, tonemap, raw_pq10, label) = args;
        let ctx = panel_host.context();
        let (dst_fourcc, dst_wgpu_format) = if raw_pq10 {
            (DRM_FORMAT_XBGR2101010, wgpu::TextureFormat::Rgb10a2Unorm)
        } else {
            (DRM_FORMAT_ABGR8888, wgpu::TextureFormat::Rgba8Unorm)
        };
        let dst_info = fourcc_to_client_format(dst_fourcc).ok_or_else(|| {
            GpuError::DmabufImport(format!(
                "capture format {dst_fourcc:#010x} missing from format table"
            ))
        })?;
        let dst_target = self.take_or_create_capture_target_for_format(
            ctx,
            crop.width,
            crop.height,
            dst_wgpu_format,
        )?;
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let full_crop = CaptureCropRect::full(crop.width, crop.height);
        let encode_res = self
            .dmabuf_capture_blitter
            .encode_blit_to_texture(
                ctx,
                &mut encoder,
                src.0,
                src.1,
                src.2,
                crop,
                &dst_target.texture,
                dst_info,
                tonemap,
            )
            .and_then(|_| {
                if raw_pq10 {
                    self.capture_readback.encode_copy_raw_pq10(
                        ctx,
                        &mut encoder,
                        &dst_target.texture,
                        dst_target.format,
                        (crop.width, crop.height),
                        full_crop,
                    )
                } else {
                    self.capture_readback.encode_copy(
                        ctx,
                        &mut encoder,
                        &dst_target.texture,
                        dst_target.format,
                        (crop.width, crop.height),
                        full_crop,
                    )
                }
            });
        self.return_capture_target(dst_target);
        let ticket = encode_res?;
        let _submission = ctx.queue().submit([encoder.finish()]);
        self.capture_readback.begin_map(ticket);
        Ok(ticket)
    }

    fn encode_and_begin_async_copy(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        args: (CaptureCropRect, bool, &'static str),
    ) -> Result<CaptureSlotTicket, GpuError> {
        let (tex, fmt, size) = src;
        let (crop, raw_pq10, label) = args;
        let ctx = panel_host.context();
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let ticket = if raw_pq10 {
            self.capture_readback
                .encode_copy_raw_pq10(ctx, &mut encoder, tex, fmt, size, crop)?
        } else {
            self.capture_readback
                .encode_copy(ctx, &mut encoder, tex, fmt, size, crop)?
        };
        let _submission = ctx.queue().submit([encoder.finish()]);
        self.capture_readback.begin_map(ticket);
        Ok(ticket)
    }
}
