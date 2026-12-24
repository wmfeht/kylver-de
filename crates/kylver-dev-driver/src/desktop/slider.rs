// SPDX-License-Identifier: MIT

use kylver_protocol::automation::{ControlRange, ErrorCode as Code, command::Desired};
use kylver_shell_ui::luau_renderer::snap_slider_value;
use rune::rune_a11y::{Action, ActionData, Node, NodeId, Role};

use super::Desktop;

const ACTIONS: [(&str, Action); 3] = [
    ("set_value", Action::SetValue),
    ("increment", Action::Increment),
    ("decrement", Action::Decrement),
];

#[derive(Clone, PartialEq)]
pub(crate) struct Slider {
    id: NodeId,
    frame: u64,
    pub value: f64,
    pub range: ControlRange,
    enabled: bool,
    supported: [bool; 3],
}

pub(crate) struct Adjustment {
    key: String,
    original: Slider,
    action: Action,
    expected: f64,
}

impl Slider {
    pub(super) fn from_node(id: NodeId, node: &Node, frame: u64) -> Option<Self> {
        if node.role() != Role::Slider {
            return None;
        }
        let unit = if node.label().is_some_and(|s| s.ends_with("(%)")) {
            "%"
        } else {
            ""
        };
        let range = ControlRange {
            min: node.min_numeric_value()?,
            max: node.max_numeric_value()?,
            step: node.numeric_value_step()?,
            unit: unit.to_owned(),
        };
        let value = node.numeric_value()?;
        if ![range.min, range.max, range.step, value]
            .into_iter()
            .all(f64::is_finite)
            || !(range.min..=range.max).contains(&value)
            || range.step <= 0.0
        {
            return None;
        }
        Some(Self {
            id,
            frame,
            value,
            range,
            enabled: !node.is_disabled(),
            supported: ACTIONS.map(|(_, action)| node.supports_action(action)),
        })
    }

    pub fn actions(&self) -> impl Iterator<Item = &'static str> {
        ACTIONS
            .into_iter()
            .zip(self.supported)
            .filter_map(|((name, _), allowed)| (self.enabled && allowed).then_some(name))
    }

    pub fn plan(&self, key: &str, name: &str, value: Option<&Desired>) -> Result<Adjustment, Code> {
        if !self.enabled {
            return Err(Code::Disabled);
        }
        let index = ACTIONS
            .iter()
            .position(|(s, _)| *s == name)
            .ok_or(Code::Unsupported)?;
        if !self.supported[index] {
            return Err(Code::Unsupported);
        }
        let action = ACTIONS[index].1;
        let ControlRange { min, max, step, .. } = self.range;
        let expected = match (action, value) {
            (Action::SetValue, Some(Desired::Number(v))) if (min..=max).contains(v) => {
                snap_slider_value(*v, min, max, Some(step))
            }
            (Action::Increment, None) => (self.value + step).min(max),
            (Action::Decrement, None) => (self.value - step).max(min),
            _ => return Err(Code::InvalidArgument),
        };
        Ok(Adjustment {
            key: key.into(),
            original: self.clone(),
            action,
            expected,
        })
    }
}

impl Desktop {
    pub(crate) fn slider(&self, key: &str) -> Option<Slider> {
        self.host.slider(key)
    }

    pub(crate) fn adjust(&mut self, change: Adjustment) -> Result<&'static str, Code> {
        let Adjustment {
            key,
            original,
            action,
            expected,
        } = change;
        // Rune exposes keyed dispatch. Check the node and frame again before queuing it.
        if self.slider(&key).as_ref() != Some(&original) {
            return Err(Code::StaleTarget);
        }
        if original.value == expected {
            return Ok("unchanged");
        }
        let data = (action == Action::SetValue).then_some(ActionData::NumericValue(expected));
        if !self.host.accessibility_action(&key, action, data) {
            return Err(Code::Blocked);
        }
        self.recipient = Some(key.clone());
        if self.advance(96).is_ok()
            && self
                .slider(&key)
                .is_some_and(|next| next.id == original.id && next.value == expected)
        {
            Ok("rendered_offline")
        } else {
            Ok("accepted")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_respects_rune_disabled_and_supported_actions() {
        let mut node = Node::new(Role::Slider);
        node.set_numeric_value(1.0);
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(2.0);
        node.set_numeric_value_step(0.5);
        node.add_action(Action::Increment);
        let slider = Slider::from_node(NodeId(1), &node, 1).expect("slider");
        assert!(slider.actions().eq(["increment"]));
        assert!(matches!(
            slider.plan("key", "decrement", None),
            Err(Code::Unsupported)
        ));
        node.set_disabled();
        let disabled = Slider::from_node(NodeId(1), &node, 1).expect("disabled");
        assert!(disabled.actions().next().is_none());
        assert!(matches!(
            disabled.plan("key", "increment", None),
            Err(Code::Disabled)
        ));
    }
}
