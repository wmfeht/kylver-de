// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionLockIdleAction {
    LockerRequestLock(u8),
    PresentLockedFrames,
    CommitLockSurface {
        locker: u8,
        output_idx: u8,
    },
    DestroyPendingLock(u8),
    UnlockAndDestroy(u8),
    CrashDisconnectLocker(u8),
    AddSecondaryOutput,
    RemoveSecondaryOutput,
    InjectInput,
    TriggerIdleTimeout,
    PollIdleNoTimeout,
    UserActivity,
    CreateInhibitor,
    DestroyInhibitor,
    UnmapAppSurface,
    RemapAppSurface,
    SwitchWorkspace(u32),
    SetDpmsOff,
    SetDpmsOn,
    LogindPrepareForSleep(bool),
    LogindDeadlineTick {
        advance_ms: u64,
    },
    LogindAdminUnlock,
    SupervisorTick {
        advance_ms: u64,
        child_exited_ok: Option<bool>,
    },
}

pub fn build_choices() -> Vec<Choice<SessionLockIdleAction>> {
    vec![
        Choice::exact(SessionLockIdleAction::LockerRequestLock(0)).weight(8),
        Choice::exact(SessionLockIdleAction::LockerRequestLock(1)).weight(6),
        Choice::exact(SessionLockIdleAction::PresentLockedFrames).weight(8),
        Choice::exact(SessionLockIdleAction::CommitLockSurface {
            locker: 0,
            output_idx: 0,
        })
        .weight(6),
        Choice::exact(SessionLockIdleAction::CommitLockSurface {
            locker: 0,
            output_idx: 1,
        })
        .weight(4),
        Choice::exact(SessionLockIdleAction::CommitLockSurface {
            locker: 1,
            output_idx: 0,
        })
        .weight(4),
        Choice::exact(SessionLockIdleAction::DestroyPendingLock(0)).weight(3),
        Choice::exact(SessionLockIdleAction::DestroyPendingLock(1)).weight(3),
        Choice::exact(SessionLockIdleAction::UnlockAndDestroy(0)).weight(6),
        Choice::exact(SessionLockIdleAction::UnlockAndDestroy(1)).weight(4),
        Choice::exact(SessionLockIdleAction::CrashDisconnectLocker(0)).weight(5),
        Choice::exact(SessionLockIdleAction::CrashDisconnectLocker(1)).weight(4),
        Choice::exact(SessionLockIdleAction::AddSecondaryOutput).weight(4),
        Choice::exact(SessionLockIdleAction::RemoveSecondaryOutput).weight(4),
        Choice::exact(SessionLockIdleAction::InjectInput).weight(7),
        Choice::exact(SessionLockIdleAction::TriggerIdleTimeout).weight(7),
        Choice::exact(SessionLockIdleAction::PollIdleNoTimeout).weight(3),
        Choice::exact(SessionLockIdleAction::UserActivity).weight(5),
        Choice::exact(SessionLockIdleAction::CreateInhibitor).weight(5),
        Choice::exact(SessionLockIdleAction::DestroyInhibitor).weight(5),
        Choice::exact(SessionLockIdleAction::UnmapAppSurface).weight(3),
        Choice::exact(SessionLockIdleAction::RemapAppSurface).weight(4),
        Choice::exact(SessionLockIdleAction::SwitchWorkspace(1)).weight(3),
        Choice::exact(SessionLockIdleAction::SwitchWorkspace(2)).weight(3),
        Choice::exact(SessionLockIdleAction::SetDpmsOff).weight(3),
        Choice::exact(SessionLockIdleAction::SetDpmsOn).weight(4),
        Choice::exact(SessionLockIdleAction::LogindPrepareForSleep(true)).weight(4),
        Choice::exact(SessionLockIdleAction::LogindPrepareForSleep(false)).weight(4),
        Choice::exact(SessionLockIdleAction::LogindDeadlineTick { advance_ms: 2_000 }).weight(3),
        Choice::exact(SessionLockIdleAction::LogindDeadlineTick { advance_ms: 4_500 }).weight(3),
        Choice::exact(SessionLockIdleAction::LogindAdminUnlock).weight(3),
        Choice::exact(SessionLockIdleAction::SupervisorTick {
            advance_ms: 300,
            child_exited_ok: None,
        })
        .weight(4),
        Choice::exact(SessionLockIdleAction::SupervisorTick {
            advance_ms: 1_000,
            child_exited_ok: Some(false),
        })
        .weight(3),
        Choice::exact(SessionLockIdleAction::SupervisorTick {
            advance_ms: 5_500,
            child_exited_ok: Some(true),
        })
        .weight(3),
    ]
}
