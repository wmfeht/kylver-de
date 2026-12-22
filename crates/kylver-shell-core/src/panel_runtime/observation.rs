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

fn observation_tree<S: 'static>(runtime: &rune::Runtime<S>) -> Option<TreeUpdate> {
    let mut tree = runtime.accessibility_tree();
    if tree.nodes.len() > MAX_NODES {
        return None;
    }
    // Rune presents keyed textbox and searchbox wrappers as groups.
    let mut groups = HashMap::new();
    for (id, node) in &mut tree.nodes {
        if node.role() == Role::Group
            && let Some((path, Some(_))) = runtime.element_path(owner(*id))
            && groups.insert(path, node).is_some()
        {
            return None;
        }
    }
    if !groups.is_empty() {
        for el in runtime.elements() {
            if let Some(node) = groups.remove(el.path.as_str()) {
                match el.role {
                    "textbox" => node.set_role(Role::TextInput),
                    "searchbox" => node.set_role(Role::SearchInput),
                    _ => {}
                }
            }
        }
    }
    groups.is_empty().then_some(tree)
}

#[derive(Default)]
pub(super) struct Observation {
    requested: Option<u32>,
    revoked: Cell<bool>,
    last: Option<PanelTree>,
    revision: u64,
}

impl Observation {
    pub(super) fn clear(&mut self) {
        self.requested = None;
        self.last = None;
    }

    pub(super) fn request<S>(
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
            self.clear();
        }
    }

    pub(super) fn get<S>(
        &self,
        runtime: &CpuPanelRuntime<S>,
        wl_surface_id: u32,
        frame_seq: u32,
        allowed: bool,
    ) -> Option<&PanelTree> {
        if !allowed {
            self.revoked.set(true);
        }
        self.last.as_ref().filter(|tree| {
            !self.revoked.get()
                && runtime.frame_seq() == frame_seq
                && self.requested.is_none()
                && tree.wl_surface_id == wl_surface_id
                && tree.frame_seq == frame_seq
        })
    }

    pub(super) fn step<S>(
        &mut self,
        runtime: &mut CpuPanelRuntime<S>,
        dt: f64,
        glass: PanelGlassSpec,
        protected: impl Fn(&S) -> bool,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        let requested = self
            .requested
            .take()
            .filter(|_| !self.revoked.get() && !protected(&runtime.runtime().state));
        let frame = runtime.step_frame(dt, glass);
        if !matches!(frame, Ok(None)) {
            self.last = requested
                .filter(|_| frame.is_ok() && !protected(&runtime.runtime().state))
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
        if !self.last.as_ref().is_some_and(|old| {
            old.frame_seq.checked_add(1) == Some(runtime.frame_seq())
                && old.wl_surface_id == wl_surface_id
                && old.size_logical == size_logical
                && old.scale_120 == scale_120
                && old.nodes == nodes
        }) {
            self.revision = self.revision.checked_add(1)?;
        }
        Some(PanelTree {
            wl_surface_id,
            frame_seq: runtime.frame_seq(),
            semantic_revision: self.revision,
            size_logical,
            scale_120,
            nodes,
        })
    }
}
