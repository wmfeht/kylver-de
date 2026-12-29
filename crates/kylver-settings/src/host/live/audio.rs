// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError};

use super::audio_worker::AudioVolumeDispatcher;
use crate::host::{HostResult, LiveSettingsHost};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, send_request};
use kylver_services::{
    AudioMoveOutcome, AudioMoveRequest, PipeWireSnapshot, RememberRouteRequest, SavedAudioRoute,
};

use crate::host::audio::{AudioTarget, DefaultDevice};

pub(in crate::host) fn make_audio_volume_dispatcher(socket_path: PathBuf) -> AudioVolumeDispatcher {
    AudioVolumeDispatcher::new(Arc::new(move |target, clamped| {
        let (action, id) = target_action(target, "audio-set-volume", "audio-set-stream-volume");
        let req = ControlRequest::ShellDispatch {
            target: "settings".to_owned(),
            action: action.to_owned(),
            args: vec![id.to_string(), format!("{clamped:.4}")],
        };
        match send_request(&socket_path, &req).map_err(|err| err.to_string())? {
            ControlResponse::Ok { .. } => Ok(()),
            ControlResponse::Err { message } => Err(message),
        }
    }))
}

pub(in crate::host) fn load_audio(host: &LiveSettingsHost) -> PipeWireSnapshot {
    let snap: PipeWireSnapshot = host.shell_snapshot("audio-status").unwrap_or_default();
    let mut active_devices = BTreeSet::new();
    let mut active_streams = BTreeSet::new();
    {
        let mut observed = host
            .cached_observed_audio_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        observed.clear();
        for device in snap.sinks.iter().chain(&snap.sources) {
            active_devices.insert(device.id);
            observed.insert(AudioTarget::Device(device.id), device.volume);
        }
        for stream in &snap.streams {
            active_streams.insert(stream.id);
            observed.insert(AudioTarget::Stream(stream.id), stream.volume);
        }
    }
    host.audio_volume_dispatcher
        .prune_disconnected(&active_devices, &active_streams);
    snap
}

pub(in crate::host) fn audio_test_sound(host: &LiveSettingsHost) -> HostResult {
    audio_test_sound_inner(host, None)
}

pub(in crate::host) fn audio_test_sound_device(host: &LiveSettingsHost, id: u32) -> HostResult {
    audio_test_sound_inner(host, Some(id))
}

fn audio_test_sound_inner(host: &LiveSettingsHost, device_id: Option<u32>) -> HostResult {
    let args = device_id.map(|id| vec![id.to_string()]).unwrap_or_default();
    let data = host.dispatch_shell_settings("audio-test-sound", args)?;
    parse_test_sound_response(data)
}

pub(in crate::host) fn audio_move_stream(
    host: &LiveSettingsHost,
    request: &AudioMoveRequest,
) -> HostResult<AudioMoveOutcome> {
    let payload = serde_json::to_string(request)
        .map_err(|err| format!("Failed to encode audio route request: {err}"))?;
    let data = host
        .dispatch_shell_settings("audio-move-stream", vec![payload])?
        .ok_or_else(|| "Empty reply from audio routing service".to_owned())?;
    serde_json::from_value::<AudioMoveOutcome>(data)
        .map_err(|err| format!("Invalid reply from audio routing service: {err}"))
}

pub(in crate::host) fn audio_set_remember_route(
    host: &LiveSettingsHost,
    request: &RememberRouteRequest,
) -> HostResult<Vec<SavedAudioRoute>> {
    let payload = serde_json::to_string(request)
        .map_err(|err| format!("Failed to encode saved audio route request: {err}"))?;
    let data = host.dispatch_shell_settings("audio-set-remember-route", vec![payload])?;
    parse_saved_routes_response(data)
}

pub(in crate::host) fn audio_forget_device_routes(
    host: &LiveSettingsHost,
    device_key: &str,
) -> HostResult<Vec<SavedAudioRoute>> {
    let data =
        host.dispatch_shell_settings("audio-forget-device-routes", vec![device_key.to_owned()])?;
    parse_saved_routes_response(data)
}

fn parse_saved_routes_response(
    data: Option<serde_json::Value>,
) -> HostResult<Vec<SavedAudioRoute>> {
    let value = data.ok_or_else(|| "Empty reply when updating saved audio routes".to_owned())?;
    let raw = value
        .get("saved_routes")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    serde_json::from_value::<Vec<SavedAudioRoute>>(raw)
        .map_err(|err| format!("Invalid saved audio routes response: {err}"))
}

fn parse_test_sound_response(data: Option<serde_json::Value>) -> HostResult {
    let Some(value) = data else {
        return Err("Test sound did not play: empty response from audio service".to_owned());
    };
    let ok = value.get("ok").and_then(serde_json::Value::as_bool) != Some(false);
    if ok && value.get("played").and_then(serde_json::Value::as_bool) == Some(true) {
        return Ok(());
    }
    let reason = value
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let detail = value.get("error").and_then(serde_json::Value::as_str);
    Err(test_sound_error_message(reason, detail))
}

fn test_sound_error_message(reason: &str, detail: Option<&str>) -> String {
    match reason {
        "offline" => "Audio service is offline; cannot play test sound".to_owned(),
        "missing_sound" => "No test sound file found on this system".to_owned(),
        "unavailable_player" => {
            "No audio playback tool available (pw-play or paplay not found)".to_owned()
        }
        "playback_failed" => match detail.filter(|d| !d.trim().is_empty()) {
            Some(err) => format!("Test sound playback failed: {err}"),
            None => "Test sound playback failed".to_owned(),
        },
        _ => "Test sound did not play".to_owned(),
    }
}

pub(in crate::host) fn set_default(
    host: &LiveSettingsHost,
    kind: DefaultDevice,
    id: u32,
) -> HostResult {
    let action = match kind {
        DefaultDevice::Sink => "audio-set-default-sink",
        DefaultDevice::Source => "audio-set-default-source",
    };
    host.shell_action(action, vec![id.to_string()])
}

fn target_action<'a>(
    target: AudioTarget,
    device_action: &'a str,
    stream_action: &'a str,
) -> (&'a str, u32) {
    match target {
        AudioTarget::Device(id) => (device_action, id),
        AudioTarget::Stream(id) => (stream_action, id),
    }
}

pub(in crate::host) fn set_volume(
    host: &LiveSettingsHost,
    target: AudioTarget,
    volume: f64,
) -> HostResult {
    let clamped = target.volume(volume)?;
    let observed = host
        .cached_observed_audio_volumes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&target)
        .copied();
    host.audio_volume_dispatcher
        .enqueue(target, clamped, observed)
}

pub(in crate::host) fn take_audio_volume_errors(
    host: &LiveSettingsHost,
) -> Vec<(AudioTarget, String)> {
    host.audio_volume_dispatcher.take_errors()
}

pub(in crate::host) fn is_audio_volume_held(host: &LiveSettingsHost, target: AudioTarget) -> bool {
    host.audio_volume_dispatcher.is_holding(target)
}

pub(in crate::host) fn set_muted(
    host: &LiveSettingsHost,
    target: AudioTarget,
    muted: bool,
) -> HostResult {
    let (action, id) = target_action(target, "audio-set-muted", "audio-set-stream-muted");
    host.shell_action(action, vec![id.to_string(), muted.to_string()])
}

pub(in crate::host) fn audio_set_mic_monitor(
    host: &LiveSettingsHost,
    active: bool,
    source_id: Option<u32>,
) -> HostResult {
    let mut args = vec![active.to_string()];
    if let Some(id) = source_id {
        args.push(id.to_string());
    }
    host.shell_action("audio-set-mic-monitor", args)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::thread;

    use kylver_protocol::ipc::{ControlRequest, ControlResponse};
    use kylver_services::ServicePaths;
    use tempfile::TempDir;

    use super::*;
    use crate::state::{SettingsPage, SettingsState};

    fn spawn_audio_mock(data: Option<serde_json::Value>) -> (TempDir, Arc<LiveSettingsHost>) {
        let tmp = TempDir::new().expect("tempdir");
        let sock = tmp.path().join("kylver.sock");
        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let Ok(req) = serde_json::from_str::<ControlRequest>(line.trim()) else {
                    continue;
                };
                let resp = match req {
                    ControlRequest::ShellDispatch { action, .. }
                        if action == "audio-test-sound" =>
                    {
                        ControlResponse::Ok {
                            message: None,
                            data: data.clone(),
                        }
                    }
                    _ => ControlResponse::Ok {
                        message: None,
                        data: None,
                    },
                };
                let mut out = serde_json::to_string(&resp).expect("serialize resp");
                out.push('\n');
                let mut writer = stream;
                let _ = writer.write_all(out.as_bytes());
                let _ = writer.flush();
            }
        });
        let host = Arc::new(LiveSettingsHost::with_service_paths(
            ServicePaths::in_dir(tmp.path()),
            None,
            sock,
            None,
        ));
        (tmp, host)
    }

    #[test]
    fn parse_test_sound_distinguishes_all_outcomes() {
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": true,
                "player": "pw-play"
            }))),
            Ok(())
        );
        assert!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": false,
                "played": true
            })))
            .is_err()
        );
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "offline"
            }))),
            Err("Audio service is offline; cannot play test sound".to_owned())
        );
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "missing_sound"
            }))),
            Err("No test sound file found on this system".to_owned())
        );
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "unavailable_player"
            }))),
            Err("No audio playback tool available (pw-play or paplay not found)".to_owned())
        );
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "playback_failed",
                "error": "pw-play exited with exit status: 1"
            }))),
            Err("Test sound playback failed: pw-play exited with exit status: 1".to_owned())
        );
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": false,
                "reason": "playback_failed"
            }))),
            Err("Test sound playback failed".to_owned())
        );
        assert_eq!(
            parse_test_sound_response(Some(serde_json::json!({
                "ok": true,
                "played": false
            }))),
            Err("Test sound did not play".to_owned())
        );
        assert_eq!(
            parse_test_sound_response(None),
            Err("Test sound did not play: empty response from audio service".to_owned())
        );
    }

    #[test]
    fn settings_state_reports_status_banner_only_when_playback_starts() {
        let cases = [
            (
                serde_json::json!({ "ok": true, "played": false, "reason": "missing_sound" }),
                "No test sound file found on this system",
            ),
            (
                serde_json::json!({ "ok": true, "played": false, "reason": "unavailable_player" }),
                "No audio playback tool available (pw-play or paplay not found)",
            ),
            (
                serde_json::json!({
                    "ok": true,
                    "played": false,
                    "reason": "playback_failed",
                    "error": "pw-play exited with exit status: 7"
                }),
                "Test sound playback failed: pw-play exited with exit status: 7",
            ),
            (
                serde_json::json!({ "ok": true, "played": false, "reason": "offline" }),
                "Audio service is offline; cannot play test sound",
            ),
        ];
        for (payload, expected_err) in cases {
            let (_tmp, host) = spawn_audio_mock(Some(payload));
            let mut state = SettingsState::new(host, SettingsPage::Audio);
            state.audio_test_sound();
            assert_eq!(state.save_error.as_deref(), Some(expected_err));
            assert_eq!(state.status_banner, None);
        }

        let (_tmp, host) = spawn_audio_mock(Some(serde_json::json!({
            "ok": true,
            "played": true,
            "player": "pw-play"
        })));
        let mut state = SettingsState::new(host, SettingsPage::Audio);
        state.audio_test_sound();
        assert_eq!(state.save_error, None);
        assert_eq!(
            state.status_banner.as_deref(),
            Some("Played test sound on default output")
        );
    }
}
