// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

pub const CAP_KEYBOARD: u32 = 1;
pub const CAP_POINTER: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapChoice {
    PointerOnly,
    KeyboardAndPointer,
}

impl CapChoice {
    pub const fn bits(self) -> u32 {
        match self {
            Self::PointerOnly => CAP_POINTER,
            Self::KeyboardAndPointer => CAP_KEYBOARD | CAP_POINTER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputCaptureAction {
    CreateSession { caps: CapChoice, persist: bool },
    GetZones,
    CommitValidBarrier,
    CommitInvalidAndStaleBarriers,
    Enable,
    Disable,
    ConnectEisReceiver,
    CrossTopBarrier,
    SendPointerMotion,
    SendPointerButton { pressed: bool },
    SendKeyboardKey { pressed: bool },
    Release { warp_cursor: bool },
    PressReleaseChord,
    PressVtSwitch,
    HotplugSecondOutput,
    RemoveSecondOutput,
    LockSession,
    UnlockSession,
    CloseSession,
    RestartCompositor,
    ProbeWrongCallerAndEisSender,
}

fn c(action: InputCaptureAction, weight: u32) -> Choice<InputCaptureAction> {
    Choice::exact(action).weight(weight)
}

pub fn build_choices() -> Vec<Choice<InputCaptureAction>> {
    vec![
        c(
            InputCaptureAction::CreateSession {
                caps: CapChoice::KeyboardAndPointer,
                persist: true,
            },
            35,
        ),
        c(
            InputCaptureAction::CreateSession {
                caps: CapChoice::PointerOnly,
                persist: false,
            },
            20,
        ),
        c(InputCaptureAction::GetZones, 30),
        c(InputCaptureAction::CommitValidBarrier, 35),
        c(InputCaptureAction::CommitInvalidAndStaleBarriers, 18),
        c(InputCaptureAction::Enable, 35),
        c(InputCaptureAction::Disable, 20),
        c(InputCaptureAction::ConnectEisReceiver, 30),
        c(InputCaptureAction::CrossTopBarrier, 40),
        c(InputCaptureAction::SendPointerMotion, 25),
        c(InputCaptureAction::SendPointerButton { pressed: true }, 20),
        c(InputCaptureAction::SendPointerButton { pressed: false }, 20),
        c(InputCaptureAction::SendKeyboardKey { pressed: true }, 20),
        c(InputCaptureAction::SendKeyboardKey { pressed: false }, 20),
        c(InputCaptureAction::Release { warp_cursor: true }, 25),
        c(InputCaptureAction::Release { warp_cursor: false }, 20),
        c(InputCaptureAction::PressReleaseChord, 25),
        c(InputCaptureAction::PressVtSwitch, 18),
        c(InputCaptureAction::HotplugSecondOutput, 18),
        c(InputCaptureAction::RemoveSecondOutput, 18),
        c(InputCaptureAction::LockSession, 25),
        c(InputCaptureAction::UnlockSession, 25),
        c(InputCaptureAction::CloseSession, 20),
        c(InputCaptureAction::RestartCompositor, 10),
        c(InputCaptureAction::ProbeWrongCallerAndEisSender, 12),
    ]
}
