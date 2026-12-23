// SPDX-License-Identifier: MIT

use kylver_protocol::automation::{
    Control, ErrorCode, MAX_REPLY_BYTES, Output, Reply, command::Cursor, write_frame,
};
use serde_json::{Value, json};

use super::{PanelInspection, Selection};
use crate::references::{Identity, Item, Snapshot};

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

    #[cfg(debug_assertions)]
    pub(crate) fn delivery_frame(
        &mut self,
        refs: &mut crate::references::References,
        reply: &mut Reply,
        snapshot: Option<Cursor>,
        client_current: impl FnOnce() -> bool,
    ) -> Result<(Vec<u8>, Option<Cursor>), ErrorCode> {
        let mut frame = Vec::new();
        write_frame(&mut frame, reply, MAX_REPLY_BYTES).map_err(|_| ErrorCode::FrameTooLarge)?;
        if !client_current() {
            return Err(ErrorCode::Revoked);
        }
        match self.check_watch(refs) {
            Ok(()) => Ok((frame, snapshot)),
            Err(ErrorCode::StaleFrame) => {
                if reply
                    .error
                    .as_ref()
                    .is_some_and(|error| error.code == ErrorCode::Timeout)
                {
                    return Ok((frame, None));
                }
                frame.clear();
                *reply = Reply::failure(
                    reply.id.take(),
                    ErrorCode::StaleFrame,
                    "panel frame changed",
                );
                write_frame(&mut frame, reply, MAX_REPLY_BYTES)
                    .map_err(|_| ErrorCode::FrameTooLarge)?;
                Ok((frame, None))
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn reply(
        &mut self,
        id: Value,
        selected: Selection,
        targets: Vec<String>,
    ) -> Result<(Reply, Option<Cursor>), ErrorCode> {
        let [x, y] = self.scene.origin_logical;
        let [w, h] = self.scene.size_logical;
        let snapshot = self.snapshots[0].unwrap_or(Cursor(self.cursor.0 + 1));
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
            Selection::Snapshot { .. } if self.snapshots[0].is_none() => {
                self.cursor = snapshot;
                return Ok((reply, Some(snapshot)));
            }
            _ => {}
        }
        Ok((reply, None))
    }
}
