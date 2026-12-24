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
    let frame = VisitFrame {
        id: tree.tree?.root,
        depth: 0,
        transform: Affine::IDENTITY,
        clip,
        hidden: false,
    };
    projection.visit(frame)?;
    projection
        .remaining
        .is_empty()
        .then_some(projection.controls)
}

#[derive(Clone, Copy)]
struct VisitFrame {
    id: NodeId,
    depth: u8,
    transform: Affine,
    clip: Rect,
    hidden: bool,
}

struct Projection<F> {
    secure: F,
    remaining: HashMap<NodeId, Node>,
    focus: NodeId,
    controls: Vec<PanelNode>,
}

impl<F: Fn(NodeId) -> bool> Projection<F> {
    fn next_transform(&self, frame: VisitFrame, node: &Node) -> Affine {
        // Rune's root transform converts logical points to pixels.
        if frame.depth == 0 {
            return frame.transform;
        }
        node.transform()
            .map_or(frame.transform, |local| frame.transform * *local)
    }

    fn push_control(&mut self, frame: VisitFrame, node: &Node, bounds: Option<Rect>) {
        if frame.hidden || frame.depth == 0 {
            return;
        }
        let Some(rect) = bounds.filter(visible) else {
            return;
        };
        self.controls.push(PanelNode {
            node: frame.id.0,
            depth: frame.depth,
            role: role_name(node.role()),
            name: None,
            name_status: NameStatus::Missing,
            bounds_logical: [rect.x0, rect.y0, rect.width(), rect.height()],
            states: node_states(node, self.focus == frame.id),
            actions: actions(node),
        });
    }

    fn visit_children(&mut self, node: &Node, base: VisitFrame) -> Option<bool> {
        let mut redact = false;
        for &child in node.children() {
            let child_frame = VisitFrame {
                id: child,
                depth: base.depth + 1,
                ..base
            };
            redact |= self.visit(child_frame)?;
        }
        Some(redact)
    }

    fn child_clip(node: &Node, bounds: Option<Rect>, fallback: Rect) -> Option<Rect> {
        if node.clips_children() {
            bounds
        } else {
            Some(fallback)
        }
    }

    fn visit(&mut self, frame: VisitFrame) -> Option<bool> {
        if frame.depth > MAX_DEPTH {
            return None;
        }
        let node = self.remaining.remove(&frame.id)?;
        let transform = self.next_transform(frame, &node);
        let bounds = node
            .bounds()
            .map(|b| transform.transform_rect_bbox(b).intersect(frame.clip));
        let hidden = frame.hidden || node.is_hidden();
        let index = self.controls.len();
        let sensitive = is_input(node.role()) || (frame.depth != 0 && (self.secure)(frame.id));
        self.push_control(VisitFrame { hidden, ..frame }, &node, bounds);
        let clip = Self::child_clip(&node, bounds, frame.clip)?;
        let child_base = VisitFrame {
            transform,
            clip,
            hidden: hidden || sensitive,
            ..frame
        };
        let redact = sensitive | self.visit_children(&node, child_base)?;
        // Accessible names can be computed from descendant content.
        if let Some(control) = self
            .controls
            .get_mut(index)
            .filter(|c| c.node == frame.id.0)
        {
            set_name(control, &node, redact)?;
        }
        Some(redact)
    }
}

fn visible(rect: &Rect) -> bool {
    rect.width() > 0.0 && rect.height() > 0.0
}

pub(super) fn is_input(role: Role) -> bool {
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

pub(super) fn role_name(role: Role) -> String {
    match role {
        Role::DefaultButton => "button".to_owned(),
        Role::ListBoxOption => "option".to_owned(),
        Role::RadioButton => "radio".to_owned(),
        role => format!("{role:?}").to_ascii_lowercase(),
    }
}

pub(super) fn node_states(node: &Node, focused: bool) -> Vec<ControlState> {
    let states = [
        (node.is_disabled(), ControlState::Disabled),
        (node.is_selected() == Some(true), ControlState::Selected),
        (node.is_expanded() == Some(true), ControlState::Expanded),
        (node.toggled() == Some(Toggled::True), ControlState::Checked),
        (focused, ControlState::Focused),
    ];
    states
        .into_iter()
        .filter_map(|(set, state)| set.then_some(state))
        .collect()
}

pub(super) fn stable_states_match(observed: &[ControlState], live: &[ControlState]) -> bool {
    const STABLE: [ControlState; 4] = [
        ControlState::Disabled,
        ControlState::Selected,
        ControlState::Expanded,
        ControlState::Checked,
    ];
    STABLE
        .iter()
        .all(|state| observed.contains(state) == live.contains(state))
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
