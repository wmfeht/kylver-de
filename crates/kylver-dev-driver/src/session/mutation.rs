// SPDX-License-Identifier: MIT

mod sequence;

use super::{Code, History, Op, OutcomeStrength, Reply, Response, Session, json, reply};
use crate::desktop::control::SemanticChange;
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
    Semantic(SemanticChange),
    Control(Box<ElementInfo>, bool),
}

impl Session {
    fn mark_sequence_rejected(args: &Value, outcome: &mut Reply) {
        outcome.fields.insert("status".into(), json!("rejected"));
        outcome.fields.insert("completed".into(), json!([]));
        outcome.fields.insert("delivered".into(), json!(false));
        if let Some(key) = args["request_id"].as_str().filter(|s| s.len() <= 128) {
            outcome.fields.insert("request_id".into(), json!(key));
        }
    }

    fn is_unrecorded_sequence_error(op: Op, outcome: &Reply) -> bool {
        op == Op::Sequence && !outcome.ok && outcome.fields.is_empty()
    }

    pub(super) fn mutate(&mut self, id: Value, op: Op, args: Value) -> Reply {
        let result = self.try_mutate(op, &args);
        let mut outcome = result.unwrap_or_else(|code| reply(Value::Null, Err(code)));
        outcome.id = id;
        if Self::is_unrecorded_sequence_error(op, &outcome) {
            Self::mark_sequence_rejected(&args, &mut outcome);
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

    fn attach_slider_range(&self, op: Op, command: &Mutation, result: &mut Reply) {
        let Some(error) = &mut result.error else {
            return;
        };
        let is_slider_arg_error = error.code == Code::InvalidArgument
            && op == Op::UiAct
            && command.action.as_deref() == Some("set_value");
        if !is_slider_arg_error || !self.has("inspect") {
            return;
        }
        let Ok(binding) = self.binding(&command.target) else {
            return;
        };
        if let Some(slider) = &binding.slider {
            error.details.insert("range".into(), json!(slider.range));
        }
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
        self.attach_slider_range(op, &command, &mut result);
        Ok(result)
    }

    fn check_observe_after(&self, cmd: &Mutation, mute: bool) -> Result<(), Code> {
        match cmd.observe_after {
            After::None => Ok(()),
            After::Ui if mute && self.has("audio.inspect") => Ok(()),
            After::Ui | After::Desktop => self.require("inspect"),
        }
    }

    fn plan_mute(&self, cmd: &Mutation) -> Result<Action, Code> {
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
        if self.violates_default_guard(cmd, device.id)? {
            return Err(Code::StaleTarget);
        }
        let Some(Desired::Toggle(muted)) = cmd.value else {
            return Err(Code::InvalidArgument);
        };
        Ok(Action::Mute(device.id, muted))
    }

    fn violates_default_guard(&self, cmd: &Mutation, device_id: u32) -> Result<bool, Code> {
        if !cmd.preconditions.as_ref().is_some_and(|c| c.still_default) {
            return Ok(false);
        }
        let default = self
            .desktop
            .default_output()
            .map_err(|_| Code::StaleTarget)?;
        Ok(default.id != device_id)
    }

    fn plan(&self, op: Op, cmd: &Mutation) -> Result<Action, Code> {
        let mute = op == Op::UiAct && cmd.action.as_deref() == Some("set_muted");
        self.check_observe_after(cmd, mute)?;
        if mute {
            return self.plan_mute(cmd);
        }
        self.plan_control(op, cmd)
    }

    fn plan_keyed_action(
        &self,
        cmd: &Mutation,
        element: &ElementInfo,
        action: &str,
    ) -> Result<Action, Code> {
        let key = element.key.as_deref().ok_or(Code::StaleTarget)?;
        let binding = self.binding(&cmd.target)?;
        match action {
            "set_value" | "increment" | "decrement" => binding
                .slider
                .as_ref()
                .ok_or(Code::Unsupported)?
                .plan(key, action, cmd.value.as_ref())
                .map(Action::Slider),
            _ => binding
                .control
                .as_ref()
                .ok_or(Code::Unsupported)?
                .plan(key, action, cmd.value.as_ref())
                .map(Action::Semantic),
        }
    }

    fn check_control_state(&self, target: &str, element: &ElementInfo) -> Result<(), Code> {
        let node_disabled = self
            .binding(target)?
            .control
            .as_ref()
            .is_some_and(|n| !n.enabled);
        if element.disabled || node_disabled {
            return Err(Code::Disabled);
        }
        if element.inert {
            return Err(Code::Blocked);
        }
        Ok(())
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
        self.check_control_state(&cmd.target, &element)?;
        self.plan_control_kind(pointer, cmd, element)
    }

    fn finish_control_plan(&self, pointer: bool, element: ElementInfo) -> Result<Action, Code> {
        if pointer {
            self.desktop
                .check_hit(&element)
                .map_err(|_| Code::Blocked)?;
        } else if element.role != "button" {
            return Err(Code::Unsupported);
        }
        Ok(Action::Control(Box::new(element), pointer))
    }

    fn plan_control_kind(
        &self,
        pointer: bool,
        cmd: &Mutation,
        element: ElementInfo,
    ) -> Result<Action, Code> {
        match (pointer, cmd.action.as_deref(), cmd.events.as_deref()) {
            (
                false,
                Some(
                    action @ ("set_value" | "increment" | "decrement" | "set_checked" | "select"
                    | "reveal"),
                ),
                None,
            ) => self.plan_keyed_action(cmd, &element, action),
            _ if cmd.value.is_some() => Err(Code::InvalidArgument),
            (true, None, Some([Click { click: true }]))
            | (false, Some("click" | "activate"), None) => {
                self.finish_control_plan(pointer, element)
            }
            _ => Err(Code::Unsupported),
        }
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
        self.observe_after(&mut result, command, &original);
        Ok(result)
    }

    fn post_observation(&mut self, command: &Mutation, original: &str) -> Response {
        let audio = command.action.as_deref() == Some("set_muted");
        match command.observe_after {
            After::Ui if audio => self.audio(Some(&command.target)),
            After::Ui if self.desktop.surface() != original => Err(Code::StaleTarget),
            _ => self.observe(Op::DesktopSnapshot, json!({})),
        }
    }

    fn observe_after(&mut self, result: &mut Value, command: &Mutation, original: &str) {
        if matches!(command.observe_after, After::None) {
            return;
        }
        let dry_run = self.dry_run || command.dry_run;
        match self.post_observation(command, original) {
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
            Action::Semantic(change) => self.desktop.apply_semantic(change)?,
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
            self.scroll_parents.clear();
        }
        Ok(status)
    }
}
