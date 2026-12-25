// SPDX-License-Identifier: MIT

use kylver_services::AudioDevice;
use rune::ElementInfo;
use serde::Deserialize;
use serde_json::Value;

use super::{Code, Op, Response, Session, json};
use crate::desktop::control::{
    ControlNode, classify_name, control_states, is_clipped, is_redacted,
};
use crate::desktop::slider::Slider;
use crate::scenario::Selector;

#[derive(PartialEq)]
pub(super) struct Binding {
    key: String,
    path: String,
    pub(super) slider: Option<Slider>,
    pub(super) control: Option<ControlNode>,
}

pub(super) fn is_listed_role(role: &str) -> bool {
    matches!(
        role,
        "button" | "slider" | "checkbox" | "switch" | "radio" | "tab" | "option"
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    scope: Option<String>,
    #[serde(rename = "ref")]
    target: Option<String>,
    max_items: Option<usize>,
}

impl Session {
    pub(super) fn observe(&mut self, op: Op, args: Value) -> Response {
        match op {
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

    fn is_audio_query(query: &Inspect) -> bool {
        let scoped = query.scope.as_deref() == Some("audio.default_output");
        let targeted = query.target.as_deref().is_some_and(|s| s.starts_with('d'));
        scoped || targeted
    }

    fn inspect(&mut self, args: Value) -> Response {
        let args = self.resolve_mark(args)?;
        let query = Inspect::deserialize(args).map_err(|_| Code::InvalidArgument)?;
        if query.target.is_some() && query.scope.is_some() {
            return Err(Code::InvalidArgument);
        }
        if Self::is_audio_query(&query) {
            return self.audio(query.target.as_deref());
        }
        self.require("inspect")?;
        if let Some(target) = query.target {
            let element = self.element(&target)?;
            return self.control(&element);
        }
        self.snapshot(query.scope.as_deref(), query.max_items.unwrap_or(64))
    }

    fn snapshot(&mut self, scope: Option<&str>, limit: usize) -> Response {
        let surface = self.desktop.surface();
        if scope.is_some_and(|s| s != surface) {
            return Err(Code::NotFound);
        }
        if !(1..=128).contains(&limit) {
            return Err(Code::InvalidArgument);
        }
        let controls = self
            .desktop
            .elements()
            .iter()
            .filter(|e| e.key.is_some() && is_listed_role(e.role))
            .take(limit)
            .map(|e| self.control(e))
            .collect::<Result<Vec<_>, _>>()?;
        let mut payload = json!({"session":self.id,"environment":"offline","surface":surface,"structural_revision":self.revision,
            "virtual_ms": self.desktop.now_ms, "renderer":"production-panel-driver","view_mode":"interactive",
            "focus_key": self.desktop.focus_key(), "window_focused": self.desktop.window_focused(),
            "exclusive": self.desktop.keyboard_exclusive(), "controls":controls,
            "locked":false,"settling":false,"max_outcome_strength":"rendered_offline","granted":self.grants});
        if let Ok(state) = self.desktop.launcher_snapshot() {
            payload["launcher"] = json!({
                "pins": state.pins,
                "rows": state.rows,
                "selected_index": state.selected_index,
                "selection_preserved": state.selection_preserved,
            });
        }
        if let Ok(state) = self.desktop.settings_snapshot() {
            payload["settings"] = json!({
                "display": state.display,
                "hdr": state.hdr,
                "pending": state.pending,
                "hardware_writes": state.hardware_writes,
            });
        }
        Ok(payload)
    }

    fn control_binding(&self, el: &ElementInfo) -> Result<Binding, Code> {
        let key = el.key.clone().ok_or(Code::Unsupported)?;
        let slider = if el.role == "slider" {
            self.desktop.slider(&key)
        } else {
            None
        };
        let control = self.desktop.control_node(&key);
        Ok(Binding {
            key,
            path: el.path.clone(),
            slider,
            control,
        })
    }

    fn scroll_parent_ref(&mut self, el: &ElementInfo) -> Option<String> {
        let id = self.desktop.scroll_parent_id(el)?;
        if let Some(index) = self.scroll_parents.iter().position(|old| old == &id) {
            return Some(format!("sp{}-{}-{index}", self.id, self.revision));
        }
        if self.scroll_parents.len() >= 1024 {
            return None;
        }
        let index = self.scroll_parents.len();
        self.scroll_parents.push(id);
        Some(format!("sp{}-{}-{index}", self.id, self.revision))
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

    fn semantic_actions(&self, el: &ElementInfo, binding: &Binding) -> Vec<&'static str> {
        let mut actions = Vec::new();
        if el.role == "button" {
            actions.push("click");
        }
        if let Some(slider) = &binding.slider {
            actions.extend(slider.actions());
        }
        if let Some(node) = &binding.control {
            node.push_actions(&mut actions);
        }
        actions
    }

    fn can_pointer_act(&self, el: &ElementInfo) -> bool {
        self.has("foreground_input") && self.desktop.check_hit(el).is_ok()
    }

    fn control_actions(
        &self,
        el: &ElementInfo,
        binding: &Binding,
        disabled: bool,
    ) -> Vec<&'static str> {
        if disabled || el.inert {
            return Vec::new();
        }
        let mut actions = if self.has("semantic_act") {
            self.semantic_actions(el, binding)
        } else {
            Vec::new()
        };
        if self.can_pointer_act(el) {
            actions.push("pointer");
        }
        actions
    }

    pub(super) fn control(&mut self, el: &ElementInfo) -> Response {
        let index = self.bind_control(el)?;
        let focus_key = self.desktop.focus_key();
        let viewport = self.desktop.viewport_size();
        let binding = &self.controls[index];
        let node = binding.control.as_ref();
        let states = control_states(el, node, focus_key, viewport);
        let disabled = states.contains(&kylver_protocol::automation::ControlState::Disabled);
        let focused = states.contains(&kylver_protocol::automation::ControlState::Focused);
        let redacted = is_redacted(el, node);
        let name_status = classify_name(el.accessible_name.as_deref(), redacted);
        let name = if redacted {
            None
        } else {
            el.accessible_name.as_deref()
        };
        let clipped = is_clipped(el.rect, el.visible);
        let actions = self.control_actions(el, binding, disabled);
        let slider = binding.slider.clone();
        let scroll_parent = self.scroll_parent_ref(el);
        let mut control = json!({
            "ref": format!("b{}-{}-{index}", self.id, self.revision),
            "revision": self.revision,
            "role": el.role,
            "name": name,
            "name_status": name_status,
            "test_key": el.key,
            "bounds_logical": el.visible,
            "full_bounds_logical": el.rect,
            "clipped_bounds_logical": el.visible,
            "clipped": clipped,
            "focused": focused,
            "states": states,
            "scroll_parent": scroll_parent,
            "surface": self.desktop.surface(),
            "disabled": disabled,
            "actions": actions,
        });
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::automation::{HelloRequest, VERSION};

    #[test]
    fn redacted_control_emits_null_name() {
        let (mut session, _) = Session::open(
            HelloRequest {
                version: VERSION,
                client_name: None,
                request: vec!["inspect".into()],
                dry_run: false,
                journal: false,
                timing: None,
            },
            &crate::session::OfflineOptions::default(),
        )
        .expect("session");
        let mut el = session.desktop.elements().into_iter().next().expect("el");
        el.role = "password";
        el.accessible_name = Some("hunter2".into());
        let control = session.control(&el).expect("control");
        assert_eq!(control["name_status"], "redacted");
        assert_eq!(control["name"], Value::Null);
    }
}
