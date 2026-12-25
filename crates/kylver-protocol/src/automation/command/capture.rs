// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::super::{Delivery, decisions::MAX_INTENT_BYTES};
use super::{ErrorCode, Limits, check, valid_id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Interactive,
    Accessibility,
    Focus,
    Layout,
    Windows,
    Diff,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Raw,
    #[default]
    Deterministic,
    Adaptive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Annotation {
    pub mode: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_capture: Option<String>,
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub strategy: Strategy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_marks: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name_suffix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub send_crop: bool,
}

impl Annotation {
    pub(super) fn validate(&self) -> Result<(), ErrorCode> {
        check(match self.mode {
            Mode::Diff => self.previous_capture.as_deref().is_some_and(valid_id),
            _ => self.previous_capture.is_none(),
        })?;
        check(
            self.max_marks
                .is_none_or(|limit| (1..=128).contains(&limit)),
        )?;
        check(self.name_suffix.as_deref().is_none_or(|suffix| {
            suffix.len() <= 256
                && !suffix.trim().is_empty()
                && !suffix.chars().any(char::is_control)
        }))?;
        check(self.strategy == Strategy::Raw || self.offset.is_none())?;
        check(self.strategy == Strategy::Adaptive || self.intent.is_none() && !self.send_crop)?;
        check(self.intent.as_deref().is_none_or(|text| {
            !text.trim().is_empty()
                && text.len() <= MAX_INTENT_BYTES
                && !text.chars().any(char::is_control)
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screenshot {
    #[serde(alias = "scope", skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region_px: Option<[u32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_width_px: Option<std::num::NonZeroU32>,
    #[serde(
        default,
        deserialize_with = "super::optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub annotate: Option<Annotation>,
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub delivery: Delivery,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

pub(super) fn region_valid([x, y, w, h]: [u32; 4]) -> bool {
    w > 0 && h > 0 && x.checked_add(w).is_some() && y.checked_add(h).is_some()
}

impl Screenshot {
    pub(super) fn validate(&self) -> Result<(), ErrorCode> {
        check(self.surface.is_none() || self.window.is_none())?;
        check(
            self.surface
                .as_deref()
                .or(self.window.as_deref())
                .is_none_or(valid_id),
        )?;
        check(self.region_px.is_none_or(region_valid))?;
        self.annotate.as_ref().map_or(Ok(()), Annotation::validate)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Zoom {
    pub capture: String,
    pub region_px: [u32; 4],
    #[serde(
        default,
        deserialize_with = "super::optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub annotate: Option<Annotation>,
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub delivery: Delivery,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

impl Zoom {
    pub(super) fn validate(&self) -> Result<(), ErrorCode> {
        check(valid_id(&self.capture) && region_valid(self.region_px))?;
        self.annotate.as_ref().map_or(Ok(()), Annotation::validate)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageRead {
    pub handle: String,
    pub offset: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<usize>,
}

impl ImageRead {
    pub(super) fn validate(&self, limits: &Limits) -> Result<(), ErrorCode> {
        let len = self.max_bytes.unwrap_or(limits.max_inline_png_bytes);
        check(
            valid_id(&self.handle)
                && (1..=limits.max_inline_png_bytes).contains(&len)
                && self.offset.checked_add(len).is_some(),
        )
    }
}
