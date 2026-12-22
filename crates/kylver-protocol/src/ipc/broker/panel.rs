// SPDX-License-Identifier: MIT

use crate::automation::{ControlState, NameStatus};

pub const MAX_NODES: usize = 512;
pub const MAX_DEPTH: u8 = 32;
pub const MAX_NAME_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq)]
pub struct PanelTree {
    pub wl_surface_id: u32,
    pub frame_seq: u32,
    pub semantic_revision: u64,
    pub size_logical: [u32; 2],
    pub scale_120: u32,
    pub nodes: Vec<PanelNode>,
}

#[derive(Clone, Debug, PartialEq)]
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
