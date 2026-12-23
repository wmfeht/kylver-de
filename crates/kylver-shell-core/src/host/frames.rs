// SPDX-License-Identifier: MIT

//! Commit ready frames and recover failed panels after the frame pass.

use std::time::Instant;

use crate::surface::ShellDispatcher;

use super::panels::{guard_panel_call, sync_panel_blur_rect, sync_panel_input_region};
use super::transport::HostTransport;
use super::{HostRuntime, MountedPanel};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn commit_pending_frames(&mut self) {
        let now = Instant::now();
        let mut panicked_panels = Vec::new();
        for panel in self.panels.values_mut() {
            if let Some(id) = step_panel(panel, now, &self.dispatcher, self.observation.as_mut()) {
                panicked_panels.push(id);
            }
        }
        self.observation.take_if(|r| r.needs_commit());
        for panel_id in panicked_panels {
            self.recover_from_panel_panic(&panel_id);
        }
        self.sync_focused_panel_text_input();
    }
}

fn step_panel(
    panel: &mut MountedPanel,
    now: Instant,
    dispatcher: &ShellDispatcher,
    observation: Option<&mut super::observation::Observation>,
) -> Option<String> {
    let panel_id = panel.panel_id.clone();
    let visible =
        guard_panel_call(&panel_id, "is_visible", || panel.driver.is_visible()).unwrap_or(false);
    if !visible || panel.in_flight_seq.is_some() {
        return None;
    }
    let needs_frame =
        guard_panel_call(&panel_id, "needs_frame", || panel.driver.needs_frame()).unwrap_or(false);
    if !needs_frame {
        return None;
    }
    let dt = now
        .saturating_duration_since(panel.last_frame_time)
        .as_secs_f64()
        .clamp(0.0, 0.05);
    panel.last_frame_time = now;

    let step_result = guard_panel_call(&panel_id, "step_frame", || {
        panel.driver.step_frame(dt, dispatcher)
    });
    match step_result {
        Some(Ok(Some(meta))) => {
            if !panel.sync_protection(true) {
                panel.wayland.set_visible(false);
                panel.last_visible = Some(false);
                panel.driver.on_frame_done(meta.slot_idx, meta.frame_seq);
                tracing::warn!("protected modal requires shell manager v10");
                return None;
            }
            if panel.driver.take_ring_reattach() {
                panel
                    .wayland
                    .attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
            }
            sync_panel_input_region(panel);
            sync_panel_blur_rect(panel);
            panel.wayland.commit_frame(&meta);
            panel.in_flight_seq = Some(meta.frame_seq);
            panel.last_frame_slot = meta.slot_idx;
            if let Some(request) = observation {
                request.committed(panel, meta.slot_idx, meta.frame_seq);
            }
        }
        Some(Ok(None)) => {}
        Some(Err(err)) => {
            tracing::warn!(
                target: super::LOG_TARGET,
                panel_id = %panel.panel_id,
                error = %err,
                "failed to step panel frame"
            );
        }

        None => return Some(panel_id),
    }
    None
}
