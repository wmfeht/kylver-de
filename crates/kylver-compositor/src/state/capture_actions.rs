// SPDX-License-Identifier: MIT

//! Screenshot/screen-recording capture action execution, shell wire-request decoding, and async
//! completion polling on [`KylverState`].

use kylver_protocol::ipc::{CaptureAction, CaptureEventPayload, CaptureOverlayMode};
use tracing::warn;

use crate::capture::CaptureActionOutcome;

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
    fn open_capture_overlay(&mut self, mode: CaptureOverlayMode) -> Result<String, String> {
        if !self.shell.is_connected() {
            return Err("kylver-shell is not connected".to_owned());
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

    /// Executes a [`CaptureAction`] through [`Self::capture`], emitting any `capture_command` /
    /// `capture_event` updates and pushing a fresh `CompositorSnapshot` to `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error string if the session is locked or the capture request is
    /// invalid or fails.
    pub fn execute_capture_action(&mut self, action: CaptureAction) -> Result<String, String> {
        if self.core.is_locked() {
            return Err("session is locked".to_owned());
        }
        let focused_oid = self.core.focused_output();
        let focused_is_hdr = crate::backend::scene::output_id_is_hdr(self, focused_oid);
        let (cal, _, _, _) =
            crate::backend::scene::resolve_output_hdr_calibration(self, focused_oid);
        self.capture.set_recording_target_context(
            focused_oid,
            self.hdr_store.capture().recording_color_mode,
            focused_is_hdr,
            (
                cal.effective_peak_nits,
                cal.min_luminance_nits,
                cal.max_frame_avg_luminance_nits,
            ),
        );
        let output_size = self.core.output_size();
        let windows = self.window_summaries();
        let socket = self.socket_name.clone();
        let headless = self.headless_mode;
        match self
            .capture
            .handle_action(action, output_size, &windows, &socket, headless)
        {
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
        !self.core.is_locked()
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

    /// Decodes and executes a `kylver_shell_manager_v1.capture_request(action, args_json)` wire
    /// message from `kylver-shell`.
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

    /// Drains completed async screenshot/recording events, publishes requested screenshot PNG
    /// images directly to the compositor Wayland clipboard, emits `capture_event`, and refreshes
    /// the compositor state snapshot if anything changed.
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
