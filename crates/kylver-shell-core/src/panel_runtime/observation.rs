// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::collections::HashMap;

use kylver_protocol::automation::{ControlState, ErrorCode, NameStatus};
use kylver_protocol::ipc::broker::panel::{MAX_DEPTH, MAX_NODES, PanelNode, PanelTree};
use rune::rune_a11y::{Action, ActionData, Node, NodeId, Role, Toggled, TreeUpdate};

use super::{CpuPanelRuntime, FrameCommitMeta, PanelGlassSpec, PanelRuntimeError};

mod projection;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ControlTarget {
    pub wl_surface_id: u32,
    pub frame_seq: u32,
    pub semantic_revision: u64,
    pub node_id: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedControl {
    pub key: String,
    pub name: Option<String>,
    pub role: Role,
    pub toggled: Option<Toggled>,
    pub selected: Option<bool>,
    pub numeric_value: Option<f64>,
    pub min_numeric_value: Option<f64>,
    pub max_numeric_value: Option<f64>,
    pub supports_click: bool,
    pub supports_set_value: bool,
    pub supports_increment: bool,
    pub supports_decrement: bool,
}

pub type ControlActionDecider<'a> =
    dyn FnMut(&VerifiedControl) -> Result<Option<(Action, Option<ActionData>)>, ErrorCode> + 'a;

fn owner(id: NodeId) -> rune::NodeId {
    // Rune reserves the low 16 accessibility ID bits for element-owned subnodes.
    rune::NodeId(id.0 >> 16)
}

fn input_role_override(role: &str) -> Option<Role> {
    match role {
        "textbox" => Some(Role::TextInput),
        "searchbox" => Some(Role::SearchInput),
        "password" | "passwordbox" => Some(Role::PasswordInput),
        _ => None,
    }
}

fn collect_keyed_groups<'a, S: 'static>(
    runtime: &rune::Runtime<S>,
    tree: &'a mut TreeUpdate,
) -> Option<HashMap<String, &'a mut rune::rune_a11y::Node>> {
    let mut groups = HashMap::new();
    for (id, node) in &mut tree.nodes {
        if node.role() != Role::Group {
            continue;
        }
        let Some((path, Some(_))) = runtime.element_path(owner(*id)) else {
            continue;
        };
        if groups.insert(path.to_owned(), node).is_some() {
            return None;
        }
    }
    Some(groups)
}

fn apply_group_roles<S: 'static>(
    runtime: &rune::Runtime<S>,
    groups: &mut HashMap<String, &mut rune::rune_a11y::Node>,
) {
    if groups.is_empty() {
        return;
    }
    for el in runtime.elements() {
        let Some(node) = groups.remove(el.path.as_str()) else {
            continue;
        };
        if let Some(role) = input_role_override(el.role) {
            node.set_role(role);
        }
    }
}

fn observation_tree<S: 'static>(runtime: &rune::Runtime<S>) -> Option<TreeUpdate> {
    let mut tree = runtime.accessibility_tree();
    if tree.nodes.len() > MAX_NODES {
        return None;
    }
    // Rune presents keyed textbox, searchbox, and password wrappers as groups.
    let mut groups = collect_keyed_groups(runtime, &mut tree)?;
    apply_group_roles(runtime, &mut groups);
    groups.is_empty().then_some(tree)
}

#[derive(Default)]
pub struct PanelObservation {
    requested: Option<u32>,
    revoked: Cell<bool>,
    last: Option<PanelTree>,
    revision: u64,
}

impl PanelObservation {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.requested = None;
        self.last = None;
    }

    pub fn revoke(&mut self) {
        self.revoked.set(true);
        self.clear();
    }

    pub fn revoke_read(&self) {
        self.revoked.set(true);
    }

    pub fn request<S>(
        &mut self,
        runtime: &mut CpuPanelRuntime<S>,
        wl_surface_id: u32,
        allowed: bool,
    ) {
        if self.revoked.replace(false) {
            self.clear();
        }
        if allowed && wl_surface_id != 0 {
            self.requested = Some(wl_surface_id);
            runtime.mark_commit_required();
        } else {
            self.revoke();
        }
    }

    #[must_use]
    pub fn get<S>(
        &self,
        runtime: &CpuPanelRuntime<S>,
        wl_surface_id: u32,
        frame_seq: u32,
    ) -> Option<&PanelTree> {
        self.last.as_ref().filter(|tree| {
            !self.revoked.get()
                && runtime.frame_seq() == frame_seq
                && self.requested.is_none()
                && tree.wl_surface_id == wl_surface_id
                && tree.frame_seq == frame_seq
        })
    }

    pub fn verify_and_dispatch<S: 'static>(
        &self,
        runtime: &mut CpuPanelRuntime<S>,
        target: ControlTarget,
        decide: &mut ControlActionDecider<'_>,
    ) -> Result<bool, ErrorCode> {
        let observed = self
            .get(runtime, target.wl_surface_id, target.frame_seq)
            .ok_or(ErrorCode::StaleFrame)?;
        if observed.semantic_revision != target.semantic_revision {
            return Err(ErrorCode::StaleTarget);
        }
        let panel_node = observed
            .nodes
            .iter()
            .find(|node| node.node == target.node_id)
            .ok_or(ErrorCode::StaleTarget)?;
        let verified = verify_live_control(runtime.runtime(), panel_node, NodeId(target.node_id))?;
        let Some((action, data)) = decide(&verified)? else {
            return Ok(false);
        };
        let handled = runtime
            .runtime_mut()
            .accessibility_action(&verified.key, action, data);
        if !handled {
            return Err(ErrorCode::Unsupported);
        }
        runtime.mark_dirty();
        Ok(true)
    }

    pub fn step<S>(
        &mut self,
        runtime: &mut CpuPanelRuntime<S>,
        dt: f64,
        glass: PanelGlassSpec,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        if self.revoked.get() {
            self.clear();
        }
        let requested = self.requested.take().filter(|_| !self.revoked.get());
        let frame = runtime.step_frame(dt, glass);
        if self.revoked.get() {
            self.clear();
            return frame;
        }
        if !matches!(frame, Ok(None)) {
            self.last = requested
                .filter(|_| frame.is_ok())
                .and_then(|id| self.capture(runtime, id));
        }
        frame
    }

    fn capture<S>(
        &mut self,
        runtime: &CpuPanelRuntime<S>,
        wl_surface_id: u32,
    ) -> Option<PanelTree> {
        let (width, height) = runtime.viewport.logical_size;
        let size_logical = [width.round() as u32, height.round() as u32];
        let scale_120 = (runtime.viewport.scale * 120.0).round() as u32;
        if scale_120 == 0 {
            return None;
        }
        let rune = runtime.runtime();
        let nodes = projection::project(observation_tree(rune)?, size_logical, |id| {
            rune.element_path(owner(id))
                .is_none_or(|(path, _)| rune.element_is_secure(path))
        })?;
        let unchanged = self.last.as_ref().is_some_and(|old| {
            old.frame_seq.checked_add(1) == Some(runtime.frame_seq())
                && old.wl_surface_id == wl_surface_id
                && old.size_logical == size_logical
                && old.scale_120 == scale_120
                && old.nodes == nodes
        });
        let revision = if unchanged {
            self.revision
        } else {
            self.revision.checked_add(1)?
        };
        let tree = PanelTree {
            wl_surface_id,
            frame_seq: runtime.frame_seq(),
            semantic_revision: revision,
            size_logical,
            scale_120,
            nodes,
        };
        tree.validate_tree().ok()?;
        self.revision = revision;
        Some(tree)
    }
}

fn is_secure_node<S: 'static>(rune: &rune::Runtime<S>, id: NodeId) -> bool {
    rune.element_path(owner(id))
        .is_none_or(|(path, _)| rune.element_is_secure(path))
}

fn is_sensitive_node<S: 'static>(rune: &rune::Runtime<S>, id: NodeId, node: &Node) -> bool {
    projection::is_input(node.role()) || is_secure_node(rune, id)
}

struct TargetSearch<'a, S: 'static> {
    rune: &'a rune::Runtime<S>,
    nodes: &'a HashMap<NodeId, Node>,
    target: NodeId,
}

#[derive(Clone, Copy)]
struct VisitState {
    node: NodeId,
    depth: u8,
    hidden: bool,
    sensitive: bool,
}

impl<S: 'static> TargetSearch<'_, S> {
    fn check_match(&self, state: VisitState) -> Result<(), ErrorCode> {
        if state.hidden {
            return Err(ErrorCode::StaleTarget);
        }
        if state.sensitive || self.has_sensitive_descendant(state.node, state.depth) {
            return Err(ErrorCode::ProtectedSurface);
        }
        Ok(())
    }

    fn next_state(&self, state: VisitState, node: &Node) -> VisitState {
        let node_sensitive = projection::is_input(node.role())
            || (state.depth != 0 && is_secure_node(self.rune, state.node));
        VisitState {
            node: state.node,
            depth: state.depth,
            hidden: state.hidden || node.is_hidden(),
            sensitive: state.sensitive || node_sensitive,
        }
    }

    fn visit(&self, state: VisitState) -> Option<Result<(), ErrorCode>> {
        if state.depth > MAX_DEPTH {
            return Some(Err(ErrorCode::StaleTarget));
        }
        let node = self.nodes.get(&state.node)?;
        let state = self.next_state(state, node);
        if state.node == self.target {
            return Some(self.check_match(state));
        }
        node.children().iter().find_map(|&child| {
            self.visit(VisitState {
                node: child,
                depth: state.depth + 1,
                ..state
            })
        })
    }

    fn has_sensitive_descendant(&self, current: NodeId, depth: u8) -> bool {
        if depth > MAX_DEPTH {
            return true;
        }
        let Some(node) = self.nodes.get(&current) else {
            return true;
        };
        node.children().iter().any(|&child| {
            self.nodes.get(&child).is_none_or(|child_node| {
                is_sensitive_node(self.rune, child, child_node)
                    || self.has_sensitive_descendant(child, depth + 1)
            })
        })
    }
}

fn build_verified_control(node: &Node, key: &str, name: Option<&str>) -> VerifiedControl {
    VerifiedControl {
        key: key.to_owned(),
        name: name.map(str::to_owned),
        role: node.role(),
        toggled: node.toggled(),
        selected: node.is_selected(),
        numeric_value: node.numeric_value(),
        min_numeric_value: node.min_numeric_value(),
        max_numeric_value: node.max_numeric_value(),
        supports_click: node.supports_action(Action::Click),
        supports_set_value: node.supports_action(Action::SetValue),
        supports_increment: node.supports_action(Action::Increment),
        supports_decrement: node.supports_action(Action::Decrement),
    }
}

fn verify_live_control<S: 'static>(
    rune: &rune::Runtime<S>,
    panel_node: &PanelNode,
    target: NodeId,
) -> Result<VerifiedControl, ErrorCode> {
    if panel_node.name_status == NameStatus::Redacted {
        return Err(ErrorCode::ProtectedSurface);
    }
    let live_tree = observation_tree(rune).ok_or(ErrorCode::StaleFrame)?;
    let root = live_tree.tree.as_ref().ok_or(ErrorCode::StaleFrame)?.root;
    let nodes: HashMap<NodeId, Node> = live_tree.nodes.into_iter().collect();
    let search = TargetSearch {
        rune,
        nodes: &nodes,
        target,
    };
    search
        .visit(VisitState {
            node: root,
            depth: 0,
            hidden: false,
            sensitive: false,
        })
        .unwrap_or(Err(ErrorCode::StaleTarget))?;
    let live_node = nodes.get(&target).ok_or(ErrorCode::StaleTarget)?;
    if projection::role_name(live_node.role()) != panel_node.role {
        return Err(ErrorCode::StaleTarget);
    }
    if live_node.is_disabled() || panel_node.states.contains(&ControlState::Disabled) {
        return Err(ErrorCode::Disabled);
    }
    let live_states = projection::node_states(live_node, live_tree.focus == target);
    if !projection::stable_states_match(&panel_node.states, &live_states) {
        return Err(ErrorCode::StaleTarget);
    }
    let key = live_node.author_id().ok_or(ErrorCode::Unsupported)?;
    Ok(build_verified_control(
        live_node,
        key,
        panel_node.name.as_deref(),
    ))
}
