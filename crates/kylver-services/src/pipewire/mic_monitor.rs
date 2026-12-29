// SPDX-License-Identifier: MIT

use std::process::Stdio;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::PipeWireService;
use super::snapshot::{DBFS_SILENCE, MicPeakSnapshot, PipeWireSnapshot, normalize_dbfs};

mod pcm;
pub use pcm::{
    MIC_MONITOR_CHANNELS, MIC_MONITOR_FORMAT, MIC_MONITOR_LATENCY, MIC_MONITOR_MEDIA_ROLE,
    MIC_MONITOR_SAMPLE_RATE, MIC_MONITOR_UPDATE_INTERVAL,
};
#[cfg(test)]
pub(super) use pcm::{MicPeakDecoder, build_pw_cat_args, resolve_mic_monitor_target};
#[cfg(not(test))]
use pcm::{MicPeakDecoder, build_pw_cat_args, resolve_mic_monitor_target};

const MIC_MONITOR_READ_BUF_BYTES: usize = 2048;
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15);

#[derive(Default)]
struct MicMonitorState {
    active: bool,
    requested_source_id: Option<u32>,
    running_target: Option<u32>,
    generation: u64,
    task: Option<JoinHandle<()>>,
}

pub(super) struct MicMonitorController {
    pw_cat_program: RwLock<String>,
    runtime: Mutex<Option<tokio::runtime::Handle>>,
    wake: Notify,
    state: Mutex<MicMonitorState>,
}

impl Default for MicMonitorController {
    fn default() -> Self {
        Self::new("pw-cat")
    }
}

impl MicMonitorController {
    pub(super) fn new(program: impl Into<String>) -> Self {
        Self {
            pw_cat_program: RwLock::new(program.into()),
            runtime: Mutex::new(None),
            wake: Notify::new(),
            state: Mutex::new(MicMonitorState::default()),
        }
    }

    pub(super) fn stop(&self, abort_task: bool) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let was_active = state.active || state.running_target.is_some();
        state.active = false;
        state.requested_source_id = None;
        state.running_target = None;
        state.generation = state.generation.wrapping_add(1);
        let task = if abort_task { state.task.take() } else { None };
        drop(state);
        self.wake.notify_waiters();
        if let Some(handle) = task {
            handle.abort();
        }
        was_active
    }
    pub(super) fn try_finish_task(&self) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.active {
            return false;
        }
        state.running_target = None;
        state.task = None;
        true
    }
}

impl Drop for MicMonitorController {
    fn drop(&mut self) {
        let _ = self.stop(true);
    }
}

enum ReadOutcome {
    Stop,
    Retarget,
    Disconnected { saw_audio: bool },
}

impl PipeWireService {
    #[must_use]
    pub fn is_mic_monitor_active(&self) -> bool {
        self.inner
            .mic_monitor
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
    }

    pub fn set_mic_monitor(&self, active: bool, source_id: Option<u32>) {
        if !active {
            self.stop_mic_monitor();
            return;
        }
        let rt = self
            .inner
            .mic_monitor
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok());
        let Some(rt) = rt else {
            tracing::debug!("skipping mic monitor start without an active tokio runtime");
            return;
        };
        self.set_mic_monitor_with_runtime(&rt, true, source_id);
    }

    pub fn set_mic_monitor_with_runtime(
        &self,
        rt: &tokio::runtime::Handle,
        active: bool,
        source_id: Option<u32>,
    ) {
        if !active {
            self.stop_mic_monitor();
            return;
        }
        self.set_runtime_handle(rt);
        let mut spawn_needed = false;
        {
            let mut state = self
                .inner
                .mic_monitor
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = !state.active || state.requested_source_id != source_id;
            state.active = true;
            state.requested_source_id = source_id;
            if changed {
                state.generation = state.generation.wrapping_add(1);
            }
            if state.task.as_ref().is_none_or(JoinHandle::is_finished) {
                spawn_needed = true;
                let service = self.clone();
                state.task = Some(rt.spawn(async move {
                    run_mic_monitor_loop(service).await;
                }));
            }
        }
        if !spawn_needed {
            self.inner.mic_monitor.wake.notify_waiters();
        }
    }

    pub(super) fn set_runtime_handle(&self, rt: &tokio::runtime::Handle) {
        *self
            .inner
            .mic_monitor
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());
    }

    pub(super) fn stop_mic_monitor(&self) {
        if self.inner.mic_monitor.stop(false) {
            self.clear_mic_monitor_peak();
        }
    }

    #[cfg(test)]
    pub(super) fn set_pw_cat_program(&self, program: impl Into<String>) {
        *self
            .inner
            .mic_monitor
            .pw_cat_program
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = program.into();
    }

    fn clear_mic_monitor_peak(&self) {
        let mut snap = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = snap.nodes.iter().find(|n| n.is_recording_mic) {
            snap.mic_peak = MicPeakSnapshot {
                active: true,
                dbfs: DBFS_SILENCE,
                normalized: 0.0,
                node_id: Some(rec.id),
                recorder_app: rec.app_name.clone(),
            };
        } else {
            snap.mic_peak = MicPeakSnapshot::default();
        }
    }

    fn apply_mic_monitor_sample(&self, target_id: u32, dbfs: f64) {
        let still_valid = {
            let state = self
                .inner
                .mic_monitor
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.active && state.running_target == Some(target_id)
        };
        if !still_valid {
            return;
        }
        let mut snap = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next_norm = normalize_dbfs(dbfs);
        let same = snap.mic_peak.active
            && snap.mic_peak.node_id == Some(target_id)
            && (snap.mic_peak.dbfs - dbfs).abs() < 1e-3
            && (snap.mic_peak.normalized - next_norm).abs() < 1e-4;
        if same {
            return;
        }
        let recorder_app = snap
            .nodes
            .iter()
            .find(|n| n.is_recording_mic)
            .and_then(|n| n.app_name.clone());
        snap.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs,
            normalized: next_norm,
            node_id: Some(target_id),
            recorder_app,
        };
    }

    fn set_running_mic_target(&self, target_id: Option<u32>) {
        let mut state = self
            .inner
            .mic_monitor
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.running_target = target_id;
    }

    fn mic_monitor_control(&self) -> (bool, u64, Option<u32>) {
        let state = self
            .inner
            .mic_monitor
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.active, state.generation, state.requested_source_id)
    }

    pub(super) fn preserve_mic_monitor_peak(&self, snap: &mut PipeWireSnapshot) {
        let (active, running_target, requested) = {
            let state = self
                .inner
                .mic_monitor
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.active,
                state.running_target,
                state.requested_source_id,
            )
        };
        if !active {
            return;
        }
        let resolved = resolve_mic_monitor_target(snap, requested);
        let resolved_id = resolved.as_ref().map(|(id, _)| *id);
        if resolved_id != running_target {
            let mut state = self
                .inner
                .mic_monitor
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.generation = state.generation.wrapping_add(1);
            drop(state);
            self.inner.mic_monitor.wake.notify_waiters();
        }
        let Some(target_id) = resolved_id.filter(|id| running_target == Some(*id)) else {
            return;
        };
        let current = self.snapshot().mic_peak;
        let dbfs = if current.active && current.node_id == Some(target_id) {
            current.dbfs
        } else {
            DBFS_SILENCE
        };
        let recorder_app = snap
            .nodes
            .iter()
            .find(|n| n.is_recording_mic)
            .and_then(|n| n.app_name.clone());
        snap.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs,
            normalized: normalize_dbfs(dbfs),
            node_id: Some(target_id),
            recorder_app,
        };
    }

    fn pw_cat_program(&self) -> String {
        self.inner
            .mic_monitor
            .pw_cat_program
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

enum LoopStep {
    Continue,
    Exit,
}

async fn finish_mic_monitor_if_stopped(service: &PipeWireService) -> LoopStep {
    if service.inner.mic_monitor.try_finish_task() {
        service.clear_mic_monitor_peak();
        LoopStep::Exit
    } else {
        LoopStep::Continue
    }
}

async fn handle_session_outcome(
    service: &PipeWireService,
    outcome: ReadOutcome,
    retry_delay: &mut Duration,
) -> LoopStep {
    match outcome {
        ReadOutcome::Stop => finish_mic_monitor_if_stopped(service).await,
        ReadOutcome::Retarget => {
            *retry_delay = INITIAL_RETRY_DELAY;
            LoopStep::Continue
        }
        ReadOutcome::Disconnected { saw_audio } => {
            service.set_running_mic_target(None);
            service.clear_mic_monitor_peak();
            if saw_audio {
                *retry_delay = INITIAL_RETRY_DELAY;
            }
            let woken = wait_retry_or_wake(service, *retry_delay).await;
            *retry_delay = if woken {
                INITIAL_RETRY_DELAY
            } else {
                (*retry_delay * 2).min(MAX_RETRY_DELAY)
            };
            LoopStep::Continue
        }
    }
}

async fn run_mic_monitor_loop(service: PipeWireService) {
    let mut retry_delay = INITIAL_RETRY_DELAY;
    loop {
        let notified = service.inner.mic_monitor.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let (active, generation, requested) = service.mic_monitor_control();
        if !active {
            if matches!(
                finish_mic_monitor_if_stopped(&service).await,
                LoopStep::Exit
            ) {
                return;
            }
            continue;
        }
        let Some((target_id, selector)) =
            resolve_mic_monitor_target(&service.snapshot(), requested)
        else {
            service.set_running_mic_target(None);
            service.clear_mic_monitor_peak();
            notified.await;
            continue;
        };

        service.set_running_mic_target(Some(target_id));
        let outcome = run_mic_monitor_session(&service, target_id, &selector, generation).await;
        if matches!(
            handle_session_outcome(&service, outcome, &mut retry_delay).await,
            LoopStep::Exit
        ) {
            return;
        }
    }
}

async fn wait_retry_or_wake(service: &PipeWireService, delay: Duration) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = service.inner.mic_monitor.wake.notified() => true,
    }
}

fn spawn_pw_cat(program: &str, selector: &str) -> Result<Child, std::io::Error> {
    Command::new(program)
        .args(build_pw_cat_args(Some(selector)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

fn session_control_outcome(service: &PipeWireService, generation: u64) -> Option<ReadOutcome> {
    let (active, cur_gen, _) = service.mic_monitor_control();
    if !active {
        Some(ReadOutcome::Stop)
    } else if cur_gen != generation {
        Some(ReadOutcome::Retarget)
    } else {
        None
    }
}

async fn stream_mic_samples(
    service: &PipeWireService,
    stdout: &mut tokio::process::ChildStdout,
    target_id: u32,
    generation: u64,
) -> ReadOutcome {
    let mut decoder = MicPeakDecoder::new(MIC_MONITOR_UPDATE_INTERVAL);
    let mut buf = [0_u8; MIC_MONITOR_READ_BUF_BYTES];
    let mut saw_audio = false;

    loop {
        if let Some(outcome) = session_control_outcome(service, generation) {
            return outcome;
        }
        let read_res = tokio::select! {
            () = service.inner.mic_monitor.wake.notified() => {
                if let Some(outcome) = session_control_outcome(service, generation) {
                    return outcome;
                }
                continue;
            }
            res = stdout.read(&mut buf) => res,
        };
        match read_res {
            Ok(0) => return ReadOutcome::Disconnected { saw_audio },
            Ok(n) => {
                saw_audio = true;
                if let Some((_peak, dbfs)) = decoder.push(&buf[..n], Instant::now()) {
                    service.apply_mic_monitor_sample(target_id, dbfs);
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "pw-cat mic monitor read failed");
                return ReadOutcome::Disconnected { saw_audio };
            }
        }
    }
}

async fn run_mic_monitor_session(
    service: &PipeWireService,
    target_id: u32,
    selector: &str,
    generation: u64,
) -> ReadOutcome {
    let program = service.pw_cat_program();
    let mut child = match spawn_pw_cat(&program, selector) {
        Ok(child) => child,
        Err(err) => {
            tracing::debug!(error = %err, program, "pw-cat mic monitor unavailable");
            return ReadOutcome::Disconnected { saw_audio: false };
        }
    };
    let Some(mut stdout) = child.stdout.take() else {
        reap_child(&mut child).await;
        return ReadOutcome::Disconnected { saw_audio: false };
    };

    let outcome = stream_mic_samples(service, &mut stdout, target_id, generation).await;
    reap_child(&mut child).await;
    outcome
}

async fn reap_child(child: &mut Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}
