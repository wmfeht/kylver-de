// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 65_536;
pub const MAX_REPLY_BYTES: usize = 262_144;
pub const MAX_INLINE_PNG_BYTES: usize = 49_152;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub max_request_bytes: usize,
    pub max_reply_bytes: usize,
    pub max_inline_png_bytes: usize,
    pub max_sequence_steps: usize,
    pub max_sequence_ms: u64,
    pub max_wait_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_request_bytes: MAX_REQUEST_BYTES,
            max_reply_bytes: MAX_REPLY_BYTES,
            max_inline_png_bytes: MAX_INLINE_PNG_BYTES,
            max_sequence_steps: 16,
            max_sequence_ms: 5000,
            max_wait_ms: 15_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloRequest {
    pub version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timing: Option<Timing>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub journal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub version: u32,
    pub session: String,
    pub timing: Timing,
    pub environment: Environment,
    pub isolation: Isolation,
    pub max_outcome_strength: OutcomeStrength,
    pub limits: Limits,
    pub granted: Vec<String>,
    pub expires_in_s: u64,
    pub delivery_modes: Vec<Delivery>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Inspect,
    Capture,
    SemanticAct,
    WindowManage,
    DesktopManage,
    ForegroundInput,
    RemoteDecisionsApi,
    #[serde(rename = "audio.inspect")]
    AudioInspect,
    #[serde(rename = "audio.set_muted")]
    AudioSetMuted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Environment {
    Live,
    Offline,
    Isolated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Timing {
    Virtual,
    Hybrid,
    Realtime,
}

impl Timing {
    pub fn supports(self, environment: Environment) -> bool {
        match environment {
            Environment::Offline => self == Self::Virtual,
            Environment::Isolated => true,
            Environment::Live => self == Self::Realtime,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    Sandboxed,
    LocalUnconfined,
    Offline,
    Isolated,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    #[default]
    Handle,
    File,
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeStrength {
    Accepted,
    Applied,
    Committed,
    Composited,
    Presented,
    RenderedOffline,
}

impl OutcomeStrength {
    pub const fn supports(self, requested: Self) -> bool {
        match requested {
            Self::Accepted => true,
            Self::Applied => !matches!(self, Self::Accepted),
            Self::Committed => matches!(self, Self::Committed | Self::Composited | Self::Presented),
            Self::Composited => matches!(self, Self::Composited | Self::Presented),
            Self::Presented => matches!(self, Self::Presented),
            Self::RenderedOffline => matches!(self, Self::RenderedOffline),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Accepted,
    Applied,
    Unchanged,
    Committed,
    Composited,
    Presented,
    RenderedOffline,
    Rehearsed,
    Rejected,
    Interrupted,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorAutomationReport {
    #[serde(default)]
    pub compositor_ready: bool,
    pub version: u32,
    pub isolation: Isolation,
    pub granted: Vec<String>,
    pub expires_in_s: u64,
    pub atspi_bus: bool,
    pub atspi_registry: bool,
    pub delivery_modes: Vec<Delivery>,
    pub max_inline_png_bytes: usize,
    pub private_exports: bool,
    pub foreground_input: bool,
    pub physical_abort: bool,
    pub windows: Vec<WindowReadiness>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowReadiness {
    #[serde(rename = "ref")]
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub provider: String,
    pub coverage: Coverage,
    pub bounds_usable: bool,
    pub paths: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Coverage {
    Complete,
    FrameOnly,
    Unreachable,
    Ambiguous,
}
