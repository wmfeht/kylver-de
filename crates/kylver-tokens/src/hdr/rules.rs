// SPDX-License-Identifier: MIT

//! Persisted per-window HDR rule and matcher schema types.

use serde::{Deserialize, Serialize};

use super::patches::{HdrContentPatch, SdrToHdrPatch};

const fn default_true() -> bool {
    true
}

/// Explicit exact vs. glob string pattern so literal `*` in window titles (e.g. `*unsaved.rs`)
/// never silently degrades from exact matching to glob matching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "kebab-case")]
pub enum MatchPattern {
    /// Case-insensitive Unicode exact string match.
    Exact(String),
    /// Anchored case-insensitive Unicode glob match (`*`, `?`, `\*`, `\?`, `\\`).
    Glob(String),
}

impl MatchPattern {
    /// Returns the raw pattern string regardless of mode.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Exact(s) | Self::Glob(s) => s.as_str(),
        }
    }

    /// Returns `true` when this pattern uses [`Self::Exact`].
    #[must_use]
    pub const fn is_exact(&self) -> bool {
        matches!(self, Self::Exact(_))
    }
}

/// Matcher targeting a window (and optionally a specific output) in [`WindowHdrRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowHdrMatcher {
    /// Match pattern for Wayland `app_id` or X11 class.
    pub app_id: MatchPattern,
    /// Optional match pattern for window title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<MatchPattern>,
    /// Optional connector name fallback used when [`Self::output_serial`] is absent/empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    /// Optional EDID serial scope matched ahead of [`Self::output_name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_serial: Option<String>,
}

impl WindowHdrMatcher {
    /// Returns the specificity tier (`1..=6`) defined for Tier 2 rule resolution.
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

    /// Returns `true` when this matcher restricts scope to a specific output serial or connector.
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

/// Persisted per-window HDR profile rule stored under `[[window_rules]]` in `hdr.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowHdrRule {
    /// Stable unique identifier for in-place updates and deletion.
    pub id: String,
    /// Human-readable label shown in `kylver-settings` and the live popover.
    #[serde(default)]
    pub label: String,
    /// Whether this rule actively participates in window resolution.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Window and optional output matcher.
    pub matcher: WindowHdrMatcher,
    /// Sparse SDR -> HDR overrides applied when this rule wins.
    #[serde(default)]
    pub sdr: SdrToHdrPatch,
    /// Sparse native HDR overrides applied when this rule wins.
    #[serde(default)]
    pub hdr: HdrContentPatch,
    /// In-memory monotonic mutation generation stamped during live session edits/reloads.
    #[serde(skip)]
    pub session_gen: u64,
}
