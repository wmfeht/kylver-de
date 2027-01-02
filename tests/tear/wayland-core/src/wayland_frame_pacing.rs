// SPDX-License-Identifier: MIT

mod choices;
mod engine;
mod probes;

use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

use kylver_compositor::state::KylverState;
use smithay::reexports::wayland_server::Display;

use engine::FramePacingEngine;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeKind {
    SandboxVisibility,
    FifoErrorAlreadyExists,
    FifoErrorSurfaceDestroyedSet,
    FifoErrorSurfaceDestroyedWait,
    FifoDestroyOnDeadSurface,
    FifoManagerDestroyPreservesChild,
    TimerErrorCommitTimerExists,
    TimerErrorSurfaceDestroyed,
    TimerErrorInvalidNsecBoundary,
    TimerErrorTimestampExists,
    TimerErrorTimestampExistsAfterReattach,
    TimerManagerDestroyPreservesChild,
    FifoReattachAndDoubleBuffer,
    FifoMergeIntoOrSemantics,
    FifoSyncSubsurfaceIgnoresWait,
    FifoSyncSubsurfaceMultipleSetBarriers,
    CommitTimingSyncobjOrdering,
    CommitTimingPerSurfaceCutoff,
    CommitTimingFixedVsImmediateCutoff,
    CommitTimingShortRealWakeup,
    PureModelDifferential,
    FifoAndTimerStaleSnapshotSuperseded,
    TimerHeapBoundedAndCleared,
    SyncSubsurfaceSetThenDesyncWait,
    UnmapAndChildDestroyFlushBlockerCleared,
    LockSurfaceSubsurfaceAndDpmsVisibility,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FramePacingAction {
    FifoSetBarrier {
        slot: u8,
    },
    FifoWaitBarrier {
        slot: u8,
    },
    FifoDestroyReattach {
        slot: u8,
    },
    TimerSetTimestamp {
        slot: u8,
        offset_ms: i64,
    },
    TimerDestroyReattach {
        slot: u8,
    },
    AttachAcquireBlocker {
        slot: u8,
    },
    SignalAcquireBlocker {
        slot: u8,
    },
    Commit {
        slot: u8,
        new_buffer: bool,
        unmap: bool,
    },
    CaptureSnapshot,
    PresentSnapshot {
        stale_index: Option<u8>,
        async_flip: bool,
        interval_ms: u32,
    },
    HeadlessVblankTick,
    AdvanceFallbackPast1s,
    PollTimers {
        advance_ms: u32,
        fixed_vblank_extra_ms: u32,
    },
    ToggleWorkspaceHidden(bool),
    PollOutputUnavailable,
    ClearAllDpmsOff,
    FlushPendingCleared,
    RecreateOrDestroySlot {
        slot: u8,
    },
    ToggleSecondaryClient,
    RunProbe(ProbeKind),
}

pub struct FramePacingApp {
    engine: FramePacingEngine,
    probe_server: Option<(Display<KylverState>, KylverState)>,
    err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FramePacingSnap {
    active_fifo_count: usize,
    pending_timer_count: usize,
    applied_buffer_commits: u64,
    stale_snapshots: usize,
    secondary_connected: bool,
}

impl FramePacingApp {
    fn open() -> Result<Self, Failure> {
        let engine =
            FramePacingEngine::new().map_err(|e| Failure::assert("open-frame-pacing", e))?;
        Ok(Self {
            engine,
            probe_server: None,
            err: None,
        })
    }

    fn step(&mut self, action: FramePacingAction) {
        self.err = None;
        let res = match action {
            FramePacingAction::RunProbe(kind) => probes::run_probe(&mut self.probe_server, kind),
            other => self.engine.step(other),
        };
        if let Err(err) = res {
            self.err = Some(err);
        }
    }

    fn snap(&self) -> FramePacingSnap {
        self.engine.snap()
    }
}

pub struct FramePacingHost;

impl Host for FramePacingHost {
    type App = LocalBox<FramePacingApp>;
    type Action = FramePacingAction;
    type Reply = ();
    type Snap = FramePacingSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<FramePacingApp>, Failure> {
        LocalBox::new(FramePacingApp::open)
    }

    fn act(
        &self,
        app: &mut LocalBox<FramePacingApp>,
        action: FramePacingAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| inner.step(action));
        Ok(())
    }

    fn observe(&self, app: &LocalBox<FramePacingApp>, _ctx: &HostCtx) -> Option<FramePacingSnap> {
        Some(app.exec(|inner| inner.snap()))
    }
}

pub struct WaylandFramePacingTest;

impl Test for WaylandFramePacingTest {
    type State = ();
    type Action = FramePacingAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wayland-frame-pacing".to_owned(),
            description: Some(
                "Wayland wp_fifo_manager_v1 and wp_commit_timing_manager_v1 wire protocol, sandbox visibility, error probes, double-buffering, stale snapshots, async-flip, occlusion/unmap/DPMS/sync-subsurface, commit-timing cutoffs, syncobj coordination, and lifecycle cleanup"
                    .to_owned(),
            ),
            max_steps: Some(40),
            bug: None,
            services: None,
            hosts: vec!["frame-pacing".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("frame-pacing", FramePacingHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<FramePacingAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: FramePacingAction) -> Result<(), Failure> {
        w.send("frame-pacing", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<FramePacingApp>>("frame-pacing")
            .exec(|app| app.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
