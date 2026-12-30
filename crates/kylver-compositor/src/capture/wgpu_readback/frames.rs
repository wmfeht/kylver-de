// SPDX-License-Identifier: MIT

use super::super::{
    ScreencopyFrameSpec, output_render_target_spec, screencopy_dmabuf_flags_supported,
};
use super::{WgpuCaptureCtx, clamp_region_to_crop};
use crate::backend::scene::{
    OutputRenderTargetSpec, SceneCaptureTarget, StageBRenderOptions, output_id_is_hdr,
};
use kylver_gpu::{
    CaptureCropRect, DmabufPlaneDesc, MAX_DMABUF_PLANES, ScanoutDmabufDesc,
    is_hdr_capture_dmabuf_fourcc, is_supported_capture_dmabuf_fourcc,
};
use smithay::{
    backend::allocator::{Buffer as AllocatorBuffer, dmabuf::Dmabuf},
    reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    wayland::dmabuf::get_dmabuf,
};
use tracing::{debug, warn};

impl WgpuCaptureCtx<'_> {
    pub(super) fn copy_frame(&mut self, spec: &ScreencopyFrameSpec, buffer: &WlBuffer) {
        let Some(target_spec) = self.live_target(spec) else {
            return;
        };
        let (target_w, target_h) = target_spec.physical_size;
        let crop = clamp_region_to_crop(spec.region, target_w, target_h);
        let opts = StageBRenderOptions {
            include_cursor: spec.overlay_cursor,
            exclude_capture_ui: true,
            only_window: None,
            target_source_key: None,
        };

        let target = SceneCaptureTarget {
            spec: target_spec,
            crop,
            options: opts,
        };
        match get_dmabuf(buffer) {
            Ok(dmabuf) => self.copy_dmabuf(spec, target, buffer, dmabuf),
            Err(_) => self.copy_shm(spec, target, buffer),
        }
    }

    fn live_target(&self, spec: &ScreencopyFrameSpec) -> Option<OutputRenderTargetSpec> {
        let state = &self.state;
        let Some(target_spec) = state
            .outputs
            .get(spec.target_output_id)
            .filter(|out| out.is_independent())
            .map(output_render_target_spec)
        else {
            debug!(
                output = %spec.target_output_name,
                "failing zwlr_screencopy frame: target wl_output is no longer active"
            );
            spec.resource.failed();
            return None;
        };

        let (target_w, target_h) = target_spec.physical_size;
        if (target_w, target_h) != spec.output_size
            || target_spec.transform != spec.output_transform
        {
            debug!(
                output = %spec.target_output_name,
                expected_size = ?spec.output_size,
                actual_size = ?(target_w, target_h),
                expected_transform = ?spec.output_transform,
                actual_transform = ?target_spec.transform,
                "failing zwlr_screencopy frame: target output geometry or transform changed before copy"
            );
            spec.resource.failed();
            return None;
        }

        Some(target_spec)
    }

    fn copy_shm(
        &mut self,
        spec: &ScreencopyFrameSpec,
        target: SceneCaptureTarget,
        buffer: &WlBuffer,
    ) {
        let (scene, request) = self.capture_request(target);
        match scene.capture_region_sync_for_output(request) {
            Ok(result) => spec.fulfill_shm(buffer, &result),
            Err(err) => {
                warn!(
                    output = %spec.target_output_name,
                    error = %err,
                    "zwlr_screencopy wgpu wl_shm capture failed"
                );
                spec.resource.failed();
            }
        }
    }

    fn copy_dmabuf(
        &mut self,
        spec: &ScreencopyFrameSpec,
        target: SceneCaptureTarget,
        buffer: &WlBuffer,
        dmabuf: &Dmabuf,
    ) {
        let crop = target.crop;
        let output_is_hdr = output_id_is_hdr(self.state, spec.target_output_id);
        let Some(planes) = validated_planes(self.state, spec, dmabuf, crop, output_is_hdr) else {
            spec.resource.failed();
            return;
        };
        let dst_buffer_id = self.state.client_buffer_id(buffer);
        let fmt = dmabuf.format();
        let dst_desc = ScanoutDmabufDesc {
            width: crop.width,
            height: crop.height,
            fourcc: fmt.code as u32,
            modifier: u64::from(fmt.modifier),
            planes: &planes,
        };

        let (scene, request) = self.capture_request(target);
        match scene.capture_dmabuf_for_output_with_id(request, &dst_desc, Some(dst_buffer_id)) {
            Ok(_report) => spec.ready(crop.width, crop.height),
            Err(err) => {
                warn!(
                    output = %spec.target_output_name,
                    error = %err,
                    "zwlr_screencopy zero-copy DMA-BUF blit failed"
                );
                spec.resource.failed();
            }
        }
    }
}

pub(in crate::capture) fn is_screencopy_dmabuf_fourcc_allowed(
    state: &crate::state::KylverState,
    fourcc: u32,
    modifier: u64,
    output_is_hdr: bool,
) -> bool {
    if !is_supported_capture_dmabuf_fourcc(fourcc) {
        return false;
    }
    if !output_is_hdr && is_hdr_capture_dmabuf_fourcc(fourcc) {
        return false;
    }
    state.capture_dmabuf_formats().iter().any(|entry| {
        entry.fourcc == fourcc
            && (entry.modifiers.is_empty() || entry.modifiers.contains(&modifier))
    })
}

fn validated_planes<'a>(
    state: &crate::state::KylverState,
    spec: &ScreencopyFrameSpec,
    dmabuf: &'a Dmabuf,
    crop: CaptureCropRect,
    output_is_hdr: bool,
) -> Option<Vec<DmabufPlaneDesc<'a>>> {
    if !screencopy_dmabuf_flags_supported(dmabuf) {
        warn!(
            output = %spec.target_output_name,
            y_inverted = dmabuf.y_inverted(),
            "failing zwlr_screencopy DMA-BUF frame: unsupported Y_INVERT DMA-BUF flag"
        );

        return None;
    }
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    if !is_screencopy_dmabuf_fourcc_allowed(state, fourcc, modifier, output_is_hdr) {
        warn!(
            output = %spec.target_output_name,
            fourcc = format_args!("{fourcc:#010x}"),
            output_is_hdr,
            "failing zwlr_screencopy DMA-BUF frame: unsupported FourCC or HDR format on SDR output"
        );
        return None;
    }
    let buf_w = u32::try_from(dmabuf.size().w).ok()?;
    let buf_h = u32::try_from(dmabuf.size().h).ok()?;
    if buf_w != crop.width || buf_h != crop.height {
        warn!(
            output = %spec.target_output_name,
            buf_w,
            buf_h,
            expected_w = crop.width,
            expected_h = crop.height,
            "failing zwlr_screencopy DMA-BUF frame: buffer size mismatch"
        );

        return None;
    }
    let num_planes = dmabuf.num_planes();
    if num_planes == 0 || num_planes > MAX_DMABUF_PLANES {
        warn!(
            output = %spec.target_output_name,
            num_planes,
            "failing zwlr_screencopy DMA-BUF frame: unsupported plane count"
        );

        return None;
    }
    let mut planes = Vec::with_capacity(num_planes);
    for ((fd, offset), stride) in dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()) {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }

    (planes.len() == num_planes).then_some(planes)
}
