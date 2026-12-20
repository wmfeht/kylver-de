// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost};
use kylver_services::pipewire::volume_to_percent;
use kylver_services::{AudioDevice, AudioStream, PipeWireSnapshot};

use crate::host::audio::{AudioTarget, DefaultDevice};

pub(in crate::host) fn load_audio(host: &InMemorySettingsHost) -> PipeWireSnapshot {
    host.lock().audio.clone()
}

pub(in crate::host) fn audio_test_sound(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.audio_test_sounds = g.audio_test_sounds.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn set_volume(
    host: &InMemorySettingsHost,
    target: AudioTarget,
    volume: f64,
) -> HostResult {
    let clamped = target.volume(volume)?;
    let pct = volume_to_percent(clamped);
    let audio = &mut host.lock().audio;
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
