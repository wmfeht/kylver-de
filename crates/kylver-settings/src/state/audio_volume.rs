// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_services::PipeWireSnapshot;
use kylver_services::pipewire::{clamp_volume, volume_to_percent};

use super::SettingsState;
use crate::host::{AUDIO_VOLUME_HOLDOFF, AudioTarget};

#[derive(Clone, Copy, Debug)]
pub(crate) struct AudioVolumeHold {
    pub(crate) target: f64,
    pub(crate) pre_write: Option<f64>,
    pub(crate) recorded_at: Instant,
}

fn should_release_audio_hold(hold: &AudioVolumeHold, observed: f64) -> bool {
    volume_to_percent(observed) == volume_to_percent(hold.target)
        || hold
            .pre_write
            .is_some_and(|pre| volume_to_percent(observed) != volume_to_percent(pre))
}

fn find_audio_target_volume(audio: &PipeWireSnapshot, target: AudioTarget) -> Option<f64> {
    match target {
        AudioTarget::Device(id) => audio
            .sinks
            .iter()
            .chain(&audio.sources)
            .find(|d| d.id == id)
            .map(|d| d.volume),
        AudioTarget::Stream(id) => audio.streams.iter().find(|s| s.id == id).map(|s| s.volume),
    }
}

fn write_audio_target_volume(audio: &mut PipeWireSnapshot, target: AudioTarget, volume: f64) {
    let pct = volume_to_percent(volume);
    match target {
        AudioTarget::Device(id) => {
            for device in audio.sinks.iter_mut().chain(&mut audio.sources) {
                if device.id == id {
                    device.volume = volume;
                    device.volume_pct = pct;
                }
            }
        }
        AudioTarget::Stream(id) => {
            if let Some(stream) = audio.streams.iter_mut().find(|s| s.id == id) {
                stream.volume = volume;
                stream.volume_pct = pct;
            }
        }
    }
}

impl SettingsState {
    pub(crate) fn refresh_audio_snapshot(&mut self) {
        let mut next = self.host.load_audio();
        let _ = self.drain_async_audio_volume_errors();
        self.apply_audio_volume_holds(&mut next, Instant::now());
        self.audio = next;
        self.reconcile_audio_routing();
    }

    pub(crate) fn poll_audio(&mut self) -> bool {
        let mut next = self.host.load_audio();
        let had_error = self.drain_async_audio_volume_errors();
        self.apply_audio_volume_holds(&mut next, Instant::now());
        let changed = next != self.audio;
        if changed {
            self.audio = next;
        }
        let pulse_expired = self.audio_routing.prune_expired_pulse(Instant::now());
        let had_pending = !self.audio_routing.pending_moves.is_empty();
        if changed || had_pending {
            self.reconcile_audio_routing();
        }
        changed || had_error || pulse_expired || had_pending
    }

    pub(crate) fn audio_set_target_volume(&mut self, target: AudioTarget, volume: f64) {
        let clamped = if volume.is_finite() {
            clamp_volume(volume)
        } else {
            let err = match target {
                AudioTarget::Device(_) => "Audio volume must be finite",
                AudioTarget::Stream(_) => "Audio stream volume must be finite",
            };
            self.save_error = Some(err.to_owned());
            self.clear_status_banner();
            return;
        };
        let prev = find_audio_target_volume(&self.audio, target);
        if prev.is_some() {
            write_audio_target_volume(&mut self.audio, target, clamped);
            self.upsert_audio_volume_hold(target, clamped, prev);
        }
        let result = match target {
            AudioTarget::Device(id) => self.host.audio_set_volume(id, clamped),
            AudioTarget::Stream(id) => self.host.audio_set_stream_volume(id, clamped),
        };
        match result {
            Ok(()) => {
                self.save_error = None;
            }
            Err(err) => {
                tracing::warn!(?target, error = %err, "kylver-settings audio volume update failed");
                self.hardware_ops
                    .slider_sync
                    .audio_volume_holds
                    .remove(&target);
                if let Some(old) = prev {
                    write_audio_target_volume(&mut self.audio, target, old);
                }
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    fn upsert_audio_volume_hold(
        &mut self,
        target: AudioTarget,
        value: f64,
        fallback_pre_write: Option<f64>,
    ) {
        let pre_write = self
            .hardware_ops
            .slider_sync
            .audio_volume_holds
            .get(&target)
            .map_or(fallback_pre_write, |h| h.pre_write);
        self.hardware_ops.slider_sync.audio_volume_holds.insert(
            target,
            AudioVolumeHold {
                target: value,
                pre_write,
                recorded_at: Instant::now(),
            },
        );
    }

    fn drain_async_audio_volume_errors(&mut self) -> bool {
        let errors = self.host.take_audio_volume_errors();
        if errors.is_empty() {
            return false;
        }
        for (target, err) in errors {
            if !self.host.is_audio_volume_held(target) {
                self.hardware_ops
                    .slider_sync
                    .audio_volume_holds
                    .remove(&target);
            }
            self.save_error = Some(err);
            self.clear_status_banner();
        }
        true
    }

    fn apply_audio_volume_holds(&mut self, next: &mut PipeWireSnapshot, now: Instant) {
        let host = &self.host;
        self.hardware_ops
            .slider_sync
            .audio_volume_holds
            .retain(|&target, hold| {
                if now.saturating_duration_since(hold.recorded_at) >= AUDIO_VOLUME_HOLDOFF {
                    return false;
                }
                let Some(observed) = find_audio_target_volume(next, target) else {
                    return false;
                };
                let host_held = host.is_audio_volume_held(target);
                if !host_held && should_release_audio_hold(hold, observed) {
                    return false;
                }
                write_audio_target_volume(next, target, hold.target);
                true
            });
    }
}
