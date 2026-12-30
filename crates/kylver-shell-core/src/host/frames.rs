// SPDX-License-Identifier: MIT

use std::time::Instant;

use crate::surface::ShellDispatcher;

use super::panels::{
    guard_panel_call, sync_panel_blur_rect, sync_panel_input_region, sync_panel_keyboard_mode,
};
use super::transport::HostTransport;
use super::{HostRuntime, MountedPanel};

struct FrameCtx<'a> {
    observation: Option<&'a mut super::observation::Observation>,
    session_locked: bool,
    a11y_wake: Option<&'a calloop::ping::Ping>,
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn commit_pending_frames(&mut self) {
        self.sync_luau_panel_popout_switch();
        self.flush_a11y();
        let now = Instant::now();
        self.prune_observation(now);
        let session_locked = self.idle_daemon.lock_status().locked;
        let mut ctx = FrameCtx {
            observation: self.observation.as_mut(),
            session_locked,
            a11y_wake: self.a11y_wake.as_ref(),
        };
        let mut panicked_panels = Vec::new();
        for panel in self.panels.values_mut() {
            if let Some(id) = step_panel(panel, now, &self.dispatcher, &mut ctx) {
                panicked_panels.push(id);
            }
        }
        if self.observation.as_ref().is_some_and(|r| r.needs_commit()) {
            self.revoke_observation();
        }
        self.prune_observation(now);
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
    ctx: &mut FrameCtx<'_>,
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

    if panel.awaiting_first_commit {
        let _ = guard_panel_call(&panel_id, "require_next_commit", || {
            panel.driver.require_next_commit();
        });
    }

    let step_result = guard_panel_call(&panel_id, "step_frame", || {
        panel.driver.step_frame(dt, dispatcher)
    });
    match step_result {
        Some(Ok(Some(meta))) => commit_panel_frame(panel, &meta, ctx),
        Some(Ok(None)) => {
            if !panel.awaiting_first_commit {
                sync_panel_input_region(panel);
                sync_panel_blur_rect(panel);
            }
            super::a11y::sync_panel_a11y(panel, ctx.session_locked, ctx.a11y_wake);
        }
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

fn commit_panel_frame(
    panel: &mut MountedPanel,
    meta: &kylver_protocol::shm_ring::FrameCommitMeta,
    ctx: &mut FrameCtx<'_>,
) {
    if !panel.sync_protection(true) {
        panel.wayland.set_visible(false);
        panel.last_visible = Some(false);
        panel.driver.on_frame_done(meta.slot_idx, meta.frame_seq);
        tracing::warn!("protected modal requires shell manager v10");
        return;
    }
    if panel.driver.take_ring_reattach() {
        panel
            .wayland
            .attach_ring(panel.driver.ring_fd(), panel.driver.ring_byte_size());
    }
    sync_panel_input_region(panel);
    sync_panel_blur_rect(panel);
    panel.wayland.commit_frame(meta);
    panel.in_flight_seq = Some(meta.frame_seq);
    panel.last_frame_slot = meta.slot_idx;
    reveal_committed_panel_if_ready(panel);
    if let Some(request) = ctx.observation.as_deref_mut() {
        request.committed(panel, meta.slot_idx, meta.frame_seq);
    }
    super::a11y::sync_panel_a11y(panel, ctx.session_locked, ctx.a11y_wake);
}

fn reveal_committed_panel_if_ready(panel: &mut MountedPanel) {
    if !panel.awaiting_first_commit || panel.last_input_region.as_deref() == Some(&[]) {
        return;
    }
    panel.awaiting_first_commit = false;
    sync_panel_keyboard_mode(panel, true);
    if panel.last_visible != Some(true) {
        panel.wayland.set_visible(true);
        panel.last_visible = Some(true);
    }
}
