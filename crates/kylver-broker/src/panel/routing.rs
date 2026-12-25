// SPDX-License-Identifier: MIT

use kylver_protocol::automation::{ControlState, InputTarget, Modal, NameStatus, command::Cursor};
use serde_json::{Value, json};

use super::PanelInspection;

pub(super) struct SnapshotControls {
    pub(super) indices: Vec<usize>,
    focused: Option<usize>,
    selected: Option<usize>,
}

impl PanelInspection {
    fn unique_control(&self, state: ControlState) -> Option<usize> {
        let mut matches = self
            .tree
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.states.contains(&state));
        let (index, node) = matches.next()?;
        (matches.next().is_none() && node.name_status != NameStatus::Redacted).then_some(index)
    }

    pub(super) fn snapshot_controls(&self) -> SnapshotControls {
        let focused = self
            .unique_control(ControlState::Focused)
            .filter(|_| self.scene.routing.keyboard_owner);
        let selected = self.unique_control(ControlState::Selected);
        let mut indices: Vec<_> = focused.into_iter().chain(selected).collect();
        indices.dedup();
        SnapshotControls {
            indices,
            focused,
            selected,
        }
    }

    pub(super) fn snapshot_fields(
        &self,
        cursor: Cursor,
        controls: &SnapshotControls,
        targets: &[String],
    ) -> Value {
        let target = |index| {
            controls
                .indices
                .iter()
                .position(|i| *i == index)
                .and_then(|slot| targets.get(slot))
        };
        let input = |target: &String| InputTarget {
            kind: Some("panel".into()),
            surface: self.surface.clone(),
            target: target.clone(),
        };
        let routing = self.scene.routing;
        let keyboard = routing
            .keyboard_owner
            .then(|| input(controls.focused.and_then(target).unwrap_or(&self.surface)));
        let pointer = routing.pointer_target.then(|| input(&self.surface));
        let modal = routing.blocking_modal.then(|| Modal {
            target: Some(self.surface.clone()),
            protected: false,
        });
        let [x, y] = self.scene.origin_logical;
        let [w, h] = self.scene.size_logical;
        json!({
            "cursor": cursor, "bounds_logical": [x,y,w,h], "scale_120": self.scene.scale_120,
            "focused_window": null, "keyboard_owner": keyboard, "pointer_target": pointer,
            "blocking_modal": modal, "selected_item": controls.selected.and_then(target),
        })
    }
}
