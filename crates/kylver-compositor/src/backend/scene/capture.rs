// SPDX-License-Identifier: MIT

use kylver_core::OutputId;
use kylver_gpu::wgpu;
use kylver_gpu::{
    AsyncDmabufBlitSubmission, CaptureBlitReport, CaptureCropRect, CaptureReadbackF16Result,
    CaptureReadbackResult, CaptureSlotTicket, CaptureSourceSurface, CaptureTargetContents,
    ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_XBGR2101010, DmabufBlitRequest,
    ExplicitSyncPool, GpuError, HdrCaptureTonemapParams, MappedCaptureFrame, MemfdPanelHost,
    OutputTargetEncoding, ScanoutDmabufDesc, SceneFrame, SceneItem, SceneLoadOp, SceneResources,
    fourcc_to_client_format, is_hdr_capture_dmabuf_fourcc, submit_dmabuf_blit_async,
};
use smithay::{
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point},
    wayland::compositor::with_states,
};

use crate::state::KylverState;

use super::{
    FrameRenderTarget, OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost,
    cursor::{push_software_cursor_item, scale_to_scale_120},
    hdr_resolve::{
        OutputHdrFrameState, compute_output_capture_tonemap_params, output_id_is_hdr,
        window_is_native_hdr,
    },
    output_viewport::OutputSceneViewport,
    quads::push_surface_tree_items_with_hdr,
    render_frame_prep::resolve_frame_software_cursor_icon,
    targets::{
        CaptureReuseQuery, can_reuse_rendered_output, can_reuse_rendered_output_for_dmabuf,
        can_reuse_rendered_output_with_cursor_overlay,
    },
    types::{StageBSubmitHooks, SyncedSurfaceBuffers},
};

type CaptureTexture<'a> = (&'a wgpu::Texture, wgpu::TextureFormat, (u32, u32));

#[derive(Clone, Copy)]
struct ShmAsyncCaptureRequest {
    crop: CaptureCropRect,
    tonemap: Option<HdrCaptureTonemapParams>,
    spec: OutputRenderTargetSpec,
}

enum CursorOverlaySpec<'a> {
    Software {
        metrics: (u32, u32, i32, i32),
    },
    Surface {
        surface: &'a WlSurface,
        synced: &'a SyncedSurfaceBuffers,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CursorReuseAction {
    DirectReuse,
    OverlaySoftwareCursor,
    OverlaySurfaceCursor,
    FallbackOffscreen,
}

fn classify_cursor_reuse_action(
    state: &KylverState,
    spec: OutputRenderTargetSpec,
    max_tex_dim: u32,
    ssd_hover_cursor: crate::ssd_input::SsdCursorIcon,
) -> CursorReuseAction {
    if spec.mirror_source.is_some() {
        return CursorReuseAction::FallbackOffscreen;
    }
    let vp = OutputSceneViewport::resolve(state, spec, max_tex_dim);
    let local_pointer = vp.local_pointer(state.pointer_location);
    if !vp.pointer_on_output(local_pointer) {
        return CursorReuseAction::DirectReuse;
    }
    let force_default =
        state.shell.has_visible_overlay_or_launcher() || state.core.is_overview_active();
    if !force_default
        && (state.is_pointer_locked() || matches!(state.cursor_status, CursorImageStatus::Hidden))
    {
        return CursorReuseAction::DirectReuse;
    }
    if state.dnd_icon.is_some() {
        return CursorReuseAction::FallbackOffscreen;
    }
    let uses_custom_surface_cursor = !force_default
        && ssd_hover_cursor == crate::ssd_input::SsdCursorIcon::Default
        && matches!(state.cursor_status, CursorImageStatus::Surface(_));
    if uses_custom_surface_cursor {
        return CursorReuseAction::OverlaySurfaceCursor;
    }
    CursorReuseAction::OverlaySoftwareCursor
}

#[derive(Clone, Copy)]
pub(crate) struct CaptureTarget {
    pub spec: OutputRenderTargetSpec,
    pub crop: CaptureCropRect,
    pub options: StageBRenderOptions,
}

pub(crate) struct CaptureRequest<'a> {
    pub state: &'a mut KylverState,
    pub panel_host: &'a mut MemfdPanelHost,
    pub rendered_output: Option<CaptureTexture<'a>>,
    pub rendered_output_id: Option<OutputId>,
    pub rendered_has_cursor: bool,
    pub target: CaptureTarget,
}

impl CaptureRequest<'_> {
    #[must_use]
    pub(crate) fn source_surface(&self) -> Option<CaptureSourceSurface<'_>> {
        self.rendered_output
            .map(|(tex, fmt, size)| CaptureSourceSurface::from_wgpu(tex, fmt, size))
    }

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

    fn cursor_overlay_source(
        &self,
        ssd_hover_cursor: crate::ssd_input::SsdCursorIcon,
    ) -> Option<(CaptureTexture<'_>, CursorReuseAction)> {
        let query = self.reuse_query();
        if !can_reuse_rendered_output_with_cursor_overlay(&query) {
            return None;
        }
        let src = query.rendered_output?;
        let max_dim = self
            .panel_host
            .context()
            .device()
            .limits()
            .max_texture_dimension_2d;
        let action =
            classify_cursor_reuse_action(self.state, self.target.spec, max_dim, ssd_hover_cursor);
        let is_full_frame = self.target.crop.x == 0
            && self.target.crop.y == 0
            && (self.target.crop.width, self.target.crop.height) == self.target.spec.physical_size;
        let needs_overlay = matches!(
            action,
            CursorReuseAction::OverlaySoftwareCursor | CursorReuseAction::OverlaySurfaceCursor
        );
        if needs_overlay
            && !is_full_frame
            && self.target.spec.transform != kylver_gpu::OutputTransform::Normal
        {
            return None;
        }
        (action != CursorReuseAction::FallbackOffscreen).then_some((src, action))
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
        if !request.should_bypass_sdr_window()
            && let Some((src, CursorReuseAction::DirectReuse)) =
                request.cursor_overlay_source(self.ssd_hover.cursor_icon())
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

    pub(crate) fn capture_dmabuf_for_output_with_id(
        &mut self,
        request: CaptureRequest<'_>,
        dst: &ScanoutDmabufDesc<'_>,
        dst_buffer_id: Option<ClientBufferId>,
    ) -> Result<CaptureBlitReport, GpuError> {
        let crop = request.target.crop;
        let tonemap = request.tonemap_params();
        let blit = |host: &mut Self,
                    panels: &MemfdPanelHost,
                    (tex, fmt, size): CaptureTexture<'_>| {
            let req = DmabufBlitRequest {
                source: CaptureSourceSurface::from_wgpu(tex, fmt, size),
                crop,
                dst_buffer_id,
                dst: *dst,
                contents: CaptureTargetContents::Discard,
                hdr_tonemap: tonemap,
            };
            let encoded = host
                .dmabuf_capture_blitter
                .encode_dmabuf_blit(panels.context(), &req)?;
            let report = encoded.report();
            let mut sync_pool = ExplicitSyncPool::new(panels.context());
            let submission =
                submit_dmabuf_blit_async(panels.context(), &mut sync_pool, encoded, Vec::new())?;
            if let Some(sub_idx) = submission.submission.as_ref() {
                let _ = panels.context().device().poll(wgpu::PollType::Wait {
                    submission_index: Some(sub_idx.clone()),
                    timeout: None,
                });
            }
            drop(submission);
            Ok(report)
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
        let offscreen_cfg = dmabuf_offscreen_config(is_hdr_dst, request.should_bypass_sdr_window());
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::Scanout(Default::default()),
            offscreen_cfg,
            blit,
        )
    }

    pub(crate) fn capture_dmabuf_async_for_output(
        &mut self,
        request: CaptureRequest<'_>,
        source_surface: Option<CaptureSourceSurface<'_>>,
        dst: &ScanoutDmabufDesc<'_>,
        dst_buffer_id: Option<ClientBufferId>,
        explicit_sync: &mut ExplicitSyncPool,
    ) -> Result<(AsyncDmabufBlitSubmission, bool), GpuError> {
        let queued_acquire_fd = self.dup_pending_tap_acquire_fd();
        let crop = request.target.crop;
        let tonemap = request.tonemap_params();
        let take_acquire_waits = |explicit_sync: &mut ExplicitSyncPool,
                                  fd: Option<std::os::fd::OwnedFd>|
         -> Result<Vec<kylver_gpu::AcquireSyncHandle>, GpuError> {
            let Some(fd) = fd else {
                return Ok(Vec::new());
            };
            let handle = explicit_sync.import_acquire_sync_fd(fd)?;
            Ok(if handle.is_noop() {
                Vec::new()
            } else {
                vec![handle]
            })
        };
        let override_wgpu = match source_surface {
            Some(ext) if ext.external_dmabuf.is_some() => {
                let req = DmabufBlitRequest {
                    source: ext,
                    crop,
                    dst_buffer_id,
                    dst: *dst,
                    contents: CaptureTargetContents::Discard,
                    hdr_tonemap: tonemap,
                };
                let encoded = self
                    .dmabuf_capture_blitter
                    .encode_dmabuf_blit(request.panel_host.context(), &req)?;
                let waits = take_acquire_waits(explicit_sync, queued_acquire_fd)?;
                let sub = submit_dmabuf_blit_async(
                    request.panel_host.context(),
                    explicit_sync,
                    encoded,
                    waits,
                )?;
                return Ok((sub, false));
            }
            other => other.and_then(|src| {
                src.wgpu_texture
                    .map(|(tex, fmt, size)| (tex, fmt, size, src.src_swap_rb))
            }),
        };
        let is_hdr_dst = is_hdr_capture_dmabuf_fourcc(dst.fourcc);
        let candidate_src = override_wgpu.or_else(|| {
            let query = request.reuse_query();
            (!(!is_hdr_dst && request.should_bypass_sdr_window())
                && can_reuse_rendered_output_for_dmabuf(&query, dst.fourcc))
            .then(|| {
                request
                    .source_surface()
                    .and_then(|s| s.wgpu_texture.map(|(t, f, sz)| (t, f, sz, s.src_swap_rb)))
            })
            .flatten()
        });
        if let Some((tex, fmt, size, src_swap_rb)) = candidate_src {
            let req = DmabufBlitRequest {
                source: CaptureSourceSurface::from_wgpu(tex, fmt, size)
                    .with_src_swap_rb(src_swap_rb),
                crop,
                dst_buffer_id,
                dst: *dst,
                contents: CaptureTargetContents::Discard,
                hdr_tonemap: tonemap,
            };
            match self
                .dmabuf_capture_blitter
                .encode_dmabuf_blit(request.panel_host.context(), &req)
            {
                Ok(encoded) => {
                    let waits = take_acquire_waits(explicit_sync, queued_acquire_fd)?;
                    let sub = submit_dmabuf_blit_async(
                        request.panel_host.context(),
                        explicit_sync,
                        encoded,
                        waits,
                    )?;
                    return Ok((sub, true));
                }
                Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
                Err(_) if !tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) => {}
                Err(err) => return Err(err),
            }
        }

        let offscreen_cfg = dmabuf_offscreen_config(is_hdr_dst, request.should_bypass_sdr_window());
        self.with_offscreen_capture(
            request,
            StageBSubmitHooks::CommandBuffers {
                pre: None,
                post: None,
            },
            offscreen_cfg,
            |host, panels, (tex, fmt, size)| {
                let req = DmabufBlitRequest {
                    source: CaptureSourceSurface::from_wgpu(tex, fmt, size),
                    crop,
                    dst_buffer_id,
                    dst: *dst,
                    contents: CaptureTargetContents::Discard,
                    hdr_tonemap: tonemap,
                };
                let encoded = host
                    .dmabuf_capture_blitter
                    .encode_dmabuf_blit(panels.context(), &req)?;
                let sub =
                    submit_dmabuf_blit_async(panels.context(), explicit_sync, encoded, Vec::new())?;
                Ok((sub, false))
            },
        )
    }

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

    pub(crate) fn poll_shm_capture_ready<R>(
        &mut self,
        panel_host: &MemfdPanelHost,
        on_ready: impl FnOnce(MappedCaptureFrame<'_>) -> R,
    ) -> Result<Option<R>, GpuError> {
        self.shm_capture_readback
            .try_poll_ready_with(panel_host.context(), on_ready)
    }

    pub(crate) fn start_shm_capture_async(
        &mut self,
        request: CaptureRequest<'_>,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        if self.shm_capture_readback.idle_slot_count() == 0 {
            return Ok(None);
        }
        let crop = request.target.crop;
        let tonemap = request.tonemap_params();
        let spec = request.target.spec;
        if !request.should_bypass_sdr_window()
            && let Some(src) = request.readback_source()
        {
            return self
                .encode_shm_async_from_source(request.panel_host, src, (crop, tonemap))
                .map(Some);
        }
        if !request.should_bypass_sdr_window()
            && let Some(action) = request
                .cursor_overlay_source(self.ssd_hover.cursor_icon())
                .map(|(_, action)| action)
            && let Some(src) = request.rendered_output
        {
            let shm_req = ShmAsyncCaptureRequest {
                crop,
                tonemap,
                spec,
            };
            if let Some(ticket) = self.try_encode_shm_async_cursor_reuse(
                request.state,
                request.panel_host,
                src,
                shm_req,
                action,
            )? {
                return Ok(Some(ticket));
            }
        }
        let encoding = if request.should_bypass_sdr_window() {
            OutputTargetEncoding::SdrDirectBypass
        } else {
            OutputTargetEncoding::SdrSrgb
        };
        let hooks = StageBSubmitHooks::CommandBuffers {
            pre: None,
            post: None,
        };
        self.with_offscreen_capture(
            request,
            hooks,
            (wgpu::TextureFormat::Rgba8Unorm, encoding),
            |host, panels, src| host.encode_shm_async_from_source(panels, src, (crop, None)),
        )
        .map(Some)
    }

    fn encode_shm_async_from_source(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        args: (CaptureCropRect, Option<HdrCaptureTonemapParams>),
    ) -> Result<CaptureSlotTicket, GpuError> {
        let (crop, tonemap) = args;
        let ctx = panel_host.context();
        if src.1 == wgpu::TextureFormat::Rgba16Float {
            let dst_info = fourcc_to_client_format(DRM_FORMAT_ABGR8888).ok_or_else(|| {
                GpuError::DmabufImport("AB24 missing from format table".to_owned())
            })?;
            let dst_target = self.take_or_create_capture_target_for_format(
                ctx,
                crop.width,
                crop.height,
                wgpu::TextureFormat::Rgba8Unorm,
            )?;
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-shm-capture-hdr-to-sdr"),
                    });
            let full_crop = CaptureCropRect::full(crop.width, crop.height);
            let res = self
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
                    self.shm_capture_readback.encode_copy(
                        ctx,
                        &mut encoder,
                        &dst_target.texture,
                        dst_target.format,
                        (crop.width, crop.height),
                        full_crop,
                    )
                });
            self.return_capture_target(dst_target);
            let ticket = res?;
            let _submission = ctx.queue().submit([encoder.finish()]);
            self.shm_capture_readback.begin_map(ticket);
            return Ok(ticket);
        }

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-shm-capture-async-copy"),
            });
        let ticket =
            self.shm_capture_readback
                .encode_copy(ctx, &mut encoder, src.0, src.1, src.2, crop)?;
        let _submission = ctx.queue().submit([encoder.finish()]);
        self.shm_capture_readback.begin_map(ticket);
        Ok(ticket)
    }

    fn upload_software_cursor_for_viewport(
        &mut self,
        ctx: &kylver_gpu::VulkanHostContext,
        state: &KylverState,
        scene_scale: f32,
    ) -> Result<(u32, u32, i32, i32), GpuError> {
        let icon = resolve_frame_software_cursor_icon(state, self.ssd_hover.cursor_icon());
        self.ensure_software_cursor_uploaded(ctx, state, (icon, scale_to_scale_120(scene_scale)))
    }

    fn encode_software_cursor_overlay(
        &mut self,
        state: &KylverState,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        req: ShmAsyncCaptureRequest,
    ) -> Result<CaptureSlotTicket, GpuError> {
        let ctx = panel_host.context();
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let vp = OutputSceneViewport::resolve(state, req.spec, max_dim);
        let metrics = self.upload_software_cursor_for_viewport(ctx, state, vp.scene_scale)?;
        self.encode_shm_async_with_cursor_overlay(
            state,
            panel_host,
            src,
            req,
            CursorOverlaySpec::Software { metrics },
        )
    }

    fn try_encode_shm_async_cursor_reuse(
        &mut self,
        state: &mut KylverState,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        req: ShmAsyncCaptureRequest,
        action: CursorReuseAction,
    ) -> Result<Option<CaptureSlotTicket>, GpuError> {
        match action {
            CursorReuseAction::DirectReuse => self
                .encode_shm_async_from_source(panel_host, src, (req.crop, req.tonemap))
                .map(Some),
            CursorReuseAction::OverlaySoftwareCursor => self
                .encode_software_cursor_overlay(state, panel_host, src, req)
                .map(Some),
            CursorReuseAction::OverlaySurfaceCursor => {
                let cursor_surface = match &state.cursor_status {
                    CursorImageStatus::Surface(surface) if surface.alive() => surface.clone(),
                    _ => return Ok(None),
                };
                let synced = self.sync_surface_roots(
                    panel_host.context(),
                    state,
                    std::iter::once(&cursor_surface),
                );
                if !synced.active_dmabuf_ids.is_empty() {
                    return Ok(None);
                }
                self.encode_shm_async_with_cursor_overlay(
                    state,
                    panel_host,
                    src,
                    req,
                    CursorOverlaySpec::Surface {
                        surface: &cursor_surface,
                        synced: &synced,
                    },
                )
                .map(Some)
            }
            CursorReuseAction::FallbackOffscreen => Ok(None),
        }
    }

    fn copy_or_blit_capture_source(
        &mut self,
        ctx: &kylver_gpu::VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        src: CaptureTexture<'_>,
        dst_texture: &wgpu::Texture,
        req: ShmAsyncCaptureRequest,
    ) -> Result<(), GpuError> {
        let direct_copy = matches!(
            src.1,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
        );
        if direct_copy {
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: src.0,
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: req.crop.x,
                        y: req.crop.y,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: dst_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: req.crop.width,
                    height: req.crop.height,
                    depth_or_array_layers: 1,
                },
            );
            return Ok(());
        }
        let dst_info = fourcc_to_client_format(DRM_FORMAT_ABGR8888)
            .ok_or_else(|| GpuError::DmabufImport("AB24 missing from format table".to_owned()))?;
        self.dmabuf_capture_blitter
            .encode_blit_to_texture(
                ctx,
                encoder,
                src.0,
                src.1,
                src.2,
                req.crop,
                dst_texture,
                dst_info,
                req.tonemap,
            )
            .map(|_| ())
    }

    fn cursor_overlay_frame_coords(
        state: &KylverState,
        vp: &OutputSceneViewport,
        crop: CaptureCropRect,
    ) -> ([f32; 2], Point<f64, Logical>) {
        let local_ptr = vp.local_pointer(state.pointer_location);
        let is_full_frame =
            crop.x == 0 && crop.y == 0 && (crop.width, crop.height) == vp.scene_phys_size;
        if is_full_frame {
            return (vp.src_logical_size, local_ptr);
        }
        let scale = vp.scene_scale.max(0.5);
        (
            [crop.width as f32 / scale, crop.height as f32 / scale],
            Point::from((
                local_ptr.x - f64::from(crop.x as f32 / scale),
                local_ptr.y - f64::from(crop.y as f32 / scale),
            )),
        )
    }

    fn push_surface_cursor_items(
        items: &mut Vec<SceneItem<'_>>,
        state: &KylverState,
        target: (OutputRenderTargetSpec, Point<f64, Logical>),
        overlay: (&WlSurface, &SyncedSurfaceBuffers),
    ) -> bool {
        let (spec, cursor_pt) = target;
        let (surface, synced) = overlay;
        if synced.surfaces.is_empty() {
            return false;
        }
        // The cursor overlay pass draws into an already tone-mapped SDR Rgba8Unorm/Bgra8Unorm
        // target, so bypass the HDR scene pipeline even when the output itself is HDR.
        let mut sdr_spec = spec;
        sdr_spec.target_encoding = OutputTargetEncoding::SdrDirectBypass;
        sdr_spec.hdr_swap_rb = false;
        let hdr_ctx = OutputHdrFrameState::resolve(state, sdr_spec, true);
        let hotspot = with_states(surface, |states| {
            states
                .data_map
                .get::<CursorImageSurfaceData>()
                .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
                .unwrap_or_default()
        });
        let origin = (
            cursor_pt.x.round() as i32 - hotspot.x,
            cursor_pt.y.round() as i32 - hotspot.y,
        );
        let before = items.len();
        push_surface_tree_items_with_hdr(
            items,
            surface,
            (origin, 1.0),
            synced,
            (&hdr_ctx, state, None),
        );
        items.len() > before
    }

    fn encode_cursor_overlay_pass(
        &mut self,
        state: &KylverState,
        panel_host: &MemfdPanelHost,
        encoder: &mut wgpu::CommandEncoder,
        dst_target: &super::PooledRenderTarget,
        req: ShmAsyncCaptureRequest,
        overlay: CursorOverlaySpec<'_>,
    ) -> Result<(), GpuError> {
        let ctx = panel_host.context();
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let vp = OutputSceneViewport::resolve(state, req.spec, max_dim);
        let (logical_size, cursor_pt) = Self::cursor_overlay_frame_coords(state, &vp, req.crop);
        let mut items = Vec::with_capacity(1);
        let use_single_pixel = match overlay {
            CursorOverlaySpec::Software {
                metrics: (cw, ch, hx, hy),
            } => {
                push_software_cursor_item(&mut items, cursor_pt, (cw, ch), (hx, hy));
                false
            }
            CursorOverlaySpec::Surface { surface, synced } => {
                let emitted = Self::push_surface_cursor_items(
                    &mut items,
                    state,
                    (req.spec, cursor_pt),
                    (surface, synced),
                );
                if !emitted {
                    let (cw, ch, hx, hy) =
                        self.upload_software_cursor_for_viewport(ctx, state, vp.scene_scale)?;
                    push_software_cursor_item(&mut items, cursor_pt, (cw, ch), (hx, hy));
                }
                emitted
            }
        };
        let frame = SceneFrame {
            output_width: req.crop.width,
            output_height: req.crop.height,
            logical_size,
            output_scale: vp.scene_scale,
            output_transform: vp.scene_transform,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            hdr_chrome: None,
            items: &items,
        };
        let mut resources = SceneResources {
            dmabufs: None,
            shm: Some(&self.shm_cache),
            single_pixel: use_single_pixel.then_some(&self.single_pixel_cache),
            panels: None,
            external_views: &[],
            backdrop_blur: None,
            ssd_atlas: None,
        };
        self.compositor.begin_frame();
        self.compositor.encode_pass(
            ctx,
            encoder,
            &dst_target.view,
            dst_target.format,
            &frame,
            &mut resources,
            SceneLoadOp::Load,
        )
    }

    fn encode_shm_async_with_cursor_overlay(
        &mut self,
        state: &KylverState,
        panel_host: &MemfdPanelHost,
        src: CaptureTexture<'_>,
        req: ShmAsyncCaptureRequest,
        overlay: CursorOverlaySpec<'_>,
    ) -> Result<CaptureSlotTicket, GpuError> {
        let ctx = panel_host.context();
        let dst_format = match src.1 {
            wgpu::TextureFormat::Bgra8Unorm => wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
            _ => wgpu::TextureFormat::Rgba8Unorm,
        };
        let dst_target = self.take_or_create_capture_target_for_format(
            ctx,
            req.crop.width,
            req.crop.height,
            dst_format,
        )?;
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-shm-capture-cursor-overlay"),
            });
        let full_crop = CaptureCropRect::full(req.crop.width, req.crop.height);
        let ticket_res = self
            .copy_or_blit_capture_source(ctx, &mut encoder, src, &dst_target.texture, req)
            .and_then(|()| {
                self.encode_cursor_overlay_pass(
                    state,
                    panel_host,
                    &mut encoder,
                    &dst_target,
                    req,
                    overlay,
                )
            })
            .and_then(|()| {
                self.shm_capture_readback.encode_copy(
                    ctx,
                    &mut encoder,
                    &dst_target.texture,
                    dst_target.format,
                    (req.crop.width, req.crop.height),
                    full_crop,
                )
            });
        self.return_capture_target(dst_target);
        let ticket = ticket_res?;
        let _submission = ctx.queue().submit([encoder.finish()]);
        self.shm_capture_readback.begin_map(ticket);
        Ok(ticket)
    }
}

const fn dmabuf_offscreen_config(
    is_hdr_dst: bool,
    bypass_sdr_window: bool,
) -> (wgpu::TextureFormat, OutputTargetEncoding) {
    if is_hdr_dst {
        (
            wgpu::TextureFormat::Rgba16Float,
            OutputTargetEncoding::HdrLinearBt2020,
        )
    } else if bypass_sdr_window {
        (
            wgpu::TextureFormat::Rgba8Unorm,
            OutputTargetEncoding::SdrDirectBypass,
        )
    } else {
        (
            wgpu::TextureFormat::Rgba8Unorm,
            OutputTargetEncoding::SdrSrgb,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evict_client_buffers_runs_dmabuf_capture_blitter_eviction_hook() {
        let Ok(ctx) = kylver_gpu::VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene =
            crate::backend::scene::StageBSceneHost::new(panel_host.context()).expect("scene host");
        let id = ClientBufferId(9001);
        assert_eq!(scene.dmabuf_capture_blitter.cache_stats().len, 0);
        scene.evict_client_buffers(&[id]);
        assert_eq!(scene.dmabuf_capture_blitter.cache_stats().len, 0);
    }
}
