// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use super::super::snapshot::{
    MIC_MONITOR_APP_NAME, MIC_MONITOR_NODE_NAME, PipeWireSnapshot, linear_to_dbfs, pcm_f32le_peak,
};

pub const MIC_MONITOR_SAMPLE_RATE: u32 = 16_000;
pub const MIC_MONITOR_CHANNELS: u32 = 1;
pub const MIC_MONITOR_FORMAT: &str = "f32";
pub const MIC_MONITOR_LATENCY: &str = "50ms";
pub const MIC_MONITOR_MEDIA_ROLE: &str = "Monitoring";
pub const MIC_MONITOR_UPDATE_INTERVAL: Duration = Duration::from_millis(50);

pub(in crate::pipewire) struct MicPeakDecoder {
    interval: Duration,
    rem: [u8; 4],
    rem_len: usize,
    window_peak: f32,
    last_emit: Option<Instant>,
}

impl MicPeakDecoder {
    pub(in crate::pipewire) const fn new(interval: Duration) -> Self {
        Self {
            interval,
            rem: [0; 4],
            rem_len: 0,
            window_peak: 0.0,
            last_emit: None,
        }
    }

    pub(in crate::pipewire) fn push(
        &mut self,
        mut chunk: &[u8],
        now: Instant,
    ) -> Option<(f32, f64)> {
        if self.rem_len > 0 {
            let need = 4 - self.rem_len;
            if chunk.len() < need {
                self.rem[self.rem_len..self.rem_len + chunk.len()].copy_from_slice(chunk);
                self.rem_len += chunk.len();
                return None;
            }
            self.rem[self.rem_len..4].copy_from_slice(&chunk[..need]);
            self.record_peak(pcm_f32le_peak(&self.rem));
            self.rem_len = 0;
            chunk = &chunk[need..];
        }

        let aligned_len = chunk.len() & !3;
        if aligned_len > 0 {
            self.record_peak(pcm_f32le_peak(&chunk[..aligned_len]));
        }
        let trailing = &chunk[aligned_len..];
        if !trailing.is_empty() {
            self.rem[..trailing.len()].copy_from_slice(trailing);
            self.rem_len = trailing.len();
        }

        let due = self
            .last_emit
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.interval);
        if !due {
            return None;
        }
        let peak = self.window_peak;
        self.window_peak = 0.0;
        self.last_emit = Some(now);
        Some((peak, linear_to_dbfs(f64::from(peak))))
    }

    fn record_peak(&mut self, peak: f32) {
        if peak.is_finite() && peak > self.window_peak {
            self.window_peak = peak.min(1.0);
        }
    }
}

pub(in crate::pipewire) fn build_pw_cat_args(target_selector: Option<&str>) -> Vec<String> {
    let props = format!(
        "{{ node.name = \"{MIC_MONITOR_NODE_NAME}\" application.name = \"{MIC_MONITOR_APP_NAME}\" node.description = \"Kylver microphone level monitor\" node.dont-reconnect = true }}"
    );
    let mut args = vec![
        "--record".to_owned(),
        "--raw".to_owned(),
        format!("--rate={MIC_MONITOR_SAMPLE_RATE}"),
        format!("--channels={MIC_MONITOR_CHANNELS}"),
        format!("--format={MIC_MONITOR_FORMAT}"),
        format!("--latency={MIC_MONITOR_LATENCY}"),
        "--media-category=Capture".to_owned(),
        format!("--media-role={MIC_MONITOR_MEDIA_ROLE}"),
        "--properties".to_owned(),
        props,
    ];
    if let Some(target) = target_selector.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(format!("--target={target}"));
    }
    args.push("-".to_owned());
    args
}

pub(in crate::pipewire) fn resolve_mic_monitor_target(
    snapshot: &PipeWireSnapshot,
    requested_source_id: Option<u32>,
) -> Option<(u32, String)> {
    let source = requested_source_id
        .and_then(|id| snapshot.sources.iter().find(|s| s.id == id))
        .or_else(|| snapshot.default_source())?;
    let selector = snapshot
        .routing
        .device_meta
        .get(&source.id)
        .and_then(|m| m.object_serial)
        .map(|serial| serial.to_string())
        .or_else(|| (!source.name.trim().is_empty()).then(|| source.name.clone()))
        .unwrap_or_else(|| source.id.to_string());
    Some((source.id, selector))
}
