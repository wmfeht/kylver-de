// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_services::PipeWireSnapshot;
use kylver_services::pipewire::{clamp_volume, volume_to_percent};

use super::SettingsState;
use crate::host::{AUDIO_VOLUME_HOLDOFF, AudioTarget};

const MAX_RECENT_ECHOES: usize = 8;

#[derive(Default)]
pub(crate) struct MicMonitorLease {
    pub(crate) host: Option<std::sync::Arc<dyn crate::host::KylverSettingsHost>>,
    pub(crate) source_id: Option<u32>,
}

impl MicMonitorLease {
    pub(crate) fn is_active(&self) -> bool {
        self.host.is_some()
    }

    pub(crate) fn stop(&mut self) {
        if let Some(host) = self.host.take() {
            self.source_id = None;
            if let Err(err) = host.audio_set_mic_monitor(false, None) {
                tracing::debug!(error = %err, "failed to stop audio mic monitor");
            }
        }
    }
}

impl Drop for MicMonitorLease {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AudioVolumeHold {
    pub(crate) target: f64,
    pub(crate) pre_write: Option<f64>,
    pub(crate) recorded_at: Instant,
    recent_percents: [u16; MAX_RECENT_ECHOES],
    recent_len: usize,
    recent_next: usize,
}

impl AudioVolumeHold {
    fn new(target: f64, pre_write: Option<f64>, recorded_at: Instant) -> Self {
        let mut hold = Self {
            target,
            pre_write,
            recorded_at,
            recent_percents: [0; MAX_RECENT_ECHOES],
            recent_len: 0,
            recent_next: 0,
        };
        hold.record_percent(volume_to_percent(target));
        hold
    }

    fn record_percent(&mut self, pct: u16) {
        if self.recent_percents[..self.recent_len].contains(&pct) {
            return;
        }
        self.recent_percents[self.recent_next] = pct;
        self.recent_next = (self.recent_next + 1) % MAX_RECENT_ECHOES;
        if self.recent_len < MAX_RECENT_ECHOES {
            self.recent_len += 1;
        }
    }

    fn is_own_echo(&self, observed_pct: u16) -> bool {
        self.recent_percents[..self.recent_len].contains(&observed_pct)
    }

    fn should_release(&self, observed: f64) -> bool {
        let observed_pct = volume_to_percent(observed);
        if observed_pct == volume_to_percent(self.target) {
            return true;
        }
        if self.is_own_echo(observed_pct) {
            return false;
        }
        self.pre_write
            .is_some_and(|pre| observed_pct != volume_to_percent(pre))
    }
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

fn audio_slider_keys(target: AudioTarget) -> Vec<String> {
    match target {
        AudioTarget::Device(id) => vec![
            format!("audio-output-volume-{id}"),
            format!("audio-input-volume-{id}"),
        ],
        AudioTarget::Stream(id) => vec![format!("audio-stream-{id}-volume")],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioDiff {
    None,
    VolumeOrMute,
    Structural { streams_changed: bool },
}

fn devices_structurally_equal(
    a: &[kylver_services::AudioDevice],
    b: &[kylver_services::AudioDevice],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.description == y.description
                && x.is_default == y.is_default
                && x.active_port == y.active_port
                && x.profile == y.profile
                && x.state == y.state
        })
}

fn streams_structurally_equal(
    a: &[kylver_services::AudioStream],
    b: &[kylver_services::AudioStream],
) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.description == y.description
                && x.app_name == y.app_name
                && x.app_id == y.app_id
                && x.media_role == y.media_role
                && x.sec_pid == y.sec_pid
                && x.direction == y.direction
                && x.state == y.state
        })
}

fn classify_audio_diff(prev: &PipeWireSnapshot, next: &PipeWireSnapshot) -> AudioDiff {
    let streams_changed = !streams_structurally_equal(&prev.streams, &next.streams)
        || prev.routing.stream_meta != next.routing.stream_meta;
    let structural = prev.available != next.available
        || prev.nodes != next.nodes
        || prev.active_playback_apps != next.active_playback_apps
        || prev.default_sink_id != next.default_sink_id
        || prev.default_source_id != next.default_source_id
        || prev.routing != next.routing
        || !devices_structurally_equal(&prev.sinks, &next.sinks)
        || !devices_structurally_equal(&prev.sources, &next.sources)
        || streams_changed;
    if structural {
        return AudioDiff::Structural { streams_changed };
    }
    let devices_live_changed = prev
        .sinks
        .iter()
        .chain(&prev.sources)
        .zip(next.sinks.iter().chain(&next.sources))
        .any(|(x, y)| x.volume != y.volume || x.volume_pct != y.volume_pct || x.muted != y.muted);
    let streams_live_changed =
        prev.streams.iter().zip(&next.streams).any(|(x, y)| {
            x.volume != y.volume || x.volume_pct != y.volume_pct || x.muted != y.muted
        });
    if devices_live_changed || streams_live_changed || prev.mic_peak != next.mic_peak {
        AudioDiff::VolumeOrMute
    } else {
        AudioDiff::None
    }
}

fn apply_live_audio_fields_in_place(dst: &mut PipeWireSnapshot, src: &PipeWireSnapshot) {
    for (d, s) in dst
        .sinks
        .iter_mut()
        .chain(&mut dst.sources)
        .zip(src.sinks.iter().chain(&src.sources))
    {
        d.volume = s.volume;
        d.volume_pct = s.volume_pct;
        d.muted = s.muted;
    }
    for (d, s) in dst.streams.iter_mut().zip(&src.streams) {
        d.volume = s.volume;
        d.volume_pct = s.volume_pct;
        d.muted = s.muted;
    }
    if dst.mic_peak != src.mic_peak {
        dst.mic_peak = src.mic_peak.clone();
    }
}

impl SettingsState {
    pub(crate) fn sync_audio_mic_monitor(&mut self) {
        let want_active =
            self.page == super::SettingsPage::Audio && self.window_active && !self.should_close;
        if !want_active {
            self.stop_audio_mic_monitor();
            return;
        }
        let want_source = self.audio.default_source().map(|d| d.id);
        if self.audio_routing.mic_monitor.is_active()
            && self.audio_routing.mic_monitor.source_id == want_source
        {
            return;
        }
        match self.host.audio_set_mic_monitor(true, want_source) {
            Ok(()) => {
                self.audio_routing.mic_monitor.host = Some(std::sync::Arc::clone(&self.host));
                self.audio_routing.mic_monitor.source_id = want_source;
            }
            Err(err) => {
                tracing::debug!(error = %err, ?want_source, "failed to sync audio mic monitor");
            }
        }
    }

    pub(crate) fn stop_audio_mic_monitor(&mut self) {
        self.audio_routing.mic_monitor.stop();
    }

    fn apply_audio_snapshot(&mut self, mut next: PipeWireSnapshot) -> (bool, bool) {
        let on_audio = self.page == super::SettingsPage::Audio;
        let diff = classify_audio_diff(&self.audio, &next);
        match diff {
            AudioDiff::None => {
                if on_audio {
                    self.seed_audio_order_if_empty();
                }
                (false, false)
            }
            AudioDiff::VolumeOrMute => {
                apply_live_audio_fields_in_place(&mut self.audio, &next);
                if on_audio {
                    self.seed_audio_order_if_empty();
                }
                (true, false)
            }
            AudioDiff::Structural { streams_changed } => {
                if on_audio
                    && self.audio_routing.order.devices_need_reconcile(
                        &next.sinks,
                        &next.sources,
                        &next.routing.device_meta,
                    )
                {
                    self.stabilize_audio_snapshot(&mut next);
                }
                match classify_audio_diff(&self.audio, &next) {
                    AudioDiff::None => {
                        if on_audio {
                            self.seed_audio_order_if_empty();
                        }
                        return (false, false);
                    }
                    AudioDiff::VolumeOrMute => {
                        apply_live_audio_fields_in_place(&mut self.audio, &next);
                        if on_audio {
                            self.seed_audio_order_if_empty();
                        }
                        return (true, false);
                    }
                    AudioDiff::Structural { .. } => {}
                }
                self.audio = next;
                if on_audio && (streams_changed || self.audio_routing.order.is_empty_apps()) {
                    self.sync_audio_app_order();
                }
                (true, true)
            }
        }
    }

    fn seed_audio_order_if_empty(&mut self) {
        if self
            .audio_routing
            .order
            .is_unseeded_for(&self.audio.sinks, &self.audio.sources)
        {
            self.audio_routing.order.reconcile_devices(
                &mut self.audio.sinks,
                &mut self.audio.sources,
                &self.audio.routing.device_meta,
            );
        }
        if self.audio_routing.order.is_empty_apps() && !self.audio.streams.is_empty() {
            self.sync_audio_app_order();
        }
    }

    pub(crate) fn refresh_audio_snapshot(&mut self) {
        let mut next = self.host.load_audio();
        let _ = self.drain_async_audio_volume_errors();
        self.apply_audio_volume_holds(&mut next, Instant::now());
        let (_, structural) = self.apply_audio_snapshot(next);
        if structural || !self.audio_routing.pending_moves.is_empty() {
            self.reconcile_audio_routing();
        }
        self.sync_audio_mic_monitor();
    }

    pub(crate) fn poll_audio(&mut self) -> bool {
        let mut next = self.host.load_audio();
        let had_error = self.drain_async_audio_volume_errors();
        self.apply_audio_volume_holds(&mut next, Instant::now());
        let (changed, structural) = self.apply_audio_snapshot(next);
        let pulse_expired = self.audio_routing.prune_expired_pulse(Instant::now());
        let had_pending = !self.audio_routing.pending_moves.is_empty();
        if structural || had_pending {
            self.reconcile_audio_routing();
        }
        self.sync_audio_mic_monitor();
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
                self.clear_audio_volume_hold(target);
                if let Some(old) = prev {
                    write_audio_target_volume(&mut self.audio, target, old);
                }
                self.save_error = Some(err);
                self.clear_status_banner();
            }
        }
    }

    fn clear_audio_volume_hold(&mut self, target: AudioTarget) {
        self.hardware_ops
            .slider_sync
            .audio_volume_holds
            .remove(&target);
        for key in audio_slider_keys(target) {
            self.hardware_ops.slider_sync.pending_commits.remove(&key);
            if let Some(sf) = self.slider_fields.get_mut(&key) {
                sf.clear_hold();
            }
        }
    }

    fn upsert_audio_volume_hold(
        &mut self,
        target: AudioTarget,
        value: f64,
        fallback_pre_write: Option<f64>,
    ) {
        let now = Instant::now();
        let entry = self
            .hardware_ops
            .slider_sync
            .audio_volume_holds
            .entry(target)
            .or_insert_with(|| AudioVolumeHold::new(value, fallback_pre_write, now));
        entry.target = value;
        entry.recorded_at = now;
        entry.record_percent(volume_to_percent(value));
    }

    fn drain_async_audio_volume_errors(&mut self) -> bool {
        let errors = self.host.take_audio_volume_errors();
        if errors.is_empty() {
            return false;
        }
        for (target, err) in errors {
            if !self.host.is_audio_volume_held(target) {
                self.clear_audio_volume_hold(target);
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
                if !host_held && hold.should_release(observed) {
                    return false;
                }
                write_audio_target_volume(next, target, hold.target);
                true
            });
    }
}
