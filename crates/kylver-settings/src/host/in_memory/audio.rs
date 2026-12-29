// SPDX-License-Identifier: MIT

use crate::host::audio::{AudioTarget, DefaultDevice};
use crate::host::{HostResult, InMemorySettingsHost};
use kylver_services::pipewire::{
    AudioRouteStore, ValidatedMovePlan, validate_move_request, volume_to_percent,
};
use kylver_services::{
    AudioDevice, AudioMoveOutcome, AudioMoveRequest, AudioMoveStatus, AudioStream,
    AudioStreamDirection, ObservedAudioLink, ObservedRoute, PipeWireSnapshot, RememberRouteRequest,
    SavedAudioRoute,
};

pub(in crate::host) fn load_audio(host: &InMemorySettingsHost) -> PipeWireSnapshot {
    host.lock().audio.clone()
}

pub(in crate::host) fn audio_test_sound(host: &InMemorySettingsHost) -> HostResult {
    host.lock().audio_mock.test_sound_targets.push(None);
    Ok(())
}

pub(in crate::host) fn audio_test_sound_device(host: &InMemorySettingsHost, id: u32) -> HostResult {
    let mut g = host.lock();
    if !g.audio.sinks.iter().any(|s| s.id == id) {
        return Err(format!("Unknown audio output `{id}`"));
    }
    g.audio_mock.test_sound_targets.push(Some(id));
    Ok(())
}

pub(in crate::host) fn audio_move_stream(
    host: &InMemorySettingsHost,
    request: &AudioMoveRequest,
) -> HostResult<AudioMoveOutcome> {
    let mut g = host.lock();
    if let Some(prev) = g.audio_mock.seen_moves.get(&request.request_id).cloned() {
        return Ok(prev);
    }
    g.audio_mock.move_requests.push(request.clone());

    if let Some((code, message)) = g.audio_mock.fail_next_move.take() {
        let outcome = AudioMoveOutcome {
            request_id: request.request_id.clone(),
            status: AudioMoveStatus::Failed { code, message },
            observed_route: g.audio.stream_route(request.stream.node_id),
        };
        g.audio_mock
            .seen_moves
            .insert(request.request_id.clone(), outcome.clone());
        return Ok(outcome);
    }

    let outcome = match validate_move_request(&g.audio, request) {
        Ok(ValidatedMovePlan::AlreadyAtTarget { observed_route }) => AudioMoveOutcome {
            request_id: request.request_id.clone(),
            status: AudioMoveStatus::Unchanged,
            observed_route,
        },
        Ok(ValidatedMovePlan::Dispatch { observed_route, .. }) => {
            if g.audio_mock.defer_move_confirmation {
                AudioMoveOutcome {
                    request_id: request.request_id.clone(),
                    status: AudioMoveStatus::Accepted,
                    observed_route,
                }
            } else {
                let new_route = apply_mock_move(&mut g.audio, request);
                AudioMoveOutcome {
                    request_id: request.request_id.clone(),
                    status: AudioMoveStatus::Accepted,
                    observed_route: new_route,
                }
            }
        }
        Err((code, message, observed_route)) => AudioMoveOutcome {
            request_id: request.request_id.clone(),
            status: AudioMoveStatus::Failed { code, message },
            observed_route,
        },
    };
    g.audio_mock
        .seen_moves
        .insert(request.request_id.clone(), outcome.clone());
    Ok(outcome)
}

pub(in crate::host) fn audio_set_remember_route(
    host: &InMemorySettingsHost,
    request: &RememberRouteRequest,
) -> HostResult<Vec<SavedAudioRoute>> {
    let mut g = host.lock();
    if let Some(err) = g.audio_mock.fail_next_remember.take() {
        return Err(err);
    }
    let mut store = AudioRouteStore::in_memory();
    let seed = RememberRouteRequest {
        updates: g
            .audio
            .routing
            .saved_routes
            .iter()
            .map(|r| kylver_services::RememberRouteUpdate {
                key: r.key.clone(),
                target: Some(r.target.clone()),
            })
            .collect(),
    };
    let _ = store.apply_request(&seed);
    let saved = store.apply_request(request).map_err(|e| e.to_string())?;
    g.audio.routing.saved_routes = saved.clone();
    Ok(saved)
}

pub(in crate::host) fn audio_forget_device_routes(
    host: &InMemorySettingsHost,
    device_key: &str,
) -> HostResult<Vec<SavedAudioRoute>> {
    let mut g = host.lock();
    let needle = device_key.trim();
    g.audio
        .routing
        .saved_routes
        .retain(|r| r.target.device_key != needle);
    Ok(g.audio.routing.saved_routes.clone())
}

pub(in crate::host) fn audio_set_mic_monitor(
    host: &InMemorySettingsHost,
    active: bool,
    source_id: Option<u32>,
) -> HostResult {
    let mut g = host.lock();
    g.audio_mock.mic_monitor_calls.push((active, source_id));
    if active && let Some(err) = g.audio_mock.fail_next_mic_monitor.take() {
        return Err(err);
    }
    Ok(())
}

fn apply_mock_move(audio: &mut PipeWireSnapshot, req: &AudioMoveRequest) -> ObservedRoute {
    let target_serial = audio
        .routing
        .device_meta
        .get(&req.target_device.node_id)
        .and_then(|m| m.object_serial);
    let new_route = ObservedRoute::Direct {
        device_id: req.target_device.node_id,
        device_serial: target_serial,
    };
    if let Some(meta) = audio.routing.stream_meta.get_mut(&req.stream.node_id) {
        meta.observed_route = new_route.clone();
    }
    audio.routing.links.retain(|l| match req.direction {
        AudioStreamDirection::Playback => l.output_node_id != req.stream.node_id,
        AudioStreamDirection::Record => l.input_node_id != req.stream.node_id,
    });
    let (out_id, in_id) = match req.direction {
        AudioStreamDirection::Playback => (req.stream.node_id, req.target_device.node_id),
        AudioStreamDirection::Record => (req.target_device.node_id, req.stream.node_id),
    };
    audio.routing.links.push(ObservedAudioLink {
        output_node_id: out_id,
        input_node_id: in_id,
        channel_count: 2,
    });
    new_route
}

pub(in crate::host) fn set_volume(
    host: &InMemorySettingsHost,
    target: AudioTarget,
    volume: f64,
) -> HostResult {
    let clamped = target.volume(volume)?;
    let pct = volume_to_percent(clamped);
    let mut g = host.lock();
    if let Some(err) = g.audio_mock.fail_audio_volume_set.clone() {
        return Err(err);
    }
    g.audio_mock.audio_volume_set_calls.push((target, clamped));
    g.audio_mock
        .async_audio_volume_errors
        .retain(|(t, _)| *t != target);
    let audio = &mut g.audio;
    match target {
        AudioTarget::Device(id) => update_device(audio, id, |device| {
            device.volume = clamped;
            device.volume_pct = pct;
        }),
        AudioTarget::Stream(id) => {
            let stream = stream(audio, id)?;
            stream.volume = clamped;
            stream.volume_pct = pct;
            Ok(())
        }
    }
}

pub(in crate::host) fn take_audio_volume_errors(
    host: &InMemorySettingsHost,
) -> Vec<(AudioTarget, String)> {
    std::mem::take(&mut host.lock().audio_mock.async_audio_volume_errors)
}

pub(in crate::host) fn is_audio_volume_held(
    host: &InMemorySettingsHost,
    target: AudioTarget,
) -> bool {
    host.lock()
        .audio_mock
        .held_audio_volume_targets
        .contains(&target)
}

pub(in crate::host) fn set_muted(
    host: &InMemorySettingsHost,
    target: AudioTarget,
    muted: bool,
) -> HostResult {
    let audio = &mut host.lock().audio;
    match target {
        AudioTarget::Device(id) => update_device(audio, id, |device| device.muted = muted),
        AudioTarget::Stream(id) => {
            stream(audio, id)?.muted = muted;
            Ok(())
        }
    }
}

pub(in crate::host) fn set_default(
    host: &InMemorySettingsHost,
    kind: DefaultDevice,
    id: u32,
) -> HostResult {
    let audio = &mut host.lock().audio;
    let (devices, default_id, kind) = match kind {
        DefaultDevice::Sink => (&mut audio.sinks, &mut audio.default_sink_id, "sink"),
        DefaultDevice::Source => (&mut audio.sources, &mut audio.default_source_id, "source"),
    };
    if !devices.iter().any(|device| device.id == id) {
        return Err(format!("Unknown audio {kind} `{id}`"));
    }
    *default_id = Some(id);
    for device in devices {
        device.is_default = device.id == id;
    }
    Ok(())
}

fn update_device(
    audio: &mut PipeWireSnapshot,
    id: u32,
    update: impl Fn(&mut AudioDevice),
) -> HostResult {
    let mut found = false;
    for device in audio.sinks.iter_mut().chain(&mut audio.sources) {
        if device.id == id {
            update(device);
            found = true;
        }
    }
    if !found {
        return Err(format!("Unknown audio device `{id}`"));
    }
    Ok(())
}

fn stream(audio: &mut PipeWireSnapshot, id: u32) -> HostResult<&mut AudioStream> {
    audio
        .streams
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or_else(|| format!("Unknown audio stream `{id}`"))
}
