// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn scale_factor_to_scale_120_converts_and_clamps_cleanly() {
    for (factor, expected) in [
        (1.0, 120),
        (1.25, 150),
        (1.5, 180),
        (2.0, 240),
        (0.25, 60),
        (8.0, 480),
        (0.0, 120),
        (-1.5, 120),
        (f64::NAN, 120),
        (f64::INFINITY, 120),
    ] {
        assert_eq!(scale_factor_to_scale_120(factor), expected);
    }
}

#[test]
fn scale_factor_changed_updates_output_scale_and_render_spec() {
    let (_display, mut state) = create_test_state(Size::new(2560, 1440));
    let mut input = TestInput::default();
    let adapter = NestedInputAdapter::new(2560, 1440, false);

    let scale_ev = adapter.translate_scale_factor_changed(1.25);
    let outcome = input.apply(&mut state, scale_ev);
    assert!(outcome.needs_redraw);
    assert_eq!(outcome.scale_120_changed, Some(150));

    let primary = state.primary_output().expect("primary output");
    assert_eq!(primary.info.scale_120, 150);
    assert_eq!(primary.logical_size(), Size::new(2048, 1152));
    assert_eq!(state.core.output_size(), Size::new(2048, 1152));

    let spec = build_nested_output_render_spec(&state, (2560, 1440));
    assert!((spec.scale - 1.25).abs() < 1e-4);
    assert_eq!(spec.transform, OutputTransform::Normal);
    assert_unscaled_surface_bounds(&spec);
}

fn assert_unscaled_surface_bounds(spec: &OutputRenderTargetSpec) {
    assert_eq!(spec.physical_size, (2560, 1440));
    assert_eq!(spec.logical_rect, Rect::new(0.0, 0.0, 2048.0, 1152.0));
    assert!(spec.color_matrix.is_none());
}

#[test]
fn live_monitor_set_scale_transform_and_night_light_populate_nested_render_spec() {
    use kylver_protocol::ipc::NightLightCommand;

    let (_display, mut state) = create_test_state(Size::new(1920, 1080));
    state.monitor_store = crate::monitors::MonitorConfigStore::in_memory();
    let name = state
        .primary_output()
        .expect("primary output")
        .info
        .name
        .clone();

    // Apply live 1.5x fractional scale and 90-degree rotation via MonitorCommand::Set path.
    let updated = state
        .apply_monitor_set(
            &name,
            None,
            None,
            None,
            Some(180),
            Some(1),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .expect("apply_monitor_set");
    assert_eq!(updated.scale_120, 180);
    assert_eq!(updated.transform, 1);

    // Enable Night Light at 3400K and finish its smooth toggle ramp so effective_kelvin == 3400.
    let _ = state
        .apply_night_light_command(NightLightCommand::Set {
            temperature_k: Some(3400),
            mode: Some("manual".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: None,
        })
        .expect("night light set");
    let _ = state
        .apply_night_light_command(NightLightCommand::On)
        .expect("night light on");
    let far_future = Instant::now() + Duration::from_secs(5);
    let _ = state.night_light.tick_at(far_future, 0, 0);

    // Matching surface size uses exact logical rect (rotated 1920x1080 @ 1.5x -> 720x1280).
    let spec = build_nested_output_render_spec(&state, (1920, 1080));
    assert!((spec.scale - 1.5).abs() < 1e-4);
    assert_eq!(spec.transform, OutputTransform::Rotate90);
    assert_eq!(spec.logical_rect, Rect::new(0.0, 0.0, 720.0, 1280.0));
    let ctm = spec
        .color_matrix
        .expect("warm Night Light must set shader color_matrix in nested backend");
    assert!(
        ctm[0] > ctm[8],
        "warm 3400K CTM must attenuate blue relative to red: {ctm:?}"
    );

    // Transient physical swapchain mismatch derives logical size cleanly without panicking.
    let transient = build_nested_output_render_spec(&state, (1500, 900));
    assert_eq!(transient.physical_size, (1500, 900));
    assert_eq!(transient.transform, OutputTransform::Rotate90);
    assert_eq!(transient.logical_rect, Rect::new(0.0, 0.0, 600.0, 1000.0));
}

#[test]
fn nested_scene_cursor_generation_sync_reloads_on_input_config_change() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-nested-cursor-gen-test".to_owned(),
        Size::new(640, 480),
        true,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    // Initial sync settles cleanly; repeating with unchanged generation returns false.
    let _ = scene.sync_cursor_generation(&state);
    assert!(!scene.sync_cursor_generation(&state));

    // Mutating cursor size bumps `state.cursor_generation()` and triggers reload/redraw.
    let prev_gen = state.cursor_generation();
    let next_size = if state.effective_cursor_config().1 == 36 {
        40
    } else {
        36
    };
    let _ = state
        .update_input_override(|ov| {
            ov.cursor.get_or_insert_with(Default::default).size = Some(next_size);
        })
        .expect("update cursor size");
    assert!(state.cursor_generation() > prev_gen);
    assert!(
        scene.sync_cursor_generation(&state),
        "sync_cursor_generation must return true when state.cursor_generation() advances"
    );
    assert!(!scene.sync_cursor_generation(&state));
}

#[test]
fn broker_badge_requires_a_visible_nested_surface_matching_the_output() {
    let (_display, mut state) = create_test_state(Size::new(800, 600));
    let spec = build_nested_output_render_spec(&state, (800, 600));
    let resized = build_nested_output_render_spec(&state, (800, 700));
    state.set_broker_activity(true);
    let badge = state.broker_badge_epoch();
    for (target, visible, expected) in [
        (&spec, true, true),
        (&spec, false, false),
        (&resized, true, false),
        (&spec, true, true),
    ] {
        render::record_badge_on_present(&mut state, target, badge, visible);
        assert_eq!(state.broker_badge_presented(), expected);
    }
    render::record_badge_on_present(&mut state, &spec, None, true);
    assert!(!state.broker_badge_presented());
}

#[test]
fn broker_badge_loses_its_receipt_without_redrawing_when_occluded() {
    let (_display, mut state) = create_test_state(Size::new(800, 600));
    let mut input = TestInput::default();
    let mut adapter = NestedInputAdapter::new(800, 600, false);
    let mut occlusion = |hidden| {
        adapter
            .translate_window_event(&winit::event::WindowEvent::Occluded(hidden), 0)
            .expect("visibility event")
    };
    let spec = build_nested_output_render_spec(&state, (800, 600));
    state.set_broker_activity(true);
    let badge = state.broker_badge_epoch();
    render::record_badge_on_present(&mut state, &spec, badge, true);
    assert!(state.broker_badge_presented());

    input.apply(&mut state, occlusion(true));
    assert!(!state.broker_badge_presented());
    assert!(state.broker_badge_epoch().is_none());
    render::record_badge_on_present(&mut state, &spec, badge, true);
    assert!(!state.broker_badge_presented());

    input.apply(&mut state, occlusion(false));
    render::record_badge_on_present(&mut state, &spec, badge, true);
    assert!(!state.broker_badge_presented());
    let fresh = state.broker_badge_epoch();
    render::record_badge_on_present(&mut state, &spec, fresh, true);
    assert!(state.broker_badge_presented());
}

#[test]
fn broker_badge_rejects_a_matching_tiny_nested_surface() {
    let (_display, mut state) = create_test_state(Size::new(800, 600));
    let mut input = TestInput::default();
    input.apply(
        &mut state,
        NestedEvent::Resized {
            width: 0,
            height: 0,
        },
    );
    let spec = build_nested_output_render_spec(&state, (1, 1));
    state.set_broker_activity(true);
    let badge = state.broker_badge_epoch();
    assert!(badge.is_some());
    render::record_badge_on_present(&mut state, &spec, badge, true);
    assert!(!state.broker_badge_presented());
}

#[test]
fn nested_presentation_evidence_correlates_frame_id_and_rejects_presented() {
    use crate::presentation::{
        CorrelationError, EvidenceTarget, FrameContents, OutcomeStrengthRejection,
    };
    use kylver_gpu::PanelId;
    use kylver_protocol::automation::{ErrorCode, OutcomeStrength};

    let (_display, mut state) = create_test_state(Size::new(800, 600));
    state.max_outcome_strength = Some(OutcomeStrength::Composited);
    let output_id = state.core.focused_output();

    let mut contents = FrameContents::default();
    contents.record_panel_seq(PanelId(4), 2);
    contents.record_window_commit(WindowId(77), 12);

    let ev = state.record_nested_presentation(output_id, contents);
    let presented_rejection = OutcomeStrengthRejection {
        code: ErrorCode::Unsupported,
        requested: OutcomeStrength::Presented,
        max_outcome_strength: OutcomeStrength::Composited,
    };
    assert_eq!(
        (
            ev.composited_frame_id(),
            ev.strength,
            state.validate_outcome_strength(OutcomeStrength::Composited),
            state.validate_outcome_strength(OutcomeStrength::Presented),
        ),
        (
            Some(1),
            OutcomeStrength::Composited,
            Ok(()),
            Err(presented_rejection),
        )
    );
    assert_eq!(
        (
            state.validate_pixel_evidence(OutcomeStrength::Composited),
            state.validate_pixel_evidence(OutcomeStrength::Presented),
        ),
        (Ok(()), Err(presented_rejection))
    );

    let tracker = state.presentation_evidence();
    let panel_target = EvidenceTarget::panel(output_id, PanelId(4), 2);
    assert!(
        tracker
            .correlate_nested_frame(state.max_outcome_strength, 1, panel_target)
            .is_ok()
    );
    assert!(
        tracker
            .correlate_nested_frame(
                state.max_outcome_strength,
                1,
                EvidenceTarget::window(output_id, WindowId(77), 12),
            )
            .is_ok()
    );
    assert_eq!(
        tracker.correlate_latest(
            state.max_outcome_strength,
            OutcomeStrength::Presented,
            panel_target,
        ),
        Err(CorrelationError::StrengthUnsupported(presented_rejection))
    );
}

#[test]
fn failed_or_gpu_lost_nested_render_records_no_presentation_evidence() {
    use crate::presentation::FrameContents;
    use kylver_gpu::PanelId;

    let (_display, mut state) = create_test_state(Size::new(800, 600));
    let output_id = state.core.focused_output();
    let mut contents = FrameContents::default();
    contents.record_panel_seq(PanelId(4), 1);

    let err_cases = [
        (GpuError::DeviceLost, false, render::FrameResult::GpuLost),
        (
            GpuError::InvalidDimensions {
                width: 0,
                height: 0,
            },
            true,
            render::FrameResult::GpuLost,
        ),
        (
            GpuError::InvalidDimensions {
                width: 0,
                height: 0,
            },
            false,
            render::FrameResult::Offscreen,
        ),
    ];
    for (err, gpu_lost, expected) in err_cases {
        let outcome = render::finalize_nested_render_result(Err::<(), _>(err), gpu_lost, |()| {
            let _ = state.record_nested_presentation(output_id, contents.clone());
            render::FrameResult::PresentedScene(Duration::ZERO)
        });
        assert_eq!(outcome, expected);
    }
    assert!(state.presentation_evidence().latest(output_id).is_none());
    assert!(state.last_output_frame(output_id).is_none());
}
