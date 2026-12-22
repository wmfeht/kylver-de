// SPDX-License-Identifier: MIT

mod input;
mod manage;

pub use input::*;
pub use manage::*;
use serde::{Deserialize, Serialize};

use super::super::Delivery;
use super::{
    Annotation, Environment, ErrorCode, Limits, Predicate, TargetRef, check, region_valid, valid_id,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum After {
    #[default]
    None,
    Ui,
    Desktop,
    Screenshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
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
}

impl ObservationOptions {
    fn validate(&self, after: After) -> Result<(), ErrorCode> {
        if after == After::Screenshot {
            check(
                self.depth.is_none()
                    && self.max_items.is_none()
                    && self.region_px.is_none_or(region_valid),
            )?;
            return self.annotate.as_ref().map_or(Ok(()), Annotation::validate);
        }
        check(matches!(after, After::Ui | After::Desktop))?;
        check(
            self.delivery.is_none()
                && self.region_px.is_none()
                && self.max_width_px.is_none()
                && self.annotate.is_none(),
        )?;
        check(self.max_items.is_none_or(|n| (1..=128).contains(&n)))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mutation<T> {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub observe_after: After,
    #[serde(
        default,
        deserialize_with = "super::optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub observation: Option<ObservationOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<Predicate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(flatten)]
    pub operation: T,
}

pub(super) trait Validate {
    fn validate(&self, environment: Environment) -> Result<(), ErrorCode>;
    fn timeout(&self, limits: &Limits) -> std::ops::RangeInclusive<u64> {
        0..=limits.max_wait_ms
    }
}

impl<T> Mutation<T> {
    pub(super) fn validate(
        &self,
        limits: &Limits,
        environment: Environment,
    ) -> Result<(), ErrorCode>
    where
        T: Validate,
    {
        check(valid_id(&self.request_id))?;
        check(
            self.timeout_ms
                .is_none_or(|ms| self.operation.timeout(limits).contains(&ms)),
        )?;
        let timeout = self.timeout_ms.unwrap_or(limits.max_wait_ms);
        check(
            self.until
                .as_ref()
                .is_none_or(|p| !matches!(p, Predicate::Virtual { .. }) && p.is_valid(timeout)),
        )?;
        if let Some(options) = &self.observation {
            options.validate(self.observe_after)?;
        }
        self.operation.validate(environment)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preconditions {
    pub still_default: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Activate,
    Click,
    Reveal,
    SetChecked,
    SetValue,
    Increment,
    Decrement,
    Select,
    SetMuted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Desired {
    Toggle(bool),
    Number(f64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Act {
    #[serde(flatten)]
    pub target: TargetRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    #[serde(
        default,
        deserialize_with = "super::optional_object",
        skip_serializing_if = "Option::is_none"
    )]
    pub preconditions: Option<Preconditions>,
    pub action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Desired>,
}

impl Validate for Act {
    fn validate(&self, _: Environment) -> Result<(), ErrorCode> {
        check(self.target.is_valid())?;
        check(self.action == Action::SetMuted || self.preconditions.is_none())?;
        check(match self.action {
            Action::SetMuted | Action::SetChecked => matches!(self.value, Some(Desired::Toggle(_))),
            Action::SetValue => matches!(self.value, Some(Desired::Number(_))),
            _ => self.value.is_none(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum Step {
    #[serde(rename = "ui.act")]
    UiAct(Act),
    #[serde(rename = "input.perform")]
    InputPerform(Input),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sequence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    pub steps: Vec<Step>,
}

impl Validate for Sequence {
    fn timeout(&self, limits: &Limits) -> std::ops::RangeInclusive<u64> {
        1..=limits.max_sequence_ms
    }

    fn validate(&self, environment: Environment) -> Result<(), ErrorCode> {
        check(self.window.as_deref().is_none_or(valid_id))?;
        check((1..=Limits::default().max_sequence_steps).contains(&self.steps.len()))?;
        for step in &self.steps {
            match step {
                Step::UiAct(act) => act.validate(environment)?,
                Step::InputPerform(input) => input.validate(environment)?,
            }
        }
        Ok(())
    }
}
