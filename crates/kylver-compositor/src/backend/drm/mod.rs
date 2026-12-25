// SPDX-License-Identifier: MIT

//! Stage B bare-metal Linux TTY backend using Smithay DRM/KMS, GBM, Vulkan/`wgpu`
//! (`ScanoutSwapchain` + `StageBSceneHost`), zero-copy Direct Scanout, `libseat`, `udev`, and
//! `libinput`.
//!
//! This module is 100% safe Rust (zero `unsafe`). All Vulkan external-memory DMA-BUF scanout
//! import and explicit-sync `unsafe` operations are quarantined inside `kylver-gpu`.
//!
//! Launches directly from a Linux virtual terminal (`Ctrl+Alt+F2`), supports native monitor modes
//! and refresh rates, advertises Vulkan-driven `zwp_linux_dmabuf_v1` (with KMS `SCANOUT` tranche
//! hints) and `wp_linux_drm_syncobj_manager_v1`, bypasses 100% of GPU compositing during Direct
//! Scanout for unobstructed fullscreen clients, falls back cleanly in one frame when overlays
//! appear, supports software-Vulkan (`llvmpipe`) KMS dumb-buffer fallback, and handles
//! `Ctrl+Alt+F1..F12` VT switching, `libseat` pause/resume, and `GPU_LOST` recovery.

use std::time::Duration;

use smithay::backend::allocator::Fourcc;

use crate::CompositorConfig;

mod buffers;
mod connectors;
mod cursor_hw;
mod cursor_plan;
mod cursor_sync;
mod direct_scanout;
mod dpms_lid;
mod event_loop;
mod explicit_sync;
mod formats;
mod frame_callbacks;
mod gamma;
mod hdr;
mod input;
mod modes;
mod output_changes;
mod outputs_reconcile;
mod planes;
pub(super) mod receipts;
mod render;
mod render_composited;
mod render_cpu;
mod runtime;
mod scanout_eval;
mod session_events;
mod startup;
mod transforms;
mod vrr;

#[cfg(test)]
mod tests;

/// Maximum number of client DMA-BUF framebuffers cached for zero-copy Direct Scanout.
const MAX_CLIENT_FB_CACHE_ENTRIES: usize = 32;

/// Number of KMS dumb buffers allocated for the software-Vulkan CPU fallback ring.
const CPU_DUMB_SLOT_COUNT: usize = 3;

/// Number of rendered frames before an idle panel's Rune `Renderer` is returned to the shared pool.
const PANEL_RENDERER_IDLE_RECLAIM_FRAMES: u64 = 120;

/// Short backoff before retrying a DRM commit after a transient kernel `EBUSY` response (for
/// example while an earlier non-blocking cursor-plane-only commit is finishing on the CRTC).
const DRM_EBUSY_RETRY_DELAY: Duration = Duration::from_millis(2);

/// Preferred SDR scanout FourCCs in priority order for GBM swapchain allocation.
const PREFERRED_SCANOUT_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

/// Preferred 10-bit integer HDR PQ scanout FourCCs in priority order (FP16 excluded in v1).
///
/// Prefers native `Rgb10a2Unorm` channel order (`XB30`/`AB30`) before `XR30`/`AR30` fallback.
const PREFERRED_HDR_SCANOUT_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xbgr2101010,
    Fourcc::Abgr2101010,
    Fourcc::Xrgb2101010,
    Fourcc::Argb2101010,
];

/// Launches the bare-metal Linux DRM/KMS compositor backend.
///
/// # Errors
/// Returns an error if libseat/DRM/GBM/Vulkan initialization, Wayland socket binding, output
/// discovery, or the main `calloop` event loop fails.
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
