// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::{Environment, ErrorCode, TargetRef, Validate, check, valid_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    Target,
    Compositor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyAction {
    Press,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Event {
    Click {
        click: bool,
    },
    ClickPx {
        click_px: [u32; 2],
    },
    Move {
        #[serde(rename = "move")]
        point: [i32; 2],
    },
    Down {
        down: u32,
    },
    Up {
        up: u32,
    },
    Wheel {
        wheel: [i32; 2],
    },
    Drag {
        drag: [[i32; 2]; 2],
    },
    Text {
        text: String,
    },
    Key {
        key: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mods: Vec<Modifier>,
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<KeyAction>,
    },
}

impl Event {
    fn is_valid(&self) -> bool {
        match self {
            Self::Click { click } => *click,
            Self::Key { key, mods, .. } => {
                valid_id(key)
                    && mods.len() <= 4
                    && mods.iter().enumerate().all(|(i, m)| !mods[..i].contains(m))
            }
            Self::Text { text } => !text.is_empty() && !text.contains('\0'),
            Self::Down { down } => *down != 0,
            Self::Up { up } => *up != 0,
            _ => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Recipient {
    Control(TargetRef),
    Image { capture: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    #[serde(flatten)]
    pub recipient: Recipient,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_focus: Option<String>,
    pub events: Vec<Event>,
}

impl Validate for Input {
    fn validate(&self, environment: Environment) -> Result<(), ErrorCode> {
        if self.route == Some(Route::Compositor) && environment != Environment::Isolated {
            return Err(ErrorCode::Unsupported);
        }
        check(self.expect_focus.as_deref().is_none_or(valid_id))?;
        check(!self.events.is_empty() && self.events.iter().all(Event::is_valid))?;
        let pixel = |e: &Event| matches!(e, Event::ClickPx { .. });
        check(match &self.recipient {
            Recipient::Control(target) => target.is_valid() && !self.events.iter().any(pixel),
            Recipient::Image { capture } => valid_id(capture) && self.events.iter().all(pixel),
        })
    }
}
