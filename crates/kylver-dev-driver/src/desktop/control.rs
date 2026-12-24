// SPDX-License-Identifier: MIT

use kylver_protocol::automation::{ControlState, ErrorCode as Code, NameStatus, command::Desired};
use kylver_shell_core::PanelDriver;
use rune::ElementInfo;
use rune::rune_a11y::{Action, Node, NodeId, Role, Toggled};

use super::{ACTION_SETTLE_MS, Desktop};

const CLIP_EPS: f32 = 0.01;

#[derive(Clone, PartialEq)]
pub(crate) struct ControlNode {
    pub(crate) id: NodeId,
    pub(crate) frame: u64,
    pub(crate) role: Role,
    pub(crate) enabled: bool,
    pub(crate) toggled: Option<Toggled>,
    pub(crate) selected: Option<bool>,
    pub(crate) expanded: Option<bool>,
    pub(crate) supports_click: bool,
    pub(crate) supports_reveal: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlAction {
    SetChecked(bool),
    Select,
    Reveal,
}

pub(crate) struct SemanticChange {
    pub(crate) key: String,
    pub(crate) original: ControlNode,
    pub(crate) action: ControlAction,
}

impl ControlNode {
    pub(crate) fn from_node(id: NodeId, node: &Node, frame: u64) -> Self {
        Self {
            id,
            frame,
            role: node.role(),
            enabled: !node.is_disabled(),
            toggled: node.toggled(),
            selected: node.is_selected(),
            expanded: node.is_expanded(),
            supports_click: node.supports_action(Action::Click),
            supports_reveal: node.supports_action(Action::ScrollIntoView),
        }
    }

    fn is_radio(&self) -> bool {
        matches!(self.role, Role::RadioButton | Role::MenuItemRadio)
    }

    pub(crate) fn supports_set_checked(&self) -> bool {
        self.toggled.is_some() && self.supports_click && !self.is_radio()
    }

    pub(crate) fn supports_select(&self) -> bool {
        let selectable_role = matches!(
            self.role,
            Role::RadioButton
                | Role::Tab
                | Role::ListBoxOption
                | Role::TreeItem
                | Role::MenuItemRadio
                | Role::MenuListOption
        );
        (self.selected.is_some() || selectable_role) && self.supports_click
    }

    pub(crate) fn is_selected(&self, el: &ElementInfo) -> bool {
        self.selected == Some(true)
            || el.item_selected
            || (self.role == Role::RadioButton && self.toggled == Some(Toggled::True))
    }

    pub(crate) fn push_actions(&self, actions: &mut Vec<&'static str>) {
        if !self.enabled {
            return;
        }
        if self.supports_set_checked() {
            actions.push("set_checked");
        }
        if self.supports_select() {
            actions.push("select");
        }
        if self.supports_reveal {
            actions.push("reveal");
        }
    }

    fn plan_toggle(&self, value: Option<&Desired>) -> Result<ControlAction, Code> {
        if !self.supports_set_checked() {
            return Err(Code::Unsupported);
        }
        match value {
            Some(Desired::Toggle(desired)) => Ok(ControlAction::SetChecked(*desired)),
            _ => Err(Code::InvalidArgument),
        }
    }

    fn plan_unit(
        supported: bool,
        value: Option<&Desired>,
        action: ControlAction,
    ) -> Result<ControlAction, Code> {
        if !supported {
            return Err(Code::Unsupported);
        }
        if value.is_some() {
            return Err(Code::InvalidArgument);
        }
        Ok(action)
    }

    pub(crate) fn plan(
        &self,
        key: &str,
        action_name: &str,
        value: Option<&Desired>,
    ) -> Result<SemanticChange, Code> {
        if !self.enabled {
            return Err(Code::Disabled);
        }
        let action = match action_name {
            "set_checked" => self.plan_toggle(value)?,
            "select" => Self::plan_unit(self.supports_select(), value, ControlAction::Select)?,
            "reveal" => Self::plan_unit(self.supports_reveal, value, ControlAction::Reveal)?,
            _ => return Err(Code::Unsupported),
        };
        Ok(SemanticChange {
            key: key.into(),
            original: self.clone(),
            action,
        })
    }
}

pub(crate) fn is_redacted(el: &ElementInfo, node: Option<&ControlNode>) -> bool {
    matches!(el.role, "password" | "password_input")
        || node.is_some_and(|n| n.role == Role::PasswordInput)
}

pub(crate) fn classify_name(name: Option<&str>, redacted: bool) -> NameStatus {
    if redacted {
        return NameStatus::Redacted;
    }
    let name = name.unwrap_or_default().trim();
    if name.is_empty() {
        return NameStatus::Missing;
    }
    let icon_only = name.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}'
            )
    });
    if icon_only {
        NameStatus::IconOnly
    } else {
        NameStatus::Ok
    }
}

pub(crate) fn is_clipped(full: [f32; 4], visible: [f32; 4]) -> bool {
    (visible[0] - full[0]).abs() > CLIP_EPS
        || (visible[1] - full[1]).abs() > CLIP_EPS
        || visible[2] + CLIP_EPS < full[2]
        || visible[3] + CLIP_EPS < full[3]
}

pub(crate) fn is_offscreen(visible: [f32; 4], (width, height): (f32, f32)) -> bool {
    visible[2] <= 0.0
        || visible[3] <= 0.0
        || visible[0] + visible[2] <= 0.0
        || visible[1] + visible[3] <= 0.0
        || visible[0] >= width
        || visible[1] >= height
}

fn is_focused(el: &ElementInfo, focus_key: Option<&str>) -> bool {
    el.focused || el.key.as_deref().is_some_and(|key| focus_key == Some(key))
}

pub(crate) fn control_states(
    el: &ElementInfo,
    node: Option<&ControlNode>,
    focus_key: Option<&str>,
    viewport: (f32, f32),
) -> Vec<ControlState> {
    let disabled = el.disabled || node.is_some_and(|n| !n.enabled);
    let checked = node.is_some_and(|n| n.toggled == Some(Toggled::True) && !n.is_radio());
    let selected = el.item_selected || node.is_some_and(|n| n.is_selected(el));
    let expanded = node.and_then(|n| n.expanded).or(el.expanded) == Some(true);
    let focused = is_focused(el, focus_key);
    let offscreen = is_offscreen(el.visible, viewport);
    [
        (disabled, ControlState::Disabled),
        (checked, ControlState::Checked),
        (selected, ControlState::Selected),
        (expanded, ControlState::Expanded),
        (focused, ControlState::Focused),
        (offscreen, ControlState::Offscreen),
    ]
    .into_iter()
    .filter_map(|(active, state)| active.then_some(state))
    .collect()
}

fn scroll_parent_token(ancestor: &ElementInfo) -> String {
    match &ancestor.key {
        Some(key) => format!("k:{key}"),
        None => format!("p:{}", ancestor.path),
    }
}

impl Desktop {
    pub(crate) fn viewport_size(&self) -> (f32, f32) {
        self.panel().cpu_runtime().runtime().state.ctx.logical_size
    }

    pub(crate) fn control_node(&self, key: &str) -> Option<ControlNode> {
        let panel = self.panel().cpu_runtime();
        let tree = panel.runtime().accessibility_tree();
        let mut matches = tree
            .nodes
            .iter()
            .filter(|(_, node)| node.author_id() == Some(key));
        let (id, node) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(ControlNode::from_node(*id, node, panel.frame_seq().into()))
    }

    pub(crate) fn scroll_parent_id(&self, el: &ElementInfo) -> Option<String> {
        let all = self.panel().cpu_runtime().runtime().elements();
        let start = all
            .iter()
            .find(|candidate| candidate.path == el.path && candidate.key == el.key)?;
        let mut parent_idx = start.parent;
        let mut steps = 0;
        while let Some(idx) = parent_idx {
            if steps >= all.len() {
                return None;
            }
            steps += 1;
            let ancestor = all.get(idx)?;
            if ancestor.scroll_axes[0] || ancestor.scroll_axes[1] {
                return Some(scroll_parent_token(ancestor));
            }
            parent_idx = ancestor.parent;
        }
        None
    }

    fn live_keyed_element(&self, key: &str) -> Option<ElementInfo> {
        let mut matches = self
            .elements()
            .into_iter()
            .filter(|el| el.key.as_deref() == Some(key));
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    fn is_noop(&self, action: ControlAction, original: &ControlNode, el: &ElementInfo) -> bool {
        match action {
            ControlAction::SetChecked(desired) => {
                let target = if desired {
                    Toggled::True
                } else {
                    Toggled::False
                };
                original.toggled == Some(target)
            }
            ControlAction::Select => original.is_selected(el),
            ControlAction::Reveal => false,
        }
    }

    fn verify_outcome(&self, change: &SemanticChange) -> bool {
        let Some(next) = self.control_node(&change.key) else {
            return false;
        };
        if next.id != change.original.id {
            return false;
        }
        match change.action {
            ControlAction::SetChecked(desired) => {
                let target = if desired {
                    Toggled::True
                } else {
                    Toggled::False
                };
                next.toggled == Some(target)
            }
            ControlAction::Select => self
                .live_keyed_element(&change.key)
                .is_some_and(|el| next.is_selected(&el)),
            ControlAction::Reveal => self
                .live_keyed_element(&change.key)
                .is_some_and(|el| !is_offscreen(el.visible, self.viewport_size())),
        }
    }

    fn check_semantic_target(&self, change: &SemanticChange) -> Result<ElementInfo, Code> {
        // Rune exposes keyed dispatch; re-verify the node id, state, and frame before queuing.
        if self.control_node(&change.key).as_ref() != Some(&change.original) {
            return Err(Code::StaleTarget);
        }
        let el = self
            .live_keyed_element(&change.key)
            .ok_or(Code::StaleTarget)?;
        if el.disabled {
            return Err(Code::Disabled);
        }
        if el.inert {
            return Err(Code::Blocked);
        }
        Ok(el)
    }

    fn dispatch_semantic(&mut self, change: &SemanticChange) -> Result<&'static str, Code> {
        let rune_action = match change.action {
            ControlAction::SetChecked(_) | ControlAction::Select => Action::Click,
            ControlAction::Reveal => Action::ScrollIntoView,
        };
        let panel = if self.panels.popup.is_visible() {
            &mut self.panels.popup
        } else {
            &mut self.panels.bar
        };
        let queued = panel.cpu_runtime_mut().runtime_mut().accessibility_action(
            &change.key,
            rune_action,
            None,
        );
        if !queued {
            return Err(Code::Blocked);
        }
        self.recipient = Some(change.key.clone());
        if self.advance(ACTION_SETTLE_MS).is_ok() && self.verify_outcome(change) {
            Ok("rendered_offline")
        } else {
            Ok("accepted")
        }
    }

    pub(crate) fn apply_semantic(&mut self, change: SemanticChange) -> Result<&'static str, Code> {
        let el = self.check_semantic_target(&change)?;
        if self.is_noop(change.action, &change.original, &el) {
            return Ok("unchanged");
        }
        self.dispatch_semantic(&change)
    }
}

#[cfg(test)]
mod tests {
    use rune::rune_a11y::Toggled;

    use super::*;

    fn switch_node(toggled: Toggled, disabled: bool, click: bool, reveal: bool) -> ControlNode {
        let mut node = Node::new(Role::Switch);
        node.set_toggled(toggled);
        if disabled {
            node.set_disabled();
        }
        if click {
            node.add_action(Action::Click);
        }
        if reveal {
            node.add_action(Action::ScrollIntoView);
        }
        ControlNode::from_node(NodeId(7), &node, 3)
    }

    #[test]
    fn name_status_classifies_ok_missing_icon_only_and_redacted() {
        assert_eq!(classify_name(Some("Save"), false), NameStatus::Ok);
        assert_eq!(classify_name(Some(""), false), NameStatus::Missing);
        assert_eq!(classify_name(Some("   "), false), NameStatus::Missing);
        assert_eq!(classify_name(None, false), NameStatus::Missing);
        assert_eq!(classify_name(Some("\u{f028}"), false), NameStatus::IconOnly);
        assert_eq!(
            classify_name(Some("\u{f028} \u{e001}\t"), false),
            NameStatus::IconOnly
        );
        assert_eq!(
            classify_name(Some("\u{f028} Volume"), false),
            NameStatus::Ok
        );
        assert_eq!(classify_name(Some("Password"), true), NameStatus::Redacted);
        assert_eq!(classify_name(None, true), NameStatus::Redacted);
    }

    #[test]
    fn clipping_and_offscreen_helpers_detect_partial_and_hidden_bounds() {
        assert!(!is_clipped(
            [10.0, 20.0, 100.0, 40.0],
            [10.0, 20.0, 100.0, 40.0]
        ));
        assert!(is_clipped(
            [10.0, 20.0, 100.0, 40.0],
            [10.0, 20.0, 100.0, 20.0]
        ));
        assert!(is_clipped(
            [10.0, 20.0, 100.0, 40.0],
            [15.0, 20.0, 95.0, 40.0]
        ));
        assert!(!is_offscreen([10.0, 10.0, 20.0, 20.0], (100.0, 100.0)));
        assert!(is_offscreen([100.0, 10.0, 20.0, 20.0], (100.0, 100.0)));
        assert!(is_offscreen([10.0, 10.0, 0.0, 20.0], (100.0, 100.0)));
        assert!(is_offscreen([-30.0, 10.0, 20.0, 20.0], (100.0, 100.0)));
    }

    #[test]
    fn control_node_advertises_and_plans_supported_actions_only() {
        let active = switch_node(Toggled::False, false, true, true);
        let mut actions = Vec::new();
        active.push_actions(&mut actions);
        assert_eq!(actions, vec!["set_checked", "reveal"]);
        assert!(matches!(
            active.plan("sw", "set_checked", Some(&Desired::Toggle(true))),
            Ok(SemanticChange {
                action: ControlAction::SetChecked(true),
                ..
            })
        ));
        assert!(matches!(
            active.plan("sw", "select", None),
            Err(Code::Unsupported)
        ));
        assert!(matches!(
            active.plan("sw", "set_checked", Some(&Desired::Number(1.0))),
            Err(Code::InvalidArgument)
        ));
        assert!(matches!(
            active.plan("sw", "reveal", Some(&Desired::Toggle(true))),
            Err(Code::InvalidArgument)
        ));

        let disabled = switch_node(Toggled::True, true, true, true);
        let mut disabled_actions = Vec::new();
        disabled.push_actions(&mut disabled_actions);
        assert!(disabled_actions.is_empty());
        assert!(matches!(
            disabled.plan("sw", "set_checked", Some(&Desired::Toggle(false))),
            Err(Code::Disabled)
        ));

        let mut radio = Node::new(Role::RadioButton);
        radio.set_toggled(Toggled::False);
        radio.add_action(Action::Click);
        let radio = ControlNode::from_node(NodeId(8), &radio, 3);
        let mut radio_actions = Vec::new();
        radio.push_actions(&mut radio_actions);
        assert_eq!(radio_actions, vec!["select"]);
        assert!(matches!(
            radio.plan("rb", "set_checked", Some(&Desired::Toggle(true))),
            Err(Code::Unsupported)
        ));
        assert!(matches!(
            radio.plan("rb", "select", None),
            Ok(SemanticChange {
                action: ControlAction::Select,
                ..
            })
        ));
    }

    #[test]
    fn stale_semantic_change_is_refused_without_dispatch() {
        let mut desktop = Desktop::new(
            kylver_shell_harness::fixtures::FixtureProfile::Rich,
            &crate::scenario::Variant {
                id: "wide".into(),
                size: [1440, 900],
                scale: 1.,
                edge: crate::scenario::Edge::Top,
            },
        )
        .expect("desktop");
        let key = "luau-bar:kylver.audio:audio_bar_btn";
        let mut node = desktop.control_node(key).expect("bar button node");
        node.frame += 1;
        let stale = SemanticChange {
            key: key.into(),
            original: node,
            action: ControlAction::Reveal,
        };
        assert_eq!(desktop.apply_semantic(stale), Err(Code::StaleTarget));
        assert!(desktop.recipient.is_none());
        assert_eq!(desktop.surface(), "bar");
    }

    #[test]
    fn control_states_report_disabled_checked_selected_expanded_focused_and_offscreen() {
        let desktop = Desktop::new(
            kylver_shell_harness::fixtures::FixtureProfile::Rich,
            &crate::scenario::Variant {
                id: "wide".into(),
                size: [1440, 900],
                scale: 1.,
                edge: crate::scenario::Edge::Top,
            },
        )
        .expect("desktop");
        let mut el = desktop.elements().into_iter().next().expect("element");
        el.disabled = true;
        el.focused = true;
        el.item_selected = true;
        el.expanded = Some(true);
        el.visible = [2000.0, 0.0, 20.0, 20.0];
        let node = switch_node(Toggled::True, true, true, false);
        let states = control_states(&el, Some(&node), el.key.as_deref(), (1440.0, 900.0));
        assert_eq!(
            states,
            vec![
                ControlState::Disabled,
                ControlState::Checked,
                ControlState::Selected,
                ControlState::Expanded,
                ControlState::Focused,
                ControlState::Offscreen,
            ]
        );

        let mut focus_only_el = el.clone();
        focus_only_el.disabled = false;
        focus_only_el.focused = false;
        focus_only_el.item_selected = false;
        focus_only_el.expanded = None;
        focus_only_el.visible = [10.0, 10.0, 20.0, 20.0];
        focus_only_el.key = Some("focus-target".into());
        assert_eq!(
            control_states(&focus_only_el, None, Some("focus-target"), (1440.0, 900.0)),
            vec![ControlState::Focused]
        );
        assert!(control_states(&focus_only_el, None, Some("other"), (1440.0, 900.0)).is_empty());

        for role in [Role::RadioButton, Role::MenuItemRadio] {
            let mut radio = Node::new(role);
            radio.set_toggled(Toggled::True);
            let radio_node = ControlNode::from_node(NodeId(9), &radio, 1);
            let mut radio_el = focus_only_el.clone();
            radio_el.item_selected = role == Role::MenuItemRadio;
            let radio_states = control_states(&radio_el, Some(&radio_node), None, (1440.0, 900.0));
            assert_eq!(radio_states, vec![ControlState::Selected]);
        }
    }
}
