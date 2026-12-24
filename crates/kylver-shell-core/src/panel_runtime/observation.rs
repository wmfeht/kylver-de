// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::collections::HashMap;

use kylver_protocol::ipc::broker::panel::{MAX_NODES, PanelTree};
use rune::rune_a11y::{NodeId, Role, TreeUpdate};

use super::{CpuPanelRuntime, FrameCommitMeta, PanelGlassSpec, PanelRuntimeError};

mod projection;
#[cfg(test)]
mod tests;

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
            runtime.mark_dirty();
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
