// SPDX-License-Identifier: MIT

use super::*;

fn fake_vrr_prop(id: u32) -> property::Handle {
    property::Handle::from(NonZeroU32::new(id).expect("non-zero"))
}

fn base_vrr_eval_ctx() -> VrrEvaluationContext {
    VrrEvaluationContext {
        mode: VrrMode::FullscreenOnly,
        vrr_capable: true,
        has_vrr_prop: true,
        output_active: true,
        has_fullscreen_surface: true,
        session_locked: false,
        overview_active: false,
        obscured_by_modal: false,
        workspace_sliding: false,
        has_active_grab: false,
    }
}

fn make_vrr_controller(mode: VrrMode, capable: bool) -> DrmVrrController {
    DrmVrrController::from_parts(mode, capable, Some(fake_vrr_prop(77)), false)
}

fn submit_vrr_test_planes(
    surf: &vrr_mocks::FakeVrrSurface,
    ctrl: &mut DrmVrrController,
    output_name: &str,
    first_frame: bool,
) -> Result<(), vrr_mocks::FakeSurfaceError> {
    let vrr_commit = prepare_vrr_for_commit(surf, output_name, ctrl, true);
    submit_planes_with_vrr_fallback(
        surf,
        ctrl,
        VrrPlaneSubmitOptions {
            vrr_commit,
            first_frame,
        },
        Vec::new,
    )
}

#[test]
fn vrr_connector_props_detection_handles_present_absent_and_zero_values() {
    let cases = [
        (vec![], false),
        (
            vec![(b"DPMS".as_slice(), 0), (b"vrr_capable".as_slice(), 0)],
            false,
        ),
        (
            vec![(b"DPMS".as_slice(), 0), (b"vrr_capable".as_slice(), 1)],
            true,
        ),
        (
            vec![
                (b"non-desktop".as_slice(), 1),
                (b"content type".as_slice(), 4),
            ],
            false,
        ),
    ];
    for (props, expected) in cases {
        let mut ctx = base_vrr_eval_ctx();
        ctx.vrr_capable = is_vrr_capable_connector_props(props);
        assert_eq!(
            (ctx.vrr_capable, resolve_desired_vrr(ctx)),
            (expected, expected)
        );
    }
}

#[test]
fn vrr_desired_state_resolution_covers_modes_capability_fullscreen_and_blockers() {
    let base = base_vrr_eval_ctx();
    assert!(resolve_desired_vrr(base));

    let mut always_on = base;
    always_on.mode = VrrMode::On;
    always_on.has_fullscreen_surface = false;
    assert!(resolve_desired_vrr(always_on));

    let disabled_cases: [fn(&mut VrrEvaluationContext); 10] = [
        |c| c.mode = VrrMode::Off,
        |c| {
            c.mode = VrrMode::On;
            c.vrr_capable = false;
        },
        |c| {
            c.mode = VrrMode::On;
            c.has_vrr_prop = false;
        },
        |c| {
            c.mode = VrrMode::On;
            c.output_active = false;
        },
        |c| c.has_fullscreen_surface = false,
        |c| c.session_locked = true,
        |c| c.overview_active = true,
        |c| c.obscured_by_modal = true,
        |c| c.workspace_sliding = true,
        |c| c.has_active_grab = true,
    ];
    for (idx, mutate) in disabled_cases.into_iter().enumerate() {
        let mut ctx = base;
        mutate(&mut ctx);
        assert!(!resolve_desired_vrr(ctx), "case {idx}");
    }
}

#[test]
fn drm_vrr_controller_tracks_commit_plans_and_steady_state() {
    let non_capable = make_vrr_controller(VrrMode::On, false);
    assert_eq!(
        (
            non_capable.is_capable(),
            non_capable.is_active(),
            non_capable.plan_commit(true)
        ),
        (false, false, VrrCommitPlan::Unchanged { active: false })
    );

    let mut ctrl = make_vrr_controller(VrrMode::FullscreenOnly, true);
    let fs_ctx = base_vrr_eval_ctx();
    assert_eq!(
        (
            ctrl.is_capable(),
            ctrl.is_active(),
            ctrl.desired_enabled(fs_ctx)
        ),
        (true, false, true)
    );
    assert_eq!(
        ctrl.plan_commit(true),
        VrrCommitPlan::Toggle {
            target: true,
            require_modeset: false
        }
    );

    ctrl.mark_committed(true);
    assert_eq!(
        (ctrl.is_active(), ctrl.plan_commit(true)),
        (true, VrrCommitPlan::Unchanged { active: true })
    );
    assert_eq!(
        ctrl.plan_commit(false),
        VrrCommitPlan::Toggle {
            target: false,
            require_modeset: false
        }
    );
    ctrl.mark_committed(false);
    assert!(!ctrl.is_active());
}

#[test]
fn drm_vrr_controller_tracks_modeset_fallback_and_lifecycle_resets() {
    let mut ctrl = make_vrr_controller(VrrMode::FullscreenOnly, true);
    let fs_ctx = base_vrr_eval_ctx();

    ctrl.mark_requires_modeset();
    assert_eq!(
        ctrl.plan_commit(true),
        VrrCommitPlan::Toggle {
            target: true,
            require_modeset: true
        }
    );
    ctrl.mark_committed(true);
    assert!(ctrl.is_active());

    ctrl.reset_committed_state();
    assert_eq!(
        (ctrl.is_active(), ctrl.plan_commit(true)),
        (
            false,
            VrrCommitPlan::Toggle {
                target: true,
                require_modeset: true
            }
        )
    );

    ctrl.mark_enable_failed();
    assert_eq!(
        (
            ctrl.is_active(),
            ctrl.desired_enabled(fs_ctx),
            ctrl.plan_commit(true)
        ),
        (false, false, VrrCommitPlan::Unchanged { active: false })
    );

    ctrl.set_mode(VrrMode::On);
    assert!(ctrl.desired_enabled(VrrEvaluationContext {
        mode: ctrl.mode(),
        ..fs_ctx
    }));
}

#[test]
fn vrr_client_frame_callback_pacing_avoids_busy_spin_on_repeated_empty_damage_loops() {
    let refresh_144 = 144_000;
    let fixed = drm_frame_interval(refresh_144);
    assert!(fixed > Duration::from_millis(6));

    let vrr_off_ready = IdleFrameCallbackPacing {
        refresh_mhz: refresh_144,
        unpaced_present_active: false,
        post_flip_immediate_available: true,
    };
    let vrr_off_unready = IdleFrameCallbackPacing {
        refresh_mhz: refresh_144,
        unpaced_present_active: false,
        post_flip_immediate_available: false,
    };
    assert_eq!(
        (
            vrr_off_ready.interval(),
            vrr_off_unready.wait(Duration::from_millis(2)),
            vrr_off_ready.should_send(Duration::from_millis(2)),
            vrr_off_unready.should_send(fixed),
        ),
        (fixed, fixed - Duration::from_millis(2), false, true)
    );

    let mut ctrl = make_vrr_controller(VrrMode::On, true);
    ctrl.mark_committed(true);
    ctrl.on_vblank();

    let post_flip = IdleFrameCallbackPacing {
        refresh_mhz: refresh_144,
        unpaced_present_active: ctrl.is_active(),
        post_flip_immediate_available: ctrl.post_flip_idle_cb_ready(),
    };
    assert_eq!(
        (
            ctrl.post_flip_idle_cb_ready(),
            post_flip.interval(),
            post_flip.wait(Duration::ZERO),
            post_flip.should_send(Duration::ZERO)
        ),
        (true, Duration::ZERO, Duration::ZERO, true)
    );

    ctrl.consume_post_flip_idle_cb();
    let consumed = IdleFrameCallbackPacing {
        refresh_mhz: refresh_144,
        unpaced_present_active: ctrl.is_active(),
        post_flip_immediate_available: ctrl.post_flip_idle_cb_ready(),
    };
    assert_eq!(
        (
            ctrl.post_flip_idle_cb_ready(),
            consumed.interval(),
            consumed.wait(Duration::from_millis(2)),
            consumed.should_send(Duration::from_millis(2)),
            consumed.should_send(fixed),
        ),
        (false, fixed, fixed - Duration::from_millis(2), false, true)
    );
}

fn async_tearing_pacing(
    ctrl: &DrmVrrController,
    tearing_active: bool,
    ready: bool,
) -> IdleFrameCallbackPacing {
    IdleFrameCallbackPacing::from_sources(
        144_000,
        IdleFramePacingSources {
            vrr_active: ctrl.is_active(),
            vrr_post_flip_ready: ctrl.post_flip_idle_cb_ready(),
            direct_scanout_tearing_active: tearing_active,
            async_flip_post_flip_ready: ready,
        },
    )
}

#[test]
fn async_tearing_client_frame_callback_pacing_delivers_post_flip_immediately_and_avoids_busy_spin()
{
    let fixed = drm_frame_interval(144_000);
    let mut async_cb = DrmAsyncFlipIdleCbState::default();
    let mut ctrl = make_vrr_controller(VrrMode::Off, false);

    let initial_ready = async_cb.is_ready();
    async_cb.on_vblank(false, false);
    let after_non_direct_vblank = async_cb.is_ready();
    async_cb.on_vblank(true, false);
    let synced = async_tearing_pacing(&ctrl, true, async_cb.is_ready());
    assert_eq!(
        (
            initial_ready,
            after_non_direct_vblank,
            async_cb.is_ready(),
            synced.unpaced_present_active,
            synced.post_flip_immediate_available,
            synced.interval()
        ),
        (false, false, false, true, false, fixed)
    );

    async_cb.on_vblank(true, true);
    let armed = async_tearing_pacing(&ctrl, true, async_cb.is_ready());
    let inactive = async_tearing_pacing(&ctrl, false, async_cb.is_ready());
    assert_eq!(
        (
            async_cb.is_ready(),
            armed.unpaced_present_active,
            armed.post_flip_immediate_available,
            armed.interval(),
            armed.wait(Duration::ZERO),
            armed.should_send(Duration::ZERO),
            inactive.unpaced_present_active,
            inactive.post_flip_immediate_available,
            inactive.wait(Duration::from_millis(2)),
            inactive.should_send(Duration::from_millis(2)),
        ),
        (
            true,
            true,
            true,
            Duration::ZERO,
            Duration::ZERO,
            true,
            false,
            false,
            fixed - Duration::from_millis(2),
            false,
        )
    );

    async_cb.consume();
    let consumed = async_tearing_pacing(&ctrl, true, async_cb.is_ready());
    assert_eq!(
        (
            async_cb.is_ready(),
            consumed.interval(),
            consumed.wait(Duration::from_millis(2)),
            consumed.should_send(Duration::from_millis(2)),
            consumed.should_send(fixed)
        ),
        (false, fixed, fixed - Duration::from_millis(2), false, true)
    );

    async_cb.on_vblank(true, true);
    let armed_before_reset = async_cb.is_ready();
    async_cb.reset();
    ctrl.reset_committed_state();
    assert_eq!((armed_before_reset, async_cb.is_ready()), (true, false));
}

mod vrr_mocks {
    use std::cell::{Cell, RefCell};

    use smithay::backend::drm::PlaneState;

    use super::DrmVrrSurfaceOps;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum FakeSurfaceError {
        InvalidArg,
    }

    impl std::fmt::Display for FakeSurfaceError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("EINVAL")
        }
    }

    pub(super) struct FakeVrrSurface {
        pub(super) staged_vrr: Cell<bool>,
        pub(super) fail_all_with_cursor: Cell<bool>,
        pub(super) fail_vrr_enable: Cell<bool>,
        pub(super) fail_non_modeset_toggle: Cell<bool>,
        vrr_calls: RefCell<Vec<bool>>,
        commits: RefCell<Vec<(bool, bool)>>,
    }

    impl FakeVrrSurface {
        pub(super) fn new() -> Self {
            Self {
                staged_vrr: Cell::new(false),
                fail_all_with_cursor: Cell::new(false),
                fail_vrr_enable: Cell::new(false),
                fail_non_modeset_toggle: Cell::new(false),
                vrr_calls: RefCell::new(Vec::new()),
                commits: RefCell::new(Vec::new()),
            }
        }

        fn should_fail(&self, vrr: bool, allow_modeset: bool) -> bool {
            let vrr_rejected = self.fail_vrr_enable.get() && vrr;
            let modeset_needed = !allow_modeset && self.fail_non_modeset_toggle.get() && vrr;
            self.fail_all_with_cursor.get() || vrr_rejected || modeset_needed
        }
    }

    impl<'a> DrmVrrSurfaceOps<'a> for FakeVrrSurface {
        type Error = FakeSurfaceError;

        fn commit_pending(&self) -> bool {
            false
        }

        fn use_vrr(&self, enabled: bool) -> Result<(), Self::Error> {
            self.staged_vrr.set(enabled);
            self.vrr_calls.borrow_mut().push(enabled);
            Ok(())
        }

        fn commit_planes(&self, _planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error> {
            let vrr = self.staged_vrr.get();
            self.commits.borrow_mut().push((true, vrr));
            if self.should_fail(vrr, true) {
                return Err(FakeSurfaceError::InvalidArg);
            }
            Ok(())
        }

        fn page_flip_planes(&self, _planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error> {
            let vrr = self.staged_vrr.get();
            self.commits.borrow_mut().push((false, vrr));
            if self.should_fail(vrr, false) {
                return Err(FakeSurfaceError::InvalidArg);
            }
            Ok(())
        }

        fn is_busy(_err: &Self::Error) -> bool {
            false
        }
    }
}

#[test]
fn vrr_fallback_keeps_vrr_enabled_when_unrelated_cursor_error_fails_both_commits() {
    use vrr_mocks::{FakeSurfaceError, FakeVrrSurface};

    let surf = FakeVrrSurface::new();
    surf.fail_all_with_cursor.set(true);
    let mut ctrl = make_vrr_controller(VrrMode::On, true);

    let first_err = submit_vrr_test_planes(&surf, &mut ctrl, "DP-1", true);
    assert_eq!(
        (
            first_err,
            ctrl.runtime_disabled_on_error(),
            ctrl.committed_enabled(),
            surf.staged_vrr.get()
        ),
        (Err(FakeSurfaceError::InvalidArg), false, None, false)
    );

    surf.fail_all_with_cursor.set(false);
    let retry_commit = prepare_vrr_for_commit(&surf, "DP-1", &mut ctrl, true);
    assert_eq!(
        (
            retry_commit.toggled,
            retry_commit.target_enabled,
            surf.staged_vrr.get()
        ),
        (true, true, true)
    );
    submit_planes_with_vrr_fallback(
        &surf,
        &mut ctrl,
        VrrPlaneSubmitOptions {
            vrr_commit: retry_commit,
            first_frame: true,
        },
        Vec::new,
    )
    .expect("cursor-disabled retry with re-staged VRR=1 must succeed");
    assert_eq!(
        (ctrl.is_active(), ctrl.runtime_disabled_on_error()),
        (true, false)
    );
}

#[test]
fn vrr_fallback_disables_on_vrr_rejection_and_retries_modeset_on_seamless_rejection() {
    use vrr_mocks::FakeVrrSurface;

    let surf2 = FakeVrrSurface::new();
    surf2.fail_vrr_enable.set(true);
    let mut ctrl2 = make_vrr_controller(VrrMode::On, true);
    submit_vrr_test_planes(&surf2, &mut ctrl2, "DP-1", false)
        .expect("VRR=0 fallback must succeed when only VRR=1 is rejected");
    assert_eq!(
        (
            ctrl2.is_active(),
            ctrl2.runtime_disabled_on_error(),
            ctrl2.committed_enabled()
        ),
        (false, true, Some(false))
    );

    let surf3 = FakeVrrSurface::new();
    surf3.fail_non_modeset_toggle.set(true);
    let mut ctrl3 = make_vrr_controller(VrrMode::On, true);
    submit_vrr_test_planes(&surf3, &mut ctrl3, "HDMI-A-1", false)
        .expect("ALLOW_MODESET retry must succeed");
    assert_eq!(
        (
            ctrl3.is_active(),
            ctrl3.requires_modeset(),
            ctrl3.runtime_disabled_on_error()
        ),
        (true, true, false)
    );
}

#[test]
fn vrr_active_bypasses_late_latch_and_avoids_missed_vblank_headroom_bumps() {
    use crate::frame_scheduling::{
        DEFAULT_SAFETY_HEADROOM_US, FrameSchedulingConfig, LateLatchBypassContext,
        OutputFrameScheduler, RenderScheduleDecision,
    };

    let mut ctrl = make_vrr_controller(VrrMode::On, true);
    ctrl.mark_committed(true);
    let cfg = FrameSchedulingConfig::default();
    let interval_144hz = drm_frame_interval(144_000);
    let t0 = Instant::now();

    let mut scheduler = OutputFrameScheduler::new();
    let _ = scheduler.on_vblank(t0, interval_144hz);
    let early_in_period = t0 + Duration::from_micros(500);
    assert!(matches!(
        scheduler.plan_render(early_in_period, interval_144hz, cfg, false),
        RenderScheduleDecision::WaitUntil(_)
    ));

    let bypass = LateLatchBypassContext {
        first_frame: false,
        vrr_enabled: ctrl.is_active(),
        direct_scanout_tearing_active: false,
        session_lock_pending: false,
    }
    .should_bypass();
    assert_eq!(
        (
            bypass,
            scheduler.plan_render(early_in_period, interval_144hz, cfg, bypass)
        ),
        (true, RenderScheduleDecision::Immediate)
    );

    scheduler.record_frame_submitted(
        early_in_period,
        early_in_period + Duration::from_micros(900),
        interval_144hz,
        cfg,
        true,
        false,
    );
    let slow_vrr_vblank = t0 + Duration::from_micros(20_833);
    let missed = scheduler.on_vblank(slow_vrr_vblank, interval_144hz);
    assert_eq!(
        (
            missed,
            scheduler.missed_vblanks(),
            scheduler.safety_headroom_us()
        ),
        (false, 0, DEFAULT_SAFETY_HEADROOM_US)
    );
}
