//! Unit tests for the DRM backend modules, organized by domain.

use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};

use kylver_core::{OutputId, Rect};
use kylver_gpu::{
    ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DrmFormatModifier, DrmNodeId,
    HardwareCursorCaps, OutputTransform, OverlayPlaneCaps, ScanoutFormatModifier,
};
use kylver_protocol::ipc::VrrMode;
use smithay::{
    backend::allocator::{Fourcc, Modifier},
    input::{
        keyboard::LedState,
        pointer::{CursorIcon, CursorImageStatus},
    },
    reexports::{
        drm::control::{connector, crtc, framebuffer, plane, property},
        input::Led as LibinputLed,
        rustix::fs::makedev,
    },
    utils::{Logical, Point},
};

use super::{
    buffers::{ClientFramebufferCache, select_free_dumb_slot_index},
    connectors::{
        ConnectorCrtcCandidate, allocate_connector_crtcs, connector_is_non_desktop,
        is_non_desktop_connector_props, is_vrr_capable_connector_props,
    },
    cursor_plan::{
        AtomicCursorPlaneSpec, AtomicCursorPlaneTracker, CursorStatusClassifyInput,
        DrmCursorPlaneAtomicProps, HardwareCursorPlan, HardwareCursorSource,
        OutputCursorMotionSnapshot, PointerMotionCommitContext, PointerMotionCommitPlan,
        atomic_cursor_has_pending_update, build_atomic_cursor_plane_state, classify_cursor_status,
        cursor_plane_origin, downgrade_cursor_transform_support, is_drm_error_busy,
        is_io_error_busy, plan_hardware_cursor, plan_output_cursor_motion_commit,
        select_cursor_owner_output_iter, should_use_cursor_plane_only_commit,
        submit_drm_cursor_plane_move, sync_cursor_theme_for_generation,
    },
    cursor_sync::{CursorPackSpec, pack_rgba_to_argb8888_cursor, pointer_obstructed_above_windows},
    direct_scanout::{
        DrmAsyncFlipAttemptArgs, can_attempt_drm_async_flip, should_blacklist_async_flip_format,
    },
    dpms_lid::{
        DrmPowerKeyAction, classify_drm_power_key_action, compute_drm_wait_timeout,
        compute_locked_frame_submitted, promote_locked_frame_on_vblank, should_lock_on_vt_return,
    },
    explicit_sync::{
        collect_composited_explicit_sync_points, collect_inactive_workspace_explicit_sync_roots,
    },
    formats::{
        I915_FORMAT_MOD_4_TILED_BMG_CCS, I915_FORMAT_MOD_4_TILED_DG2_MC_CCS,
        I915_FORMAT_MOD_4_TILED_DG2_RC_CCS, I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_LNL_CCS, I915_FORMAT_MOD_4_TILED_MTL_MC_CCS,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS, I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
        I915_FORMAT_MOD_Y_TILED_CCS, I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS,
        I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS, I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
        I915_FORMAT_MOD_YF_TILED_CCS, ScanoutFormatSelection, build_overlay_plane_caps,
        drm_node_id_from_rdev, intel_drm_modifier, is_intel_ccs_modifier, negotiate_scanout_format,
    },
    frame_callbacks::{
        IdleFrameCallbackPacing, IdleFramePacingSources, drm_frame_interval,
        has_visible_pending_frame_callbacks_for_output, send_visible_frame_callbacks_for_output,
        surface_tree_has_frame_callbacks,
    },
    gamma::DrmGammaController,
    input::{
        KeyboardLedDevice, KeyboardLedTracker, classify_drm_input_wake, led_state_to_libinput_leds,
    },
    modes::{
        DrmModeCandidate, ModeTimingSpec, build_mode_summaries, compute_mode_refresh_mhz,
        resolve_mode_index_with_saved, select_best_mode_index,
    },
    output_changes::{
        DrmOutputChangeDispatchPlan, DrmOutputDispatchSlot, order_pending_output_changes,
        plan_drm_output_change_dispatch,
    },
    outputs_reconcile::{DisabledSlotReconcileAction, classify_disabled_slot_reconcile_action},
    planes::probe_plane_fb_damage_clips_prop,
    runtime::{DrmAsyncFlipIdleCbState, DrmLoopReadiness, DrmWgpuMaintenance, LateLatchTimer},
    scanout_eval::{
        MultiPlaneScanoutEvalInput, evaluate_drm_multi_plane_scanout,
        has_potential_direct_scanout_candidate_for_output,
    },
    transforms::{
        BufferHotspotTransform, LogicalPointTransform, PlaneTransformPlan,
        map_buffer_hotspot_for_transform, map_point_logical_to_physical,
        resolve_plane_transform_for_buffer,
    },
    vrr::{
        DrmVrrController, DrmVrrSurfaceOps, VrrCommitPlan, VrrEvaluationContext,
        VrrPlaneSubmitOptions, prepare_vrr_for_commit, resolve_desired_vrr,
        submit_planes_with_vrr_fallback,
    },
};
use crate::{
    backend::scene::{CURSOR_HEIGHT, CURSOR_WIDTH, default_cursor_rgba},
    cursor_theme::CursorThemeCache,
    presentation::DrmAsyncFlipCaps,
};

mod connectors_and_modes;
mod cursor_motion;
mod cursor_policy;
mod explicit_sync;
mod formats_and_buffers;
mod frame_callbacks;
mod input_and_dpms;
mod outputs_and_gamma;
mod runtime_and_scheduling;
mod scanout_and_async_flip;
mod vrr_and_pacing;
mod wayland_harness;

fn test_connector(id: u32) -> connector::Handle {
    connector::Handle::from(NonZeroU32::new(id).expect("non-zero connector"))
}

fn test_crtc(id: u32) -> crtc::Handle {
    crtc::Handle::from(NonZeroU32::new(id).expect("non-zero crtc"))
}

fn select_cursor_owner_output(
    outputs: &[(OutputId, Rect, bool, bool)],
    pointer_location: Point<f64, Logical>,
) -> Option<OutputId> {
    select_cursor_owner_output_iter(outputs.iter().copied(), pointer_location)
}

#[derive(Default)]
struct FakeGammaDrmState {
    next_blob_id: u64,
    live_blobs: std::collections::HashSet<u64>,
    created_blobs: Vec<(u64, usize)>,
    destroyed_blobs: Vec<u64>,
    set_prop_calls: Vec<(u32, u32, u64)>,
    legacy_set_gamma_calls: Vec<(u32, usize, u16)>,
    fail_set_property: bool,
    fail_legacy_set_gamma: bool,
}

struct FakeGammaDrmDevice {
    dummy_fd: std::fs::File,
    state: std::cell::RefCell<FakeGammaDrmState>,
}

impl FakeGammaDrmDevice {
    fn new() -> Self {
        Self {
            dummy_fd: std::fs::File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
            state: std::cell::RefCell::new(FakeGammaDrmState {
                next_blob_id: 200,
                ..FakeGammaDrmState::default()
            }),
        }
    }
}

impl std::os::unix::io::AsFd for FakeGammaDrmDevice {
    fn as_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
        self.dummy_fd.as_fd()
    }
}

impl smithay::reexports::drm::Device for FakeGammaDrmDevice {}

impl smithay::reexports::drm::control::Device for FakeGammaDrmDevice {
    fn set_property<T: smithay::reexports::drm::control::ResourceHandle>(
        &self,
        handle: T,
        prop: property::Handle,
        value: property::RawValue,
    ) -> std::io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.set_prop_calls.push((handle.into(), prop.into(), value));
        if st.fail_set_property {
            return Err(std::io::Error::other(
                "simulated GAMMA_LUT set_property error",
            ));
        }
        Ok(())
    }

    fn create_property_blob<T>(&self, _data: &T) -> std::io::Result<property::Value<'static>> {
        let mut st = self.state.borrow_mut();
        let id = st.next_blob_id;
        st.next_blob_id += 1;
        st.live_blobs.insert(id);
        st.created_blobs.push((id, std::mem::size_of::<T>()));
        Ok(property::Value::Blob(id))
    }

    fn destroy_property_blob(&self, blob: u64) -> std::io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.live_blobs.remove(&blob);
        st.destroyed_blobs.push(blob);
        Ok(())
    }

    fn set_gamma(
        &self,
        crtc: crtc::Handle,
        red: &[u16],
        _green: &[u16],
        _blue: &[u16],
    ) -> std::io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.legacy_set_gamma_calls
            .push((crtc.into(), red.len(), red.last().copied().unwrap_or(0)));
        if st.fail_legacy_set_gamma {
            return Err(std::io::Error::other("simulated legacy set_gamma error"));
        }
        Ok(())
    }
}

struct NamedCursorPlanQuery {
    icon: CursorIcon,
    scale_120: u32,
    pre_rotate: OutputTransform,
    available: bool,
    pointer_pos: (i32, i32),
}

fn plan_named_cursor_for_scale(
    cursor_theme: &mut CursorThemeCache,
    caps: &HardwareCursorCaps,
    query: NamedCursorPlanQuery,
) -> (HardwareCursorPlan, (u32, u32, i32, i32)) {
    let base_sprite = cursor_theme
        .get_for_scale(query.icon, query.scale_120)
        .clone();
    let sprite = if query.pre_rotate == OutputTransform::Normal {
        base_sprite
    } else {
        base_sprite.transformed(query.pre_rotate)
    };
    let spec = (
        sprite.width,
        sprite.height,
        sprite.hotspot_x,
        sprite.hotspot_y,
    );
    let source = classify_cursor_status(
        &CursorImageStatus::Named(query.icon),
        CursorStatusClassifyInput {
            force_default_cursor: false,
            pointer_locked: false,
            named_spec: Some(spec),
            surface_info: None,
        },
    );
    let plan = plan_hardware_cursor(caps, query.available, source, query.pointer_pos);
    (plan, spec)
}

struct SyntheticXcursorFrame {
    nominal: u32,
    w: u32,
    h: u32,
    xhot: u32,
    yhot: u32,
    bgra: [u8; 4],
}

fn build_synthetic_xcursor_bytes(frames: &[SyntheticXcursorFrame]) -> Vec<u8> {
    const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
    let header_len: u32 = 16;
    let ntoc = u32::try_from(frames.len()).expect("frame count fits u32");
    let mut out = Vec::new();
    out.extend_from_slice(b"Xcur");
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
    out.extend_from_slice(&ntoc.to_le_bytes());

    let toc_start = out.len();
    out.resize(toc_start + frames.len() * 12, 0);

    for (i, frame) in frames.iter().enumerate() {
        let pos = u32::try_from(out.len()).expect("pos fits u32");
        let toc_off = toc_start + i * 12;
        out[toc_off..toc_off + 4].copy_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out[toc_off + 4..toc_off + 8].copy_from_slice(&frame.nominal.to_le_bytes());
        out[toc_off + 8..toc_off + 12].copy_from_slice(&pos.to_le_bytes());

        out.extend_from_slice(&36_u32.to_le_bytes());
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&frame.nominal.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&frame.w.to_le_bytes());
        out.extend_from_slice(&frame.h.to_le_bytes());
        out.extend_from_slice(&frame.xhot.to_le_bytes());
        out.extend_from_slice(&frame.yhot.to_le_bytes());
        out.extend_from_slice(&50_u32.to_le_bytes());
        for _ in 0..(frame.w * frame.h) {
            out.extend_from_slice(&frame.bgra);
        }
    }
    out
}

fn write_synthetic_xcursor_theme(
    root: &std::path::Path,
    theme: &str,
    frames: &[SyntheticXcursorFrame],
) {
    let dir = root.join(theme).join("cursors");
    std::fs::create_dir_all(&dir).expect("mkdir cursor theme");
    std::fs::write(dir.join("default"), build_synthetic_xcursor_bytes(frames))
        .expect("write synthetic default cursor");
}
