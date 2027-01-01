// SPDX-License-Identifier: MIT

use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, RwLock};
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

pub const MIC_MONITOR_LEASE_TTL: Duration = Duration::from_secs(4);
const MIC_MONITOR_READ_BUF_BYTES: usize = 2048;
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15);

struct MicMonitorState {
    active: bool,
    requested_source_id: Option<u32>,
    running_target: Option<u32>,
    generation: u64,
    lease_deadline: Option<Instant>,
    lease_ttl: Duration,
    task: Option<JoinHandle<()>>,
}

impl Default for MicMonitorState {
    fn default() -> Self {
        Self {
            active: false,
            requested_source_id: None,
            running_target: None,
            generation: 0,
            lease_deadline: None,
            lease_ttl: MIC_MONITOR_LEASE_TTL,
            task: None,
        }
    }
}

impl MicMonitorState {
    fn lease_expired(&self, now: Instant) -> bool {
        self.lease_deadline.is_some_and(|deadline| now >= deadline)
    }

    fn can_begin_target(&self, generation: u64, now: Instant) -> bool {
        self.active && self.generation == generation && !self.lease_expired(now)
    }

    fn deactivate(&mut self) -> bool {
        let was_active = self.active || self.running_target.is_some();
        self.active = false;
        self.requested_source_id = None;
        self.running_target = None;
        self.lease_deadline = None;
        self.generation = self.generation.wrapping_add(1);
        was_active
    }
}

pub(super) struct MicMonitorController {
    pw_cat_program: RwLock<String>,
    runtime: Mutex<Option<tokio::runtime::Handle>>,
    wake: Notify,
    // Lock ordering invariant: always lock `state` before `PipeWireServiceInner::snapshot`.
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

    fn lock_state(&self) -> MutexGuard<'_, MicMonitorState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn stop(&self, abort_task: bool) -> bool {
        let mut state = self.lock_state();
        let was_active = state.deactivate();
        let task = if abort_task { state.task.take() } else { None };
        drop(state);
        self.wake.notify_waiters();
        if let Some(handle) = task {
            handle.abort();
        }
        was_active
    }

    pub(super) fn try_finish_task(&self) -> bool {
        let mut state = self.lock_state();
        if state.active {
            return false;
        }
        state.running_target = None;
        state.lease_deadline = None;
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

enum LoopStep {
    Continue,
    Exit,
}

fn recorder_app_for_source(snap: &PipeWireSnapshot, target_id: u32) -> Option<String> {
    snap.nodes
        .iter()
        .find(|n| {
            n.is_recording_mic && snap.stream_route(n.id).direct_device_id() == Some(target_id)
        })
        .and_then(|n| n.app_name.clone())
}

fn reset_snapshot_mic_peak(snap: &mut PipeWireSnapshot) {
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

fn write_active_peak(snap: &mut PipeWireSnapshot, target_id: u32, dbfs: f64) {
    let next_norm = normalize_dbfs(dbfs);
    let same = snap.mic_peak.active
        && snap.mic_peak.node_id == Some(target_id)
        && (snap.mic_peak.dbfs - dbfs).abs() < 1e-3
        && (snap.mic_peak.normalized - next_norm).abs() < 1e-4;
    if same {
        return;
    }
    let recorder_app = recorder_app_for_source(snap, target_id);
    snap.mic_peak = MicPeakSnapshot {
        active: true,
        dbfs,
        normalized: next_norm,
        node_id: Some(target_id),
        recorder_app,
    };
}

impl PipeWireService {
    #[must_use]
    pub fn is_mic_monitor_active(&self) -> bool {
        self.inner.mic_monitor.lock_state().active
    }

    pub fn refresh_mic_monitor_lease(&self) {
        let mut state = self.inner.mic_monitor.lock_state();
        if state.active {
            state.lease_deadline = Some(Instant::now() + state.lease_ttl);
        }
    }

    #[cfg(test)]
    pub(super) fn set_mic_monitor_lease_ttl(&self, ttl: Duration) {
        let mut state = self.inner.mic_monitor.lock_state();
        state.lease_ttl = ttl;
        if state.active {
            state.lease_deadline = Some(Instant::now() + ttl);
        }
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
            let mut state = self.inner.mic_monitor.lock_state();
            let changed = !state.active || state.requested_source_id != source_id;
            state.active = true;
            state.requested_source_id = source_id;
            state.lease_deadline = Some(Instant::now() + state.lease_ttl);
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
            self.clear_mic_monitor_peak_if_stopped();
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

    #[cfg(test)]
    pub(super) fn configure_mic_monitor_for_test(&self, source_id: Option<u32>) -> u64 {
        let mut state = self.inner.mic_monitor.lock_state();
        state.active = true;
        state.requested_source_id = source_id;
        state.running_target = None;
        state.lease_deadline = Some(Instant::now() + state.lease_ttl);
        state.generation = state.generation.wrapping_add(1);
        state.generation
    }

    fn clear_mic_monitor_peak_if_stopped(&self) {
        let state = self.inner.mic_monitor.lock_state();
        if state.active {
            return;
        }
        let mut snap = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset_snapshot_mic_peak(&mut snap);
    }

    fn clear_mic_monitor_peak_if_running(&self, target_id: Option<u32>) {
        let mut state = self.inner.mic_monitor.lock_state();
        state.running_target = target_id;
        let mut snap = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset_snapshot_mic_peak(&mut snap);
    }

    fn apply_mic_monitor_sample(&self, target_id: u32, dbfs: f64) {
        let mut state = self.inner.mic_monitor.lock_state();
        if !state.active || state.running_target != Some(target_id) {
            return;
        }
        if state.lease_expired(Instant::now()) {
            state.deactivate();
            let mut snap = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reset_snapshot_mic_peak(&mut snap);
            return;
        }
        let mut snap = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_active_peak(&mut snap, target_id, dbfs);
    }

    pub(super) fn begin_mic_target(&self, generation: u64, target_id: u32) -> bool {
        let mut state = self.inner.mic_monitor.lock_state();
        if !state.can_begin_target(generation, Instant::now()) {
            return false;
        }
        state.running_target = Some(target_id);
        true
    }

    pub(super) fn mic_monitor_control(&self) -> (bool, u64, Option<u32>, Option<Instant>) {
        let mut state = self.inner.mic_monitor.lock_state();
        if state.active && state.lease_expired(Instant::now()) {
            state.deactivate();
            let mut snap = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reset_snapshot_mic_peak(&mut snap);
        }
        (
            state.active,
            state.generation,
            state.requested_source_id,
            state.lease_deadline,
        )
    }

    pub(super) fn preserve_mic_monitor_peak(&self, snap: &mut PipeWireSnapshot) {
        let (should_wake, preserve_target, current_peak) = {
            let mut state = self.inner.mic_monitor.lock_state();
            if !state.active || state.lease_expired(Instant::now()) {
                return;
            }
            let resolved_id =
                resolve_mic_monitor_target(snap, state.requested_source_id).map(|(id, _)| id);
            let should_wake = state.running_target.is_some() && resolved_id != state.running_target;
            if should_wake {
                state.generation = state.generation.wrapping_add(1);
            }
            let preserve_target = resolved_id.filter(|id| state.running_target == Some(*id));
            let current_peak = self.snapshot().mic_peak;
            (should_wake, preserve_target, current_peak)
        };
        if should_wake {
            self.inner.mic_monitor.wake.notify_waiters();
        }
        let Some(target_id) = preserve_target else {
            return;
        };
        let dbfs = if current_peak.active && current_peak.node_id == Some(target_id) {
            current_peak.dbfs
        } else {
            DBFS_SILENCE
        };
        snap.mic_peak = MicPeakSnapshot {
            active: true,
            dbfs,
            normalized: normalize_dbfs(dbfs),
            node_id: Some(target_id),
            recorder_app: recorder_app_for_source(snap, target_id),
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

async fn finish_mic_monitor_if_stopped(service: &PipeWireService) -> LoopStep {
    if service.inner.mic_monitor.try_finish_task() {
        service.clear_mic_monitor_peak_if_stopped();
        LoopStep::Exit
    } else {
        LoopStep::Continue
    }
}

async fn sleep_until_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
        None => std::future::pending::<()>().await,
    }
}

async fn wait_for_target_or_wake(
    deadline: Option<Instant>,
    notified: std::pin::Pin<&mut tokio::sync::futures::Notified<'_>>,
) {
    tokio::select! {
        () = notified => {}
        () = sleep_until_deadline(deadline) => {}
    }
}

async fn handle_session_outcome(
    service: &PipeWireService,
    outcome: ReadOutcome,
    retry_delay: &mut Duration,
    deadline: Option<Instant>,
) -> LoopStep {
    match outcome {
        ReadOutcome::Stop => finish_mic_monitor_if_stopped(service).await,
        ReadOutcome::Retarget => {
            *retry_delay = INITIAL_RETRY_DELAY;
            LoopStep::Continue
        }
        ReadOutcome::Disconnected { saw_audio } => {
            service.clear_mic_monitor_peak_if_running(None);
            if saw_audio {
                *retry_delay = INITIAL_RETRY_DELAY;
            }
            let woken = wait_retry_or_wake(service, *retry_delay, deadline).await;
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

        let (active, generation, requested, deadline) = service.mic_monitor_control();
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
            service.clear_mic_monitor_peak_if_running(None);
            wait_for_target_or_wake(deadline, notified).await;
            continue;
        };
        if !service.begin_mic_target(generation, target_id) {
            continue;
        }

        let outcome = run_mic_monitor_session(&service, target_id, &selector, generation).await;
        if matches!(
            handle_session_outcome(&service, outcome, &mut retry_delay, deadline).await,
            LoopStep::Exit
        ) {
            return;
        }
    }
}

async fn wait_retry_or_wake(
    service: &PipeWireService,
    delay: Duration,
    deadline: Option<Instant>,
) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = sleep_until_deadline(deadline) => true,
        () = service.inner.mic_monitor.wake.notified() => true,
    }
}

fn spawn_pw_cat(program: &str, selector: &str) -> Result<Child, std::io::Error> {
    let mut cmd = Command::new(program);
    cmd.args(build_pw_cat_args(Some(selector)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::parent_death::configure_parent_death_signal(cmd.as_std_mut());
    cmd.spawn()
}

fn check_session_control(
    service: &PipeWireService,
    generation: u64,
) -> Result<Option<Instant>, ReadOutcome> {
    let (active, cur_gen, _, deadline) = service.mic_monitor_control();
    if !active {
        Err(ReadOutcome::Stop)
    } else if cur_gen != generation {
        Err(ReadOutcome::Retarget)
    } else {
        Ok(deadline)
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
        let deadline = match check_session_control(service, generation) {
            Ok(deadline) => deadline,
            Err(outcome) => return outcome,
        };
        let read_res = tokio::select! {
            () = service.inner.mic_monitor.wake.notified() => continue,
            () = sleep_until_deadline(deadline) => continue,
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
