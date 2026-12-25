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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrollPx {
    pub point: [u32; 2],
    pub steps: [i32; 2],
}

impl ScrollPx {
    pub fn valid_steps(steps: [i32; 2]) -> bool {
        steps != [0, 0] && steps.into_iter().all(|step| (-10..=10).contains(&step))
    }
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
    Hover {
        hover: bool,
    },
    HoverPx {
        hover_px: [u32; 2],
    },
    SecondaryClick {
        secondary_click: bool,
    },
    SecondaryClickPx {
        secondary_click_px: [u32; 2],
    },
    DoubleClick {
        double_click: bool,
    },
    DoubleClickPx {
        double_click_px: [u32; 2],
    },
    ScrollPx {
        #[serde(deserialize_with = "super::super::object")]
        scroll_px: ScrollPx,
    },
    DragPx {
        drag_px: [[u32; 2]; 2],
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
    fn is_pixel(&self) -> bool {
        matches!(
            self,
            Self::ClickPx { .. }
                | Self::HoverPx { .. }
                | Self::SecondaryClickPx { .. }
                | Self::DoubleClickPx { .. }
                | Self::ScrollPx { .. }
                | Self::DragPx { .. }
        )
    }

    fn is_mark_only(&self) -> bool {
        matches!(
            self,
            Self::Hover { .. } | Self::SecondaryClick { .. } | Self::DoubleClick { .. }
        )
    }

    fn is_valid(&self) -> bool {
        match self {
            Self::Click { click } => *click,
            Self::Hover { hover } => *hover,
            Self::SecondaryClick { secondary_click } => *secondary_click,
            Self::DoubleClick { double_click } => *double_click,
            Self::ScrollPx { scroll_px } => ScrollPx::valid_steps(scroll_px.steps),
            Self::DragPx {
                drag_px: [start, end],
            } => start != end,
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
        if environment != Environment::Isolated {
            return self.validate_non_isolated();
        }
        match &self.recipient {
            Recipient::Control(target @ TargetRef::Bound { .. }) => check(
                target.is_valid()
                    && self.events.iter().all(|e| {
                        !e.is_pixel() && !e.is_mark_only() && !matches!(e, Event::Wheel { .. })
                    }),
            ),
            Recipient::Control(target @ TargetRef::Mark { .. }) => {
                check(target.is_valid())?;
                check(match self.single_gesture()? {
                    Event::Wheel { wheel } => ScrollPx::valid_steps(*wheel),
                    Event::Click { .. } => true,
                    event => event.is_mark_only(),
                })
            }
            Recipient::Image { capture } => {
                check(valid_id(capture))?;
                check(self.single_gesture()?.is_pixel())
            }
        }
    }
}

impl Input {
    fn validate_non_isolated(&self) -> Result<(), ErrorCode> {
        if self
            .events
            .iter()
            .any(|e| e.is_mark_only() || (e.is_pixel() && !matches!(e, Event::ClickPx { .. })))
        {
            return Err(ErrorCode::Unsupported);
        }
        check(match &self.recipient {
            Recipient::Control(target) => {
                target.is_valid() && !self.events.iter().any(Event::is_pixel)
            }
            Recipient::Image { capture } => {
                valid_id(capture) && self.events.iter().all(Event::is_pixel)
            }
        })
    }

    fn single_gesture(&self) -> Result<&Event, ErrorCode> {
        match self.events.as_slice() {
            [event] if self.route != Some(Route::Compositor) => Ok(event),
            _ => Err(ErrorCode::Unsupported),
        }
    }
}
