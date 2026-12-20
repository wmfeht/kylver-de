// SPDX-License-Identifier: MIT

use super::{
    MAX_TRANSITION_SLOTS, Motion, SpringReconciler, SpringScalar, TransitionSlot, WorkspaceSlide,
};

impl SpringReconciler {
    pub(super) fn advance_slide(&mut self, active_ws: u32, stride: f32, motion: Motion) -> bool {
        if let Some(old_ws) = self.last_active_workspace.filter(|&ws| ws != active_ws) {
            let step = if active_ws > old_ws { 1 } else { -1 };
            let outgoing = TransitionSlot {
                workspace: old_ws,
                slot_index: 0,
                in_overview: self.last_overview_active,
            };
            let incoming = TransitionSlot {
                workspace: active_ws,
                slot_index: step,
                in_overview: false,
            };
            if let Some(slide) = &mut self.workspace_slide {
                slide.set_presentation(old_ws, outgoing.in_overview);
                slide.retarget(incoming);
                slide.prune(active_ws);
            } else {
                self.workspace_slide = Some(WorkspaceSlide::new(outgoing, incoming, stride));
            }
        } else if let Some(slide) = &mut self.workspace_slide {
            slide.set_presentation(active_ws, false);
        }
        self.step_camera(motion)
    }

    fn step_camera(&mut self, motion: Motion) -> bool {
        let Some(slide) = &mut self.workspace_slide else {
            return false;
        };
        let target_y = slide.active_slot_index as f32 * slide.stride;
        let active = motion.pixels(
            &mut slide.camera_y,
            target_y,
            motion.cfg.workspace_slide_omega,
        );
        if !active {
            self.workspace_slide = None;
        }
        active
    }
}

impl WorkspaceSlide {
    fn new(outgoing: TransitionSlot, incoming: TransitionSlot, stride: f32) -> Self {
        Self {
            slots: vec![outgoing, incoming],
            active_slot_index: incoming.slot_index,
            camera_y: SpringScalar::new(0.0),
            stride,
        }
    }

    fn set_presentation(&mut self, workspace: u32, in_overview: bool) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.workspace == workspace) {
            slot.in_overview = in_overview;
        }
    }

    pub(super) fn offset(&self, slot: &TransitionSlot) -> f32 {
        slot.slot_index as f32 * self.stride - self.camera_y.value
    }

    fn retarget(&mut self, mut incoming: TransitionSlot) {
        let active_ws = incoming.workspace;
        if let Some(pos) = self.slots.iter().position(|s| s.workspace == active_ws) {
            // Reverse in place while visible; otherwise re-enter from beyond the camera.
            if self.offset(&self.slots[pos]).abs() < self.stride {
                self.slots[pos].in_overview = false;
                self.active_slot_index = self.slots[pos].slot_index;
                return;
            }
            self.relocate(incoming);
        } else {
            incoming.slot_index = self.offscreen_entry_slot(incoming);
            self.slots.retain(|s| s.slot_index != incoming.slot_index);
            self.slots.push(incoming);
            self.active_slot_index = incoming.slot_index;
        }
    }

    fn relocate(&mut self, mut incoming: TransitionSlot) {
        incoming.slot_index = self.offscreen_entry_slot(incoming);
        self.slots
            .retain(|s| s.workspace == incoming.workspace || s.slot_index != incoming.slot_index);
        if let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.workspace == incoming.workspace)
        {
            *slot = incoming;
        }
        self.active_slot_index = incoming.slot_index;
    }

    fn offscreen_entry_slot(&self, incoming: TransitionSlot) -> i32 {
        let cam_slots = self.camera_y.value / self.stride.max(1.0);
        if incoming.slot_index > 0 {
            cam_slots.ceil() as i32 + 1
        } else {
            cam_slots.floor() as i32 - 1
        }
    }

    fn prune(&mut self, active_ws: u32) {
        while self.slots.len() > MAX_TRANSITION_SLOTS {
            let furthest = self
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.workspace != active_ws)
                .max_by(|(_, a), (_, b)| self.offset(a).abs().total_cmp(&self.offset(b).abs()));
            let Some((idx, _)) = furthest else {
                break;
            };
            self.slots.remove(idx);
        }
    }
}
