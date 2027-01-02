// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

pub const CAP_KEYBOARD: u32 = 1;
pub const CAP_POINTER: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapChoice {
    PointerOnly,
    KeyboardOnly,
    KeyboardAndPointer,
}

impl CapChoice {
    pub const fn bits(self) -> u32 {
        match self {
            Self::PointerOnly => CAP_POINTER,
            Self::KeyboardOnly => CAP_KEYBOARD,
            Self::KeyboardAndPointer => CAP_KEYBOARD | CAP_POINTER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BarrierKind {
    TopInclusive,
    RightHalfOpen,
    BottomHalfOpen,
    LeftInclusive,
    SeamAdjacentRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputCaptureAction {
    CreateSession {
        caps: CapChoice,
        persist: bool,
    },
    GetZones,
    CommitValidBarrier {
        kind: BarrierKind,
    },
    CommitInvalidAndStaleBarriers,
    Enable,
    Disable,
    ConnectEisReceiver,
    CrossBarrier {
        subpixel_right: bool,
    },
    SendPointerMotion,
    SendPointerButton {
        pressed: bool,
    },
    SendPointerScroll,
    SendKeyboardKey {
        pressed: bool,
    },
    SendShiftModifier,
    ProbePreCaptureButtonRelease,
    Release {
        warp_cursor: bool,
        stale_activation_id: bool,
    },
    PressReleaseChord,
    PressVtSwitch,
    HotplugSecondOutput,
    RemoveSecondOutput,
    ResizePrimaryOutput,
    LockSession,
    UnlockSession,
    CloseSession,
    RestartCompositor,
    ProbeWrongCallerAndEisSender,
    ProbeSecurityContextSandbox,
    ProbeCustomChordAndIme,
    ProbeHardeningAndLimits,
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
            30,
        ),
        c(
            InputCaptureAction::CreateSession {
                caps: CapChoice::PointerOnly,
                persist: false,
            },
            18,
        ),
        c(
            InputCaptureAction::CreateSession {
                caps: CapChoice::KeyboardOnly,
                persist: false,
            },
            18,
        ),
        c(InputCaptureAction::GetZones, 24),
        c(
            InputCaptureAction::CommitValidBarrier {
                kind: BarrierKind::TopInclusive,
            },
            28,
        ),
        c(
            InputCaptureAction::CommitValidBarrier {
                kind: BarrierKind::RightHalfOpen,
            },
            24,
        ),
        c(
            InputCaptureAction::CommitValidBarrier {
                kind: BarrierKind::BottomHalfOpen,
            },
            12,
        ),
        c(
            InputCaptureAction::CommitValidBarrier {
                kind: BarrierKind::LeftInclusive,
            },
            12,
        ),
        c(
            InputCaptureAction::CommitValidBarrier {
                kind: BarrierKind::SeamAdjacentRight,
            },
            16,
        ),
        c(InputCaptureAction::CommitInvalidAndStaleBarriers, 18),
        c(InputCaptureAction::Enable, 32),
        c(InputCaptureAction::Disable, 18),
        c(InputCaptureAction::ConnectEisReceiver, 28),
        c(
            InputCaptureAction::CrossBarrier {
                subpixel_right: false,
            },
            32,
        ),
        c(
            InputCaptureAction::CrossBarrier {
                subpixel_right: true,
            },
            24,
        ),
        c(InputCaptureAction::SendPointerMotion, 24),
        c(InputCaptureAction::SendPointerButton { pressed: true }, 20),
        c(InputCaptureAction::SendPointerButton { pressed: false }, 20),
        c(InputCaptureAction::SendPointerScroll, 18),
        c(InputCaptureAction::SendKeyboardKey { pressed: true }, 20),
        c(InputCaptureAction::SendKeyboardKey { pressed: false }, 20),
        c(InputCaptureAction::SendShiftModifier, 18),
        c(InputCaptureAction::ProbePreCaptureButtonRelease, 16),
        c(
            InputCaptureAction::Release {
                warp_cursor: true,
                stale_activation_id: false,
            },
            20,
        ),
        c(
            InputCaptureAction::Release {
                warp_cursor: false,
                stale_activation_id: false,
            },
            16,
        ),
        c(
            InputCaptureAction::Release {
                warp_cursor: false,
                stale_activation_id: true,
            },
            14,
        ),
        c(InputCaptureAction::PressReleaseChord, 24),
        c(InputCaptureAction::PressVtSwitch, 18),
        c(InputCaptureAction::HotplugSecondOutput, 18),
        c(InputCaptureAction::RemoveSecondOutput, 16),
        c(InputCaptureAction::ResizePrimaryOutput, 16),
        c(InputCaptureAction::LockSession, 22),
        c(InputCaptureAction::UnlockSession, 22),
        c(InputCaptureAction::CloseSession, 18),
        c(InputCaptureAction::RestartCompositor, 10),
        c(InputCaptureAction::ProbeWrongCallerAndEisSender, 12),
        c(InputCaptureAction::ProbeSecurityContextSandbox, 10),
        c(InputCaptureAction::ProbeCustomChordAndIme, 12),
        c(InputCaptureAction::ProbeHardeningAndLimits, 12),
    ]
}
