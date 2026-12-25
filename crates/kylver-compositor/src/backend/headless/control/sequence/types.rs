// SPDX-License-Identifier: MIT

use kylver_protocol::automation::command::{Modifier, ScrollPx};
use serde::{Deserialize, Serialize};

const MAX_SEQUENCE_STEPS: usize = 256;
const MAX_WAIT_MS: u64 = 5_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputRoute {
    #[default]
    Window,
    Compositor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStepAction {
    #[default]
    Tap,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SequenceHook {
    LockSession,
    RevokeFocus,
    MarkModal,
    ShiftWindow { dx: i32, dy: i32 },
    BumpRevision,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SequenceStep {
    Key {
        key: u32,
        #[serde(default)]
        modifiers: Vec<Modifier>,
        #[serde(default)]
        action: KeyStepAction,
        #[serde(default)]
        before: Option<SequenceHook>,
    },
    PointerMotion {
        point: [u32; 2],
        #[serde(default)]
        before: Option<SequenceHook>,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        #[serde(default)]
        before: Option<SequenceHook>,
    },
    PointerScroll {
        point: [u32; 2],
        steps: [i32; 2],
        #[serde(default)]
        before: Option<SequenceHook>,
    },
    WaitMs {
        ms: u64,
        #[serde(default)]
        before: Option<SequenceHook>,
    },
}

impl SequenceStep {
    pub(super) fn hook(&self) -> Option<SequenceHook> {
        match self {
            Self::Key { before, .. }
            | Self::PointerMotion { before, .. }
            | Self::PointerButton { before, .. }
            | Self::PointerScroll { before, .. }
            | Self::WaitMs { before, .. } => *before,
        }
    }

    pub(super) fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Key { key, modifiers, .. } if !valid_evdev_key(*key) || modifiers.len() > 4 => {
                Err("invalid_key_step")
            }
            Self::PointerButton { button, .. } if !valid_button(*button) => {
                Err("invalid_pointer_button")
            }
            Self::PointerScroll { steps, .. } if !ScrollPx::valid_steps(*steps) => {
                Err("invalid_scroll_steps")
            }
            Self::WaitMs { ms, .. } if *ms > MAX_WAIT_MS => Err("wait_too_long"),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SequenceRequest {
    pub window: u64,
    pub revision: u64,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub route: InputRoute,
    pub steps: Vec<SequenceStep>,
}

impl SequenceRequest {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if self.steps.is_empty() || self.steps.len() > MAX_SEQUENCE_STEPS {
            return Err("invalid_step_count");
        }
        for step in &self.steps {
            step.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SequenceStatus {
    Accepted,
    Interrupted,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SequenceOutcome {
    pub status: SequenceStatus,
    pub completed_steps: usize,
    pub partial_events: usize,
    pub released: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SequenceOutcome {
    pub(super) fn accepted(completed_steps: usize, partial_events: usize, released: bool) -> Self {
        Self {
            status: SequenceStatus::Accepted,
            completed_steps,
            partial_events,
            released,
            reason: None,
        }
    }

    pub(super) fn blocked(reason: impl Into<String>) -> Self {
        Self {
            status: SequenceStatus::Blocked,
            completed_steps: 0,
            partial_events: 0,
            released: false,
            reason: Some(reason.into()),
        }
    }

    pub(super) fn interrupted(
        completed_steps: usize,
        partial_events: usize,
        released: bool,
        reason: &'static str,
    ) -> Self {
        Self {
            status: SequenceStatus::Interrupted,
            completed_steps,
            partial_events,
            released,
            reason: Some(reason.to_owned()),
        }
    }
}

pub(super) const fn modifier_evdev(modifier: Modifier) -> u32 {
    match modifier {
        Modifier::Ctrl => 29,
        Modifier::Shift => 42,
        Modifier::Alt => 56,
        Modifier::Super => 125,
    }
}

const fn valid_evdev_key(code: u32) -> bool {
    matches!(
        code,
        1..=29 | 30..=54 | 56..=68 | 87..=88 | 97 | 100 | 102..=111 | 125..=126
    )
}

const fn valid_button(button: u32) -> bool {
    matches!(button, 0x110..=0x117)
}

pub(super) fn dedup_modifiers(modifiers: &[Modifier]) -> Vec<u32> {
    let mut codes = Vec::with_capacity(modifiers.len());
    for &modifier in modifiers {
        let code = modifier_evdev(modifier);
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_validation_accepts_chords_and_rejects_invalid_bounds() {
        let valid = SequenceRequest {
            window: 1,
            revision: 1,
            dry_run: true,
            route: InputRoute::Window,
            steps: vec![
                SequenceStep::Key {
                    key: 46,
                    modifiers: vec![Modifier::Ctrl, Modifier::Shift],
                    action: KeyStepAction::Tap,
                    before: None,
                },
                SequenceStep::Key {
                    key: 42,
                    modifiers: vec![],
                    action: KeyStepAction::Down,
                    before: None,
                },
                SequenceStep::PointerButton {
                    button: 0x110,
                    pressed: true,
                    before: None,
                },
            ],
        };
        assert!(valid.validate().is_ok());
        assert!(
            SequenceRequest {
                steps: vec![],
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            SequenceRequest {
                steps: vec![SequenceStep::Key {
                    key: 999,
                    modifiers: vec![],
                    action: KeyStepAction::Tap,
                    before: None,
                }],
                ..valid.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            SequenceRequest {
                steps: vec![SequenceStep::PointerButton {
                    button: 42,
                    pressed: true,
                    before: None,
                }],
                ..valid
            }
            .validate()
            .is_err()
        );
    }
}
