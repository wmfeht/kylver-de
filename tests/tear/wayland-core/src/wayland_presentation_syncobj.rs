// SPDX-License-Identifier: MIT

mod choices;
mod commit_rules;
mod drm_policies;
mod sync_pool;
mod wayland_pres;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

use drm_policies::{
    CrossGpuArgs, DamageArgs, DpmsLidArgs, DrmPolicyHarness, PatchArgs, SchedulerArgs,
};
use sync_pool::{SyncPoolHarness, SyncobjWireArgs};
use wayland_pres::{ContentTypeArg, FrameSpec, WaylandPresHarness};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PresSyncAction {
    QueueFeedback,
    CompleteFrame(FrameSpec),
    DiscardFrame,
    SetMapped(bool),
    DestroySurface,
    SetTearingHint { wants_async: bool, commit: bool },
    DestroyTearing,
    ProbeDuplicateTearing,
    SetContentType { ct: ContentTypeArg, commit: bool },
    ToggleFullscreen,
    EnqueueRelease { pre_signaled: bool },
    SignalReleasePipe(u8),
    PollReleaseQueue,
    FlushReleaseQueue { drop_queue: bool },
    ExerciseSyncPool { gpu_lost: bool },
    CheckSyncobjWire(SyncobjWireArgs),
    CheckSyncobjCommitRules,
    CheckCrossGpu(CrossGpuArgs),
    StepDamage(DamageArgs),
    CheckStagingReuse(u8),
    StepScheduler(SchedulerArgs),
    StepCalibrationPatch(PatchArgs),
    CheckDpmsLid(DpmsLidArgs),
}

pub struct PresSyncApp {
    pres: WaylandPresHarness,
    sync: SyncPoolHarness,
    drm: DrmPolicyHarness,
    err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PresSyncSnap {
    presented_count: usize,
    discarded_count: usize,
    pending_release_len: usize,
    missed_vblanks: u64,
}

impl PresSyncApp {
    fn open() -> Result<Self, Failure> {
        let pres =
            WaylandPresHarness::new().map_err(|e| Failure::assert("open-pres-wayland", e))?;
        let sync = SyncPoolHarness::new().map_err(|e| Failure::assert("open-sync-pool", e))?;
        let drm = DrmPolicyHarness::new();
        Ok(Self {
            pres,
            sync,
            drm,
            err: None,
        })
    }

    fn step(&mut self, action: PresSyncAction) {
        self.err = None;
        let res = match action {
            PresSyncAction::QueueFeedback
            | PresSyncAction::CompleteFrame(_)
            | PresSyncAction::DiscardFrame
            | PresSyncAction::SetMapped(_)
            | PresSyncAction::DestroySurface
            | PresSyncAction::SetTearingHint { .. }
            | PresSyncAction::DestroyTearing
            | PresSyncAction::ProbeDuplicateTearing
            | PresSyncAction::SetContentType { .. }
            | PresSyncAction::ToggleFullscreen => self.step_pres(action),
            PresSyncAction::EnqueueRelease { .. }
            | PresSyncAction::SignalReleasePipe(_)
            | PresSyncAction::PollReleaseQueue
            | PresSyncAction::FlushReleaseQueue { .. }
            | PresSyncAction::ExerciseSyncPool { .. }
            | PresSyncAction::CheckSyncobjWire(_) => self.step_sync(action),
            PresSyncAction::CheckSyncobjCommitRules => commit_rules::check_commit_rules(),
            _ => self.step_drm(action),
        };
        if let Err(err) = res {
            self.err = Some(err);
        }
    }

    fn step_pres(&mut self, action: PresSyncAction) -> Result<(), (String, String)> {
        match action {
            PresSyncAction::QueueFeedback => self.pres.queue_feedback(),
            PresSyncAction::CompleteFrame(spec) => self.pres.complete_frame(spec),
            PresSyncAction::DiscardFrame => self.pres.discard_frame(),
            PresSyncAction::SetMapped(m) => self.pres.unmap_or_remap(m),
            PresSyncAction::DestroySurface => self.pres.destroy_surface(),
            PresSyncAction::SetTearingHint {
                wants_async,
                commit,
            } => self.pres.set_tearing_hint(wants_async, commit),
            PresSyncAction::DestroyTearing => self.pres.destroy_tearing(),
            PresSyncAction::ProbeDuplicateTearing => self.pres.probe_duplicate_tearing(),
            PresSyncAction::SetContentType { ct, commit } => self.pres.set_content_type(ct, commit),
            PresSyncAction::ToggleFullscreen => self.pres.toggle_fullscreen(),
            _ => unreachable!(),
        }
    }

    fn step_sync(&mut self, action: PresSyncAction) -> Result<(), (String, String)> {
        match action {
            PresSyncAction::EnqueueRelease { pre_signaled } => {
                self.sync.enqueue_release(pre_signaled)
            }
            PresSyncAction::SignalReleasePipe(which) => self.sync.signal_pipe(which),
            PresSyncAction::PollReleaseQueue => self.sync.poll_queue(),
            PresSyncAction::FlushReleaseQueue { drop_queue } => {
                self.sync.signal_all_or_drop(drop_queue)
            }
            PresSyncAction::ExerciseSyncPool { gpu_lost } => {
                self.sync.exercise_explicit_sync_pool(gpu_lost)
            }
            PresSyncAction::CheckSyncobjWire(args) => self.sync.check_syncobj_wire_rules(args),
            _ => unreachable!(),
        }
    }

    fn step_drm(&mut self, action: PresSyncAction) -> Result<(), (String, String)> {
        match action {
            PresSyncAction::CheckCrossGpu(args) => self.drm.check_cross_gpu_policy(args),
            PresSyncAction::StepDamage(args) => self.drm.step_damage_triple_buffer(args),
            PresSyncAction::CheckStagingReuse(case) => self.drm.check_staging_reuse(case),
            PresSyncAction::StepScheduler(args) => self.drm.step_frame_scheduler(args),
            PresSyncAction::StepCalibrationPatch(args) => self.drm.step_calibration_patch(args),
            PresSyncAction::CheckDpmsLid(args) => self.drm.step_dpms_lid(args),
            _ => unreachable!(),
        }
    }

    fn snap(&self) -> PresSyncSnap {
        PresSyncSnap {
            presented_count: self.pres.presented_count,
            discarded_count: self.pres.discarded_count,
            pending_release_len: self.sync.pending_len(),
            missed_vblanks: self.drm.missed_vblanks(),
        }
    }
}

pub struct PresSyncHost;

impl Host for PresSyncHost {
    type App = LocalBox<PresSyncApp>;
    type Action = PresSyncAction;
    type Reply = ();
    type Snap = PresSyncSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<PresSyncApp>, Failure> {
        LocalBox::new(PresSyncApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<PresSyncApp>,
        action: PresSyncAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &LocalBox<PresSyncApp>, _ctx: &HostCtx) -> Option<PresSyncSnap> {
        Some(app.exec(|inner| inner.snap()))
    }
}

pub struct WaylandPresentationSyncobjTest;

impl Test for WaylandPresentationSyncobjTest {
    type State = ();
    type Action = PresSyncAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-presentation-syncobj".to_owned(),
            description: Some(
                "Wayland wp_presentation, wp_tearing_control_v1, wp_content_type_v1, explicit syncobj validation and pool lifecycle, cross-GPU/damage/scheduler/HDR/DPMS policies"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["pres-sync".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("pres-sync", PresSyncHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PresSyncAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: PresSyncAction) -> Result<(), Failure> {
        w.send("pres-sync", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<PresSyncApp>>("pres-sync")
            .exec(|app| app.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
