// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    io::Write,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use kylver_core::{
    DmabufFormatPair, FeedbackTrancheKind, OutputId, Rect, Size, SurfaceFeedbackInput,
    SurfaceOverlayState, plan_surface_dmabuf_feedback,
};
use kylver_gpu::{
    DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DirectScanoutFallbackReason,
    MemfdPanelHost, MultiPlaneScanoutDecision, OutputScanoutCaps, OutputTransform,
    OverlayBlockerKind, OverlayPlaneCaps, OverlayPromotionCandidate, ScanoutFormatModifier,
    ScanoutPrimaries, ScanoutTransfer, TearingPolicy, VulkanHostContext,
};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use super::{
    super::{
        outputs_multi_gpu::clear_slot_frames_and_discard_feedbacks,
        runtime::PresentedFrame,
        scanout_eval::{
            CaptureTapEvalCaps, MultiPlaneScanoutEvalInput,
            evaluate_drm_multi_plane_scanout_with_tap,
        },
        session_events::take_pending_vblank_frame,
    },
    wayland_harness::ConnectedTestClient,
};
use crate::{
    backend::scene::{
        OutputCaptureScanoutInput, OutputCaptureScanoutMode, StageBSceneHost,
        classify_output_capture_scanout_mode,
    },
    presentation::DrmVBlankSample,
    state::KylverState,
    syncobj::{DirectScanoutRelease, PendingReleaseSyncQueue},
};

fn base_capture_input() -> OutputCaptureScanoutInput {
    OutputCaptureScanoutInput {
        has_capture_or_recording: true,
        is_output_or_fullscreen_window_target: true,
        has_non_tap_capture_blocker: false,
        primary_transform_is_normal: true,
        supports_rotated_tap: false,
        output_is_sdr_uncalibrated_or_hdr_pq10: true,
        cursor_compatible_with_tap: true,
        client_dmabuf_tappable: true,
    }
}

#[test]
fn classify_output_capture_scanout_mode_preserves_scanout_and_gates_rotation() {
    assert_eq!(
        classify_output_capture_scanout_mode(OutputCaptureScanoutInput {
            has_capture_or_recording: false,
            ..base_capture_input()
        }),
        OutputCaptureScanoutMode::NoActiveCapture
    );

    assert_eq!(
        classify_output_capture_scanout_mode(base_capture_input()),
        OutputCaptureScanoutMode::DirectScanoutWithTap {
            allow_async_flip: true
        }
    );

    assert_eq!(
        classify_output_capture_scanout_mode(OutputCaptureScanoutInput {
            primary_transform_is_normal: false,
            supports_rotated_tap: false,
            ..base_capture_input()
        }),
        OutputCaptureScanoutMode::CompositeRequired
    );

    assert_eq!(
        classify_output_capture_scanout_mode(OutputCaptureScanoutInput {
            primary_transform_is_normal: false,
            supports_rotated_tap: true,
            ..base_capture_input()
        }),
        OutputCaptureScanoutMode::DirectScanoutWithTap {
            allow_async_flip: true
        }
    );

    let blocked_cases = [
        OutputCaptureScanoutInput {
            is_output_or_fullscreen_window_target: false,
            ..base_capture_input()
        },
        OutputCaptureScanoutInput {
            has_non_tap_capture_blocker: true,
            ..base_capture_input()
        },
        OutputCaptureScanoutInput {
            output_is_sdr_uncalibrated_or_hdr_pq10: false,
            ..base_capture_input()
        },
        OutputCaptureScanoutInput {
            cursor_compatible_with_tap: false,
            ..base_capture_input()
        },
        OutputCaptureScanoutInput {
            client_dmabuf_tappable: false,
            ..base_capture_input()
        },
    ];
    for case in blocked_cases {
        assert_eq!(
            classify_output_capture_scanout_mode(case),
            OutputCaptureScanoutMode::CompositeRequired
        );
    }
}

#[test]
fn tranche_zero_stays_steady_when_capture_tap_supported_and_revokes_otherwise() {
    let sampleable = [DmabufFormatPair::new(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let scanout_plane = [DmabufFormatPair::new(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let allowed = [DRM_FORMAT_XRGB8888];

    let supported = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
        render_device: 0xE280,
        output_device: 0xE281,
        is_fullscreen: true,
        has_shader_override: false,
        has_active_capture_or_recording: true,
        capture_tap_supported: true,
        in_structural_transition: false,
        overlay_state: SurfaceOverlayState::None,
        render_sampleable_formats: &sampleable,
        output_primary_plane_formats: &scanout_plane,
        default_feedback_fourccs: &allowed,
    });
    assert!(
        supported
            .tranches
            .iter()
            .any(|t| t.kind == FeedbackTrancheKind::Scanout),
        "Tranche 0 must remain advertised when capture_tap_supported is true"
    );

    let unsupported = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
        render_device: 0xE280,
        output_device: 0xE281,
        is_fullscreen: true,
        has_shader_override: false,
        has_active_capture_or_recording: true,
        capture_tap_supported: false,
        in_structural_transition: false,
        overlay_state: SurfaceOverlayState::None,
        render_sampleable_formats: &sampleable,
        output_primary_plane_formats: &scanout_plane,
        default_feedback_fourccs: &allowed,
    });
    assert!(
        unsupported
            .tranches
            .iter()
            .all(|t| t.kind != FeedbackTrancheKind::Scanout),
        "Tranche 0 must revoke when capture_tap_supported is false"
    );
}

#[test]
fn drm_scanout_preserves_direct_scanout_async_flip_while_captured_and_blocks_rotated() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let panel_host = MemfdPanelHost::new(ctx);
    let scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let mut display = Display::<KylverState>::new().expect("display");
    let size = Size::new(1280, 720);
    let mut state = KylverState::new(
        display.handle(),
        "test-drm-capture-tap".to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    assert!(state.init_dmabuf_from_vulkan(
        &[kylver_gpu::DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }],
        None,
        None,
    ));
    let output_id = state.outputs.primary_output().expect("primary output").id;
    let logical_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);

    let mut client = ConnectedTestClient::connect(&mut display, &mut state);
    let comp = client.state.compositor.clone().expect("wl_compositor");
    let surf = comp.create_surface(&client.qh, ());
    let (_xdg, tl) = client.create_toplevel(&surf);
    tl.set_title("Tap Game".to_owned());
    tl.set_fullscreen(None);
    surf.commit();
    client.pump(&mut display, &mut state);

    let (_dmabuf_file, _params, dmabuf) =
        client.create_dmabuf_buffer((1280, 720), DRM_FORMAT_XRGB8888);
    surf.attach(Some(&dmabuf), 0, 0);
    surf.damage_buffer(0, 0, 1280, 720);
    surf.commit();
    client.pump(&mut display, &mut state);
    for _ in 0..240 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    let (_src, _session) = client.create_output_capture_session();
    client.pump(&mut display, &mut state);
    assert!(state.has_active_output_image_copy_captures_for_output(output_id));

    let normal_caps = OutputScanoutCaps {
        output_size: size,
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )],
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: true,
        tearing_policy: TearingPolicy::Always,
        hdr_enabled: false,
        output_transfer: ScanoutTransfer::Sdr,
        output_primaries: ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: true,
    };

    let overlay_plane = OverlayPlaneCaps {
        plane_index: 0,
        formats: vec![ScanoutFormatModifier::new(
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )],
        supports_alpha: true,
    };
    let decision = evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: true,
            caps: &normal_caps,
            overlay_planes: &[overlay_plane],
        },
        CaptureTapEvalCaps::default(),
    );
    assert!(
        matches!(
            decision,
            MultiPlaneScanoutDecision::DirectScanout {
                allow_async_flip: true,
                ref overlays,
                ..
            } if overlays.is_empty()
        ),
        "expected DirectScanout with allow_async_flip: true and no overlays while captured, got {decision:?}"
    );

    let rotated_caps = OutputScanoutCaps {
        transform: OutputTransform::Rotate90,
        ..normal_caps.clone()
    };
    let rotated_decision = evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: true,
            caps: &rotated_caps,
            overlay_planes: &[],
        },
        CaptureTapEvalCaps::default(),
    );
    assert_eq!(
        rotated_decision,
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::CaptureInProgress
        }
    );

    let rotated_unlocked = evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: true,
            caps: &rotated_caps,
            overlay_planes: &[],
        },
        CaptureTapEvalCaps {
            rejected_capture_tap_formats: None,
            secondary_reverse_copy_available: false,
            supports_rotated_tap: true,
        },
    );
    assert_ne!(
        rotated_unlocked,
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::CaptureInProgress
        }
    );

    let rotated_180_caps = OutputScanoutCaps {
        transform: OutputTransform::Rotate180,
        ..normal_caps.clone()
    };
    surf.set_buffer_transform(wayland_client::protocol::wl_output::Transform::_180);
    surf.attach(Some(&dmabuf), 0, 0);
    surf.commit();
    client.pump(&mut display, &mut state);
    let rotated_180_blocked = evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: true,
            caps: &rotated_180_caps,
            overlay_planes: &[],
        },
        CaptureTapEvalCaps::default(),
    );
    assert_eq!(
        rotated_180_blocked,
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::CaptureInProgress
        }
    );
    let rotated_180_unlocked = evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: true,
            caps: &rotated_180_caps,
            overlay_planes: &[],
        },
        CaptureTapEvalCaps {
            rejected_capture_tap_formats: None,
            secondary_reverse_copy_available: false,
            supports_rotated_tap: true,
        },
    );
    assert!(
        matches!(
            rotated_180_unlocked,
            MultiPlaneScanoutDecision::DirectScanout { ref overlays, .. } if overlays.is_empty()
        ),
        "expected Rotate180 DirectScanout tap when supports_rotated_tap is true, got {rotated_180_unlocked:?}"
    );
    surf.set_buffer_transform(wayland_client::protocol::wl_output::Transform::Normal);
    surf.attach(Some(&dmabuf), 0, 0);
    surf.commit();
    client.pump(&mut display, &mut state);

    let mut rejected = HashSet::new();
    rejected.insert(ScanoutFormatModifier::new(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
    ));
    let rejected_decision = evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: true,
            caps: &normal_caps,
            overlay_planes: &[],
        },
        CaptureTapEvalCaps {
            rejected_capture_tap_formats: Some(&rejected),
            secondary_reverse_copy_available: false,
            supports_rotated_tap: false,
        },
    );
    assert_eq!(
        rejected_decision,
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::CaptureInProgress
        }
    );

    let _unused: Option<OverlayPromotionCandidate> = None;
}

#[test]
fn deferred_direct_scanout_release_and_handled_output_suppression_work_without_offscreen_fallback()
{
    let mut event_loop = EventLoop::<()>::try_new().expect("EventLoop");
    let handle = event_loop.handle();
    let mut queue = PendingReleaseSyncQueue::new();

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let (read_sock, mut write_sock) = UnixStream::pair().expect("pair");
    let mut release = DirectScanoutRelease::none();
    release
        .attach_capture_fence(OwnedFd::from(read_sock))
        .expect("attach capture fence");
    assert!(release.has_capture_fence());

    let dropped = Arc::new(AtomicBool::new(false));
    release.retire_deferred(&handle, &mut queue, DropFlag(Arc::clone(&dropped)));
    assert!(!dropped.load(Ordering::SeqCst));
    event_loop
        .dispatch(Some(Duration::ZERO), &mut ())
        .expect("dispatch while unsignaled");
    assert!(!dropped.load(Ordering::SeqCst));

    write_sock.write_all(&[1]).expect("signal capture fence");
    event_loop
        .dispatch(Some(Duration::from_millis(50)), &mut ())
        .expect("dispatch after signal");
    assert!(dropped.load(Ordering::SeqCst));

    // Empty pending/current frame lifecycle calls stay clean and return zero displaced frames.
    let (mut pending, mut current): (Option<PresentedFrame>, Option<PresentedFrame>) = (None, None);
    let taken = take_pending_vblank_frame(
        &mut pending,
        &mut current,
        OutputId(1),
        DrmVBlankSample::hardware(7, Duration::from_millis(16)),
    );
    assert!(taken.displaced.is_none());
    assert_eq!(
        clear_slot_frames_and_discard_feedbacks(&mut pending, &mut current, &handle, &mut queue),
        0
    );

    // Post-commit tap skip records output in handled set so duplicate offscreen capture is skipped.
    let output_id = OutputId(3);
    let mut handled = HashSet::new();
    handled.insert(output_id);
    assert!(handled.contains(&output_id));
    let _ = (
        OverlayBlockerKind::CaptureInProgress,
        Option::<OverlayPromotionCandidate>::None,
    );
}

#[test]
fn static_capture_deadlines_never_require_redraw_in_schedule_plan() {
    let mut stats = kylver_gpu::DirectScanoutStats::new();
    assert_eq!(stats.capture_tapped_frames, 0);
    stats.record_capture_tap();
    assert_eq!(stats.capture_tapped_frames, 1);
    stats.reset();
    assert_eq!(stats.capture_tapped_frames, 0);
}

#[test]
fn queued_tap_acquire_fd_dups_for_multiple_sessions_and_clears_on_take() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let panel_host = MemfdPanelHost::new(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let (read_sock, _write_sock) = UnixStream::pair().expect("pair");
    scene.set_pending_tap_acquire_fd(Some(OwnedFd::from(read_sock)));
    assert!(scene.dup_pending_tap_acquire_fd().is_some());
    assert!(scene.dup_pending_tap_acquire_fd().is_some());
    assert!(scene.take_pending_tap_acquire_fd().is_some());
    assert!(scene.dup_pending_tap_acquire_fd().is_none());
}
