// SPDX-License-Identifier: MIT

//! Shell-side native hardware keybind command dispatcher.
//!
//! Translates compositor-relayed `kylver_shell_manager_v1.shell_command` events (from hardware
//! volume, microphone mute, MPRIS2 media transport, display/keyboard backlight, notification, and
//! session power keys) directly into in-process [`ServiceHub`] mutations and [`ShellAction`]s
//! without spawning external shell scripts or helper binaries.

use kylver_services::{
    IncomingNotification, MediaSnapshot, MprisPlayer, NotificationUrgency, PlaybackStatus,
    ServiceHub, SessionPowerAction,
    pipewire::{clamp_volume, volume_to_percent},
};
use serde_json::{Value, json};

use crate::surface::{ShellAction, ShellDispatcher};

/// Default maximum audio sink volume ceiling (`100%`) when over-amplification is disabled.
pub const DEFAULT_MAX_VOLUME: f64 = 1.0;

/// Maximum audio sink volume ceiling (`150%`) when over-amplification is explicitly enabled.
pub const OVER_AMPLIFIED_MAX_VOLUME: f64 = 1.5;

const MAX_STEP_PERCENT: f64 = 100.0;
const MAX_STEP_PERCENT_I32: i32 = 100;

/// Returns `true` when `target` is handled natively by [`dispatch_hardware_command`].
#[must_use]
pub fn is_hardware_command_target(target: &str) -> bool {
    matches!(
        target,
        "audio" | "media" | "brightness" | "notifications" | "session"
    )
}

/// Resolves the active maximum output volume ceiling (`1.0` default, or `1.5` when
/// over-amplification is enabled in `shell.toml` extension settings).
#[must_use]
pub fn resolve_max_volume(hub: &ServiceHub) -> f64 {
    let snap = hub.snapshot();
    for ext_id in ["kylver.audio", "kylver.osd"] {
        let settings = snap.config.extensions.extension_settings_json(ext_id);
        for key in ["allow_over_amplification", "over_amplification"] {
            if settings.get(key).and_then(Value::as_bool) == Some(true) {
                return OVER_AMPLIFIED_MAX_VOLUME;
            }
        }
    }
    DEFAULT_MAX_VOLUME
}

/// Dispatches a native shell hardware command for `target`, `action`, and `args` against `hub` and
/// `dispatcher`, deriving the output volume ceiling from [`resolve_max_volume`].
///
/// Supported targets:
/// - `"audio"`: `"volume-step"`, `"toggle-mute"`, `"toggle-mic-mute"`
/// - `"media"`: `"play-pause"`, `"play"`, `"pause"`, `"stop"`, `"next"`, `"previous"` (alias `"prev"`)
/// - `"brightness"`: `"display-step"`, `"kbd-step"`
/// - `"notifications"`: `"toggle-dnd"`, `"dismiss-latest"`, `"dismiss-all"`, `"notify"`
/// - `"session"`: `"lock"`, `"logout"`, `"suspend"`, `"reboot"`, `"shutdown"` (alias `"poweroff"`)
///
/// # Errors
/// Returns a human-readable error message when `target` or `action` is unsupported, arguments are
/// invalid, or the underlying hardware/service target is unavailable.
pub fn dispatch_hardware_command(
    hub: &ServiceHub,
    dispatcher: &ShellDispatcher,
    target: &str,
    action: &str,
    args: &[String],
) -> Result<Value, String> {
    dispatch_hardware_command_with_volume_cap(
        hub,
        dispatcher,
        target,
        action,
        args,
        resolve_max_volume(hub),
    )
}

/// Dispatches a native shell hardware command with an explicit maximum output volume ceiling
/// (`max_volume`, clamped to `(0.0, 1.5]`; non-finite or non-positive values fall back to
/// [`DEFAULT_MAX_VOLUME`]).
///
/// # Errors
/// Returns a human-readable error message when `target` or `action` is unsupported, arguments are
/// invalid, or the underlying hardware/service target is unavailable.
pub fn dispatch_hardware_command_with_volume_cap(
    hub: &ServiceHub,
    dispatcher: &ShellDispatcher,
    target: &str,
    action: &str,
    args: &[String],
    max_volume: f64,
) -> Result<Value, String> {
    let volume_cap = if max_volume.is_finite() && max_volume > 0.0 {
        max_volume.min(OVER_AMPLIFIED_MAX_VOLUME)
    } else {
        DEFAULT_MAX_VOLUME
    };

    match target {
        "audio" => dispatch_audio(hub, action, args, volume_cap),
        "media" => dispatch_media(hub, action),
        "brightness" => dispatch_brightness(hub, action, args),
        "notifications" => dispatch_notifications(hub, action, args),
        "session" => dispatch_session(dispatcher, action, args),
        other => Err(format!("unsupported hardware command target `{other}`")),
    }
}

fn dispatch_audio(
    hub: &ServiceHub,
    action: &str,
    args: &[String],
    volume_cap: f64,
) -> Result<Value, String> {
    match action {
        "volume-step" | "volume_step" => {
            let delta_pct = parse_finite_step_f64(args.first(), "audio.volume-step")?;
            step_volume(hub, delta_pct, volume_cap)
        }
        "toggle-mute" | "toggle_mute" => toggle_mute(hub, AudioEndpoint::Sink),
        "toggle-mic-mute" | "toggle_mic_mute" => toggle_mute(hub, AudioEndpoint::Source),
        other => Err(format!("unsupported audio hardware action `{other}`")),
    }
}

fn step_volume(hub: &ServiceHub, delta_pct: f64, volume_cap: f64) -> Result<Value, String> {
    let mut snapshot = hub.pipewire().snapshot();
    let sink = snapshot
        .default_sink()
        .ok_or_else(|| "no default audio output sink available".to_owned())?;
    let sink_id = sink.id;
    let muted = sink.muted;
    let raw_next = sink.volume + (delta_pct / 100.0);
    let rounded = (raw_next * 10_000.0).round() / 10_000.0;
    let next_vol = clamp_volume(rounded).min(volume_cap);
    let next_pct = volume_to_percent(next_vol);

    if hub.pipewire().is_live() {
        let _ = hub
            .pipewire()
            .set_volume_optimistic(&hub.runtime_handle(), sink_id, next_vol);
    } else {
        for dev in &mut snapshot.sinks {
            if dev.id == sink_id {
                dev.volume = next_vol;
                dev.volume_pct = next_pct;
            }
        }
        hub.pipewire().set_snapshot(snapshot);
    }
    hub.sync_service_snapshots();

    Ok(json!({
        "sink_id": sink_id,
        "volume": next_vol,
        "volume_pct": next_pct,
        "muted": muted,
    }))
}

#[derive(Clone, Copy)]
enum AudioEndpoint {
    Sink,
    Source,
}

fn toggle_mute(hub: &ServiceHub, endpoint: AudioEndpoint) -> Result<Value, String> {
    let mut snapshot = hub.pipewire().snapshot();
    let device = match endpoint {
        AudioEndpoint::Sink => snapshot
            .default_sink()
            .ok_or_else(|| "no default audio output sink available".to_owned())?,
        AudioEndpoint::Source => snapshot
            .default_source()
            .ok_or_else(|| "no default audio input source available".to_owned())?,
    };
    let id = device.id;
    let next_muted = !device.muted;
    if hub.pipewire().is_live() {
        queue_mute_toggle(hub, endpoint, id);
    } else {
        let devices = match endpoint {
            AudioEndpoint::Sink => &mut snapshot.sinks,
            AudioEndpoint::Source => &mut snapshot.sources,
        };
        for dev in devices {
            if dev.id == id {
                dev.muted = next_muted;
            }
        }
        hub.pipewire().set_snapshot(snapshot);
        hub.sync_service_snapshots();
    }

    Ok(match endpoint {
        AudioEndpoint::Sink => json!({ "sink_id": id, "muted": next_muted }),
        AudioEndpoint::Source => json!({ "source_id": id, "muted": next_muted }),
    })
}

fn queue_mute_toggle(hub: &ServiceHub, endpoint: AudioEndpoint, id: u32) {
    let pw = hub.pipewire().clone();
    let hub_clone = hub.clone();
    drop(hub.runtime_handle().spawn(async move {
        if let Err(err) = pw.toggle_mute(id).await {
            match endpoint {
                AudioEndpoint::Sink => tracing::debug!(
                    sink_id = id,
                    error = %err,
                    "hardware audio toggle-mute failed; refreshing PipeWire snapshot"
                ),
                AudioEndpoint::Source => tracing::debug!(
                    source_id = id,
                    error = %err,
                    "hardware audio toggle-mic-mute failed; refreshing PipeWire snapshot"
                ),
            }
            let _ = pw.refresh_now().await;
        }
        hub_clone.sync_service_snapshots();
    }));
}

fn dispatch_media(hub: &ServiceHub, action: &str) -> Result<Value, String> {
    let canonical = match action {
        "play-pause" | "play_pause" => "play-pause",
        "play" => "play",
        "pause" => "pause",
        "stop" => "stop",
        "next" => "next",
        "previous" | "prev" => "previous",
        other => return Err(format!("unsupported media hardware action `{other}`")),
    };

    let media_snap = hub.media().snapshot();
    let active = media_snap
        .active
        .clone()
        .ok_or_else(|| "no active MPRIS media player".to_owned())?;

    let next_status = match canonical {
        "play-pause" => match active.playback_status {
            PlaybackStatus::Playing => PlaybackStatus::Paused,
            PlaybackStatus::Paused | PlaybackStatus::Stopped => PlaybackStatus::Playing,
        },
        "play" => PlaybackStatus::Playing,
        "pause" => PlaybackStatus::Paused,
        "stop" => PlaybackStatus::Stopped,
        _ => active.playback_status,
    };

    update_offline_playback(hub, media_snap, &active, next_status);
    queue_media_transport(hub, canonical);

    Ok(json!({
        "action": canonical,
        "player": active.key,
        "status": next_status,
    }))
}

fn update_offline_playback(
    hub: &ServiceHub,
    media_snap: MediaSnapshot,
    active: &MprisPlayer,
    next_status: PlaybackStatus,
) {
    // Only mutate the in-memory player list in offline test mode; `MediaService::set_players`
    // clears `raw_players` and `bus_owners` on live sessions, where MPRIS `PropertiesChanged`
    // signals drive reactive updates after the async D-Bus transport call below.
    if hub.monitors().is_offline() && next_status != active.playback_status {
        let mut players = media_snap.players;
        for player in &mut players {
            if player.key == active.key {
                player.playback_status = next_status;
            }
        }
        let _ = hub.media().set_players(players, media_snap.available);
        hub.sync_service_snapshots();
    }
}

fn queue_media_transport(hub: &ServiceHub, canonical: &'static str) {
    let media = hub.media().clone();
    drop(hub.runtime_handle().spawn(async move {
        let res = match canonical {
            "play-pause" => media.play_pause().await,
            "play" => media.play().await,
            "pause" => media.pause().await,
            "stop" => media.stop().await,
            "next" => media.next().await,
            "previous" => media.previous().await,
            _ => Ok(()),
        };
        if let Err(err) = res {
            tracing::debug!(
                action = canonical,
                error = %err,
                "hardware media command D-Bus dispatch failed"
            );
        }
    }));
}

fn dispatch_brightness(hub: &ServiceHub, action: &str, args: &[String]) -> Result<Value, String> {
    match action {
        "display-step" | "display_step" => {
            let delta_pct = parse_finite_step_i32(args.first(), "brightness.display-step")?;
            if hub.monitors().is_offline() {
                let status = hub.adjust_display_brightness(delta_pct)?;
                return Ok(json!({
                    "available": status.available,
                    "percent": status.percent,
                    "device": status.device,
                }));
            }
            let current = hub.snapshot().monitor.display_backlight;
            let hub_clone = hub.clone();
            drop(hub.runtime_handle().spawn(async move {
                if let Err(err) = hub_clone.adjust_display_brightness_async(delta_pct).await {
                    tracing::debug!(
                        delta_pct,
                        error = %err,
                        "hardware display brightness step failed"
                    );
                }
            }));
            Ok(json!({
                "available": current.available,
                "percent": current.percent,
                "device": current.device,
                "queued": true,
            }))
        }
        "kbd-step" | "kbd_step" => {
            let delta_pct = parse_finite_step_i32(args.first(), "brightness.kbd-step")?;
            if hub.monitors().is_offline() {
                let status = hub.adjust_kbd_brightness(delta_pct)?;
                return Ok(json!({
                    "available": status.available,
                    "percent": status.percent,
                    "device": status.device,
                }));
            }
            let current = hub.snapshot().monitor.kbd_backlight;
            let hub_clone = hub.clone();
            drop(hub.runtime_handle().spawn_blocking(move || {
                if let Err(err) = hub_clone.adjust_kbd_brightness(delta_pct) {
                    tracing::debug!(
                        delta_pct,
                        error = %err,
                        "hardware keyboard brightness step failed"
                    );
                }
            }));
            Ok(json!({
                "available": current.available,
                "percent": current.percent,
                "device": current.device,
                "queued": true,
            }))
        }
        other => Err(format!("unsupported brightness hardware action `{other}`")),
    }
}

fn dispatch_notifications(
    hub: &ServiceHub,
    action: &str,
    args: &[String],
) -> Result<Value, String> {
    match action {
        "toggle-dnd" | "toggle_dnd" => {
            let dnd = hub.notifications().toggle_dnd();
            hub.sync_service_snapshots();
            Ok(json!({ "dnd": dnd }))
        }
        "dismiss-latest" | "dismiss_latest" => {
            let dismissed_id = hub.notifications().dismiss_newest();
            hub.sync_service_snapshots();
            Ok(json!({
                "dismissed": dismissed_id.is_some(),
                "id": dismissed_id,
            }))
        }
        "dismiss-all" | "dismiss_all" => {
            let ids = hub.notifications().dismiss_all();
            hub.sync_service_snapshots();
            Ok(json!({
                "dismissed_count": ids.len(),
                "ids": ids,
            }))
        }
        "notify" => dispatch_notification_error(hub, args),
        other => Err(format!(
            "unsupported notifications hardware action `{other}`"
        )),
    }
}

fn dispatch_notification_error(hub: &ServiceHub, args: &[String]) -> Result<Value, String> {
    let summary = args
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "notifications.notify requires a non-empty summary".to_owned())?;
    let body = args.get(1).map(|s| s.trim()).unwrap_or_default();
    let stored = hub.notifications().ingest(IncomingNotification {
        app_name: "Kylver".to_owned(),
        app_icon: "dialog-error-symbolic".to_owned(),
        summary: summary.to_owned(),
        body: body.to_owned(),
        urgency: NotificationUrgency::Critical,
        expire_timeout: 8000,
        transient: true,
        category: Some("system.error".to_owned()),
        ..IncomingNotification::default()
    });
    hub.sync_service_snapshots();
    Ok(json!({ "id": stored.id }))
}

fn dispatch_session(
    dispatcher: &ShellDispatcher,
    action: &str,
    args: &[String],
) -> Result<Value, String> {
    let parsed = SessionPowerAction::parse(action)
        .ok_or_else(|| format!("unsupported session hardware action `{action}`"))?;

    if parsed == SessionPowerAction::Lock {
        dispatcher.dispatch(ShellAction::RequestLock);
        return Ok(json!({
            "action": parsed.as_str(),
            "dispatched": true,
        }));
    }

    let skip_confirm = parse_optional_skip_confirm(args.first())?;
    dispatcher.dispatch(ShellAction::RequestSessionAction {
        action: parsed,
        skip_confirm,
    });
    Ok(json!({
        "action": parsed.as_str(),
        "skip_confirm": skip_confirm,
        "dispatched": true,
    }))
}

fn parse_finite_step_f64(raw: Option<&String>, api: &str) -> Result<f64, String> {
    let text = raw
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{api} requires a finite numeric delta argument"))?;
    let val = text
        .parse::<f64>()
        .map_err(|_| format!("{api} expects a finite numeric delta, got `{text}`"))?;
    if !val.is_finite() {
        return Err(format!(
            "{api} expects a finite numeric delta, got `{text}`"
        ));
    }
    Ok(val.clamp(-MAX_STEP_PERCENT, MAX_STEP_PERCENT))
}

fn parse_finite_step_i32(raw: Option<&String>, api: &str) -> Result<i32, String> {
    let val = parse_finite_step_f64(raw, api)?;
    let rounded = val.round() as i32;
    Ok(rounded.clamp(-MAX_STEP_PERCENT_I32, MAX_STEP_PERCENT_I32))
}

fn parse_optional_skip_confirm(raw: Option<&String>) -> Result<bool, String> {
    let Some(text) = raw else {
        return Ok(false);
    };
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "false" | "0" | "no" | "confirm" => Ok(false),
        "true" | "1" | "yes" | "skip-confirm" | "skip_confirm" | "immediate" => Ok(true),
        other => Err(format!("invalid skip_confirm flag `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc;

    use kylver_services::{AudioDevice, IncomingNotification, PipeWireSnapshot, ServiceSlice};
    use tempfile::TempDir;

    use super::*;

    fn sample_device(endpoint: AudioEndpoint, id: u32, volume: f64, muted: bool) -> AudioDevice {
        let (name, description) = match endpoint {
            AudioEndpoint::Sink => (format!("alsa_output.sink_{id}"), "Built-in Speakers"),
            AudioEndpoint::Source => (format!("alsa_input.source_{id}"), "Built-in Microphone"),
        };
        AudioDevice {
            id,
            name,
            description: description.to_owned(),
            volume,
            volume_pct: volume_to_percent(volume),
            muted,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }
    }

    fn sample_player(key: &str, playback_status: PlaybackStatus) -> MprisPlayer {
        MprisPlayer {
            bus_name: format!("org.mpris.MediaPlayer2.{key}"),
            key: key.to_owned(),
            identity: "Spotify".to_owned(),
            desktop_entry: None,
            owner_pid: None,
            playback_status,
            title: "Track".to_owned(),
            artist: "Artist".to_owned(),
            album: String::new(),
            art_url: None,
            track_id: None,
            length_us: None,
            position_us: None,
            position_updated_at_ms: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: false,
            can_control: true,
            is_proxy: false,
            has_active_audio_stream: false,
        }
    }

    #[test]
    fn hardware_command_target_classifier_matches_expected_domains() {
        for target in ["audio", "media", "brightness", "notifications", "session"] {
            assert!(is_hardware_command_target(target));
        }
        assert!(!is_hardware_command_target("luau-modal"));
        assert!(!is_hardware_command_target("bar"));
        assert!(!is_hardware_command_target(""));
    }

    #[test]
    fn audio_volume_step_clamps_default_and_over_amplified_and_rejects_invalid_args() {
        let hub = ServiceHub::offline();
        hub.pipewire().set_snapshot(PipeWireSnapshot {
            available: true,
            sinks: vec![sample_device(AudioEndpoint::Sink, 42, 0.90, false)],
            sources: vec![sample_device(AudioEndpoint::Source, 77, 0.75, false)],
            default_sink_id: Some(42),
            default_source_id: Some(77),
            ..PipeWireSnapshot::default()
        });
        hub.sync_service_snapshots();
        let dispatcher = ShellDispatcher::noop();

        // Default ceiling caps at 1.0 (100%).
        let res = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "audio",
            "volume-step",
            &["25".to_owned()],
        )
        .expect("volume-step +25");
        assert_eq!(res["sink_id"], json!(42));
        assert_eq!(res["volume"], json!(1.0));
        assert_eq!(res["muted"], json!(false));
        assert_eq!(
            hub.snapshot().pipewire.default_sink().map(|s| s.volume_pct),
            Some(100)
        );

        // Stepping down clamps at 0.0.
        let down = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "audio",
            "volume-step",
            &["-150".to_owned()],
        )
        .expect("volume-step -150");
        assert_eq!(down["volume"], json!(0.0));
        assert_eq!(
            hub.snapshot().pipewire.default_sink().map(|s| s.volume_pct),
            Some(0)
        );

        // Over-amplification ceiling permits stepping up to 1.5 (150%).
        let boost = |delta: &str| {
            dispatch_hardware_command_with_volume_cap(
                &hub,
                &dispatcher,
                "audio",
                "volume-step",
                &[delta.to_owned()],
                OVER_AMPLIFIED_MAX_VOLUME,
            )
        };
        let _ = boost("100").expect("step to 100%");
        let boosted = boost("80").expect("step to 150%");
        assert_eq!(boosted["volume"], json!(1.5));
        assert_eq!(
            hub.snapshot().pipewire.default_sink().map(|s| s.volume_pct),
            Some(150)
        );

        // Invalid delta arguments are rejected cleanly.
        assert!(dispatch_hardware_command(&hub, &dispatcher, "audio", "volume-step", &[]).is_err());
        for delta in ["NaN", "inf", "loud"] {
            let args = [delta.to_owned()];
            assert!(
                dispatch_hardware_command(&hub, &dispatcher, "audio", "volume-step", &args)
                    .is_err()
            );
        }
    }

    #[test]
    fn audio_toggle_mute_and_toggle_mic_mute_update_offline_pipewire_snapshot() {
        let hub = ServiceHub::offline();
        hub.pipewire().set_snapshot(PipeWireSnapshot {
            available: true,
            sinks: vec![sample_device(AudioEndpoint::Sink, 10, 0.5, false)],
            sources: vec![sample_device(AudioEndpoint::Source, 20, 0.8, false)],
            default_sink_id: Some(10),
            default_source_id: Some(20),
            ..PipeWireSnapshot::default()
        });
        hub.sync_service_snapshots();
        let dispatcher = ShellDispatcher::noop();

        let mute_on = dispatch_hardware_command(&hub, &dispatcher, "audio", "toggle-mute", &[])
            .expect("toggle-mute on");
        assert_eq!(mute_on, json!({ "sink_id": 10, "muted": true }));
        assert_eq!(
            hub.snapshot().pipewire.default_sink().map(|s| s.muted),
            Some(true)
        );

        let mute_off = dispatch_hardware_command(&hub, &dispatcher, "audio", "toggle-mute", &[])
            .expect("toggle-mute off");
        assert_eq!(mute_off, json!({ "sink_id": 10, "muted": false }));

        let mic_on = dispatch_hardware_command(&hub, &dispatcher, "audio", "toggle-mic-mute", &[])
            .expect("toggle-mic-mute on");
        assert_eq!(mic_on, json!({ "source_id": 20, "muted": true }));
        assert_eq!(
            hub.snapshot().pipewire.default_source().map(|s| s.muted),
            Some(true)
        );
    }

    #[test]
    fn media_transport_commands_drive_offline_mpris_state() {
        let hub = ServiceHub::offline();
        let dispatcher = ShellDispatcher::noop();

        // Fails cleanly when no player is active.
        assert!(dispatch_hardware_command(&hub, &dispatcher, "media", "play-pause", &[]).is_err());

        let _ = hub
            .media()
            .set_players(vec![sample_player("spotify", PlaybackStatus::Paused)], true);
        hub.sync_service_snapshots();

        let toggled = dispatch_hardware_command(&hub, &dispatcher, "media", "play-pause", &[])
            .expect("play-pause");
        assert_eq!(toggled["action"], json!("play-pause"));
        assert_eq!(toggled["status"], json!("playing"));
        assert_eq!(
            hub.snapshot().media.active.map(|p| p.playback_status),
            Some(PlaybackStatus::Playing)
        );

        let paused =
            dispatch_hardware_command(&hub, &dispatcher, "media", "pause", &[]).expect("pause");
        assert_eq!(paused["status"], json!("paused"));

        let played =
            dispatch_hardware_command(&hub, &dispatcher, "media", "play", &[]).expect("play");
        assert_eq!(played["status"], json!("playing"));

        let stopped =
            dispatch_hardware_command(&hub, &dispatcher, "media", "stop", &[]).expect("stop");
        assert_eq!(stopped["action"], json!("stop"));
        assert_eq!(stopped["status"], json!("stopped"));
        assert_eq!(
            hub.snapshot().media.active.map(|p| p.playback_status),
            Some(PlaybackStatus::Stopped)
        );

        let next =
            dispatch_hardware_command(&hub, &dispatcher, "media", "next", &[]).expect("next");
        assert_eq!(next["action"], json!("next"));

        let prev =
            dispatch_hardware_command(&hub, &dispatcher, "media", "prev", &[]).expect("prev alias");
        assert_eq!(prev["action"], json!("previous"));

        let previous = dispatch_hardware_command(&hub, &dispatcher, "media", "previous", &[])
            .expect("previous");
        assert_eq!(previous["action"], json!("previous"));
    }

    #[test]
    fn brightness_steps_update_mock_sysfs_and_bump_monitor_slice_revision() {
        let tmp = TempDir::new().expect("tempdir");
        let bl_dir = tmp.path().join("backlight/intel_backlight");
        let kbd_dir = tmp.path().join("leds/tpacpi::kbd_backlight");
        fs::create_dir_all(&bl_dir).expect("mkdir backlight");
        fs::create_dir_all(&kbd_dir).expect("mkdir kbd");
        fs::write(bl_dir.join("max_brightness"), "1000\n").expect("write bl max");
        fs::write(bl_dir.join("brightness"), "500\n").expect("write bl cur");
        fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write kbd max");
        fs::write(kbd_dir.join("brightness"), "1\n").expect("write kbd cur");

        let hub = ServiceHub::offline();
        hub.set_monitor_sysfs_roots(
            Some(tmp.path().join("backlight")),
            Some(tmp.path().join("leds")),
        );
        let dispatcher = ShellDispatcher::noop();

        let rev_before = hub.snapshot().slices.get(ServiceSlice::Monitor);
        let display = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "brightness",
            "display-step",
            &["10".to_owned()],
        )
        .expect("display-step +10");
        assert_eq!(display["available"], json!(true));
        assert_eq!(display["percent"], json!(60));
        assert_eq!(display["device"], json!("intel_backlight"));
        let rev_after_display = hub.snapshot().slices.get(ServiceSlice::Monitor);
        assert!(rev_after_display > rev_before);
        assert_eq!(hub.snapshot().monitor.display_backlight.percent, 60);

        let kbd = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "brightness",
            "kbd-step",
            &["50".to_owned()],
        )
        .expect("kbd-step +50");
        assert_eq!(kbd["available"], json!(true));
        assert_eq!(kbd["percent"], json!(100));
        assert_eq!(kbd["device"], json!("tpacpi::kbd_backlight"));
        let rev_after_kbd = hub.snapshot().slices.get(ServiceSlice::Monitor);
        assert!(rev_after_kbd > rev_after_display);
        assert_eq!(hub.snapshot().monitor.kbd_backlight.percent, 100);

        // Invalid brightness delta rejected.
        assert!(
            dispatch_hardware_command(
                &hub,
                &dispatcher,
                "brightness",
                "display-step",
                &["NaN".to_owned()]
            )
            .is_err()
        );
    }

    #[test]
    fn notifications_commands_toggle_dnd_and_dismiss_toasts() {
        let hub = ServiceHub::offline();
        let dispatcher = ShellDispatcher::noop();

        assert!(!hub.notifications().is_dnd());
        let dnd_on =
            dispatch_hardware_command(&hub, &dispatcher, "notifications", "toggle-dnd", &[])
                .expect("toggle-dnd on");
        assert_eq!(dnd_on, json!({ "dnd": true }));
        assert!(hub.snapshot().notifications.dnd);

        let dnd_off =
            dispatch_hardware_command(&hub, &dispatcher, "notifications", "toggle-dnd", &[])
                .expect("toggle-dnd off");
        assert_eq!(dnd_off, json!({ "dnd": false }));
        assert!(!hub.snapshot().notifications.dnd);

        let first_id = hub
            .notifications()
            .ingest(IncomingNotification {
                app_name: "Test".to_owned(),
                summary: "First".to_owned(),
                ..IncomingNotification::default()
            })
            .id;

        let second_id = hub
            .notifications()
            .ingest(IncomingNotification {
                app_name: "Test".to_owned(),
                summary: "Second".to_owned(),
                ..IncomingNotification::default()
            })
            .id;

        let third_id = hub
            .notifications()
            .ingest(IncomingNotification {
                app_name: "Test".to_owned(),
                summary: "Third".to_owned(),
                ..IncomingNotification::default()
            })
            .id;

        assert_eq!(hub.notifications().snapshot().active_toasts.len(), 3);

        let latest =
            dispatch_hardware_command(&hub, &dispatcher, "notifications", "dismiss-latest", &[])
                .expect("dismiss-latest");
        assert_eq!(latest["dismissed"], json!(true));
        assert_eq!(latest["id"], json!(third_id));
        assert_eq!(hub.notifications().snapshot().active_toasts.len(), 2);

        let all = dispatch_hardware_command(&hub, &dispatcher, "notifications", "dismiss-all", &[])
            .expect("dismiss-all");
        assert_eq!(all["dismissed_count"], json!(2));
        assert!(hub.notifications().snapshot().active_toasts.is_empty());
        assert!(first_id != second_id);

        assert!(
            dispatch_hardware_command(&hub, &dispatcher, "notifications", "notify", &[]).is_err()
        );
        let notify_args = vec![
            "No terminal found".to_owned(),
            "Install foot or set $TERMINAL".to_owned(),
        ];
        let notified =
            dispatch_hardware_command(&hub, &dispatcher, "notifications", "notify", &notify_args)
                .expect("notify");
        assert!(notified["id"].as_u64().is_some());
        let toasts = hub.notifications().snapshot().active_toasts;
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].record.summary, "No terminal found");
        assert_eq!(toasts[0].record.body_plain, "Install foot or set $TERMINAL");
        assert_eq!(toasts[0].record.urgency, NotificationUrgency::Critical);
    }

    #[test]
    fn session_commands_dispatch_expected_shell_actions() {
        let hub = ServiceHub::offline();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let _ = dispatch_hardware_command(&hub, &dispatcher, "session", "lock", &[])
            .expect("session lock");
        let _ = dispatch_hardware_command(&hub, &dispatcher, "session", "logout", &[])
            .expect("session logout");
        let _ = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "session",
            "suspend",
            &["skip-confirm".to_owned()],
        )
        .expect("session suspend");
        let _ = dispatch_hardware_command(&hub, &dispatcher, "session", "reboot", &[])
            .expect("session reboot");
        let _ = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "session",
            "poweroff",
            &["true".to_owned()],
        )
        .expect("session poweroff");

        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(
            actions,
            vec![
                ShellAction::RequestLock,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Logout,
                    skip_confirm: false,
                },
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Suspend,
                    skip_confirm: true,
                },
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Reboot,
                    skip_confirm: false,
                },
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Shutdown,
                    skip_confirm: true,
                },
            ]
        );

        assert!(dispatch_hardware_command(&hub, &dispatcher, "session", "hibernate", &[]).is_err());
        assert!(
            dispatch_hardware_command(
                &hub,
                &dispatcher,
                "session",
                "reboot",
                &["maybe".to_owned()]
            )
            .is_err()
        );
    }

    #[test]
    fn live_hardware_display_step_refreshes_stale_ddc_monitor_before_adjusting() {
        let tmp = TempDir::new().expect("tempdir");
        let empty_bl = tmp.path().join("empty_backlight");
        let drm_dir = tmp.path().join("drm");
        fs::create_dir_all(&empty_bl).expect("mkdir empty bl");
        fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let transport =
            std::sync::Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 50));
        let ttl = std::time::Duration::from_millis(45);
        let monitors = kylver_services::MonitorBrightnessService::with_deps(
            drm_dir,
            empty_bl.clone(),
            transport.clone(),
            ttl,
            std::time::Duration::from_millis(200),
            std::time::Duration::from_millis(15),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);
        hub.set_monitor_sysfs_roots(Some(empty_bl), None);
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                internal: false,
                focused: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });

        let init_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let initial_read_pending = || {
            hub.snapshot()
                .brightness_by_connector
                .get("DP-1")
                .is_none_or(|b| !b.available || b.percent != 50)
        };
        while initial_read_pending() && std::time::Instant::now() < init_deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7]);

        // Idle past TTL -> zero background reads.
        std::thread::sleep(ttl * 3);
        assert_eq!(transport.get_calls(), vec![7]);

        // External brightness changed to 80%; pressing brightness-up (+5%) refreshes then steps.
        transport.set_bus_value(7, 80);
        let dispatcher = ShellDispatcher::noop();
        let resp = dispatch_hardware_command(
            &hub,
            &dispatcher,
            "brightness",
            "display-step",
            &["5".to_owned()],
        )
        .expect("display-step +5");
        assert_eq!(resp["queued"], json!(true));

        let step_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while hub.snapshot().monitor.display_backlight.percent != 85
            && std::time::Instant::now() < step_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(hub.snapshot().monitor.display_backlight.percent, 85);
        assert_eq!(transport.get_calls(), vec![7, 7]);

        hub.stop();
    }
}
