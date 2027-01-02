// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::{FramePacingAction, ProbeKind};

pub(super) fn all() -> Vec<Choice<FramePacingAction>> {
    let mut out = Vec::new();
    append_surface_actions(&mut out);
    append_presentation_and_fallback_actions(&mut out);
    append_probes(&mut out);
    out
}

fn append_surface_actions(out: &mut Vec<Choice<FramePacingAction>>) {
    for slot in [0u8, 1, 2] {
        let w = if slot == 2 { 2 } else { 4 };
        out.push(Choice::exact(FramePacingAction::FifoSetBarrier { slot }).weight(w));
        out.push(Choice::exact(FramePacingAction::FifoWaitBarrier { slot }).weight(w));
        out.push(Choice::exact(FramePacingAction::FifoDestroyReattach {
            slot,
        }));
        out.push(
            Choice::exact(FramePacingAction::TimerSetTimestamp {
                slot,
                offset_ms: -50,
            })
            .weight(2),
        );
        out.push(
            Choice::exact(FramePacingAction::TimerSetTimestamp {
                slot,
                offset_ms: 10_000,
            })
            .weight(3),
        );
        out.push(
            Choice::exact(FramePacingAction::TimerSetTimestamp {
                slot,
                offset_ms: 20_000,
            })
            .weight(2),
        );
        out.push(Choice::exact(FramePacingAction::TimerDestroyReattach {
            slot,
        }));
        out.push(Choice::exact(FramePacingAction::AttachAcquireBlocker { slot }).weight(2));
        out.push(Choice::exact(FramePacingAction::SignalAcquireBlocker { slot }).weight(2));
        out.push(
            Choice::exact(FramePacingAction::Commit {
                slot,
                new_buffer: true,
                unmap: false,
            })
            .weight(6),
        );
        out.push(Choice::exact(FramePacingAction::Commit {
            slot,
            new_buffer: false,
            unmap: false,
        }));
        out.push(Choice::exact(FramePacingAction::Commit {
            slot,
            new_buffer: false,
            unmap: true,
        }));
        out.push(Choice::exact(FramePacingAction::RecreateOrDestroySlot {
            slot,
        }));
    }
}

fn append_presentation_and_fallback_actions(out: &mut Vec<Choice<FramePacingAction>>) {
    out.push(Choice::exact(FramePacingAction::CaptureSnapshot).weight(4));
    out.push(
        Choice::exact(FramePacingAction::PresentSnapshot {
            stale_index: None,
            async_flip: false,
            interval_ms: 16,
        })
        .weight(4),
    );
    out.push(
        Choice::exact(FramePacingAction::PresentSnapshot {
            stale_index: Some(0),
            async_flip: false,
            interval_ms: 16,
        })
        .weight(4),
    );
    out.push(
        Choice::exact(FramePacingAction::PresentSnapshot {
            stale_index: None,
            async_flip: true,
            interval_ms: 250,
        })
        .weight(2),
    );
    out.push(Choice::exact(FramePacingAction::PresentSnapshot {
        stale_index: None,
        async_flip: true,
        interval_ms: 0,
    }));
    out.push(Choice::exact(FramePacingAction::HeadlessVblankTick).weight(3));
    out.push(Choice::exact(FramePacingAction::AdvanceFallbackPast1s).weight(2));
    out.push(
        Choice::exact(FramePacingAction::PollTimers {
            advance_ms: 5_000,
            fixed_vblank_extra_ms: 0,
        })
        .weight(2),
    );
    out.push(
        Choice::exact(FramePacingAction::PollTimers {
            advance_ms: 4_995,
            fixed_vblank_extra_ms: 10,
        })
        .weight(2),
    );
    out.push(
        Choice::exact(FramePacingAction::PollTimers {
            advance_ms: 10_005,
            fixed_vblank_extra_ms: 0,
        })
        .weight(3),
    );
    out.push(Choice::exact(FramePacingAction::ToggleWorkspaceHidden(
        true,
    )));
    out.push(Choice::exact(FramePacingAction::ToggleWorkspaceHidden(false)).weight(2));
    out.push(Choice::exact(FramePacingAction::PollOutputUnavailable));
    out.push(Choice::exact(FramePacingAction::ClearAllDpmsOff));
    out.push(Choice::exact(FramePacingAction::FlushPendingCleared).weight(2));
    out.push(Choice::exact(FramePacingAction::ToggleSecondaryClient).weight(2));
}

fn append_probes(out: &mut Vec<Choice<FramePacingAction>>) {
    for kind in [
        ProbeKind::SandboxVisibility,
        ProbeKind::FifoErrorAlreadyExists,
        ProbeKind::FifoErrorSurfaceDestroyedSet,
        ProbeKind::FifoErrorSurfaceDestroyedWait,
        ProbeKind::FifoDestroyOnDeadSurface,
        ProbeKind::FifoManagerDestroyPreservesChild,
        ProbeKind::TimerErrorCommitTimerExists,
        ProbeKind::TimerErrorSurfaceDestroyed,
        ProbeKind::TimerErrorInvalidNsecBoundary,
        ProbeKind::TimerErrorTimestampExists,
        ProbeKind::TimerErrorTimestampExistsAfterReattach,
        ProbeKind::TimerManagerDestroyPreservesChild,
        ProbeKind::FifoReattachAndDoubleBuffer,
        ProbeKind::FifoMergeIntoOrSemantics,
        ProbeKind::FifoSyncSubsurfaceIgnoresWait,
        ProbeKind::FifoSyncSubsurfaceMultipleSetBarriers,
        ProbeKind::CommitTimingSyncobjOrdering,
        ProbeKind::CommitTimingPerSurfaceCutoff,
        ProbeKind::CommitTimingFixedVsImmediateCutoff,
        ProbeKind::CommitTimingShortRealWakeup,
        ProbeKind::PureModelDifferential,
        ProbeKind::FifoAndTimerStaleSnapshotSuperseded,
        ProbeKind::TimerHeapBoundedAndCleared,
        ProbeKind::SyncSubsurfaceSetThenDesyncWait,
        ProbeKind::UnmapAndChildDestroyFlushBlockerCleared,
        ProbeKind::LockSurfaceSubsurfaceAndDpmsVisibility,
    ] {
        out.push(Choice::exact(FramePacingAction::RunProbe(kind)));
    }
}
