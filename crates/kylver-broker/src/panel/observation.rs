// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_protocol::automation::{
    Control, ErrorCode, MAX_REPLY_BYTES, NameStatus, Output, Reply, command::Cursor, write_frame,
};
use kylver_protocol::ipc::broker::{
    panel::{MAX_DEPTH, MAX_NAME_BYTES, MAX_NODES, PanelNode, PanelTree},
    scene::PanelScene,
};
use serde_json::{Value, json};

use super::{PanelInspection, Selection};
use crate::references::{Identity, Item, Snapshot};

pub(super) fn validate(scene: &PanelScene, tree: &PanelTree) -> Result<(), ErrorCode> {
    if tree.wl_surface_id == 0
        || scene.wl_surface_id != tree.wl_surface_id
        || tree.frame_seq == 0
        || scene.last_frame_seq != Some(tree.frame_seq)
        || tree.semantic_revision == 0
        || tree.scale_120 == 0
        || scene.scale_120 != tree.scale_120
        || scene.size_logical != tree.size_logical
        || tree.size_logical.iter().any(|&n| {
            n == 0 || u64::from(n) * u64::from(tree.scale_120) > 120 * u64::from(u32::MAX)
        })
    {
        return Err(ErrorCode::StaleFrame);
    }
    let mut ids = HashSet::new();
    if tree.nodes.len() > MAX_NODES
        || !tree
            .nodes
            .iter()
            .all(|node| ids.insert(node.node) && valid_node(node, tree.size_logical))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

fn valid_node(node: &PanelNode, size: [u32; 2]) -> bool {
    let [x, y, w, h] = node.bounds_logical;
    let valid_name = match node.name_status {
        NameStatus::Ok => node.name.as_ref().is_some_and(|name| {
            !name.trim().is_empty()
                && name.len() <= MAX_NAME_BYTES
                && name
                    .chars()
                    .all(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r'))
        }),
        NameStatus::Redacted => node.name.is_none() && node.actions.is_empty(),
        _ => node.name.is_none(),
    };
    let input = node.role.ends_with("input")
        || matches!(node.role.as_str(), "editablecombobox" | "spinbutton");
    valid_name
        && (!input || node.name_status == NameStatus::Redacted)
        && (1..=MAX_DEPTH).contains(&node.depth)
        && (1..=64).contains(&node.role.len())
        && node
            .role
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && node.states.len() <= 6
        && node.actions.len() <= 7
        && node.actions.iter().all(|action| {
            matches!(
                action.as_str(),
                "click" | "focus" | "increment" | "decrement" | "set_value" | "expand" | "collapse"
            )
        })
        && x >= 0.
        && y >= 0.
        && w > 0.
        && h > 0.
        && x + w <= f64::from(size[0])
        && y + h <= f64::from(size[1])
}

impl PanelInspection {
    pub(super) fn snapshots(&self, indices: &[usize]) -> Vec<Snapshot> {
        indices
            .iter()
            .map(|&index| Snapshot {
                identity: Identity::Visual {
                    surface: self.surface.clone(),
                    output: Output {
                        target: self.scene.output_id.to_string(),
                        output_epoch: self.scene.output_epoch,
                    },
                    item: Item::Control {
                        node: self.tree.nodes[index].node,
                        item: self.scene.scope.panel.to_string(),
                    },
                },
                owner_generation: self.scene.shell_generation,
                structural_revision: self.scene.structural_revision,
                revision: self.tree.semantic_revision,
                protected: false,
            })
            .collect()
    }

    fn control(&self, index: usize, target: String) -> Control {
        let node = &self.tree.nodes[index];
        let [x, y, w, h] = node.bounds_logical;
        let [ox, oy] = self.scene.origin_logical.map(f64::from);
        let px = |n: f64| n * f64::from(self.scene.scale_120) / 120.;
        let (left, top) = (px(x).floor() as u32, px(y).floor() as u32);
        Control {
            target,
            revision: self.tree.semantic_revision,
            role: node.role.clone(),
            name: node.name.clone(),
            name_status: node.name_status,
            value: None,
            range: None,
            states: node.states.clone(),
            actions: Vec::new(),
            scroll_parent: None,
            bounds_logical: [ox + x, oy + y, w, h],
            bounds_px: [
                left,
                top,
                px(x + w).ceil() as u32 - left,
                px(y + h).ceil() as u32 - top,
            ],
            test_key: None,
        }
    }

    pub(super) fn reply(
        &mut self,
        id: Value,
        selected: Selection,
        targets: Vec<String>,
    ) -> Result<Reply, ErrorCode> {
        let [x, y] = self.scene.origin_logical;
        let [w, h] = self.scene.size_logical;
        let snapshot = self.snapshot.unwrap_or(Cursor(self.cursor.0 + 1));
        let mut fields = match &selected {
            Selection::Found(index) => {
                let target = targets.into_iter().next().ok_or(ErrorCode::Internal)?;
                json!(self.control(*index, target))
            }
            Selection::Controls { indices, next } => {
                let controls: Vec<_> = indices
                    .iter()
                    .zip(targets)
                    .map(|(&index, target)| self.control(index, target))
                    .collect();
                let mut page = json!({"controls": controls});
                if let Some(next) = next {
                    page["next_cursor"] = json!(next.cursor);
                }
                page
            }
            Selection::Snapshot { unchanged: true } => {
                json!({"cursor": snapshot, "unchanged": true})
            }
            Selection::Snapshot { unchanged: false } => json!({
                "cursor": snapshot, "bounds_logical": [x,y,w,h], "scale_120": self.scene.scale_120,
            }),
            Selection::Stable(ms) => json!({"stable_ms": ms}),
        };
        fields["surface"] = json!(self.surface);
        fields["frame_id"] = json!(self.frame_id);
        fields["semantic_revision"] = json!(self.tree.semantic_revision);
        fields["structural_revision"] = json!(self.scene.structural_revision);
        let Value::Object(fields) = fields else {
            return Err(ErrorCode::Internal);
        };
        let reply = Reply::success(id, fields);
        write_frame(&mut std::io::sink(), &reply, MAX_REPLY_BYTES)
            .map_err(|_| ErrorCode::FrameTooLarge)?;
        match selected {
            Selection::Controls { next, .. } => {
                self.continuation = next;
                if let Some(page) = next {
                    self.cursor = page.cursor;
                }
            }
            Selection::Snapshot { .. } if self.snapshot.is_none() => {
                self.snapshot = Some(snapshot);
                self.cursor = snapshot;
            }
            _ => {}
        }
        Ok(reply)
    }
}
