// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use tokio::sync::Notify;

use crate::ServiceError;
use crate::io_host::{ProcessRunResult, ProcessRunSpec, process_run};

const PW_DUMP_TIMEOUT_MS: u64 = 5_000;
const WPCTL_TIMEOUT_MS: u64 = 5_000;
const PW_METADATA_TIMEOUT_MS: u64 = 5_000;

mod dump;
pub use dump::DefaultOutputInfo;
mod mic_monitor;
mod monitor;
mod pactl;
mod preferences;
mod route_ops;
mod routing;
mod snapshot;
mod volume;

#[cfg(test)]
mod mic_monitor_tests;
#[cfg(test)]
mod private_tests;
#[cfg(test)]
mod routing_tests;

pub use dump::parse_pw_dump_audio;
pub use mic_monitor::{
    MIC_MONITOR_CHANNELS, MIC_MONITOR_FORMAT, MIC_MONITOR_LATENCY, MIC_MONITOR_MEDIA_ROLE,
    MIC_MONITOR_SAMPLE_RATE, MIC_MONITOR_UPDATE_INTERVAL,
};
pub use pactl::{parse_pactl_devices_json, parse_pactl_streams_json};
pub use preferences::{AudioRouteStore, DeviceTargetResolution, resolve_saved_device_target};
pub use routing::{
    AudioDeviceIdentity, AudioMoveErrorCode, AudioMoveOutcome, AudioMoveRequest, AudioMoveStatus,
    AudioObjectHandle, AudioRoutingCapabilities, AudioRoutingSnapshot, AudioStreamRouting,
    ObservedAudioLink, ObservedRoute, RememberRouteRequest, RememberRouteUpdate,
    SavedAudioDeviceTarget, SavedAudioRoute, SavedAudioRouteKey, ValidatedMovePlan,
    connected_apps_for_device, validate_move_request,
};
pub use snapshot::*;

pub fn parse_pw_dump_json(raw: &str) -> Result<Vec<PipeWireNode>, ServiceError> {
    Ok(parse_pw_dump_audio(raw)?.nodes)
}

#[derive(Clone, Copy)]
pub enum PipeWireChange {
    Default { sink: bool },
    Volume(f64),
    Muted(bool),
}

type ChangeCallback = Arc<dyn Fn(PipeWireSnapshot) + Send + Sync>;

struct PipeWireServiceInner {
    snapshot: RwLock<PipeWireSnapshot>,
    on_change: Mutex<Option<ChangeCallback>>,
    refresh_wake: Notify,
    stop_wake: Notify,
    pw_dump_program: String,
    wpctl_program: String,
    pw_metadata_program: String,
    live: AtomicBool,
    monitor_active: AtomicBool,
    generation: AtomicU64,
    pending_volumes: Mutex<HashMap<u32, f64>>,
    volume_holds: Mutex<HashMap<u32, (f64, Instant)>>,
    volume_writer_active: AtomicBool,
    route_store: Mutex<AudioRouteStore>,
    seen_moves: Mutex<route_ops::MoveRequestLedger>,
    evaluated_restore_streams: Mutex<HashSet<AudioObjectHandle>>,
    mic_monitor: mic_monitor::MicMonitorController,
}

#[derive(Clone)]
pub struct PipeWireService {
    inner: Arc<PipeWireServiceInner>,
}

impl PipeWireService {
    #[must_use]
    pub fn offline() -> Self {
        Self::offline_with_all_programs("pw-dump", "wpctl", "pw-metadata")
    }

    #[must_use]
    pub fn offline_with_programs(
        pw_dump_program: impl Into<String>,
        wpctl_program: impl Into<String>,
    ) -> Self {
        Self::offline_with_all_programs(pw_dump_program, wpctl_program, "pw-metadata")
    }

    #[must_use]
    pub fn offline_with_all_programs(
        pw_dump_program: impl Into<String>,
        wpctl_program: impl Into<String>,
        pw_metadata_program: impl Into<String>,
    ) -> Self {
        Self {
            inner: Arc::new(PipeWireServiceInner {
                snapshot: RwLock::new(PipeWireSnapshot::default()),
                on_change: Mutex::new(None),
                refresh_wake: Notify::new(),
                stop_wake: Notify::new(),
                pw_dump_program: pw_dump_program.into(),
                wpctl_program: wpctl_program.into(),
                pw_metadata_program: pw_metadata_program.into(),
                live: AtomicBool::new(false),
                monitor_active: AtomicBool::new(false),
                generation: AtomicU64::new(1),
                pending_volumes: Mutex::new(HashMap::new()),
                volume_holds: Mutex::new(HashMap::new()),
                volume_writer_active: AtomicBool::new(false),
                route_store: Mutex::new(AudioRouteStore::in_memory()),
                seen_moves: Mutex::new(route_ops::MoveRequestLedger::default()),
                evaluated_restore_streams: Mutex::new(HashSet::new()),
                mic_monitor: mic_monitor::MicMonitorController::default(),
            }),
        }
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    pub(super) fn bump_generation(&self) -> u64 {
        self.inner.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    #[must_use]
    pub fn is_live(&self) -> bool {
        self.inner.live.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn is_monitor_active(&self) -> bool {
        self.inner.monitor_active.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.inner.live.store(false, Ordering::Release);
        self.inner.monitor_active.store(false, Ordering::Release);
        self.stop_mic_monitor();
        self.inner.stop_wake.notify_waiters();
    }

    #[must_use]
    pub fn snapshot(&self) -> PipeWireSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_snapshot(&self, snapshot: PipeWireSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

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
        let next = self.enrich_snapshot(build_snapshot_from_pw_dump(parsed, current_peak, true));
        self.cache_snapshot(next)
    }

    fn enrich_snapshot(&self, mut snap: PipeWireSnapshot) -> PipeWireSnapshot {
        snap.routing.generation = self.generation();
        snap.routing.saved_routes = self.saved_routes();
        snap.routing.capabilities.remember_routes = true;
        snap.routing.capabilities.targeted_test_sound = true;
        self.preserve_mic_monitor_peak(&mut snap);
        snap
    }

    fn cache_snapshot(&self, mut next: PipeWireSnapshot) -> (PipeWireSnapshot, bool) {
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

    pub async fn refresh_now(&self) -> Result<PipeWireSnapshot, ServiceError> {
        let parsed = query_pw_dump_audio(&self.inner.pw_dump_program).await?;
        let next = self.enrich_snapshot(build_snapshot_from_pw_dump(
            parsed,
            self.snapshot().mic_peak,
            true,
        ));
        Ok(self.publish_snapshot(next))
    }

    pub async fn inspect_default_output_detail(&self) -> Option<DefaultOutputInfo> {
        // UI snapshots may hold optimistic slider values.
        let raw = query_pw_dump(&self.inner.pw_dump_program).await.ok()?;
        dump::inspect_default_output_detail(&raw)
    }

    #[cfg(debug_assertions)]
    pub async fn inspect_default_output(&self) -> Option<(bool, u32)> {
        let detail = self.inspect_default_output_detail().await?;
        Some((detail.muted, detail.volume_pct))
    }

    pub async fn refresh_setting(
        &self,
        node_id: u32,
        change: PipeWireChange,
    ) -> Result<(PipeWireSnapshot, bool), ServiceError> {
        let raw = query_pw_dump(&self.inner.pw_dump_program).await?;
        let (parsed, observed) = dump::parse_setting(&raw, node_id, change)?;
        let snapshot = self.enrich_snapshot(build_snapshot_from_pw_dump(
            parsed,
            self.snapshot().mic_peak,
            true,
        ));
        // Only the UI cache may include optimistic slider holds.
        self.publish_snapshot(snapshot.clone());
        Ok((snapshot, observed))
    }

    fn publish_snapshot(&self, observed: PipeWireSnapshot) -> PipeWireSnapshot {
        let (next, changed) = self.cache_snapshot(observed);
        if changed {
            let callback = self
                .inner
                .on_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(cb) = callback {
                cb(next.clone());
            }
        }
        next
    }

    pub async fn write_setting(
        &self,
        node_id: u32,
        change: PipeWireChange,
    ) -> Result<(), ServiceError> {
        let program = &self.inner.wpctl_program;
        let id = node_id.to_string();
        match change {
            PipeWireChange::Default { .. } => run_wpctl(program, &["set-default", &id]).await,
            PipeWireChange::Volume(volume) => {
                let value = format!("{:.4}", clamp_volume(volume));
                run_wpctl(program, &["set-volume", "-l", "1.5", &id, &value]).await
            }
            PipeWireChange::Muted(muted) => {
                let flag = if muted { "1" } else { "0" };
                run_wpctl(program, &["set-mute", &id, flag]).await
            }
        }
    }

    pub async fn set_default_sink(&self, id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        self.write_setting(id, PipeWireChange::Default { sink: true })
            .await?;
        self.refresh_after_mutation().await
    }

    pub async fn set_default_source(&self, id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        self.write_setting(id, PipeWireChange::Default { sink: false })
            .await?;
        self.refresh_after_mutation().await
    }

    pub async fn set_volume(
        &self,
        node_id: u32,
        volume: f64,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.write_setting(node_id, PipeWireChange::Volume(volume))
            .await?;
        self.refresh_after_mutation().await
    }

    pub async fn set_muted(
        &self,
        node_id: u32,
        muted: bool,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.write_setting(node_id, PipeWireChange::Muted(muted))
            .await?;
        self.refresh_after_mutation().await
    }

    pub async fn toggle_mute(&self, node_id: u32) -> Result<PipeWireSnapshot, ServiceError> {
        let id_str = node_id.to_string();
        run_wpctl(&self.inner.wpctl_program, &["set-mute", &id_str, "toggle"]).await?;
        self.refresh_after_mutation().await
    }

    pub async fn set_stream_volume(
        &self,
        id: u32,
        volume: f64,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.set_volume(id, volume).await
    }

    pub async fn set_stream_muted(
        &self,
        id: u32,
        muted: bool,
    ) -> Result<PipeWireSnapshot, ServiceError> {
        self.set_muted(id, muted).await
    }

    async fn refresh_after_mutation(&self) -> Result<PipeWireSnapshot, ServiceError> {
        if !self.inner.monitor_active.load(Ordering::Acquire) {
            self.inner.refresh_wake.notify_one();
        }
        match self.refresh_now().await {
            Ok(snap) => Ok(snap),
            Err(err) => {
                tracing::debug!(error = %err, "post-mutation pw-dump refresh failed; returning cached snapshot");
                Ok(self.snapshot())
            }
        }
    }

    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PipeWireSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        self.inner.live.store(true, Ordering::Release);
        self.set_runtime_handle(rt);
        let service = self.clone();
        let on_change: ChangeCallback = Arc::new(on_change);
        *self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));

        rt.spawn(async move {
            monitor::run_monitor_loop(&service, &running, &on_change).await;
        })
    }
}

enum AudioTool {
    Dump,
    Control,
    Metadata,
}

async fn run_audio_tool(
    tool: AudioTool,
    program: &str,
    args: &[&str],
) -> Result<ProcessRunResult, ServiceError> {
    let (name, timeout_ms) = match tool {
        AudioTool::Dump => ("pw-dump", PW_DUMP_TIMEOUT_MS),
        AudioTool::Control => ("wpctl", WPCTL_TIMEOUT_MS),
        AudioTool::Metadata => ("pw-metadata", PW_METADATA_TIMEOUT_MS),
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
    parse_pw_dump_audio(&query_pw_dump(program).await?)
}

async fn query_pw_dump(program: &str) -> Result<String, ServiceError> {
    let res = run_audio_tool(AudioTool::Dump, program, &[]).await?;
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "pw-dump exited with {}",
            res.exit_code
        )));
    }
    Ok(res.stdout)
}

async fn run_wpctl(program: &str, args: &[&str]) -> Result<(), ServiceError> {
    run_audio_tool_checked(AudioTool::Control, program, args).await
}

async fn run_audio_tool_checked(
    tool: AudioTool,
    program: &str,
    args: &[&str],
) -> Result<(), ServiceError> {
    let name = match tool {
        AudioTool::Dump => "pw-dump",
        AudioTool::Control => "wpctl",
        AudioTool::Metadata => "pw-metadata",
    };
    let res = run_audio_tool(tool, program, args).await?;
    if res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "{name} exited with {}: {}",
            res.exit_code,
            res.stderr.trim()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
