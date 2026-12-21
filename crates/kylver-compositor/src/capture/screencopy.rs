// SPDX-License-Identifier: MIT

//! Validate and advertise frames, then deliver buffers once per live resource.

use super::{
    CaptureManager, KylverState, OutputId, ScreencopyFrameId, ScreencopyFrameSpec,
    output_render_target_spec, region::OutputMapping, write_rgba_to_shm_argb8888,
};
use crate::{backend::scene::OutputRenderTargetSpec, output_registry::ManagedOutput};
use kylver_gpu::{
    CaptureReadbackResult, DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888, is_hdr_capture_dmabuf_fourcc,
};
use smithay::{
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::{
            self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1,
        },
        wayland_server::{
            Resource,
            protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_shm},
        },
    },
    utils::{Clock, Monotonic},
};
use std::time::Duration;
use tracing::{debug, warn};

pub(super) struct FrameRequest {
    pub(super) output: WlOutput,
    pub(super) overlay_cursor: bool,
    pub(super) requested_region: Option<[i32; 4]>,
}

impl FrameRequest {
    pub(super) fn register(
        self,
        state: &mut KylverState,
        id: ScreencopyFrameId,
        frame_res: ZwlrScreencopyFrameV1,
    ) {
        let Self {
            output,
            overlay_cursor,
            requested_region,
        } = self;
        if state.capture_blocked() {
            debug!("rejecting zwlr_screencopy_v1 request while desktop content is protected");
            frame_res.failed();
            return;
        }

        let Some(managed) = state
            .outputs
            .output_by_resource(&output)
            .filter(|out| out.is_independent())
        else {
            debug!("rejecting zwlr_screencopy_v1 request: wl_output is inactive or unknown");
            frame_res.failed();
            return;
        };

        let target_spec = output_render_target_spec(managed);
        let target_output_id = managed.id;
        let target_output_name = managed.info.name.clone();
        let output_size = target_spec.physical_size;

        let output_transform = target_spec.transform;

        let Some(region) = resolve_region(requested_region, managed, &target_spec) else {
            frame_res.failed();
            return;
        };
        let frame = ScreencopyFrameSpec {
            resource: frame_res,
            target_output_id,
            target_output_name,
            output_size,
            output_transform,
            region,
            overlay_cursor,
            pending_buffer: None,
            with_damage: false,
        };
        if frame.advertise(state) {
            state.capture.screencopy_frames.insert(id, frame);
        }
    }
}

/// Maps an output-local logical region to physical pixels, or uses the entire output if omitted.
/// Rejects negative origins, non-positive extents and regions outside the logical bounds.
fn resolve_region(
    request: Option<[i32; 4]>,
    managed: &ManagedOutput,
    target: &OutputRenderTargetSpec,
) -> Option<[i32; 4]> {
    let logical_size = managed.logical_size();
    let output_size = target.physical_size;
    let Some(logical_region) = request else {
        return Some([
            0,
            0,
            i32::try_from(output_size.0).ok()?,
            i32::try_from(output_size.1).ok()?,
        ]);
    };
    let output_transform = target.transform;
    let mapping = OutputMapping {
        logical_size,
        physical_size: output_size,
        scale: target.scale,
        transform: output_transform,
    };
    let region = mapping.map_region(logical_region);
    if region.is_none() {
        let [x, y, width, height] = logical_region;
        debug!(
            output = %managed.info.name,
            x,
            y,
            width,
            height,
            ?logical_size,
            ?output_transform,
            "rejecting zwlr_screencopy_v1 request: region is invalid or out of bounds"
        );
    }
    region
}

impl ScreencopyFrameSpec {
    fn advertise(&self, state: &KylverState) -> bool {
        let frame_res = &self.resource;
        let region = self.region;
        let width = u32::try_from(region[2].max(1)).unwrap_or(1);
        let height = u32::try_from(region[3].max(1)).unwrap_or(1);
        let Some(stride) = width.checked_mul(4) else {
            debug!(
                output = %self.target_output_name,
                width,
                "rejecting zwlr_screencopy_v1 request: stride overflow"
            );
            frame_res.failed();
            return false;
        };

        frame_res.buffer(wl_shm::Format::Argb8888, width, height, stride);
        if frame_res.version() >= 3 {
            let output_is_hdr =
                crate::backend::scene::output_id_is_hdr(state, self.target_output_id);
            for fmt in state.capture_dmabuf_formats() {
                let sdr_ok = matches!(fmt.fourcc, DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888);
                let hdr_ok = output_is_hdr && is_hdr_capture_dmabuf_fourcc(fmt.fourcc);
                if sdr_ok || hdr_ok {
                    frame_res.linux_dmabuf(fmt.fourcc, width, height);
                }
            }
            frame_res.buffer_done();
        }

        true
    }

    pub(super) fn fulfill_shm(&self, buffer: &WlBuffer, frame: &CaptureReadbackResult) {
        match write_rgba_to_shm_argb8888(buffer, &frame.rgba, frame.width, frame.height) {
            Ok(()) => self.ready(frame.width, frame.height),
            Err(err) => {
                warn!(error = %err, "failed to copy captured pixels into zwlr_screencopy wl_shm buffer");
                self.resource.failed();
            }
        }
    }

    pub(super) fn ready(&self, width: u32, height: u32) {
        let resource = &self.resource;
        resource.flags(ScreencopyFlags::empty());
        if self.with_damage && resource.version() >= 2 {
            resource.damage(0, 0, width, height);
        }
        let (tv_sec_hi, tv_sec_lo, tv_nsec) = monotonic_timestamp_parts();
        resource.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
    }
}

fn monotonic_timestamp_parts() -> (u32, u32, u32) {
    let now = Duration::from(Clock::<Monotonic>::new().now());
    let secs = now.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xffff_ffff) as u32;
    let tv_nsec = now.subsec_nanos();
    (tv_sec_hi, tv_sec_lo, tv_nsec)
}

/// Returns `true` when `dmabuf` has compatible orientation/layout flags for top-down zero-copy
/// `zwlr_screencopy_v1` blits.
///
/// Smithay 0.7 exposes `DmabufFlags::Y_INVERT` via [`smithay::backend::allocator::dmabuf::Dmabuf::y_inverted`]
/// (other `DmabufInternal::flags` bits are crate-private in smithay 0.7). Because
/// [`kylver_gpu::DmabufCaptureBlitter`] writes top-down frames and signals
/// `ScreencopyFlags::empty()`, Y-inverted destination buffers are rejected cleanly.
#[must_use]
pub(crate) fn screencopy_dmabuf_flags_supported(
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
) -> bool {
    !dmabuf.y_inverted()
}

impl CaptureManager {
    pub(super) fn allocate_screencopy_id(&mut self) -> ScreencopyFrameId {
        let id = ScreencopyFrameId(self.next_screencopy_id);
        self.next_screencopy_id = self.next_screencopy_id.saturating_add(1);
        id
    }

    pub(super) fn for_each_ready_frame(
        &mut self,
        accept: impl Fn(OutputId) -> bool,
        mut process: impl FnMut(&ScreencopyFrameSpec, &WlBuffer),
    ) {
        let ready_ids: Vec<_> = self
            .screencopy_frames
            .iter()
            .filter_map(|(&id, spec)| {
                (spec.pending_buffer.is_some() && accept(spec.target_output_id)).then_some(id)
            })
            .collect();
        for id in ready_ids {
            let Some(mut spec) = self.screencopy_frames.remove(&id) else {
                continue;
            };
            let Some(buffer) = spec.pending_buffer.take() else {
                continue;
            };
            if !spec.resource.is_alive() {
                continue;
            }

            process(&spec, &buffer);
        }
    }
}

impl KylverState {
    pub(super) fn queue_screencopy(
        &mut self,
        id: &ScreencopyFrameId,
        resource: &ZwlrScreencopyFrameV1,
        copy: (WlBuffer, bool),
    ) {
        let (buffer, with_damage) = copy;
        if self.capture_blocked() {
            self.capture.screencopy_frames.remove(id);
            resource.failed();
            return;
        }
        let Some(spec) = self.capture.screencopy_frames.get_mut(id) else {
            resource.failed();
            return;
        };
        if spec.pending_buffer.is_some() {
            self.capture.screencopy_frames.remove(id);
            resource.post_error(
                zwlr_screencopy_frame_v1::Error::AlreadyUsed,
                "copy has already been requested on this screencopy frame",
            );
            return;
        }
        spec.pending_buffer = Some(buffer);

        spec.with_damage = with_damage;
        self.needs_redraw = true;
    }
}
