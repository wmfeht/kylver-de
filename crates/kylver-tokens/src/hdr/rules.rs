// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::patches::{HdrContentPatch, SdrToHdrPatch};

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "kebab-case")]
pub enum MatchPattern {
    Exact(String),
    Glob(String),
}

impl MatchPattern {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Exact(s) | Self::Glob(s) => s.as_str(),
        }
    }

    #[must_use]
    pub const fn is_exact(&self) -> bool {
        matches!(self, Self::Exact(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowHdrMatcher {
    pub app_id: MatchPattern,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<MatchPattern>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_serial: Option<String>,
}

impl WindowHdrMatcher {
    #[must_use]
    pub const fn specificity_tier(&self) -> u8 {
        match (&self.app_id, &self.title) {
            (MatchPattern::Exact(_), Some(MatchPattern::Exact(_))) => 6,
            (MatchPattern::Exact(_), Some(MatchPattern::Glob(_))) => 5,
            (MatchPattern::Exact(_), None) => 4,
            (MatchPattern::Glob(_), Some(MatchPattern::Exact(_))) => 3,
            (MatchPattern::Glob(_), Some(MatchPattern::Glob(_))) => 2,
            (MatchPattern::Glob(_), None) => 1,
        }
    }

    #[must_use]
    pub fn is_output_scoped(&self) -> bool {
        self.output_serial
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .output_name
                .as_deref()
                .is_some_and(|n| !n.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowHdrRule {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub matcher: WindowHdrMatcher,
    #[serde(default)]
    pub sdr: SdrToHdrPatch,
    #[serde(default)]
    pub hdr: HdrContentPatch,
    #[serde(skip)]
    pub session_gen: u64,
}
