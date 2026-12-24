// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::automation::Limits;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Action, After, Code, Mutation, Op, Reply, Session, reply};
use crate::desktop::POINTER_SETTLE_MS;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sequence {
    request_id: String,
    steps: Vec<Value>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    observe_after: After,
    #[serde(default = "default_timeout")]
    timeout_ms: u64,
}

fn default_timeout() -> u64 {
    Limits::default().max_sequence_ms
}

struct Step {
    op: Op,
    command: Mutation,
}

impl Step {
    fn parse(mut value: Value, request_id: &str) -> Result<Self, Code> {
        let fields = value.as_object_mut().ok_or(Code::InvalidArgument)?;
        if ["request_id", "dry_run", "observe_after"]
            .iter()
            .any(|key| fields.contains_key(*key))
        {
            return Err(Code::InvalidArgument);
        }
        let op = Op::deserialize(fields.remove("op").ok_or(Code::InvalidArgument)?)
            .map_err(|_| Code::Unsupported)?;
        if !matches!(op, Op::UiAct | Op::InputPerform) {
            return Err(Code::Unsupported);
        }
        fields.insert("request_id".into(), json!(request_id));
        let command = Mutation::deserialize(value).map_err(|_| Code::InvalidArgument)?;
        Ok(Self { op, command })
    }
}

struct Guard {
    deadline: Instant,
    end_ms: u64,
    revision: u64,
    surface: String,
    focus: Option<String>,
}

impl Guard {
    fn new(session: &Session, timeout_ms: u64) -> Self {
        Self {
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
            end_ms: session.desktop.now_ms.saturating_add(timeout_ms),
            revision: session.revision,
            surface: session.desktop.surface(),
            focus: session.desktop.focus_key().map(str::to_owned),
        }
    }

    fn check(&self, session: &Session, op: Op) -> Result<(), Code> {
        let delay = if op == Op::InputPerform {
            POINTER_SETTLE_MS
        } else {
            0
        };
        self.check_ready(session, delay)
    }

    fn check_ready(&self, session: &Session, delay: u64) -> Result<(), Code> {
        if Instant::now() >= self.deadline
            || session.desktop.now_ms.saturating_add(delay) >= self.end_ms
        {
            return Err(Code::Timeout);
        }
        if self.revision != session.revision
            || self.surface != session.desktop.surface()
            || self.focus.as_deref() != session.desktop.focus_key()
        {
            return Err(Code::StaleTarget);
        }
        Ok(())
    }

    fn run(&mut self, session: &mut Session, step: &Step) -> Result<&'static str, Code> {
        self.check(session, step.op)?;
        let action = session.plan(step.op, &step.command)?;
        let audio = matches!(action, Action::Mute(..));
        self.check(session, step.op)?;
        let status = session.execute(action, |state| self.check_ready(state, 0))?;
        // Service updates invalidate control references but leave the bound device usable.
        if audio {
            self.revision = session.revision;
        }
        Ok(status)
    }
}

#[derive(Default)]
struct Progress {
    completed: Vec<usize>,
    delivered: bool,
    interruption: Option<Code>,
}

impl Progress {
    fn run(session: &mut Session, guard: &mut Guard, steps: &[Step]) -> Self {
        let mut progress = Self::default();
        for (index, step) in steps.iter().enumerate() {
            match guard.run(session, step) {
                Ok(status) => {
                    progress.delivered |= status != "unchanged";
                    progress.completed.push(index);
                }
                Err(code) => {
                    progress.interruption = Some(code);
                    break;
                }
            }
        }
        progress
    }

    fn fields(&self, request_id: &str, dry_run: bool) -> Value {
        let mut result = json!({
            "request_id":request_id,"completed":self.completed,"delivered":self.delivered
        });
        result["status"] = if let Some(reason) = self.interruption {
            result["stopped_before"] = json!(self.completed.len());
            result["reason"] = json!(reason);
            json!("interrupted")
        } else if dry_run {
            result["would_act"] = json!(Op::Sequence);
            json!("rehearsed")
        } else if self.delivered {
            json!("applied")
        } else {
            json!("unchanged")
        };
        result
    }
}

impl Session {
    pub(super) fn sequence(
        &mut self,
        args: Value,
        validation: Result<(), Code>,
    ) -> Result<Reply, Code> {
        let request = Sequence::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        let limits = Limits::default();
        if !(1..=limits.max_sequence_steps).contains(&request.steps.len())
            || !(1..=limits.max_sequence_ms).contains(&request.timeout_ms)
        {
            return Err(Code::InvalidArgument);
        }
        let mut guard = Guard::new(self, request.timeout_ms);
        let mut steps = request
            .steps
            .into_iter()
            .map(|value| Step::parse(value, &request.request_id))
            .collect::<Result<Vec<_>, _>>()?;
        validation?;
        let dry_run = self.dry_run || request.dry_run;
        let last = steps.last_mut().ok_or(Code::InvalidArgument)?;
        last.command.observe_after = request.observe_after;
        last.command.dry_run = dry_run;
        for step in &steps {
            self.plan(step.op, &step.command)?;
            guard.check(self, step.op)?;
        }
        let progress = if dry_run {
            Progress::default()
        } else {
            Progress::run(self, &mut guard, &steps)
        };
        let mut result = progress.fields(&request.request_id, dry_run);
        let last = steps.last().ok_or(Code::Internal)?;
        self.observe_after(&mut result, &last.command, &guard.surface);
        if progress.interruption.is_some() {
            let mut outcome =
                Reply::failure(Value::Null, Code::Interrupted, "sequence interrupted");
            if let Value::Object(fields) = result {
                outcome.fields = fields;
            }
            return Ok(outcome);
        }
        Ok(reply(Value::Null, Ok(result)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_sequence_expiring_during_hover_never_presses_or_replays() {
        let hello = serde_json::from_value(json!({
            "version":1,"request":["inspect","foreground_input","audio.set_muted"]
        }))
        .expect("hello");
        let (mut session, _) =
            Session::open(hello, &crate::session::OfflineOptions::default()).expect("session");
        let button = session
            .observe(
                Op::UiFind,
                json!({
                    "within":{"surface":"bar"}, "key":"luau-bar:kylver.audio:audio_bar_btn"
                }),
            )
            .expect("audio control");
        let device = session.audio(None).expect("default output");
        let args = json!({"request_id":"hover","steps":[
            {"op":"ui.act","ref":device["ref"],"action":"set_muted","value":false},
            {"op":"input.perform","ref":button["ref"],"events":[{"click":true}]}
        ]});
        let start = session.desktop.now_ms;
        session.desktop.hover_lag_ms = default_timeout();
        let interrupted = session.mutate(json!(1), Op::Sequence, args.clone());
        assert_eq!(interrupted.fields["status"], "interrupted");
        assert_eq!(interrupted.fields["reason"], "timeout");
        assert_eq!(interrupted.fields["completed"], json!([0]));
        assert_eq!(interrupted.fields["stopped_before"], 1);
        assert_eq!(interrupted.fields["delivered"], false);
        let end = session.desktop.now_ms;
        assert_eq!(end, start + POINTER_SETTLE_MS + default_timeout());
        session.desktop.hover_lag_ms = 0;
        assert_eq!(session.mutate(json!(1), Op::Sequence, args), interrupted);
        assert_eq!(session.desktop.now_ms, end);
        assert!(session.desktop.recipient.is_none());
        assert_eq!(session.desktop.surface(), "bar");
        assert_eq!(session.revision, 1);
    }
}
