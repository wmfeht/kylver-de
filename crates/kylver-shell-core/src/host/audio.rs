// SPDX-License-Identifier: MIT

//! Audio settings, optimistic offline updates and bounded test-sound playback.

use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kylver_services::ServiceHub;
use kylver_services::pipewire::volume_to_percent;

use super::settings::{SettingsRequest, parse_bool_arg, parse_u32_arg, parse_volume_arg};
use super::transport::HostTransport;
use super::{CommandResult, HostRuntime};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_settings_audio_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        let live = self.hub.pipewire().is_live();

        let request = SettingsRequest { action, args };
        match action {
            "audio-status" => serde_json::to_value(self.hub.pipewire().snapshot())
                .map_err(|err| format!("failed to serialize audio snapshot: {err}")),

            "audio-set-default-sink" | "audio-set-default-source" => {
                self.set_default_device(request, live)
            }
            "audio-set-volume" | "audio-set-stream-volume" => self.set_volume(request, live),
            "audio-set-muted" | "audio-set-stream-muted" => self.set_muted(request, live),
            "audio-test-sound" => {
                if !live {
                    return Ok(serde_json::json!({ "ok": true, "played": false }));
                }
                let played = play_audio_test_sound_detached(&self.hub);
                Ok(serde_json::json!({ "ok": true, "played": played }))
            }
            other => Err(format!("unknown settings command `{other}`")),
        }
    }

    fn set_default_device(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires [id]"))?;
        let sink = action == "audio-set-default-sink";
        if !live {
            self.set_offline_default(id, sink);
        } else if sink {
            self.block_on_settings_future(action, self.hub.pipewire().set_default_sink(id))?
                .map_err(|err| err.to_string())?;
        } else {
            self.block_on_settings_future(action, self.hub.pipewire().set_default_source(id))?
                .map_err(|err| err.to_string())?;
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "id": id }))
    }

    fn set_offline_default(&self, id: u32, sink: bool) {
        let mut snap = self.hub.pipewire().snapshot();
        if sink {
            snap.default_sink_id = Some(id);
            for sink in &mut snap.sinks {
                sink.is_default = sink.id == id;
            }
        } else {
            snap.default_source_id = Some(id);
            for src in &mut snap.sources {
                src.is_default = src.id == id;
            }
        }
        self.hub.pipewire().set_snapshot(snap);
    }

    fn set_volume(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires [id, volume]"))?;
        let volume = parse_volume_arg(args.get(1), action)?;
        if live {
            let service = self.hub.pipewire();
            if action == "audio-set-volume" {
                self.block_on_settings_future(action, service.set_volume(id, volume))?
            } else {
                self.block_on_settings_future(action, service.set_stream_volume(id, volume))?
            }
            .map_err(|err| err.to_string())?;
        } else {
            apply_offline_pipewire_volume(&self.hub, id, volume);
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "id": id, "volume": volume }))
    }

    fn set_muted(&self, request: SettingsRequest<'_>, live: bool) -> CommandResult {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires [id, bool]"))?;
        let muted = parse_bool_arg(args.get(1).map(String::as_str))
            .ok_or_else(|| format!("{action} requires [id, \"true\"|\"false\"]"))?;
        let service = self.hub.pipewire();
        match (live, action) {
            (false, _) => apply_offline_pipewire_mute(&self.hub, id, muted),
            (true, "audio-set-muted") => {
                self.block_on_settings_future(action, service.set_muted(id, muted))?
                    .map_err(|err| err.to_string())?;
            }
            (true, _) => {
                self.block_on_settings_future(action, service.set_stream_muted(id, muted))?
                    .map_err(|err| err.to_string())?;
            }
        }
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({ "ok": true, "id": id, "muted": muted }))
    }
}

fn apply_offline_pipewire_volume(hub: &ServiceHub, id: u32, volume: f64) {
    let pct = volume_to_percent(volume);
    let mut snap = hub.pipewire().snapshot();
    for sink in snap.sinks.iter_mut().filter(|item| item.id == id) {
        sink.volume = volume;
        sink.volume_pct = pct;
    }
    for src in snap.sources.iter_mut().filter(|item| item.id == id) {
        src.volume = volume;
        src.volume_pct = pct;
    }
    for stream in snap.streams.iter_mut().filter(|item| item.id == id) {
        stream.volume = volume;
        stream.volume_pct = pct;
    }
    hub.pipewire().set_snapshot(snap);
}

fn apply_offline_pipewire_mute(hub: &ServiceHub, id: u32, muted: bool) {
    let mut snap = hub.pipewire().snapshot();
    for sink in snap.sinks.iter_mut().filter(|item| item.id == id) {
        sink.muted = muted;
    }
    for src in snap.sources.iter_mut().filter(|item| item.id == id) {
        src.muted = muted;
    }
    for stream in snap.streams.iter_mut().filter(|item| item.id == id) {
        stream.muted = muted;
    }
    hub.pipewire().set_snapshot(snap);
}

fn play_audio_test_sound_detached(hub: &ServiceHub) -> bool {
    const CANDIDATE_SOUNDS: &[&str] = &[
        "/usr/share/sounds/freedesktop/stereo/audio-volume-change.oga",
        "/usr/share/sounds/freedesktop/stereo/bell.oga",
        "/usr/share/sounds/freedesktop/stereo/complete.oga",
        "/usr/share/sounds/freedesktop/stereo/message.oga",
    ];
    let Some(sound_path) = CANDIDATE_SOUNDS
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .map(Path::to_path_buf)
    else {
        return false;
    };
    drop(hub.spawn_blocking(move || {
        for program in ["pw-play", "paplay"] {
            let mut cmd = Command::new(program);
            cmd.arg(&sound_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .env_remove("WAYLAND_SOCKET")
                .process_group(0);
            if let Ok(mut child) = cmd.spawn() {
                wait_for_sound(&mut child);
                return;
            }
        }
        tracing::debug!(target: super::LOG_TARGET, "audio-test-sound: neither pw-play nor paplay available");
    }));
    true
}

fn wait_for_sound(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
}
