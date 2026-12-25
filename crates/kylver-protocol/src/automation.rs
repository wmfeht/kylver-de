// SPDX-License-Identifier: MIT

pub mod command;
pub mod decisions;
mod frame;
pub mod geometry;
mod observation;
mod session;

pub use frame::{FrameError, read_frame, write_frame};
pub use observation::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
pub use session::*;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: Value,
    pub op: Operation,
    #[serde(flatten)]
    pub args: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub id: Value,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

impl Reply {
    pub fn success(id: Value, fields: Map<String, Value>) -> Self {
        Self {
            id,
            ok: true,
            error: None,
            fields,
        }
    }

    pub fn failure(id: Value, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            error: Some(Error {
                code,
                message: message.into(),
                details: Map::new(),
            }),
            fields: Map::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    pub code: ErrorCode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub details: Map<String, Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    MalformedFrame,
    FrameTooLarge,
    UnsupportedVersion,
    InvalidArgument,
    Unsupported,
    Denied,
    Revoked,
    SessionLocked,
    ProtectedSurface,
    NotFound,
    Ambiguous,
    StaleTarget,
    StaleCapture,
    StaleFrame,
    CursorExpired,
    Disabled,
    Blocked,
    Interrupted,
    Timeout,
    ImageTooLarge,
    RequestConflict,
    Unavailable,
    Internal,
}

macro_rules! operations {
    ($($name:ident => $wire:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum Operation {
            $(#[serde(rename = $wire)] $name),+
        }

        impl Operation {
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$name => $wire),+ }
            }
        }
    };
}

operations! {
    Hello => "hello",
    DesktopSnapshot => "desktop.snapshot",
    UiInspect => "ui.inspect",
    UiFind => "ui.find",
    UiAct => "ui.act",
    DesktopManage => "desktop.manage",
    WindowManage => "window.manage",
    InputPerform => "input.perform",
    Sequence => "sequence",
    UiWait => "ui.wait",
    UiScreenshot => "ui.screenshot",
    UiZoom => "ui.zoom",
    ImageRead => "image.read",
    DoctorAutomation => "doctor.automation",
    HarnessReplay => "harness.replay",
}

impl Operation {
    pub const fn is_mutation(self) -> bool {
        matches!(
            self,
            Self::UiAct
                | Self::DesktopManage
                | Self::WindowManage
                | Self::InputPerform
                | Self::Sequence
        )
    }
}
