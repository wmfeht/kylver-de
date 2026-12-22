// SPDX-License-Identifier: MIT

use kylver_services::AudioDevice;
use rune::ElementInfo;
use serde::Deserialize;
use serde_json::Value;

use super::{Code, Op, Response, Session, json};
use crate::desktop::slider::Slider;
use crate::scenario::Selector;

#[derive(PartialEq)]
pub(super) struct Binding {
    key: String,
    path: String,
    pub(super) slider: Option<Slider>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    scope: Option<String>,
    #[serde(rename = "ref")]
    target: Option<String>,
    max_items: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    until: Until,
    request_id: Option<String>,
    timeout_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Until {
    #[serde(rename = "ref")]
    target: String,
    muted: bool,
}

impl Session {
    pub(super) fn observe(&mut self, op: Op, args: Value) -> Response {
        match op {
            Op::UiWait => self.wait(args),
            Op::UiFind => self.find(args),
            Op::DesktopSnapshot | Op::UiInspect => self.inspect(args),
            _ => Err(Code::Unsupported),
        }
    }

    fn find(&mut self, args: Value) -> Response {
        self.require("inspect")?;
        let selector = Selector::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        crate::scenario::validate_selector(&selector).map_err(|_| Code::InvalidArgument)?;
        let element = self
            .desktop
            .find(&selector)
            .map_err(|_| Code::Ambiguous)?
            .ok_or(Code::NotFound)?;
        self.control(&element)
    }

    fn inspect(&mut self, args: Value) -> Response {
        let args = self.resolve_mark(args)?;
        let query = Inspect::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        if query.target.is_some() && query.scope.is_some() {
            return Err(Code::InvalidArgument);
        }
        if query.scope.as_deref() == Some("audio.default_output")
            || query.target.as_ref().is_some_and(|s| s.starts_with('d'))
        {
            return self.audio(query.target.as_deref());
        }
        self.require("inspect")?;
        if let Some(target) = query.target {
            let element = self.element(&target)?;
            return self.control(&element);
        }
        let surface = self.desktop.surface();
        if query.scope.is_some_and(|s| s != surface) {
            return Err(Code::NotFound);
        }
        let limit = query.max_items.unwrap_or(64);
        if !(1..=128).contains(&limit) {
            return Err(Code::InvalidArgument);
        }
        let controls = self
            .desktop
            .elements()
            .iter()
            .filter(|e| {
                e.key.is_some() && matches!(e.role, "button" | "slider" | "checkbox" | "switch")
            })
            .take(limit)
            .map(|e| self.control(e))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(
            json!({"session":self.id,"environment":"offline","surface":surface,"structural_revision":self.revision,
            "renderer":"production-panel-driver","view_mode":"interactive","controls":controls,
            "locked":false,"settling":false,"max_outcome_strength":"rendered_offline","granted":self.grants}),
        )
    }

    fn control_binding(&self, el: &ElementInfo) -> Result<Binding, Code> {
        let key = el.key.clone().ok_or(Code::Unsupported)?;
        let slider = if el.role == "slider" {
            self.desktop.slider(&key)
        } else {
            None
        };
        Ok(Binding {
            key,
            path: el.path.clone(),
            slider,
        })
    }

    fn bind_control(&mut self, el: &ElementInfo) -> Result<usize, Code> {
        let binding = self.control_binding(el)?;
        if let Some(index) = self.controls.iter().position(|old| old == &binding) {
            return Ok(index);
        }
        if self.controls.len() >= 1024 {
            return Err(Code::Unavailable);
        }
        self.controls.push(binding);
        Ok(self.controls.len() - 1)
    }

    pub(super) fn control(&mut self, el: &ElementInfo) -> Response {
        let index = self.bind_control(el)?;
        let mut actions = Vec::new();
        let slider = &self.controls[index].slider;
        if !el.disabled && !el.inert && self.has("semantic_act") {
            if el.role == "button" {
                actions.push("click");
            }
            if let Some(slider) = slider {
                actions.extend(slider.actions());
            }
        }
        if !el.disabled
            && !el.inert
            && self.has("foreground_input")
            && self.desktop.check_hit(el).is_ok()
        {
            actions.push("pointer");
        }
        let mut control = json!({"ref":format!("b{}-{}-{index}",self.id,self.revision),"revision":self.revision,
            "role":el.role,"name":el.accessible_name,"test_key":el.key,"bounds_logical":el.visible,
            "surface":self.desktop.surface(),"disabled":el.disabled,
            "actions":actions});
        if let Some(slider) = slider {
            control["value"] = json!(slider.value);
            control["range"] = json!(slider.range);
        }
        Ok(control)
    }

    pub(super) fn binding(&self, target: &str) -> Result<&Binding, Code> {
        let prefix = format!("b{}-{}-", self.id, self.revision);
        let index = target
            .strip_prefix(&prefix)
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or(Code::StaleTarget)?;
        self.controls.get(index).ok_or(Code::StaleTarget)
    }

    pub(super) fn element(&self, target: &str) -> Result<ElementInfo, Code> {
        let binding = self.binding(target)?;
        let mut elements = self
            .desktop
            .elements()
            .into_iter()
            .filter(|el| el.key.as_ref() == Some(&binding.key));
        let element = elements.next().ok_or(Code::StaleTarget)?;
        if elements.next().is_some() || &self.control_binding(&element)? != binding {
            return Err(Code::StaleTarget);
        }
        Ok(element)
    }

    pub(super) fn bound_output(&self, target: &str) -> Result<AudioDevice, Code> {
        let id = self.outputs.get(target).ok_or(Code::StaleTarget)?;
        self.desktop.device(*id).map_err(|_| Code::StaleTarget)
    }

    fn bind_output(&mut self, id: u32) -> String {
        if let Some((name, _)) = self.outputs.iter().find(|(_, bound)| **bound == id) {
            return name.clone();
        }
        let name = format!("d{}-{}", self.id, self.outputs.len() + 1);
        self.outputs.insert(name.clone(), id);
        name
    }

    pub(super) fn audio(&mut self, target: Option<&str>) -> Response {
        if !self.has("audio.inspect") {
            self.require("inspect")?
        }
        let device = match target {
            Some(name) => self.bound_output(name)?,
            None => self.desktop.default_output().map_err(|_| Code::NotFound)?,
        };
        let name = self.bind_output(device.id);
        Ok(
            json!({"ref":name,"revision":self.audio_revision,"muted":device.muted,"volume_pct":device.volume_pct,
                "actions":if self.has("audio.set_muted"){vec!["set_muted"]}else{vec![]}}),
        )
    }

    fn wait(&mut self, args: Value) -> Response {
        let wait = Wait::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        if wait.timeout_ms.is_some_and(|ms| ms > 15000) {
            return Err(Code::InvalidArgument);
        }
        let mut observation = self.audio(Some(&wait.until.target))?;
        if let Some(key) = wait.request_id {
            let record = self.history.get(&key).ok_or(Code::NotFound)?;
            if let Some(error) = &record.result.error {
                return Err(error.code);
            }
            observation["status"] = record.result.fields["status"].clone();
            observation["request_id"] = Value::String(key);
        }
        // Offline device updates are synchronous. No pending update can change this predicate.
        if observation["muted"] != wait.until.muted {
            return Err(Code::Timeout);
        }
        Ok(observation)
    }
}
