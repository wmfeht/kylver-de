// SPDX-License-Identifier: MIT

mod sequence;

use super::{Code, History, Op, OutcomeStrength, Reply, Response, Session, json, reply};
use crate::desktop::slider::Adjustment;
use kylver_protocol::automation::command::Desired;
use rune::ElementInfo;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mutation {
    request_id: String,
    #[serde(rename = "ref")]
    target: String,
    expected_revision: Option<u64>,
    #[serde(default)]
    dry_run: bool,
    action: Option<String>,
    value: Option<Desired>,
    events: Option<Vec<Click>>,
    preconditions: Option<Conditions>,
    #[serde(default)]
    observe_after: After,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Conditions {
    still_default: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Click {
    click: bool,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum After {
    #[default]
    None,
    Ui,
    Desktop,
}

enum Action {
    Mute(u32, bool),
    Slider(Adjustment),
    Control(Box<ElementInfo>, bool),
}

impl Session {
    pub(super) fn mutate(&mut self, id: Value, op: Op, args: Value) -> Reply {
        let result = self.try_mutate(op, &args);
        let mut outcome = result.unwrap_or_else(|code| reply(Value::Null, Err(code)));
        outcome.id = id;
        if op == Op::Sequence && !outcome.ok && outcome.fields.is_empty() {
            outcome.fields.insert("status".into(), json!("rejected"));
            outcome.fields.insert("completed".into(), json!([]));
            outcome.fields.insert("delivered".into(), json!(false));
            if let Some(key) = args["request_id"].as_str().filter(|s| s.len() <= 128) {
                outcome.fields.insert("request_id".into(), json!(key));
            }
        }
        outcome
    }

    fn try_mutate(&mut self, op: Op, args: &Value) -> Result<Reply, Code> {
        let request_id = args["request_id"].as_str().ok_or(Code::InvalidArgument)?;
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(Code::InvalidArgument);
        }
        if let Some(prior) = self.history.get(request_id) {
            if prior.op != op || &prior.args != args {
                return Err(Code::RequestConflict);
            }
            return Ok(prior.result.clone());
        }
        if self.history.len() >= 256 {
            return Err(Code::Unavailable);
        }
        let result = self
            .run_mutation(op, args.clone())
            .unwrap_or_else(|code| reply(Value::Null, Err(code)));
        self.history.insert(
            request_id.to_owned(),
            History {
                op,
                args: args.clone(),
                result: result.clone(),
            },
        );
        Ok(result)
    }

    fn run_mutation(&mut self, op: Op, mut args: Value) -> Result<Reply, Code> {
        if let Some(strength) = args.get("require_strength") {
            OutcomeStrength::deserialize(strength).map_err(|_| Code::InvalidArgument)?;
        }
        // Only defer argument errors for invalid step and slider diagnostics.
        let validation = match Self::decode(op, &mut args) {
            Ok(_) => Ok(()),
            Err(Code::InvalidArgument) => Err(Code::InvalidArgument),
            Err(code) => return Err(code),
        };
        if op == Op::Sequence {
            return self.sequence(args, validation);
        }
        let command =
            Mutation::deserialize(self.resolve_mark(args)?).map_err(|_| Code::InvalidArgument)?;
        let mut result = reply(
            Value::Null,
            validation.and_then(|()| self.deliver(op, &command)),
        );
        if let Some(error) = &mut result.error
            && error.code == Code::InvalidArgument
            && op == Op::UiAct
            && command.action.as_deref() == Some("set_value")
            && self.has("inspect")
            && let Ok(binding) = self.binding(&command.target)
            && let Some(slider) = &binding.slider
        {
            error.details.insert("range".into(), json!(slider.range));
        }
        Ok(result)
    }

    fn plan(&self, op: Op, cmd: &Mutation) -> Result<Action, Code> {
        let mute = op == Op::UiAct && cmd.action.as_deref() == Some("set_muted");
        match cmd.observe_after {
            After::None => {}
            After::Ui if mute && self.has("audio.inspect") => {}
            After::Ui | After::Desktop => self.require("inspect")?,
        }
        if mute {
            self.require("audio.set_muted")?;
            let device = self.bound_output(&cmd.target)?;
            if cmd
                .expected_revision
                .is_some_and(|n| n != self.audio_revision)
            {
                return Err(Code::StaleTarget);
            }
            if cmd.events.is_some() {
                return Err(Code::InvalidArgument);
            }
            if cmd.preconditions.as_ref().is_some_and(|c| c.still_default)
                && self
                    .desktop
                    .default_output()
                    .map_err(|_| Code::StaleTarget)?
                    .id
                    != device.id
            {
                return Err(Code::StaleTarget);
            }
            let Some(Desired::Toggle(muted)) = cmd.value else {
                return Err(Code::InvalidArgument);
            };
            return Ok(Action::Mute(device.id, muted));
        }
        self.plan_control(op, cmd)
    }

    fn plan_control(&self, op: Op, cmd: &Mutation) -> Result<Action, Code> {
        let pointer = op == Op::InputPerform;
        self.require(if pointer {
            "foreground_input"
        } else {
            "semantic_act"
        })?;
        if cmd.preconditions.is_some() {
            return Err(Code::InvalidArgument);
        }
        let element = self.element(&cmd.target)?;
        if cmd.expected_revision.is_some_and(|n| n != self.revision) {
            return Err(Code::StaleTarget);
        }
        if element.disabled {
            return Err(Code::Disabled);
        }
        if element.inert {
            return Err(Code::Blocked);
        }
        match (pointer, cmd.action.as_deref(), cmd.events.as_deref()) {
            (false, Some(action @ ("set_value" | "increment" | "decrement")), None) => {
                let key = element.key.as_deref().ok_or(Code::StaleTarget)?;
                return self
                    .binding(&cmd.target)?
                    .slider
                    .as_ref()
                    .ok_or(Code::Unsupported)?
                    .plan(key, action, cmd.value.as_ref())
                    .map(Action::Slider);
            }
            _ if cmd.value.is_some() => return Err(Code::InvalidArgument),
            (true, None, Some([Click { click: true }]))
            | (false, Some("click" | "activate"), None) => {}
            _ => return Err(Code::Unsupported),
        }
        if pointer {
            self.desktop
                .check_hit(&element)
                .map_err(|_| Code::Blocked)?;
        } else if element.role != "button" {
            return Err(Code::Unsupported);
        }
        Ok(Action::Control(Box::new(element), pointer))
    }

    fn deliver(&mut self, op: Op, command: &Mutation) -> Response {
        let action = self.plan(op, command)?;
        let dry_run = self.dry_run || command.dry_run;
        let original = self.desktop.surface();
        let audio = matches!(action, Action::Mute(..));
        let status = if dry_run {
            "rehearsed"
        } else {
            self.execute(action, |_| Ok(()))?
        };
        let mut result = json!({"status":status,"request_id":command.request_id,"ref":command.target,
            "revision":if audio {self.audio_revision} else {self.revision},
            "delivered":!dry_run && status!="unchanged"});
        if dry_run {
            result["would_act"] = json!(op);
        }
        self.observe_after(&mut result, command, &original, dry_run);
        Ok(result)
    }

    fn observe_after(
        &mut self,
        result: &mut Value,
        command: &Mutation,
        original: &str,
        dry_run: bool,
    ) {
        let audio = command.action.as_deref() == Some("set_muted");
        let observation = match command.observe_after {
            After::None => return,
            After::Ui if audio => self.audio(Some(&command.target)),
            After::Ui if self.desktop.surface() != original => Err(Code::StaleTarget),
            _ => self.observe(Op::DesktopSnapshot, json!({})),
        };
        match observation {
            Ok(mut observation) => {
                observation["phase"] = json!(if dry_run { "current" } else { "after" });
                result["observation"] = observation;
            }
            Err(code) => result["observation_error"] = json!({"code":code}),
        }
    }

    fn execute(
        &mut self,
        action: Action,
        before_press: impl FnOnce(&Self) -> Result<(), Code>,
    ) -> Result<&'static str, Code> {
        let before = self.desktop.outputs();
        let status = match action {
            Action::Slider(change) => self.desktop.adjust(change)?,
            Action::Mute(id, value) => self
                .desktop
                .set_muted(id, value)
                .map_err(|_| Code::StaleTarget)?,
            Action::Control(element, pointer) => {
                if pointer {
                    let hit = self.desktop.hover(&element).map_err(|_| Code::Blocked)?;
                    before_press(self)?;
                    self.desktop.press_and_release(hit)
                } else {
                    self.desktop.activate(&element)
                }
                .map_err(|_| Code::Blocked)?;
                "rendered_offline"
            }
        };
        if before != self.desktop.outputs() {
            self.audio_revision += 1;
        }
        if status != "unchanged" {
            self.revision += 1;
            self.controls.clear();
        }
        Ok(status)
    }
}
