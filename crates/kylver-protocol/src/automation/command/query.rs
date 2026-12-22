// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::{Environment, ErrorCode, Limits, check, valid_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scope {
    Audio(AudioScope),
    Surface(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioScope {
    #[serde(rename = "audio.default_output")]
    DefaultOutput,
}

impl Scope {
    fn is_valid(&self) -> bool {
        match self {
            Self::Audio(_) => true,
            Self::Surface(surface) => valid_id(surface),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes_since: Option<Cursor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
}

fn valid_limit(limit: Option<usize>) -> bool {
    limit.is_none_or(|n| (1..=128).contains(&n))
}

impl Snapshot {
    pub(super) fn validate(&self) -> Result<(), ErrorCode> {
        check(valid_limit(self.max_items) && self.scope.as_ref().is_none_or(Scope::is_valid))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Subject {
    Scope {
        scope: Scope,
    },
    Bound {
        #[serde(rename = "ref")]
        target: String,
    },
    Mark {
        capture: String,
        mark: NonZeroU32,
    },
    Current {},
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inspect {
    #[serde(flatten)]
    pub subject: Subject,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_non_actionable: bool,
}

impl Inspect {
    pub(super) fn validate(&self) -> Result<(), ErrorCode> {
        let valid = match &self.subject {
            Subject::Scope { scope } => scope.is_valid(),
            Subject::Bound { target } => valid_id(target),
            Subject::Mark { capture, .. } => valid_id(capture),
            Subject::Current {} => true,
        };
        check(valid && valid_limit(self.max_items))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Within {
    Surface {
        surface: String,
    },
    Window {
        window: String,
    },
    Bound {
        #[serde(rename = "ref")]
        target: String,
    },
    Device {
        device: AudioScope,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Selector {
    Named { role: String, name: String },
    Key { key: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Find {
    pub within: Within,
    #[serde(flatten)]
    pub selector: Selector,
}

impl Find {
    pub(super) fn validate(&self, environment: Environment) -> Result<(), ErrorCode> {
        check(match &self.within {
            Within::Surface { surface } => valid_id(surface),
            Within::Window { window } => valid_id(window),
            Within::Bound { target } => valid_id(target),
            Within::Device { .. } => true,
        })?;
        match &self.selector {
            Selector::Key { .. } if environment == Environment::Live => Err(ErrorCode::Unsupported),
            Selector::Key { key } => check(!key.trim().is_empty()),
            Selector::Named { role, name } => check(valid_id(role) && !name.trim().is_empty()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Predicate {
    Audio {
        #[serde(rename = "ref")]
        target: String,
        muted: bool,
    },
    Virtual {
        virtual_ms: u64,
    },
    Surface {
        surface: String,
        stable_ms: u64,
    },
    Scene {
        settled: bool,
    },
    Revision {
        #[serde(rename = "ref")]
        target: String,
        revision: u64,
    },
    Focus {
        focused_window: String,
    },
}

impl Predicate {
    pub(super) fn is_valid(&self, timeout_ms: u64) -> bool {
        match self {
            Self::Virtual { .. } => true,
            Self::Surface { surface, stable_ms } => {
                valid_id(surface) && (1..=timeout_ms).contains(stable_ms)
            }
            Self::Audio { target, .. } | Self::Revision { target, .. } => valid_id(target),
            Self::Scene { settled } => *settled,
            Self::Focus { focused_window } => valid_id(focused_window),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Predicate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl Wait {
    pub fn validate(&self, limits: &Limits, environment: Environment) -> Result<(), ErrorCode> {
        check(self.until.is_some() || self.request_id.is_some())?;
        if matches!(self.until, Some(Predicate::Virtual { .. })) && environment == Environment::Live
        {
            return Err(ErrorCode::Unsupported);
        }
        let timeout = self.timeout_ms.unwrap_or(limits.max_wait_ms);
        check(
            self.request_id.as_deref().is_none_or(valid_id)
                && self.until.as_ref().is_none_or(|p| p.is_valid(timeout))
                && self.timeout_ms.is_none_or(|ms| ms <= limits.max_wait_ms),
        )
    }
}
