// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_protocol::automation::{ControlState, NameStatus};
use kylver_protocol::ipc::broker::panel::{MAX_DEPTH, MAX_NAME_BYTES, MAX_NODES, PanelNode};
use rune::rune_a11y::{Action, Affine, Node, NodeId, Rect, Role, Toggled, TreeUpdate};

pub(super) fn project(
    tree: TreeUpdate,
    size: [u32; 2],
    secure: impl Fn(NodeId) -> bool,
) -> Option<Vec<PanelNode>> {
    let count = tree.nodes.len();
    if count > MAX_NODES {
        return None;
    }
    let mut projection = Projection {
        secure,
        remaining: tree.nodes.into_iter().collect(),
        focus: tree.focus,
        controls: Vec::new(),
    };
    if projection.remaining.len() != count {
        return None;
    }
    let clip = Rect::new(0., 0., f64::from(size[0]), f64::from(size[1]));
    projection.visit(tree.tree?.root, 0, Affine::IDENTITY, clip, false)?;
    projection
        .remaining
        .is_empty()
        .then_some(projection.controls)
}

struct Projection<F> {
    secure: F,
    remaining: HashMap<NodeId, Node>,
    focus: NodeId,
    controls: Vec<PanelNode>,
}

impl<F: Fn(NodeId) -> bool> Projection<F> {
    fn visit(
        &mut self,
        id: NodeId,
        depth: u8,
        mut transform: Affine,
        clip: Rect,
        hidden: bool,
    ) -> Option<bool> {
        if depth > MAX_DEPTH {
            return None;
        }
        let node = self.remaining.remove(&id)?;
        // Rune's root transform converts logical points to pixels.
        if depth != 0
            && let Some(local) = node.transform()
        {
            transform *= *local;
        }
        let bounds = node
            .bounds()
            .map(|b| transform.transform_rect_bbox(b).intersect(clip));
        let hidden = hidden || node.is_hidden();
        let index = self.controls.len();
        let sensitive = is_input(node.role()) || (depth != 0 && (self.secure)(id));
        if !hidden
            && depth != 0
            && let Some(rect) = bounds.filter(visible)
        {
            self.controls
                .push(control(id, &node, rect, depth, self.focus == id));
        }
        let child_clip = if node.clips_children() { bounds? } else { clip };
        let mut redact = sensitive;
        for &child in node.children() {
            redact |= self.visit(child, depth + 1, transform, child_clip, hidden || sensitive)?;
        }
        // Accessible names can be computed from descendant content.
        if let Some(control) = self.controls.get_mut(index).filter(|c| c.node == id.0) {
            set_name(control, &node, redact)?;
        }
        Some(redact)
    }
}

fn visible(rect: &Rect) -> bool {
    rect.width() > 0.0 && rect.height() > 0.0
}

fn is_input(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::DateInput
            | Role::DateTimeInput
            | Role::WeekInput
            | Role::MonthInput
            | Role::TimeInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PasswordInput
            | Role::PhoneNumberInput
            | Role::UrlInput
            | Role::EditableComboBox
            | Role::SpinButton
    )
}

fn set_name(control: &mut PanelNode, node: &Node, redact: bool) -> Option<()> {
    if redact {
        control.name_status = NameStatus::Redacted;
        control.actions.clear();
    } else if let Some(label) = node.label().map(str::trim).filter(|s| !s.is_empty()) {
        if label.len() > MAX_NAME_BYTES {
            return None;
        }
        control.name = Some(label.to_owned());
        control.name_status = NameStatus::Ok;
    }
    Some(())
}

fn control(id: NodeId, node: &Node, rect: Rect, depth: u8, focused: bool) -> PanelNode {
    let states = [
        (node.is_disabled(), ControlState::Disabled),
        (node.is_selected() == Some(true), ControlState::Selected),
        (node.is_expanded() == Some(true), ControlState::Expanded),
        (node.toggled() == Some(Toggled::True), ControlState::Checked),
        (focused, ControlState::Focused),
    ];
    PanelNode {
        node: id.0,
        depth,
        role: match node.role() {
            Role::DefaultButton => "button".to_owned(),
            Role::ListBoxOption => "option".to_owned(),
            Role::RadioButton => "radio".to_owned(),
            role => format!("{role:?}").to_ascii_lowercase(),
        },
        name: None,
        name_status: NameStatus::Missing,
        bounds_logical: [rect.x0, rect.y0, rect.width(), rect.height()],
        states: states
            .into_iter()
            .filter_map(|(set, state)| set.then_some(state))
            .collect(),
        actions: actions(node),
    }
}

fn actions(node: &Node) -> Vec<String> {
    if node.is_disabled() {
        return Vec::new();
    }
    [
        (Action::Click, "click"),
        (Action::Focus, "focus"),
        (Action::Increment, "increment"),
        (Action::Decrement, "decrement"),
        (Action::SetValue, "set_value"),
        (Action::Expand, "expand"),
        (Action::Collapse, "collapse"),
    ]
    .into_iter()
    .filter(|(action, _)| node.supports_action(*action))
    .map(|(_, name)| name.to_owned())
    .collect()
}
