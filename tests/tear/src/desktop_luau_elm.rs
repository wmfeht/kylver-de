// SPDX-License-Identifier: MIT

mod bundled;
mod checks;
mod ops;
mod scripts;

use kylver_luau::desktop::DesktopWidgetInstance;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DesktopLuauElmAction {
    PureReplay { seed: u64 },
    StaticThemeImmutability,
    FailedUpdateRollback,
    PermissionFailClosed,
    ArmAndReplaceOneShot,
    SwapAfterCancelAtLimit,
    OverflowTimerLimit,
    StaleTimerAndRequestRaces,
    RemovedNodeAndChangeGuard,
    ThemeRefreshPreservesTimers,
    CalendarDstClockJump,
    SuspendResume,
    FaultQuarantineWindow,
    HotReloadAtomic,
    BundledTideReplay,
    BundledMonitorLifecycle,
    BundledMotifDeclarative,
}

pub struct DesktopLuauElmApp {
    pub inst: DesktopWidgetInstance,
    pub now_ms: u64,
    pub theme_rev: u64,
    pub steps: u64,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DesktopLuauElmSnap {
    pub generation: u64,
    pub live_timers: usize,
    pub steps: u64,
}

pub struct DesktopLuauElmHost;

impl Host for DesktopLuauElmHost {
    type App = DesktopLuauElmApp;
    type Action = DesktopLuauElmAction;
    type Reply = ();
    type Snap = DesktopLuauElmSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<DesktopLuauElmApp, Failure> {
        let inst =
            ops::make_model_instance().map_err(|e| Failure::assert("desktop-luau-mount", e))?;
        Ok(DesktopLuauElmApp {
            inst,
            now_ms: 0,
            theme_rev: 1,
            steps: 0,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut DesktopLuauElmApp,
        action: DesktopLuauElmAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        app.steps += 1;
        let res = match action {
            DesktopLuauElmAction::PureReplay { seed } => {
                checks::check_pure_replay_determinism(seed)
            }
            DesktopLuauElmAction::StaticThemeImmutability => {
                checks::check_static_theme_refresh_and_immutability()
            }
            DesktopLuauElmAction::FailedUpdateRollback => {
                checks::check_failed_update_atomic_rollback()
            }
            DesktopLuauElmAction::PermissionFailClosed => checks::check_permission_fail_closed(),
            DesktopLuauElmAction::ArmAndReplaceOneShot => ops::op_arm_and_replace_one_shot(app),
            DesktopLuauElmAction::SwapAfterCancelAtLimit => ops::op_swap_after_cancel_at_limit(app),
            DesktopLuauElmAction::OverflowTimerLimit => ops::op_overflow_timer_limit(app),
            DesktopLuauElmAction::StaleTimerAndRequestRaces => {
                ops::op_stale_timer_and_request_races(app)
            }
            DesktopLuauElmAction::RemovedNodeAndChangeGuard => {
                ops::op_removed_node_and_change_guard(app)
            }
            DesktopLuauElmAction::ThemeRefreshPreservesTimers => {
                ops::op_theme_refresh_preserves_timers(app)
            }
            DesktopLuauElmAction::CalendarDstClockJump => ops::op_calendar_dst_clock_jump(app),
            DesktopLuauElmAction::SuspendResume => ops::op_suspend_resume(app),
            DesktopLuauElmAction::FaultQuarantineWindow => ops::op_fault_quarantine_window(app),
            DesktopLuauElmAction::HotReloadAtomic => ops::op_hot_reload_atomic(app),
            DesktopLuauElmAction::BundledTideReplay => bundled::check_bundled_tide(),
            DesktopLuauElmAction::BundledMonitorLifecycle => bundled::check_bundled_monitor(),
            DesktopLuauElmAction::BundledMotifDeclarative => bundled::check_bundled_motif(),
        };
        if let Err(err) = res.and_then(|()| ops::check_common_invariants(app)) {
            app.err = Some(err);
        }
        Ok(())
    }

    fn observe(&self, app: &DesktopLuauElmApp, _ctx: &HostCtx) -> Option<DesktopLuauElmSnap> {
        Some(DesktopLuauElmSnap {
            generation: app.inst.generation(),
            live_timers: app.inst.live_timer_count(),
            steps: app.steps,
        })
    }
}

pub struct DesktopLuauElmTest;

impl Test for DesktopLuauElmTest {
    type State = ();
    type Action = DesktopLuauElmAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "desktop-luau-elm".to_owned(),
            description: Some(
                "Desktop widget Luau Elm runtime: replay determinism, theme immutability, timer/callback races, rollback, DST/suspend/resume, quarantine, hot-reload, and manifest permissions".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["elm".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("elm", DesktopLuauElmHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<DesktopLuauElmAction>> {
        let step = w.app::<DesktopLuauElmApp>("elm").steps;
        vec![
            Choice::exact(DesktopLuauElmAction::PureReplay {
                seed: step.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 42,
            }),
            Choice::exact(DesktopLuauElmAction::StaticThemeImmutability),
            Choice::exact(DesktopLuauElmAction::FailedUpdateRollback),
            Choice::exact(DesktopLuauElmAction::PermissionFailClosed),
            Choice::exact(DesktopLuauElmAction::ArmAndReplaceOneShot),
            Choice::exact(DesktopLuauElmAction::SwapAfterCancelAtLimit),
            Choice::exact(DesktopLuauElmAction::OverflowTimerLimit),
            Choice::exact(DesktopLuauElmAction::StaleTimerAndRequestRaces),
            Choice::exact(DesktopLuauElmAction::RemovedNodeAndChangeGuard),
            Choice::exact(DesktopLuauElmAction::ThemeRefreshPreservesTimers),
            Choice::exact(DesktopLuauElmAction::CalendarDstClockJump),
            Choice::exact(DesktopLuauElmAction::SuspendResume),
            Choice::exact(DesktopLuauElmAction::FaultQuarantineWindow),
            Choice::exact(DesktopLuauElmAction::HotReloadAtomic),
            Choice::exact(DesktopLuauElmAction::BundledTideReplay),
            Choice::exact(DesktopLuauElmAction::BundledMonitorLifecycle),
            Choice::exact(DesktopLuauElmAction::BundledMotifDeclarative),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: DesktopLuauElmAction) -> Result<(), Failure> {
        w.send("elm", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<DesktopLuauElmApp>("elm");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
