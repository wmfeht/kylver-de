// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

pub const XX_CLIENT_COUNT: usize = 3;
pub const XX_SLOTS_PER_CLIENT: usize = 4;
pub const PORTAL_SESSION_COUNT: usize = 3;

pub const EV_O: u32 = 24;
pub const EV_LEFTCTRL: u32 = 29;
pub const EV_A: u32 = 30;
pub const EV_LEFTSHIFT: u32 = 42;
pub const EV_V: u32 = 47;
pub const EV_M: u32 = 50;
pub const EV_LEFTALT: u32 = 56;
pub const EV_F9: u32 = 67;
pub const EV_LEFTMETA: u32 = 125;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CanonicalTrigger {
    CtrlAltM,
    CtrlAltV,
    LoneShiftL,
    FnF9,
    BtnSide,
    BtnExtra,
}

impl CanonicalTrigger {
    pub const ALL: &[Self] = &[
        Self::CtrlAltM,
        Self::CtrlAltV,
        Self::LoneShiftL,
        Self::FnF9,
        Self::BtnSide,
        Self::BtnExtra,
    ];

    pub const fn as_portal_str(self) -> &'static str {
        match self {
            Self::CtrlAltM => "CTRL+ALT+m",
            Self::CtrlAltV => "CTRL+ALT+v",
            Self::LoneShiftL => "Shift_L",
            Self::FnF9 => "F9",
            Self::BtnSide => "BTN_SIDE",
            Self::BtnExtra => "BTN_EXTRA",
        }
    }

    pub const fn is_lone_modifier(self) -> bool {
        matches!(self, Self::LoneShiftL)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TriggerSpec {
    CtrlAltM,
    CtrlAltUpperM,
    CtrlAltV,
    LoneShiftL,
    FnF9,
    BtnSide,
    BtnExtra,
    CompOverview,
    UnsafePrimaryBtn,
    UnsafeTypingKey,
    UnsafeDeadKey,
    UnknownModBits,
}

impl TriggerSpec {
    pub fn canonical(self) -> Option<CanonicalTrigger> {
        match self {
            Self::CtrlAltM | Self::CtrlAltUpperM => Some(CanonicalTrigger::CtrlAltM),
            Self::CtrlAltV => Some(CanonicalTrigger::CtrlAltV),
            Self::LoneShiftL => Some(CanonicalTrigger::LoneShiftL),
            Self::FnF9 => Some(CanonicalTrigger::FnF9),
            Self::BtnSide => Some(CanonicalTrigger::BtnSide),
            Self::BtnExtra => Some(CanonicalTrigger::BtnExtra),
            Self::CompOverview
            | Self::UnsafePrimaryBtn
            | Self::UnsafeTypingKey
            | Self::UnsafeDeadKey
            | Self::UnknownModBits => None,
        }
    }

    pub const fn portal_str(self) -> &'static str {
        match self {
            Self::CtrlAltM => "CTRL+ALT+m",
            Self::CtrlAltUpperM => "ctrl+alt+M",
            Self::CtrlAltV => "CTRL+ALT+v",
            Self::LoneShiftL => "Shift_L",
            Self::FnF9 => "F9",
            Self::BtnSide => "BTN_SIDE",
            Self::BtnExtra => "BTN_EXTRA",
            Self::CompOverview => "LOGO+o",
            Self::UnsafePrimaryBtn => "BTN_LEFT",
            Self::UnsafeTypingKey => "a",
            Self::UnsafeDeadKey => "dead_acute",
            Self::UnknownModBits => "CTRL+ALT+m",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputKey {
    CtrlAltM,
    CtrlAltV,
    LoneShiftL,
    FnF9,
    PlainA,
    CompOverview,
}

impl InputKey {
    pub const ALL: &[Self] = &[
        Self::CtrlAltM,
        Self::CtrlAltV,
        Self::LoneShiftL,
        Self::FnF9,
        Self::PlainA,
        Self::CompOverview,
    ];

    pub const fn evdev_code(self) -> u32 {
        match self {
            Self::CtrlAltM => EV_M,
            Self::CtrlAltV => EV_V,
            Self::LoneShiftL => EV_LEFTSHIFT,
            Self::FnF9 => EV_F9,
            Self::PlainA => EV_A,
            Self::CompOverview => EV_O,
        }
    }

    pub const fn canonical_trigger(self) -> Option<CanonicalTrigger> {
        match self {
            Self::CtrlAltM => Some(CanonicalTrigger::CtrlAltM),
            Self::CtrlAltV => Some(CanonicalTrigger::CtrlAltV),
            Self::LoneShiftL => Some(CanonicalTrigger::LoneShiftL),
            Self::FnF9 => Some(CanonicalTrigger::FnF9),
            Self::PlainA | Self::CompOverview => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputButton {
    Side,
    Extra,
    Left,
}

impl InputButton {
    pub const ALL: &[Self] = &[Self::Side, Self::Extra, Self::Left];

    pub const fn evdev_code(self) -> u32 {
        match self {
            Self::Side => kylver_compositor::hotkeys::BTN_SIDE,
            Self::Extra => kylver_compositor::hotkeys::BTN_EXTRA,
            Self::Left => kylver_compositor::hotkeys::BTN_LEFT,
        }
    }

    pub const fn canonical_trigger(self) -> Option<CanonicalTrigger> {
        match self {
            Self::Side => Some(CanonicalTrigger::BtnSide),
            Self::Extra => Some(CanonicalTrigger::BtnExtra),
            Self::Left => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptMode {
    #[default]
    Approve,
    Cancel,
    Unavailable,
    RebindToV,
    Disable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PortalApp {
    Alpha,
    Beta,
}

impl PortalApp {
    pub const fn app_id(self) -> &'static str {
        match self {
            Self::Alpha => "org.portal.Alpha",
            Self::Beta => "org.portal.Beta",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum PortalShortcutSlot {
    Ptt,
    Overlay,
}

impl PortalShortcutSlot {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Ptt => "ptt",
            Self::Overlay => "overlay",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlobalShortcutsAction {
    XxConnect {
        client: u8,
    },
    XxDisconnect {
        client: u8,
    },
    XxBind {
        client: u8,
        slot: u8,
        trigger: TriggerSpec,
    },
    XxDestroy {
        client: u8,
        slot: u8,
    },
    PortalCreateSession {
        sess: u8,
        app: PortalApp,
    },
    PortalBindShortcut {
        sess: u8,
        sc: PortalShortcutSlot,
        trigger: TriggerSpec,
        prompt: PromptMode,
    },
    PortalListShortcuts {
        sess: u8,
    },
    PortalConfigureShortcuts {
        sess: u8,
        sc: PortalShortcutSlot,
        trigger: TriggerSpec,
        prompt: PromptMode,
    },
    PortalCloseSession {
        sess: u8,
    },
    PortalWrongCallerProbe {
        sess: u8,
    },
    ExternalStoreEdit {
        app: PortalApp,
        sc: PortalShortcutSlot,
        trigger: CanonicalTrigger,
        enabled: bool,
    },
    SettingsRevoke {
        trigger: CanonicalTrigger,
    },
    PressKey {
        key: InputKey,
    },
    ReleaseKey {
        key: InputKey,
    },
    PressButton {
        btn: InputButton,
    },
    ReleaseButton {
        btn: InputButton,
    },
    PointerAxisScroll,
    ToggleInhibit,
    LockSession,
    UnlockSession,
    ToggleOverview,
    ToggleCompositorOverrideF9 {
        enabled: bool,
    },
    RestartCompositor,
    ProbeSecurityContextGating,
    ProbeTriggerPolicyMatrix,
    ProbeRevokeSurvivesRestart,
    ProbeBridgeLimitsAndCleanup,
    ProbeStoreAndLifecycleHardening,
}

fn push_xx_choices(choices: &mut Vec<Choice<GlobalShortcutsAction>>) {
    let xx_triggers = [
        (TriggerSpec::CtrlAltM, 4),
        (TriggerSpec::CtrlAltUpperM, 2),
        (TriggerSpec::CtrlAltV, 4),
        (TriggerSpec::LoneShiftL, 4),
        (TriggerSpec::FnF9, 3),
        (TriggerSpec::BtnSide, 4),
        (TriggerSpec::BtnExtra, 3),
        (TriggerSpec::CompOverview, 2),
        (TriggerSpec::UnsafePrimaryBtn, 1),
        (TriggerSpec::UnsafeTypingKey, 1),
        (TriggerSpec::UnsafeDeadKey, 1),
        (TriggerSpec::UnknownModBits, 2),
    ];
    for client in 0..u8::try_from(XX_CLIENT_COUNT).unwrap_or(3) {
        choices.push(Choice::exact(GlobalShortcutsAction::XxConnect { client }).weight(2));
        choices.push(Choice::exact(GlobalShortcutsAction::XxDisconnect { client }).weight(2));
        for slot in 0..u8::try_from(XX_SLOTS_PER_CLIENT).unwrap_or(4) {
            choices
                .push(Choice::exact(GlobalShortcutsAction::XxDestroy { client, slot }).weight(2));
        }
    }
    for (idx, &(trigger, weight)) in xx_triggers.iter().enumerate() {
        let client = u8::try_from(idx % XX_CLIENT_COUNT).unwrap_or(0);
        let slot = u8::try_from((idx / XX_CLIENT_COUNT) % XX_SLOTS_PER_CLIENT).unwrap_or(0);
        choices.push(
            Choice::exact(GlobalShortcutsAction::XxBind {
                client,
                slot,
                trigger,
            })
            .weight(weight),
        );
    }
    for client in 0..2_u8 {
        for trigger in [
            TriggerSpec::CtrlAltM,
            TriggerSpec::CtrlAltV,
            TriggerSpec::LoneShiftL,
            TriggerSpec::BtnSide,
            TriggerSpec::UnknownModBits,
            TriggerSpec::UnsafePrimaryBtn,
        ] {
            choices.push(
                Choice::exact(GlobalShortcutsAction::XxBind {
                    client,
                    slot: 0,
                    trigger,
                })
                .weight(3),
            );
        }
    }
}

fn push_portal_choices(choices: &mut Vec<Choice<GlobalShortcutsAction>>) {
    for sess in 0..u8::try_from(PORTAL_SESSION_COUNT).unwrap_or(3) {
        let app = if sess == 2 {
            PortalApp::Beta
        } else {
            PortalApp::Alpha
        };
        choices.push(
            Choice::exact(GlobalShortcutsAction::PortalCreateSession { sess, app }).weight(3),
        );
        choices.push(Choice::exact(GlobalShortcutsAction::PortalListShortcuts { sess }).weight(2));
        choices.push(Choice::exact(GlobalShortcutsAction::PortalCloseSession { sess }).weight(2));
        choices
            .push(Choice::exact(GlobalShortcutsAction::PortalWrongCallerProbe { sess }).weight(1));
    }
    let portal_binds = [
        (
            0,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltV,
            PromptMode::Approve,
            4,
        ),
        (
            0,
            PortalShortcutSlot::Overlay,
            TriggerSpec::BtnSide,
            PromptMode::Approve,
            3,
        ),
        (
            0,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltM,
            PromptMode::Cancel,
            2,
        ),
        (
            0,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltM,
            PromptMode::Unavailable,
            2,
        ),
        (
            1,
            PortalShortcutSlot::Ptt,
            TriggerSpec::BtnSide,
            PromptMode::Approve,
            3,
        ),
        (
            2,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltV,
            PromptMode::Approve,
            3,
        ),
        (
            2,
            PortalShortcutSlot::Overlay,
            TriggerSpec::BtnExtra,
            PromptMode::Approve,
            3,
        ),
        (
            2,
            PortalShortcutSlot::Ptt,
            TriggerSpec::UnsafePrimaryBtn,
            PromptMode::Approve,
            1,
        ),
        (
            1,
            PortalShortcutSlot::Overlay,
            TriggerSpec::FnF9,
            PromptMode::Approve,
            3,
        ),
    ];
    for (sess, sc, trigger, prompt, weight) in portal_binds {
        choices.push(
            Choice::exact(GlobalShortcutsAction::PortalBindShortcut {
                sess,
                sc,
                trigger,
                prompt,
            })
            .weight(weight),
        );
    }
    for (sess, sc, trigger, prompt) in [
        (
            0,
            PortalShortcutSlot::Ptt,
            TriggerSpec::BtnExtra,
            PromptMode::RebindToV,
        ),
        (
            0,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltM,
            PromptMode::Approve,
        ),
        (
            0,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltM,
            PromptMode::Disable,
        ),
        (
            2,
            PortalShortcutSlot::Ptt,
            TriggerSpec::CtrlAltM,
            PromptMode::Cancel,
        ),
    ] {
        choices.push(
            Choice::exact(GlobalShortcutsAction::PortalConfigureShortcuts {
                sess,
                sc,
                trigger,
                prompt,
            })
            .weight(2),
        );
    }
    choices.push(
        Choice::exact(GlobalShortcutsAction::ExternalStoreEdit {
            app: PortalApp::Alpha,
            sc: PortalShortcutSlot::Ptt,
            trigger: CanonicalTrigger::CtrlAltV,
            enabled: true,
        })
        .weight(2),
    );
    choices.push(
        Choice::exact(GlobalShortcutsAction::ExternalStoreEdit {
            app: PortalApp::Alpha,
            sc: PortalShortcutSlot::Ptt,
            trigger: CanonicalTrigger::BtnExtra,
            enabled: false,
        })
        .weight(2),
    );
}

fn push_input_and_env_choices(choices: &mut Vec<Choice<GlobalShortcutsAction>>) {
    for &key in InputKey::ALL {
        choices.push(Choice::exact(GlobalShortcutsAction::PressKey { key }).weight(4));
        choices.push(Choice::exact(GlobalShortcutsAction::ReleaseKey { key }).weight(4));
    }
    for &btn in InputButton::ALL {
        choices.push(Choice::exact(GlobalShortcutsAction::PressButton { btn }).weight(4));
        choices.push(Choice::exact(GlobalShortcutsAction::ReleaseButton { btn }).weight(4));
    }
    choices.push(Choice::exact(GlobalShortcutsAction::PointerAxisScroll).weight(3));
    for &trigger in CanonicalTrigger::ALL {
        choices.push(Choice::exact(GlobalShortcutsAction::SettingsRevoke { trigger }).weight(2));
    }
    choices.push(Choice::exact(GlobalShortcutsAction::ToggleInhibit).weight(3));
    choices.push(Choice::exact(GlobalShortcutsAction::LockSession).weight(3));
    choices.push(Choice::exact(GlobalShortcutsAction::UnlockSession).weight(3));
    choices.push(Choice::exact(GlobalShortcutsAction::ToggleOverview).weight(2));
    choices.push(
        Choice::exact(GlobalShortcutsAction::ToggleCompositorOverrideF9 { enabled: true })
            .weight(2),
    );
    choices.push(
        Choice::exact(GlobalShortcutsAction::ToggleCompositorOverrideF9 { enabled: false })
            .weight(2),
    );
    choices.push(Choice::exact(GlobalShortcutsAction::RestartCompositor).weight(2));
    choices.push(Choice::exact(GlobalShortcutsAction::ProbeSecurityContextGating).weight(1));
    choices.push(Choice::exact(GlobalShortcutsAction::ProbeTriggerPolicyMatrix).weight(1));
    choices.push(Choice::exact(GlobalShortcutsAction::ProbeRevokeSurvivesRestart).weight(2));
    choices.push(Choice::exact(GlobalShortcutsAction::ProbeBridgeLimitsAndCleanup).weight(2));
    choices.push(Choice::exact(GlobalShortcutsAction::ProbeStoreAndLifecycleHardening).weight(2));
}

pub fn build_choices() -> Vec<Choice<GlobalShortcutsAction>> {
    let mut choices = Vec::new();
    push_xx_choices(&mut choices);
    push_portal_choices(&mut choices);
    push_input_and_env_choices(&mut choices);
    choices
}
