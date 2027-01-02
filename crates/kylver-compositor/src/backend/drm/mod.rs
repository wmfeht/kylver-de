// SPDX-License-Identifier: MIT

use std::time::Duration;

use smithay::backend::allocator::Fourcc;

use crate::CompositorConfig;

mod buffers;
mod connectors;
mod cross_gpu;
mod cross_gpu_probe;
mod cross_gpu_submit;
mod cross_gpu_zero_copy;
mod cursor_hw;
mod cursor_pack;
mod cursor_plan;
mod cursor_sync;
mod direct_scanout;
mod direct_scanout_tap;
mod display_batch;
mod dmabuf_feedback_sync;
mod dpms_lid;
mod event_loop;
mod explicit_sync;
mod foreign_surface_sync;
mod formats;
mod frame_callbacks;
mod gamma;
mod gpu_discovery;
mod gpu_hotplug;
mod gpu_lifecycle;
mod gpu_state;
mod gpu_telemetry;
mod hdr;
mod implicit_sync;
mod input;
mod modes;
mod output_changes;
mod outputs_attach;
mod outputs_multi_gpu;
mod outputs_reconcile;
mod planes;
pub(super) mod receipts;
mod render;
mod render_composited;
mod render_cpu;
mod runtime;
#[cfg(test)]
pub(crate) use runtime::{DeferredGpuPin, DeferredGpuPinReleaser};
mod scanout_eval;
mod session_events;
mod startup;
mod startup_outputs;
mod transforms;
mod vrr;

#[cfg(test)]
mod tests;

const MAX_CLIENT_FB_CACHE_ENTRIES: usize = 32;

const CPU_DUMB_SLOT_COUNT: usize = 3;

const PANEL_RENDERER_IDLE_RECLAIM_FRAMES: u64 = 120;

const DRM_EBUSY_RETRY_DELAY: Duration = Duration::from_millis(2);

const PREFERRED_SCANOUT_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

const PREFERRED_HDR_SCANOUT_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xbgr2101010,
    Fourcc::Abgr2101010,
    Fourcc::Xrgb2101010,
    Fourcc::Argb2101010,
];

pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    let mut bundle = startup::initialize_drm_session(config)?;
    let loop_result = event_loop::run_drm_event_loop(&mut bundle);
    startup::teardown_drm_session(bundle);
    loop_result
}

#[cfg(test)]
pub(crate) fn cursor_sync_suppresses_hw_cursor_for_test(
    state: &crate::state::KylverState,
    output_id: kylver_core::OutputId,
    hdr_enabled: bool,
) -> bool {
    cursor_sync::should_suppress_hw_cursor_for_calibration(state, output_id, hdr_enabled)
}

#[cfg(test)]
pub(crate) fn scanout_override_for_calibration_for_test(
    state: &crate::state::KylverState,
    output_id: kylver_core::OutputId,
    hdr_enabled: bool,
) -> bool {
    runtime::has_calibration_shader_override(state, output_id, hdr_enabled)
}
