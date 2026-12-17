// SPDX-License-Identifier: MIT

//! PipeWire / WirePlumber audio service for `kylver-shell`.
//!
//! Provides:
//! - Structured output sinks, input sources, and playback/record streams parsed from `pw-dump`
//!   and `pactl --format=json` (volume %, mute state, default device, active port & profile).
//! - Active playback stream discovery for MPRIS prioritization and normalized `-45..-15 dBFS`
//!   microphone peak level metering.
//! - Safe argument-array (`Command::new`) `wpctl` volume/mute/default sink & source controls
//!   with volume clamping (`0.0..=1.5`) and coalesced optimistic slider updates.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::ServiceError;
use crate::io_host::{ProcessRunResult, ProcessRunSpec, process_run};

const PW_DUMP_TIMEOUT_MS: u64 = 5_000;
const WPCTL_TIMEOUT_MS: u64 = 5_000;

mod dump;
mod pactl;
mod snapshot;
mod volume;

pub use dump::parse_pw_dump_audio;
pub use pactl::{parse_pactl_devices_json, parse_pactl_streams_json};
pub use snapshot::*;

/// Parses `pw-dump` JSON output into structured [`PipeWireNode`] entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pw_dump_json(raw: &str) -> Result<Vec<PipeWireNode>, ServiceError> {
    Ok(parse_pw_dump_audio(raw)?.nodes)
}

type ChangeCallback = Arc<dyn Fn(PipeWireSnapshot) + Send + Sync>;

struct PipeWireServiceInner {
    snapshot: RwLock<PipeWireSnapshot>,
    on_change: Mutex<Option<ChangeCallback>>,
    refresh_wake: Notify,
    pw_dump_program: String,
    wpctl_program: String,
    live: AtomicBool,
    pending_volumes: Mutex<HashMap<u32, f64>>,
    volume_holds: Mutex<HashMap<u32, (f64, Instant)>>,
    volume_writer_active: AtomicBool,
}

/// Reactive PipeWire / WirePlumber audio service.
#[derive(Clone)]
pub struct PipeWireService {
    inner: Arc<PipeWireServiceInner>,
}

impl PipeWireService {
    /// Creates an offline [`PipeWireService`] without invoking PipeWire tools.
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_programs("pw-dump", "wpctl")
    }

    /// Creates an offline [`PipeWireService`] pinned to custom `pw-dump` / `wpctl` binary paths
    /// (ideal for deterministic mock-script tests).
    #[must_use]
    pub fn offline_with_programs(
        pw_dump_program: impl Into<String>,
        wpctl_program: impl Into<String>,
    ) -> Self {
        Self {
            inner: Arc::new(PipeWireServiceInner {
                snapshot: RwLock::new(PipeWireSnapshot::default()),
                on_change: Mutex::new(None),
                refresh_wake: Notify::new(),
                pw_dump_program: pw_dump_program.into(),
                wpctl_program: wpctl_program.into(),
                live: AtomicBool::new(false),
                pending_volumes: Mutex::new(HashMap::new()),
                volume_holds: Mutex::new(HashMap::new()),
                volume_writer_active: AtomicBool::new(false),
            }),
        }
    }

    /// Returns `true` when the background PipeWire watcher has been started via [`Self::start`].
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.inner.live.load(Ordering::Acquire)
    }

    /// Returns a cloned copy of the latest [`PipeWireSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> PipeWireSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: PipeWireSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Updates the live microphone peak dBFS reading (normalized automatically over `-45..-15 dBFS`).
    pub fn update_mic_peak(
        &self,
        dbfs: f64,
        active: bool,
        node_id: Option<u32>,
        recorder_app: Option<String>,
    ) -> MicPeakSnapshot {
        let peak = MicPeakSnapshot {
            active,
            dbfs,
            normalized: if active { normalize_dbfs(dbfs) } else { 0.0 },
            node_id,
            recorder_app,
        };
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mic_peak = peak.clone();
        peak
    }

    fn apply_dump(&self, parsed: ParsedPwDump) -> (PipeWireSnapshot, bool) {
        let current_peak = self.snapshot().mic_peak;
        let mut next = build_snapshot_from_pw_dump(parsed, current_peak, true);
        self.preserve_active_volume_holds(&mut next);
        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        (next, changed)
    }

    /// Immediately queries `pw-dump`, updates the in-memory [`PipeWireSnapshot`], and notifies
    /// any registered `on_change` listener when the snapshot changes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `pw-dump` fails or outputs invalid JSON.
    pub async fn refresh_now(&self) -> Result<PipeWireSnapshot, ServiceError> {
        let parsed = query_pw_dump_audio(&self.inner.pw_dump_program).await?;
        let (next, changed) = self.apply_dump(parsed);
        if changed
            && let Some(cb) = self
                .inner
                .on_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        {
            cb(next.clone());
        }
        Ok(next)
    }

    /// Sets the default PipeWire output sink by node `id` via `wpctl set-default <id>` and
    /// immediately refreshes the snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_default_sink(&self, id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        run_wpctl(&self.inner.wpctl_program, &["set-default", &id.to_string()]).await?;
        self.refresh_after_mutation().await
    }

    /// Sets the default PipeWire input source by node `id` via `wpctl set-default <id>` and
    /// immediately refreshes the snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_default_source(&self, id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        run_wpctl(&self.inner.wpctl_program, &["set-default", &id.to_string()]).await?;
        self.refresh_after_mutation().await
    }

    /// Sets volume for `node_id` clamped to `0.0..=1.5` via `wpctl set-volume -l 1.5 <id> <vol>`
    /// and immediately refreshes the snapshot.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_volume(
        &self,
        node_id: u32,
        volume: f64,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        let clamped = clamp_volume(volume);
        let id_str = node_id.to_string();
        let vol_str = format!("{clamped:.4}");
        run_wpctl(
            &self.inner.wpctl_program,
            &["set-volume", "-l", "1.5", &id_str, &vol_str],
        )
        .await?;
        self.refresh_after_mutation().await
    }

    /// Sets mute state for `node_id` via `wpctl set-mute <id> <1|0>` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_muted(
        &self,
        node_id: u32,
        muted: bool,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        let id_str = node_id.to_string();
        let flag = if muted { "1" } else { "0" };
        run_wpctl(&self.inner.wpctl_program, &["set-mute", &id_str, flag]).await?;
        self.refresh_after_mutation().await
    }

    /// Toggles mute state for `node_id` via `wpctl set-mute <id> toggle` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn toggle_mute(&self, node_id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        let id_str = node_id.to_string();
        run_wpctl(&self.inner.wpctl_program, &["set-mute", &id_str, "toggle"]).await?;
        self.refresh_after_mutation().await
    }

    /// Sets volume for playback/record stream `id` clamped to `0.0..=1.5` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_stream_volume(
        &self,
        id: u32,
        volume: f64,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.set_volume(id, volume).await
    }

    /// Sets mute state for playback/record stream `id` and immediately refreshes.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `wpctl` fails.
    pub async fn set_stream_muted(
        &self,
        id: u32,
        muted: bool,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.set_muted(id, muted).await
    }

    async fn refresh_after_mutation(&self) -> Result<PipeWireSnapshot, ServiceError> {
        self.inner.refresh_wake.notify_one();
        match self.refresh_now().await {
            Ok(snap) => Ok(snap),
            Err(err) => {
                tracing::debug!(error = %err, "post-mutation pw-dump refresh failed; returning cached snapshot");
                Ok(self.snapshot())
            }
        }
    }

    /// Starts the async PipeWire node monitor on `rt`. Fails over gracefully to offline state when
    /// `pw-dump` / PipeWire is unavailable.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PipeWireSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        self.inner.live.store(true, Ordering::Release);
        let service = self.clone();
        let on_change: ChangeCallback = Arc::new(on_change);
        *self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));

        rt.spawn(async move {
            let mut poll_delay = Duration::from_secs(3);
            while running.load(Ordering::Acquire) {
                match query_pw_dump_audio(&service.inner.pw_dump_program).await {
                    Ok(parsed) => {
                        let (next, changed) = service.apply_dump(parsed);
                        if changed {
                            poll_delay = Duration::from_secs(3);
                            on_change(next);
                        } else {
                            poll_delay = (poll_delay * 2).min(Duration::from_secs(15));
                        }
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "PipeWire unavailable; backing off");
                        poll_delay = (poll_delay * 2).min(Duration::from_secs(30));
                    }
                }
                tokio::select! {
                    () = tokio::time::sleep(poll_delay) => {}
                    () = service.inner.refresh_wake.notified() => {
                        poll_delay = Duration::from_secs(3);
                    }
                }
            }
        })
    }
}

enum AudioTool {
    Dump,
    Control,
}

async fn run_audio_tool(
    tool: AudioTool,
    program: &str,
    args: &[&str],
) -> Result<ProcessRunResult, ServiceError> {
    let (name, timeout_ms) = match tool {
        AudioTool::Dump => ("pw-dump", PW_DUMP_TIMEOUT_MS),
        AudioTool::Control => ("wpctl", WPCTL_TIMEOUT_MS),
    };
    let res = process_run(ProcessRunSpec {
        program: program.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        stdin: None,
        timeout_ms: Some(timeout_ms),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out {
        return Err(ServiceError::Dbus(format!(
            "{name} timed out after {timeout_ms}ms"
        )));
    }
    Ok(res)
}

async fn query_pw_dump_audio(program: &str) -> Result<ParsedPwDump, ServiceError> {
    let res = run_audio_tool(AudioTool::Dump, program, &[]).await?;
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "pw-dump exited with {}",
            res.exit_code
        )));
    }
    parse_pw_dump_audio(&res.stdout)
}

async fn run_wpctl(program: &str, args: &[&str]) -> Result<(), ServiceError> {
    let res = run_audio_tool(AudioTool::Control, program, args).await?;
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "wpctl exited with {}: {}",
            res.exit_code,
            res.stderr.trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
