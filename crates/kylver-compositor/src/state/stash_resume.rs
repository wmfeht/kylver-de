// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{Action, StashSuspendState, WindowId};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;

use crate::{stash::ThawOutcome, xwayland::ManagedWindow};

use super::KylverState;

pub(super) fn unset_wayland_suspended_if_set(window: Option<&ManagedWindow>) {
    let Some(ManagedWindow::Wayland(toplevel)) = window else {
        return;
    };
    let was_suspended = toplevel.with_pending_state(|pending| {
        let had = pending.states.contains(xdg_toplevel::State::Suspended);
        pending.states.unset(xdg_toplevel::State::Suspended);
        had
    });
    if was_suspended {
        toplevel.send_configure();
    }
}

impl KylverState {
    pub(super) fn mirror_window_suspend_state(&mut self, id: WindowId, state: StashSuspendState) {
        let _ = kylver_core::reduce_with_layout(
            &mut self.core,
            Action::WindowSuspendStateChanged { id, state },
            None,
        );
        self.sync_overview_a11y();
        self.needs_redraw = true;
        self.decorations_dirty = true;
    }

    pub(super) fn thaw_window_respecting_stash(&mut self, id: WindowId) -> ThawOutcome {
        if self.core.is_window_stashed(id) {
            self.stash.thaw_window(id)
        } else {
            self.stash.resume_window(id)
        }
    }

    fn finish_unstashed_thaw(&mut self, id: WindowId) {
        // Ensure backpressure/unit-wide thaws drop the tracked entry once unstashed.
        let _ = self.stash.resume_window(id);
        unset_wayland_suspended_if_set(self.windows.get(&id));
        self.mirror_window_suspend_state(id, StashSuspendState::Active);
    }

    pub(super) fn send_deferred_close(&mut self, id: WindowId) {
        self.wake_toplevel_for_close(id);
        self.record_overview_close_request(id, Instant::now());
        self.send_window_close_now(id);
    }

    pub(super) fn finish_background_thawed_window(&mut self, id: WindowId) {
        let is_stashed = self.core.is_window_stashed(id);
        let close_after_thaw = self.clear_stash_resume_failure(id);
        if !is_stashed {
            self.finish_unstashed_thaw(id);
        } else if close_after_thaw || !self.try_promote_stashed_exempt(id) {
            self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
        }
        if close_after_thaw {
            self.send_deferred_close(id);
        }
    }

    pub(super) fn wake_stashed_toplevel_before_close(&mut self, id: WindowId) -> bool {
        let is_stashed = self.core.is_window_stashed(id);
        if !is_stashed && !self.stash.is_window_frozen(id) {
            return true;
        }
        match self.thaw_window_respecting_stash(id) {
            ThawOutcome::Thawed => {
                let _ = self.clear_stash_resume_failure(id);
                if is_stashed {
                    self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
                } else {
                    self.finish_unstashed_thaw(id);
                }
                self.wake_toplevel_for_close(id);
                true
            }
            ThawOutcome::NotFrozen => {
                let _ = self.clear_stash_resume_failure(id);
                self.wake_toplevel_for_close(id);
                true
            }
            ThawOutcome::Failed { error, .. } => {
                self.record_stash_resume_failure(id, &error, Some(true));
                self.mirror_window_suspend_state(id, StashSuspendState::ProcessFrozen);
                self.push_shell_state_snapshot();
                false
            }
        }
    }

    fn wake_toplevel_for_close(&self, id: WindowId) {
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(_)) => {
                unset_wayland_suspended_if_set(self.windows.get(&id));
            }
            Some(ManagedWindow::X11(x11)) if x11.is_minimized() => {
                let _ = x11.set_suspended(false);
            }
            Some(ManagedWindow::X11(_)) | None => {}
        }
    }

    pub(super) fn send_window_close_now(&self, id: WindowId) {
        match self.windows.get(&id) {
            Some(ManagedWindow::Wayland(toplevel)) => toplevel.send_close(),
            Some(ManagedWindow::X11(x11)) => {
                let _ = x11.close();
            }
            None => {}
        }
    }

    fn window_resume_label(&self, id: WindowId) -> String {
        let Some(win) = self.core.window(id) else {
            return "window".to_owned();
        };
        let app_id = win.app_id.trim();
        if !app_id.is_empty() {
            return app_id.to_owned();
        }
        let title = win.title.trim();
        if !title.is_empty() {
            return title.to_owned();
        }
        "window".to_owned()
    }

    pub(super) fn record_stash_resume_failure(
        &mut self,
        id: WindowId,
        error: &str,
        close_after_thaw: Option<bool>,
    ) {
        let existing = self
            .pending_stash_resumes
            .get(&id)
            .copied()
            .unwrap_or(false);
        self.pending_stash_resumes
            .insert(id, close_after_thaw.unwrap_or(existing));
        if self.shell.is_connected() {
            let label = self.window_resume_label(id);
            let args_json = serde_json::json!([id.0.to_string(), label, error]).to_string();
            self.shell
                .send_hardware_command("notifications", "stash-resume-failed", &args_json);
        }
    }

    pub(crate) fn clear_stash_resume_failure(&mut self, id: WindowId) -> bool {
        let Some(close_after_thaw) = self.pending_stash_resumes.remove(&id) else {
            return false;
        };
        if self.shell.is_connected() {
            let args_json = serde_json::json!([id.0.to_string()]).to_string();
            self.shell
                .send_hardware_command("notifications", "stash-resume-cleared", &args_json);
        }
        close_after_thaw
    }

    fn try_promote_stashed_exempt(&mut self, id: WindowId) -> bool {
        let Some(ctx) = self.build_stash_window_context(id) else {
            return false;
        };
        let Some(decision) = self.stash.promote_if_exempt(&ctx) else {
            return false;
        };
        self.apply_stash_eval_decision(id, decision);
        true
    }

    fn finish_stashed_retry(&mut self, id: WindowId, was_thawed: bool, close_after_thaw: bool) {
        if !close_after_thaw && self.try_promote_stashed_exempt(id) {
            return;
        }
        let was_process_frozen = self
            .core
            .window(id)
            .is_some_and(|w| w.stash_suspend_state == StashSuspendState::ProcessFrozen);
        if was_thawed || was_process_frozen {
            self.mirror_window_suspend_state(id, StashSuspendState::WaylandSuspended);
        }
    }

    pub fn retry_stash_resume(&mut self, id: WindowId) -> ThawOutcome {
        if self.core.window(id).is_none() {
            let _ = self.clear_stash_resume_failure(id);
            return self.stash.resume_window(id);
        }
        let is_stashed = self.core.is_window_stashed(id);
        let outcome = self.thaw_window_respecting_stash(id);
        match &outcome {
            ThawOutcome::Thawed | ThawOutcome::NotFrozen => {
                let close_after_thaw = self.clear_stash_resume_failure(id);
                if is_stashed {
                    self.finish_stashed_retry(id, outcome.was_thawed(), close_after_thaw);
                } else {
                    unset_wayland_suspended_if_set(self.windows.get(&id));
                    self.mirror_window_suspend_state(id, StashSuspendState::Active);
                }
                if close_after_thaw {
                    self.send_deferred_close(id);
                }
            }
            ThawOutcome::Failed { error, .. } => {
                self.record_stash_resume_failure(id, error, None);
                self.mirror_window_suspend_state(id, StashSuspendState::ProcessFrozen);
            }
        }
        self.push_shell_state_snapshot();
        outcome
    }
}
