// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn overlay_plane_caps_extraction_detects_alpha_and_opaque_only_planes() {
    let alpha_formats = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
    ];
    let alpha_plane = build_overlay_plane_caps(0, alpha_formats.clone());
    assert_eq!(
        alpha_plane,
        OverlayPlaneCaps {
            plane_index: 0,
            formats: alpha_formats,
            supports_alpha: true,
        }
    );

    let opaque_formats = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
    ];
    let opaque_plane = build_overlay_plane_caps(1, opaque_formats.clone());
    assert_eq!(
        opaque_plane,
        OverlayPlaneCaps {
            plane_index: 1,
            formats: opaque_formats,
            supports_alpha: false,
        }
    );
}

fn linear_xrgb_scanout_caps() -> kylver_gpu::OutputScanoutCaps {
    kylver_gpu::OutputScanoutCaps {
        output_size: kylver_core::Size::new(1920, 1080),
        scale: 1.0,
        transform: kylver_gpu::OutputTransform::Normal,
        primary_plane_formats: vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )],
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
    }
}

fn base_async_flip_args(fmt: ScanoutFormatModifier) -> DrmAsyncFlipAttemptArgs {
    DrmAsyncFlipAttemptArgs {
        allow_async_flip: true,
        first_frame: false,
        commit_pending: false,
        surface_is_active: true,
        vrr_enabled: false,
        primary_kms_transform: smithay::utils::Transform::Normal,
        has_new_overlays: false,
        has_active_overlays: false,
        cursor_has_pending_atomic_update: false,
        primary_plane_has_damage_clips: false,
        driver_supports_async_flip: true,
        last_frame_direct_scanout: true,
        last_direct_scanout_format: Some(fmt),
        current_format: fmt,
        format_rejected_for_async_flip: false,
    }
}

#[test]
fn evaluate_drm_multi_plane_scanout_blocks_with_session_locked_when_locked() {
    use kylver_core::{Action, Rect, Size};
    use kylver_gpu::{
        DirectScanoutFallbackReason, MemfdPanelHost, MultiPlaneScanoutDecision, VulkanHostContext,
    };
    use smithay::reexports::wayland_server::Display;

    use crate::{backend::scene::StageBSceneHost, state::KylverState};

    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let panel_host = MemfdPanelHost::new(ctx);
    let scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "test-drm-lock-scanout".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let output_id = state.outputs.primary_output().expect("primary output").id;
    let logical_rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);

    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::WindowMetadataChanged {
        id: win_id,
        app_id: "org.kylver.Game".to_owned(),
        title: "Fullscreen Game".to_owned(),
    });
    state.dispatch(Action::ToggleFullscreen);
    assert!(has_potential_direct_scanout_candidate_for_output(
        &state,
        output_id,
        logical_rect
    ));

    state.dispatch(Action::LockSession);
    state.dispatch(Action::SessionLockConfirmed);
    assert!(state.core.is_locked());
    assert!(!has_potential_direct_scanout_candidate_for_output(
        &state,
        output_id,
        logical_rect
    ));

    let caps = linear_xrgb_scanout_caps();
    let decision = evaluate_drm_multi_plane_scanout(MultiPlaneScanoutEvalInput {
        state: &state,
        scene: &scene,
        panel_host: &panel_host,
        output_id,
        logical_rect,
        pointer_on_this_output: true,
        caps: &caps,
        overlay_planes: &[],
    });
    assert_eq!(
        decision,
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::SessionLocked
        }
    );
}

#[test]
fn drm_async_flip_guards_block_vrr_inactive_rotated_overlays_damage_clips_and_modifier_changes() {
    use smithay::utils::Transform;

    let linear_xrgb = ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR);
    let tiled_xrgb = ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, 0x0100_0000_0000_0001);
    let base = base_async_flip_args(linear_xrgb);
    assert!(can_attempt_drm_async_flip(base));

    let mutations: [fn(&mut DrmAsyncFlipAttemptArgs); 14] = [
        |a| a.allow_async_flip = false,
        |a| a.first_frame = true,
        |a| a.commit_pending = true,
        |a| a.surface_is_active = false,
        |a| a.vrr_enabled = true,
        |a| a.primary_kms_transform = Transform::_90,
        |a| a.has_new_overlays = true,
        |a| a.has_active_overlays = true,
        |a| a.cursor_has_pending_atomic_update = true,
        |a| a.primary_plane_has_damage_clips = true,
        |a| a.driver_supports_async_flip = false,
        |a| a.last_frame_direct_scanout = false,
        |a| a.last_direct_scanout_format = None,
        |a| a.format_rejected_for_async_flip = true,
    ];
    for (idx, mutate) in mutations.into_iter().enumerate() {
        let mut case = base;
        mutate(&mut case);
        assert!(
            !can_attempt_drm_async_flip(case),
            "guard case {idx} must block async flip"
        );
    }
    let mut mod_change = base;
    mod_change.last_direct_scanout_format = Some(tiled_xrgb);
    assert!(!can_attempt_drm_async_flip(mod_change));
}

#[test]
fn drm_async_flip_backoff_classification_and_surface_capability_checks() {
    use std::io;

    // Rejection backoff: EBUSY / ResourceBusy / WouldBlock are transient; EINVAL / Unsupported blacklist.
    let transient = [
        io::Error::from_raw_os_error(16),
        io::Error::new(io::ErrorKind::ResourceBusy, "busy"),
        io::Error::new(io::ErrorKind::WouldBlock, "would block"),
    ];
    for err in &transient {
        assert!(!should_blacklist_async_flip_format(err));
    }
    let permanent = [
        io::Error::from_raw_os_error(22),
        io::Error::new(io::ErrorKind::Unsupported, "missing FB_ID"),
    ];
    for err in &permanent {
        assert!(should_blacklist_async_flip_format(err));
    }

    let legacy_only = DrmAsyncFlipCaps {
        atomic_async_flip: false,
        legacy_async_flip: true,
    };
    assert!(!legacy_only.supports_for_surface(false));
    assert!(legacy_only.supports_for_surface(true));

    let atomic_only = DrmAsyncFlipCaps {
        atomic_async_flip: true,
        legacy_async_flip: false,
    };
    assert!(atomic_only.supports_for_surface(false));
    assert!(!atomic_only.supports_for_surface(true));
}
