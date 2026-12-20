// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost};
use kylver_services::PipeWireSnapshot;

use crate::host::audio::{AudioTarget, DefaultDevice};

pub(in crate::host) fn load_audio(host: &LiveSettingsHost) -> PipeWireSnapshot {
    host.shell_snapshot("audio-status").unwrap_or_default()
}

pub(in crate::host) fn audio_test_sound(host: &LiveSettingsHost) -> HostResult {
    host.shell_action("audio-test-sound", Vec::new())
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

pub(in crate::host) fn set_volume(
    host: &LiveSettingsHost,
    target: AudioTarget,
    volume: f64,
) -> HostResult {
    let clamped = target.volume(volume)?;
    let (action, id) = match target {
        AudioTarget::Device(id) => ("audio-set-volume", id),
        AudioTarget::Stream(id) => ("audio-set-stream-volume", id),
    };
    host.shell_action(action, vec![id.to_string(), format!("{clamped:.4}")])
}

pub(in crate::host) fn set_muted(
    host: &LiveSettingsHost,
    target: AudioTarget,
    muted: bool,
) -> HostResult {
    let (action, id) = match target {
        AudioTarget::Device(id) => ("audio-set-muted", id),
        AudioTarget::Stream(id) => ("audio-set-stream-muted", id),
    };
    host.shell_action(action, vec![id.to_string(), muted.to_string()])
}
