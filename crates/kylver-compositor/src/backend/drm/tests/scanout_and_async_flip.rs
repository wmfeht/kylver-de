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
fn evaluate_drm_multi_plane_scanout_blocks_for_broker_badge_and_session_lock() {
    let _gpu = crate::backend::scene::scene_gpu_guard();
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

    state.broker_activity = true;
    assert!(!has_potential_direct_scanout_candidate_for_output(
        &state,
        output_id,
        logical_rect
    ));
    let caps = linear_xrgb_scanout_caps();
    let blocked = evaluate_drm_multi_plane_scanout(MultiPlaneScanoutEvalInput {
        state: &state,
        scene: &scene,
        panel_host: &panel_host,
        output_id,
        logical_rect,
        pointer_on_this_output: false,
        caps: &caps,
        overlay_planes: &[],
    });
    assert_eq!(
        blocked,
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                kylver_gpu::OverlayBlockerKind::HudOrOsd
            )
        }
    );
    state.broker_activity = false;
    state.dispatch(Action::LockSession);
    state.dispatch(Action::SessionLockConfirmed);
    assert!(state.core.is_locked());
    assert!(!has_potential_direct_scanout_candidate_for_output(
        &state,
        output_id,
        logical_rect
    ));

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

fn settle_reconciler_springs(state: &mut crate::state::KylverState) {
    for _ in 0..240 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

fn init_dmabuf_scanout_state(
    display: &smithay::reexports::wayland_server::Display<crate::state::KylverState>,
    size: kylver_core::Size,
) -> (crate::state::KylverState, kylver_core::OutputId) {
    let mut state = crate::state::KylverState::new(
        display.handle(),
        "test-drm-shm-dialog-scanout".to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let advertised = state.init_dmabuf_from_vulkan(
        &[kylver_gpu::DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }],
        None,
        None,
    );
    assert!(advertised, "zwp_linux_dmabuf_v1 must advertise XRGB8888");
    let output_id = state.outputs.primary_output().expect("primary output").id;
    (state, output_id)
}

#[test]
fn evaluate_drm_multi_plane_scanout_blocks_non_modal_shm_dialog_above_fullscreen_dmabuf() {
    use kylver_core::{Rect, Size};
    use kylver_gpu::{
        DirectScanoutFallbackReason, MemfdPanelHost, MultiPlaneScanoutDecision, OverlayBlockerKind,
        VulkanHostContext,
    };
    use smithay::reexports::wayland_server::Display;

    use super::wayland_harness::ConnectedTestClient;
    use crate::{backend::scene::StageBSceneHost, state::KylverState};

    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let panel_host = MemfdPanelHost::new(ctx);
    let scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let mut display = Display::<KylverState>::new().expect("display");
    let size = Size::new(1280, 720);
    let (mut state, output_id) = init_dmabuf_scanout_state(&display, size);
    let logical_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut caps = linear_xrgb_scanout_caps();
    caps.output_size = size;
    let eval = |state: &KylverState| {
        evaluate_drm_multi_plane_scanout(MultiPlaneScanoutEvalInput {
            state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: false,
            caps: &caps,
            overlay_planes: &[],
        })
    };

    let mut client = ConnectedTestClient::connect(&mut display, &mut state);
    let comp = client.state.compositor.clone().expect("wl_compositor");
    let game_surf = comp.create_surface(&client.qh, ());
    let (_game_xdg, game_tl) = client.create_toplevel(&game_surf);
    game_tl.set_title("Fullscreen Game".to_owned());
    game_tl.set_fullscreen(None);
    game_surf.commit();
    client.pump(&mut display, &mut state);

    let (_dmabuf_file, _dmabuf_params, dmabuf) =
        client.create_dmabuf_buffer((1280, 720), DRM_FORMAT_XRGB8888);
    game_surf.attach(Some(&dmabuf), 0, 0);
    game_surf.damage_buffer(0, 0, 1280, 720);
    game_surf.commit();
    client.pump(&mut display, &mut state);
    settle_reconciler_springs(&mut state);

    let game_id = state.core.window_order()[0];
    let game_wl_surface = state.windows[&game_id]
        .wl_surface()
        .expect("game wl_surface");
    let info = super::super::scanout_eval::inspect_surface_scanout_info(&game_wl_surface)
        .expect("committed dmabuf scanout info");
    let buffer_id = state
        .lookup_client_buffer_id(&info.wl_buffer)
        .expect("committed dmabuf ClientBufferId");
    let expected = MultiPlaneScanoutDecision::DirectScanout {
        window_id: game_id,
        buffer_id: buffer_id.0,
        format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        allow_async_flip: false,
        overlays: Vec::new(),
    };
    assert_eq!(eval(&state), expected);

    let (dialog_surf, _dialog_xdg, _dialog_tl, _dialog_role) =
        client.create_dialog_toplevel(&game_tl, "Open File");
    client.pump(&mut display, &mut state);
    let (_shm_file, _shm_pool, shm_buf) = client.create_shm_buffer(c"drm-scanout-dialog");
    dialog_surf.attach(Some(&shm_buf), 0, 0);
    dialog_surf.damage_buffer(0, 0, 64, 64);
    dialog_surf.commit();
    client.pump(&mut display, &mut state);
    settle_reconciler_springs(&mut state);

    let dialog_id = state.core.focused_window().expect("dialog window mapped");
    assert_ne!(dialog_id, game_id);
    assert!(state.core.window(game_id).expect("game").fullscreen);
    assert!(!state.modal_windows.contains(&dialog_id));
    assert!(state.core.has_dialog_parents());
    assert_eq!(
        eval(&state),
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel,
            ),
        }
    );

    dialog_surf.attach(None, 0, 0);
    dialog_surf.commit();
    client.pump(&mut display, &mut state);
    settle_reconciler_springs(&mut state);
    assert_eq!(eval(&state), expected);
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

#[test]
fn drm_scanout_honors_transparency_fullscreen_exempt_flag() {
    use kylver_core::{Rect, Size};
    use kylver_gpu::{
        DirectScanoutFallbackReason, MemfdPanelHost, MultiPlaneScanoutDecision, VulkanHostContext,
    };
    use kylver_tokens::{
        RuleMeta, RuleSourceLayer, TransparencyMode, TransparencyRuleSection, WindowRule,
        WindowRuleConfig, WindowRuleMatch, WindowRuleStore, hdr::MatchPattern,
    };
    use smithay::reexports::wayland_server::Display;

    use super::wayland_harness::ConnectedTestClient;
    use crate::{backend::scene::StageBSceneHost, state::KylverState};

    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let panel_host = MemfdPanelHost::new(ctx);
    let scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    let mut display = Display::<KylverState>::new().expect("display");
    let size = Size::new(1280, 720);
    let (mut state, output_id) = init_dmabuf_scanout_state(&display, size);
    let logical_rect = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut caps = linear_xrgb_scanout_caps();
    caps.output_size = size;
    let eval = |state: &KylverState| {
        evaluate_drm_multi_plane_scanout(MultiPlaneScanoutEvalInput {
            state,
            scene: &scene,
            panel_host: &panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output: false,
            caps: &caps,
            overlay_planes: &[],
        })
    };
    let rule_with_exempt = |fullscreen_exempt: bool| {
        WindowRuleStore::in_memory(vec![WindowRule {
            filename: "game-glass.toml".to_owned(),
            path: std::path::PathBuf::from("/mem/game-glass.toml"),
            layer: RuleSourceLayer::User,
            config: WindowRuleConfig {
                rule: RuleMeta {
                    id: "game-glass".to_owned(),
                    label: "Game".to_owned(),
                    enabled: true,
                    priority: 0,
                },
                matcher: WindowRuleMatch {
                    app_id: Some(MatchPattern::Exact("glass-game".to_owned())),
                    ..WindowRuleMatch::default()
                },
                placement: None,
                transparency: Some(TransparencyRuleSection {
                    mode: Some(TransparencyMode::Compositor),
                    opacity: Some(0.6),
                    unfocused_multiplier: None,
                    blur: Some(false),
                    fullscreen_exempt,
                }),
                hdr: None,
            },
        }])
    };

    let mut client = ConnectedTestClient::connect(&mut display, &mut state);
    let comp = client.state.compositor.clone().expect("wl_compositor");
    let game_surf = comp.create_surface(&client.qh, ());
    let (_game_xdg, game_tl) = client.create_toplevel(&game_surf);
    game_tl.set_app_id("glass-game".to_owned());
    game_tl.set_fullscreen(None);
    game_surf.commit();
    client.pump(&mut display, &mut state);

    let (_dmabuf_file, _dmabuf_params, dmabuf) =
        client.create_dmabuf_buffer((1280, 720), DRM_FORMAT_XRGB8888);
    game_surf.attach(Some(&dmabuf), 0, 0);
    game_surf.damage_buffer(0, 0, 1280, 720);
    game_surf.commit();
    client.pump(&mut display, &mut state);
    settle_reconciler_springs(&mut state);

    let game_id = state.core.window_order()[0];
    state.set_rules_store(rule_with_exempt(true));
    assert!(
        matches!(
            eval(&state),
            MultiPlaneScanoutDecision::DirectScanout { window_id, .. } if window_id == game_id
        ),
        "fullscreen_exempt = true must allow DRM direct scanout"
    );

    state.set_rules_store(rule_with_exempt(false));
    assert_eq!(
        eval(&state),
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::NotOpaque,
        },
        "fullscreen_exempt = false must force compositing on DRM scanout"
    );
}
