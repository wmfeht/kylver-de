// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::scene::{InspectPanel, PanelScene};
use crate::automation::{ControlState, ErrorCode, NameStatus};

#[cfg(test)]
mod tests;

pub const TREE_BYTES: usize = 128 * 1024;
pub const OBSERVATION_BYTES: usize = TREE_BYTES + 1024;

pub const MAX_NODES: usize = 512;
pub const MAX_DEPTH: u8 = 32;
pub const MAX_NAME_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservePanel {
    pub observe: InspectPanel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedPanel {
    pub scene: PanelScene,
    pub tree: PanelTree,
}

#[cfg(debug_assertions)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedLauncher {
    pub launcher: ObservedPanel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelTree {
    pub wl_surface_id: u32,
    pub frame_seq: u32,
    pub semantic_revision: u64,
    pub size_logical: [u32; 2],
    pub scale_120: u32,
    pub nodes: Vec<PanelNode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelNode {
    pub node: u64,
    pub depth: u8,
    pub role: String,
    pub name: Option<String>,
    pub name_status: NameStatus,
    pub bounds_logical: [f64; 4],
    pub states: Vec<ControlState>,
    pub actions: Vec<String>,
}

impl PanelTree {
    #[cfg(debug_assertions)]
    pub fn restrict_to_launcher(&mut self) {
        self.nodes.retain_mut(|node| {
            if node.name_status == NameStatus::Redacted
                || !matches!(node.role.as_str(), "option" | "gridcell")
            {
                return false;
            }
            node.depth = 1;
            node.name = None;
            node.name_status = NameStatus::Missing;
            node.actions.clear();
            node.states.retain(|state| *state == ControlState::Selected);
            node.states.dedup();
            true
        });
    }

    pub fn validate(&self, scene: &PanelScene) -> Result<(), ErrorCode> {
        if scene.wl_surface_id != self.wl_surface_id
            || scene.last_frame_seq != Some(self.frame_seq)
            || scene.scale_120 != self.scale_120
            || scene.size_logical != self.size_logical
        {
            return Err(ErrorCode::StaleFrame);
        }
        self.validate_tree()
    }

    pub fn validate_tree(&self) -> Result<(), ErrorCode> {
        if self.wl_surface_id == 0
            || self.frame_seq == 0
            || self.semantic_revision == 0
            || self.scale_120 == 0
            || self.size_logical.iter().any(|&n| {
                n == 0 || u64::from(n) * u64::from(self.scale_120) > 120 * u64::from(u32::MAX)
            })
        {
            return Err(ErrorCode::StaleFrame);
        }
        if self.nodes.len() > MAX_NODES {
            return Err(ErrorCode::InvalidArgument);
        }
        let mut ids = HashSet::with_capacity(self.nodes.len());
        for node in &self.nodes {
            if !ids.insert(node.node) || !node.valid(self.size_logical) {
                return Err(ErrorCode::InvalidArgument);
            }
        }
        Ok(())
    }
}

impl PanelNode {
    fn valid(&self, size: [u32; 2]) -> bool {
        (1..=MAX_DEPTH).contains(&self.depth)
            && (1..=64).contains(&self.role.len())
            && self
                .role
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && self.valid_name()
            && self.valid_bounds(size)
            && self.states.len() <= 6
            && self.actions.len() <= 7
            && self.actions.iter().all(|action| {
                matches!(
                    action.as_str(),
                    "click"
                        | "focus"
                        | "increment"
                        | "decrement"
                        | "set_value"
                        | "expand"
                        | "collapse"
                )
            })
    }

    fn valid_name(&self) -> bool {
        let input = self.role.ends_with("input")
            || matches!(self.role.as_str(), "editablecombobox" | "spinbutton");
        if input && self.name_status != NameStatus::Redacted {
            return false;
        }
        match self.name_status {
            NameStatus::Ok => self.name.as_ref().is_some_and(|name| {
                name.len() <= MAX_NAME_BYTES
                    && !name.trim().is_empty()
                    && name
                        .chars()
                        .all(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r'))
            }),
            NameStatus::Redacted => self.name.is_none() && self.actions.is_empty(),
            NameStatus::Missing | NameStatus::IconOnly => self.name.is_none(),
        }
    }

    fn valid_bounds(&self, size: [u32; 2]) -> bool {
        let [x, y, w, h] = self.bounds_logical;
        self.bounds_logical.into_iter().all(f64::is_finite)
            && x >= 0.
            && y >= 0.
            && w > 0.
            && h > 0.
            && x + w <= f64::from(size[0])
            && y + h <= f64::from(size[1])
    }
}
