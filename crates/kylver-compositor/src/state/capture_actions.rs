// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, WindowId};
use kylver_protocol::ipc::{CaptureAction, CaptureEventPayload, CaptureOverlayMode, CaptureTarget};
use tracing::warn;

use crate::capture::{
    CaptureActionOutcome, ResolvedWindowRecording, even_physical_crop, logical_rect_to_region,
};

use super::KylverState;

fn parse_capture_wire_action(action: &str, args_json: &str) -> Result<CaptureAction, String> {
    if let Ok(act) = serde_json::from_str::<CaptureAction>(args_json) {
        return Ok(act);
    }
    let args_val =
        serde_json::from_str::<serde_json::Value>(args_json).unwrap_or(serde_json::Value::Null);
    let mut obj = match args_val {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    obj.entry("op".to_owned())
        .or_insert_with(|| serde_json::Value::String(action.to_owned()));
    serde_json::from_value::<CaptureAction>(serde_json::Value::Object(obj))
        .map_err(|err| format!("invalid capture_request({action}): {err}"))
}

impl KylverState {
    pub(crate) fn capture_blocked(&self) -> bool {
        self.core.is_locked() || self.shell.protected_visible()
    }

    pub(crate) fn abort_protected_captures(&mut self) {
        if let Some(stop_event) = self.capture.abort_all_for_session_lock() {
            self.shell.send_capture_event(&stop_event);
        }
        self.image_capture.abort_all_for_session_lock();
        self.sync_x11_hidden_states();
    }

    fn open_capture_overlay(&mut self, mode: CaptureOverlayMode) -> Result<String, String> {
        if !self.shell.is_connected() {
            let msg = if self.shell_ownership_mode == crate::ShellOwnershipMode::Disabled {
                "interactive capture overlay requires kylver-shell (currently disabled); use direct capture commands or grim/slurp"
            } else {
                "kylver-shell is not connected"
            };
            return Err(msg.to_owned());
        }
        let should_freeze = mode == CaptureOverlayMode::Screenshot
            && !self.headless_mode
            && !self.capture.is_frozen();
        if should_freeze {
            self.capture.request_frozen_overlay();
            self.needs_redraw = true;
        } else {
            if mode == CaptureOverlayMode::Video {
                self.capture.request_unfreeze();
                self.needs_redraw = true;
            }
            let args_json = serde_json::json!({ "mode": mode.as_str() }).to_string();
            self.shell.send_capture_command("overlay", &args_json);
        }
        Ok(format!("Capture overlay opened ({})", mode.as_str()))
    }
}

fn window_recording_target_id(action: &CaptureAction, is_recording: bool) -> Option<WindowId> {
    match action {
        CaptureAction::RecordStart {
            target: CaptureTarget::Window { id },
            ..
        } => Some(WindowId(*id)),
        CaptureAction::RecordToggle {
            target: CaptureTarget::Window { id },
            ..
        } if !is_recording => Some(WindowId(*id)),
        _ => None,
    }
}

fn rects_intersect(a: kylver_core::Rect, b: kylver_core::Rect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

impl KylverState {
    fn resolve_window_recording_for_action(
        &self,
        action: &CaptureAction,
    ) -> Result<Option<ResolvedWindowRecording>, String> {
        let is_recording = self.capture.is_recording();
        let Some(win_id) = window_recording_target_id(action, is_recording) else {
            return Ok(None);
        };
        if matches!(action, CaptureAction::RecordStart { .. }) && is_recording {
            return Err("a screen recording is already active".to_owned());
        }
        let Some(win) = self.core.window(win_id) else {
            return Err(format!("window {} not found for capture", win_id.0));
        };
        if win.is_hidden() {
            let reason = if win.minimized {
                "minimized"
            } else {
                "stashed"
            };
            return Err(format!("window {} is {reason}", win_id.0));
        }
        let geom = crate::image_capture::resolve_window_geometry(self, win_id)
            .ok_or_else(|| format!("window {} not found for capture", win_id.0))?;
        let pose =
            crate::backend::scene::resolve_isolated_window_pose(self, win_id, geom.output_id)
                .ok_or_else(|| format!("window {} not found for capture", win_id.0))?;
        if pose.rect.width <= 0.0 || pose.rect.height <= 0.0 {
            return Err(format!(
                "window {} has no visible geometry to capture",
                win_id.0
            ));
        }
        if !rects_intersect(pose.rect, geom.output_logical_rect) {
            return Err("capture target does not intersect output bounds".to_owned());
        }
        let (unrotated_spec, unrotated_crop) =
            crate::image_capture::unrotated_window_render_target(&geom);
        let physical_crop = even_physical_crop(unrotated_crop, unrotated_spec.physical_size)?;
        Ok(Some(ResolvedWindowRecording {
            window_id: win_id,
            output_id: geom.output_id,
            logical_region: logical_rect_to_region(geom.local_logical_rect),
            physical_crop,
        }))
    }

    fn apply_recording_target_context(&mut self, target_oid: OutputId) {
        let target_is_hdr = crate::backend::scene::output_id_is_hdr(self, target_oid);
        let (cal, _, _, _) =
            crate::backend::scene::resolve_output_hdr_calibration(self, target_oid);
        self.capture.set_recording_target_context(
            target_oid,
            self.hdr_store.capture().recording_color_mode,
            target_is_hdr,
            (
                cal.effective_peak_nits,
                cal.min_luminance_nits,
                cal.max_frame_avg_luminance_nits,
            ),
        );
    }

    pub fn execute_capture_action(&mut self, action: CaptureAction) -> Result<String, String> {
        if self.core.is_locked() {
            return Err("session is locked".to_owned());
        }
        if self.shell.protected_visible() {
            return Err("protected surface is visible".to_owned());
        }
        let window_recording = match self.resolve_window_recording_for_action(&action) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.shell.send_capture_event(&CaptureEventPayload::Error {
                    message: err.clone(),
                });
                return Err(err);
            }
        };
        let target_oid =
            window_recording.map_or_else(|| self.core.focused_output(), |w| w.output_id);
        self.apply_recording_target_context(target_oid);
        let output_size = self.core.output_size();
        let windows = self.window_summaries();
        let socket = self.socket_name.clone();
        let headless = self.headless_mode;
        match self.capture.handle_action_with_window_recording(
            action,
            output_size,
            &windows,
            &socket,
            headless,
            window_recording,
        ) {
            Ok(CaptureActionOutcome::OpenOverlay { mode }) => self.open_capture_overlay(mode),
            Ok(CaptureActionOutcome::Ok { message, event }) => {
                if let Some(ev) = event {
                    self.shell.send_capture_event(&ev);
                }
                self.sync_x11_hidden_states();
                self.push_shell_state_snapshot();
                self.needs_redraw = true;
                Ok(message)
            }
            Err(err) => {
                self.shell.send_capture_event(&CaptureEventPayload::Error {
                    message: err.clone(),
                });
                Err(err)
            }
        }
    }

    fn can_freeze_visible_capture_overlay(&self) -> bool {
        !self.capture_blocked()
            && !self.headless_mode
            && !self.capture.is_frozen()
            && !self.capture.has_pending_freeze()
    }

    fn handle_capture_overlay_mode_request(&mut self, args_json: &str) {
        let mode = serde_json::from_str::<serde_json::Value>(args_json)
            .ok()
            .and_then(|v| {
                v.get("mode")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
        match mode.as_deref() {
            Some("video") => {
                self.capture.request_unfreeze();
                self.needs_redraw = true;
            }
            Some("screenshot") if self.can_freeze_visible_capture_overlay() => {
                self.capture.request_freeze_for_visible_overlay();
                self.needs_redraw = true;
            }
            _ => {}
        }
    }

    pub fn execute_capture_wire_request(&mut self, action: &str, args_json: &str) {
        if action == "overlay-mode" {
            self.handle_capture_overlay_mode_request(args_json);
            return;
        }
        match parse_capture_wire_action(action, args_json) {
            Ok(capture_action) => {
                if let Err(err) = self.execute_capture_action(capture_action) {
                    warn!(action = %action, error = %err, "shell capture_request failed");
                }
            }
            Err(err) => {
                warn!(action = %action, error = %err, "failed to parse shell capture_request");
                self.shell
                    .send_capture_event(&CaptureEventPayload::Error { message: err });
            }
        }
    }

    pub fn poll_capture_completions(&mut self) -> bool {
        let _ = self.poll_session_lock();
        let events = self.drain_capture_completions();
        if events.is_empty() {
            return false;
        }
        for ev in &events {
            self.shell.send_capture_event(ev);
        }
        self.sync_x11_hidden_states();
        self.push_shell_state_snapshot();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn open_capture_overlay_returns_clear_error_when_shell_disabled() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-capture-disabled-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        state.shell_ownership_mode = crate::ShellOwnershipMode::Disabled;

        let err = state
            .open_capture_overlay(CaptureOverlayMode::Screenshot)
            .expect_err("disabled shell must reject interactive capture overlay");
        assert_eq!(
            err,
            "interactive capture overlay requires kylver-shell (currently disabled); use direct capture commands or grim/slurp"
        );
    }
}
