// SPDX-License-Identifier: MIT

//! Screenshot and recording requests and recent file actions.

use std::path::Path;

use kylver_luau::{HostError, HostResult};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget};
use serde_json::{Value, json};

use super::arguments::{extract_bool, extract_str, extract_u64};
use super::{RealHostBridge, serialize_json};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn handle_capture_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "status" => {
                let snap = self.hub.snapshot();
                serialize_json(&snap.capture)
            }
            "recent" => {
                let snap = self.hub.snapshot();
                serialize_json(&snap.capture.recent)
            }
            "open_overlay" => {
                let mode = extract_str(&params, &["mode"]).map(str::to_owned);
                self.dispatcher
                    .dispatch(ShellAction::OpenCaptureOverlay(mode));
                Ok(json!({ "ok": true }))
            }
            "close_overlay" => {
                self.dispatcher.dispatch(ShellAction::CloseCaptureOverlay);
                Ok(json!({ "ok": true }))
            }

            "screenshot" => self.screenshot(&params),
            "record_start" | "record_toggle" => {
                self.recording_request(&params, method == "record_start")
            }
            "record_stop" => self.dispatch_capture("record-stop", CaptureAction::RecordStop),
            "open_path" => {
                let path = extract_str(&params, &["path"]).ok_or_else(|| {
                    HostError::InvalidArgument("capture.open_path requires path".to_owned())
                })?;
                self.dispatcher
                    .dispatch(ShellAction::OpenFile(path.to_owned()));
                Ok(json!({ "ok": true }))
            }
            "open_folder" => {
                let folder = extract_str(&params, &["path"])
                    .and_then(|p| {
                        Path::new(p)
                            .parent()
                            .map(|dir| dir.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| {
                        let home = &self.xdg.home;
                        if home.is_empty() {
                            "/tmp".to_owned()
                        } else {
                            format!("{home}/Pictures/Screenshots")
                        }
                    });
                self.dispatcher.dispatch(ShellAction::OpenFile(folder));
                Ok(json!({ "ok": true }))
            }
            other => Err(HostError::Unsupported(format!("service.capture.{other}"))),
        }
    }

    fn screenshot(&self, params: &Value) -> HostResult<Value> {
        let target = parse_capture_target_json(params);
        let include_cursor = extract_bool(params, &["include_cursor", "cursor"]).unwrap_or(false);
        let copy_to_clipboard =
            extract_bool(params, &["copy_to_clipboard", "clipboard"]).unwrap_or(true);
        let save_path = extract_str(params, &["save_path", "path"]).map(str::to_owned);
        let annotate = extract_bool(params, &["annotate"]).unwrap_or(false);
        let action = CaptureAction::Screenshot {
            target,
            include_cursor,
            copy_to_clipboard,
            save_path,
            annotate,
        };

        self.dispatch_capture("screenshot", action)
    }

    fn recording_request(&self, params: &Value, start: bool) -> HostResult<Value> {
        let target = parse_capture_target_json(params);
        let include_cursor = extract_bool(params, &["include_cursor", "cursor"]).unwrap_or(true);
        let audio = parse_capture_audio_json(params);
        let fps = extract_u64(params, &["fps"])
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(60);
        if start {
            let save_path = extract_str(params, &["save_path", "path"]).map(str::to_owned);
            let action = CaptureAction::RecordStart {
                target,
                include_cursor,
                audio,
                fps,
                save_path,
            };
            return self.dispatch_capture("record-start", action);
        }
        let action = CaptureAction::RecordToggle {
            target,
            include_cursor,
            audio,
            fps,
        };

        self.dispatch_capture("record-toggle", action)
    }

    fn dispatch_capture(&self, name: &str, action: CaptureAction) -> HostResult<Value> {
        let args_json = serde_json::to_string(&action)
            .map_err(|err| HostError::OperationFailed(err.to_string()))?;
        self.dispatcher.dispatch(ShellAction::CaptureRequest {
            action: name.to_owned(),
            args_json,
        });
        Ok(json!({ "ok": true }))
    }
}

fn parse_capture_target_json(params: &Value) -> CaptureTarget {
    if let Some(target_val) = params.get("target")
        && let Ok(parsed) = serde_json::from_value::<CaptureTarget>(target_val.clone())
    {
        return parsed;
    }
    if let Some(obj) = params.as_object() {
        if let Some(win_id) = obj.get("window_id").and_then(Value::as_u64) {
            return CaptureTarget::Window { id: win_id };
        }
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            obj.get("x").and_then(Value::as_i64),
            obj.get("y").and_then(Value::as_i64),
            obj.get("width").and_then(Value::as_u64),
            obj.get("height").and_then(Value::as_u64),
        ) {
            return CaptureTarget::Region {
                x: i32::try_from(x).unwrap_or(0),
                y: i32::try_from(y).unwrap_or(0),
                width: u32::try_from(w).unwrap_or(1),
                height: u32::try_from(h).unwrap_or(1),
            };
        }
    }
    CaptureTarget::FullScreen
}

fn parse_capture_audio_json(params: &Value) -> CaptureAudioMode {
    match extract_str(params, &["audio"])
        .unwrap_or("none")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "system" | "desktop" => CaptureAudioMode::System,
        "mic" | "microphone" => CaptureAudioMode::Mic,
        "both" | "all" => CaptureAudioMode::Both,
        _ => CaptureAudioMode::None,
    }
}
