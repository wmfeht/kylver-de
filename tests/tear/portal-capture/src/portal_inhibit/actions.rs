// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlagsCase {
    Logout,
    UserSwitch,
    Suspend,
    Idle,
    IdleSuspend,
    LogoutUserSwitch,
    AllValid,
    InvalidZero,
    InvalidUnknownBit,
    InvalidMixed,
}

impl FlagsCase {
    pub const fn bits(self) -> u32 {
        match self {
            Self::Logout => 1,
            Self::UserSwitch => 2,
            Self::Suspend => 4,
            Self::Idle => 8,
            Self::IdleSuspend => 4 | 8,
            Self::LogoutUserSwitch => 1 | 2,
            Self::AllValid => 1 | 2 | 4 | 8,
            Self::InvalidZero => 0,
            Self::InvalidUnknownBit => 16,
            Self::InvalidMixed => 8 | 32,
        }
    }

    pub const fn is_valid(self) -> bool {
        matches!(
            self,
            Self::Logout
                | Self::UserSwitch
                | Self::Suspend
                | Self::Idle
                | Self::IdleSuspend
                | Self::LogoutUserSwitch
                | Self::AllValid
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextCase {
    Normal,
    EmptyAppId,
    Utf8Boundary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionKind {
    BeginQueryEnd,
    CancelQueryEnd,
    Ending,
    Lock,
    Unlock,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InhibitAction {
    Inhibit {
        slot: u8,
        owner: u8,
        flags: FlagsCase,
        text: TextCase,
    },
    CloseInhibit {
        slot: u8,
        caller: u8,
    },
    DisconnectOwner {
        owner: u8,
    },
    CreateMonitor {
        slot: u8,
        owner: u8,
        duplicate: bool,
        invalid_path: bool,
    },
    CloseMonitor {
        slot: u8,
        caller: u8,
    },
    QueryEndResponse {
        slot: u8,
        caller: u8,
    },
    SessionTransition(TransitionKind),
    AdvanceIdleClock,
    SurfaceInhibitToggle,
    DirectClientStep {
        destroy_manager_first: bool,
    },
    StopCompositor,
    StartCompositor,
    RestartCompositor,
    ProbeProtocolErrors,
    ProbeSandboxGating,
    ProbeBridgeCaps,
    ProbeDbusWire,
    ProbeMonitorCreateCloseRace,
    ProbeStaleInhibitAndMonitor,
}

fn push_inhibit_choices(choices: &mut Vec<Choice<InhibitAction>>) {
    let flag_cases = [
        FlagsCase::Logout,
        FlagsCase::UserSwitch,
        FlagsCase::Suspend,
        FlagsCase::Idle,
        FlagsCase::IdleSuspend,
        FlagsCase::LogoutUserSwitch,
        FlagsCase::AllValid,
        FlagsCase::InvalidZero,
        FlagsCase::InvalidUnknownBit,
        FlagsCase::InvalidMixed,
    ];
    let text_cases = [
        TextCase::Normal,
        TextCase::EmptyAppId,
        TextCase::Utf8Boundary,
    ];
    for (idx, flags) in flag_cases.iter().copied().enumerate() {
        let slot = u8::try_from(idx % 4).unwrap_or(0);
        let owner = u8::try_from((idx / 2) % 2).unwrap_or(0);
        let text = text_cases[idx % text_cases.len()];
        let weight = if flags.is_valid() { 4 } else { 2 };
        choices.push(
            Choice::exact(InhibitAction::Inhibit {
                slot,
                owner,
                flags,
                text,
            })
            .weight(weight),
        );
    }
    for slot in 0..4_u8 {
        for caller in 0..2_u8 {
            choices.push(Choice::exact(InhibitAction::CloseInhibit { slot, caller }).weight(2));
        }
    }
    for owner in 0..2_u8 {
        choices.push(Choice::exact(InhibitAction::DisconnectOwner { owner }).weight(2));
    }
}

fn push_monitor_choices(choices: &mut Vec<Choice<InhibitAction>>) {
    for slot in 0..3_u8 {
        choices.push(
            Choice::exact(InhibitAction::CreateMonitor {
                slot,
                owner: slot % 2,
                duplicate: false,
                invalid_path: false,
            })
            .weight(3),
        );
        for caller in 0..2_u8 {
            choices.push(Choice::exact(InhibitAction::CloseMonitor { slot, caller }).weight(2));
            choices.push(Choice::exact(InhibitAction::QueryEndResponse { slot, caller }).weight(2));
        }
    }
    choices.push(Choice::exact(InhibitAction::CreateMonitor {
        slot: 0,
        owner: 0,
        duplicate: true,
        invalid_path: false,
    }));
    choices.push(Choice::exact(InhibitAction::CreateMonitor {
        slot: 0,
        owner: 0,
        duplicate: false,
        invalid_path: true,
    }));
    for kind in [
        TransitionKind::BeginQueryEnd,
        TransitionKind::CancelQueryEnd,
        TransitionKind::Ending,
        TransitionKind::Lock,
        TransitionKind::Unlock,
    ] {
        choices.push(Choice::exact(InhibitAction::SessionTransition(kind)).weight(2));
    }
}

pub fn build_choices() -> Vec<Choice<InhibitAction>> {
    let mut choices = Vec::new();
    push_inhibit_choices(&mut choices);
    push_monitor_choices(&mut choices);
    choices.push(Choice::exact(InhibitAction::AdvanceIdleClock).weight(3));
    choices.push(Choice::exact(InhibitAction::SurfaceInhibitToggle).weight(2));
    choices.push(
        Choice::exact(InhibitAction::DirectClientStep {
            destroy_manager_first: false,
        })
        .weight(2),
    );
    choices.push(
        Choice::exact(InhibitAction::DirectClientStep {
            destroy_manager_first: true,
        })
        .weight(2),
    );
    choices.push(Choice::exact(InhibitAction::StopCompositor).weight(2));
    choices.push(Choice::exact(InhibitAction::StartCompositor).weight(2));
    choices.push(Choice::exact(InhibitAction::RestartCompositor).weight(2));
    choices.push(Choice::exact(InhibitAction::ProbeProtocolErrors).weight(2));
    choices.push(Choice::exact(InhibitAction::ProbeSandboxGating).weight(2));
    choices.push(Choice::exact(InhibitAction::ProbeBridgeCaps));
    choices.push(Choice::exact(InhibitAction::ProbeDbusWire));
    choices.push(Choice::exact(InhibitAction::ProbeMonitorCreateCloseRace));
    choices.push(Choice::exact(InhibitAction::ProbeStaleInhibitAndMonitor));
    choices
}
