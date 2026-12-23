// SPDX-License-Identifier: MIT

mod capture;
mod mutation;
mod query;

pub use capture::*;
pub use mutation::*;
pub use query::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{
    Environment, ErrorCode, HelloRequest, Limits, Operation, OutcomeStrength, Request, TargetRef,
    VERSION,
};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TypedRequest {
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_strength: Option<OutcomeStrength>,
    #[serde(flatten)]
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
pub enum Command {
    #[serde(rename = "hello")]
    Hello(HelloRequest),
    #[serde(rename = "desktop.snapshot")]
    DesktopSnapshot(Snapshot),
    #[serde(rename = "ui.inspect")]
    UiInspect(Inspect),
    #[serde(rename = "ui.find")]
    UiFind(Find),
    #[serde(rename = "ui.wait")]
    UiWait(Wait),
    #[serde(rename = "ui.act")]
    UiAct(Mutation<Act>),
    #[serde(rename = "input.perform")]
    InputPerform(Mutation<Input>),
    #[serde(rename = "desktop.manage")]
    DesktopManage(Mutation<DesktopAction>),
    #[serde(rename = "window.manage")]
    WindowManage(Mutation<WindowAction>),
    #[serde(rename = "sequence")]
    Sequence(Mutation<Sequence>),
    #[serde(rename = "ui.screenshot")]
    UiScreenshot(Screenshot),
    #[serde(rename = "ui.zoom")]
    UiZoom(Zoom),
    #[serde(rename = "image.read")]
    ImageRead(ImageRead),
    #[serde(rename = "doctor.automation")]
    DoctorAutomation(Doctor),
    #[serde(rename = "harness.replay")]
    HarnessReplay(Replay),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Doctor {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

// The private driver owns the fixture-specific grammar inside these objects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replay {
    pub header: Map<String, Value>,
    pub variant: String,
    pub steps: Vec<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_trace: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preserve_timing: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

impl Request {
    pub fn decode(
        mut self,
        environment: Environment,
        ceiling: OutcomeStrength,
    ) -> Result<TypedRequest, ErrorCode> {
        check(self.id.is_number() || self.id.as_str().is_some_and(|s| s.len() <= 128))?;
        check(!self.args.contains_key("op") && !self.args.contains_key("id"))?;
        let require_strength = self
            .args
            .remove("require_strength")
            .map(OutcomeStrength::deserialize)
            .transpose()
            .map_err(|_| ErrorCode::InvalidArgument)?;
        if let Some(strength) = require_strength {
            check(!matches!(
                self.op,
                Operation::Hello | Operation::DoctorAutomation
            ))?;
            let operation_ceiling = match (environment, self.op) {
                (Environment::Isolated, Operation::DesktopManage | Operation::WindowManage) => {
                    OutcomeStrength::Accepted
                }
                _ => ceiling,
            };
            if !operation_ceiling.supports(strength) {
                return Err(ErrorCode::Unsupported);
            }
        }
        self.args.insert("op".into(), self.op.as_str().into());
        let command = Command::deserialize(Value::Object(self.args))
            .map_err(|_| ErrorCode::InvalidArgument)?;
        command.validate(environment)?;
        Ok(TypedRequest {
            id: self.id,
            require_strength,
            command,
        })
    }
}

impl Command {
    fn validate(&self, environment: Environment) -> Result<(), ErrorCode> {
        let limits = Limits::default();
        match self {
            Self::Hello(hello) if hello.version != VERSION => Err(ErrorCode::UnsupportedVersion),
            Self::Hello(hello) if hello.timing.is_some_and(|mode| !mode.supports(environment)) => {
                Err(ErrorCode::Unsupported)
            }
            Self::Hello(_) | Self::DoctorAutomation(_) => Ok(()),
            Self::DesktopSnapshot(cmd) => cmd.validate(),
            Self::UiInspect(cmd) => cmd.validate(),
            Self::UiFind(cmd) => cmd.validate(environment),
            Self::UiWait(cmd) => cmd.validate(&limits, environment),
            Self::UiAct(cmd) => cmd.validate(&limits, environment),
            Self::InputPerform(cmd) => cmd.validate(&limits, environment),
            Self::WindowManage(cmd) => cmd.validate(&limits, environment),
            Self::DesktopManage(cmd) => cmd.validate(&limits, environment),
            Self::Sequence(cmd) => cmd.validate(&limits, environment),
            Self::UiScreenshot(cmd) => cmd.validate(),
            Self::UiZoom(cmd) => cmd.validate(),
            Self::ImageRead(cmd) => cmd.validate(&limits),
            Self::HarnessReplay(cmd) if environment == Environment::Live || cmd.dry_run => {
                Err(ErrorCode::Unsupported)
            }
            Self::HarnessReplay(cmd) => check(
                valid_id(&cmd.variant)
                    && (!cmd.preserve_timing || cmd.expected_trace.is_some())
                    && matches!(
                        cmd.header.get("host").and_then(Value::as_str),
                        Some("offline" | "isolated")
                    )
                    && (1..=limits.max_sequence_steps).contains(&cmd.steps.len()),
            ),
        }
    }
}

// Serde otherwise accepts positional arrays for a struct's named fields.
fn object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let fields = Map::<String, Value>::deserialize(deserializer)?;
    T::deserialize(Value::Object(fields)).map_err(serde::de::Error::custom)
}

fn optional_object<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    object(deserializer).map(Some)
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn check(valid: bool) -> Result<(), ErrorCode> {
    valid.then_some(()).ok_or(ErrorCode::InvalidArgument)
}

fn valid_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
}

impl TargetRef {
    fn is_valid(&self) -> bool {
        match self {
            Self::Bound { target } => valid_id(target),
            Self::Mark { capture, .. } => valid_id(capture),
        }
    }
}

#[cfg(test)]
mod tests;
