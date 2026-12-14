//! Revalidate each output before copying to a client SHM or DMA-BUF destination.

use super::super::{
    ScreencopyFrameSpec, output_render_target_spec, screencopy_dmabuf_flags_supported,
};
use super::{WgpuCaptureCtx, clamp_region_to_crop};
use crate::backend::scene::{OutputRenderTargetSpec, StageBRenderOptions};
use kylver_gpu::{CaptureCropRect, DmabufPlaneDesc, MAX_DMABUF_PLANES, ScanoutDmabufDesc};
use smithay::{
    backend::allocator::{Buffer as AllocatorBuffer, dmabuf::Dmabuf},
    reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    wayland::dmabuf::get_dmabuf,
};
use tracing::{debug, warn};

struct FrameTarget<'a> {
    spec: &'a ScreencopyFrameSpec,
    target_spec: OutputRenderTargetSpec,
    crop: CaptureCropRect,
    opts: StageBRenderOptions,
}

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

        let target = FrameTarget {
            spec,
            target_spec,
            crop,
            opts,
        };
        match get_dmabuf(buffer) {
            Ok(dmabuf) => self.copy_dmabuf(target, dmabuf),
            Err(_) => self.copy_shm(target, buffer),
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

    fn copy_shm(&mut self, target: FrameTarget<'_>, buffer: &WlBuffer) {
        let FrameTarget {
            spec,
            target_spec,
            crop,
            opts,
        } = target;
        match self.scene.capture_region_sync_for_output(
            self.state,
            self.panel_host,
            self.rendered_output,
            self.rendered_output_id,
            target_spec,
            crop,
            opts,
            self.include_software_cursor,
        ) {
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

    fn copy_dmabuf(&mut self, target: FrameTarget<'_>, dmabuf: &Dmabuf) {
        let FrameTarget {
            spec,
            target_spec,
            crop,
            opts,
        } = target;
        let Some(planes) = validated_planes(spec, dmabuf, crop) else {
            spec.resource.failed();
            return;
        };
        let fmt = dmabuf.format();
        let dst_desc = ScanoutDmabufDesc {
            width: crop.width,
            height: crop.height,
            fourcc: fmt.code as u32,
            modifier: u64::from(fmt.modifier),
            planes: &planes,
        };

        match self.scene.capture_dmabuf_for_output(
            self.state,
            self.panel_host,
            self.rendered_output,
            self.rendered_output_id,
            target_spec,
            crop,
            opts,
            self.include_software_cursor,
            &dst_desc,
        ) {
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

fn validated_planes<'a>(
    spec: &ScreencopyFrameSpec,
    dmabuf: &'a Dmabuf,
    crop: CaptureCropRect,
) -> Option<Vec<DmabufPlaneDesc<'a>>> {
    if !screencopy_dmabuf_flags_supported(dmabuf) {
        warn!(
            output = %spec.target_output_name,
            y_inverted = dmabuf.y_inverted(),
            "failing zwlr_screencopy DMA-BUF frame: unsupported Y_INVERT DMA-BUF flag"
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
