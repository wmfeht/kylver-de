// SPDX-License-Identifier: MIT

//! Bounded child processes, detached child tracking, and clipboard commands.

use std::collections::BTreeMap;
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::ServiceError;

/// Default timeout applied to [`process_run`] when `timeout_ms` is omitted (5 seconds).
pub const DEFAULT_PROCESS_TIMEOUT_MS: u64 = 5_000;
/// Maximum permitted timeout for [`process_run`] (30 seconds).
pub const MAX_PROCESS_TIMEOUT_MS: u64 = 30_000;
const MAX_PROCESS_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
const POST_EXIT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
const POST_KILL_WAIT_GRACE: Duration = Duration::from_millis(500);

/// Clamps an optional process timeout into `1ms..=MAX_PROCESS_TIMEOUT_MS`.
#[must_use]
pub(super) fn clamped_process_timeout(timeout_ms: Option<u64>) -> Duration {
    Duration::from_millis(
        timeout_ms
            .unwrap_or(DEFAULT_PROCESS_TIMEOUT_MS)
            .clamp(1, MAX_PROCESS_TIMEOUT_MS),
    )
}

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct ProcessGroupGuard {
    pgid: Option<i32>,
    armed: bool,
}

impl ProcessGroupGuard {
    fn new(child: &tokio::process::Child) -> Self {
        Self {
            pgid: child.id().and_then(|id| i32::try_from(id).ok()),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.armed
            && let Some(raw_pid) = self.pgid
        {
            kill_process_group_id(raw_pid);
        }
    }
}

/// Request specification for [`process_run`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunSpec {
    /// Executable program name or path (never invoked through a shell).
    pub program: String,
    /// Positional arguments passed directly to `program`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional UTF-8 stdin payload written to the child process.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Optional execution timeout in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional working directory for the child process.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional environment variable overrides.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Output returned by [`process_run`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunResult {
    /// Process exit status code (`-1` when killed by signal or timed out).
    pub exit_code: i32,
    /// Captured UTF-8 (lossy) standard output.
    pub stdout: String,
    /// Captured UTF-8 (lossy) standard error.
    pub stderr: String,
    /// `true` when the child exceeded `timeout_ms` and was terminated.
    pub timed_out: bool,
}

/// Request specification for [`process_spawn_detached`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnSpec {
    /// Executable program name or path.
    pub program: String,
    /// Positional arguments passed directly to `program`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Optional environment variable overrides.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Runs a child process asynchronously with optional `stdin` and `timeout_ms` and bounded stdout /
/// stderr capture.
///
/// # Errors
/// Returns [`ServiceError::Io`] if spawning or writing stdin fails.
pub async fn process_run(spec: ProcessRunSpec) -> Result<ProcessRunResult, ServiceError> {
    let mut child = spawn_piped(&spec)?;
    let mut pg_guard = ProcessGroupGuard::new(&child);
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    // Drain both pipes concurrently with stdin to avoid deadlocking on large payloads, and abort
    // all helper tasks if this future is dropped by an outer timeout.
    let stdout_task = tokio::spawn(capture_pipe(stdout_pipe));
    let stderr_task = tokio::spawn(capture_pipe(stderr_pipe));
    let _stdout_guard = AbortOnDrop(stdout_task.abort_handle());
    let _stderr_guard = AbortOnDrop(stderr_task.abort_handle());
    let stdin_task = write_input(&mut child, spec.stdin);
    let _stdin_guard = stdin_task
        .as_ref()
        .map(|task| AbortOnDrop(task.abort_handle()));
    let timeout = clamped_process_timeout(spec.timeout_ms);
    let status = wait_for_exit(&mut child, timeout).await?;
    pg_guard.disarm();
    let timed_out = status.is_none();
    if let Some(task) = stdin_task {
        if timed_out {
            task.abort();
        } else {
            let _ = tokio::time::timeout(POST_EXIT_PIPE_DRAIN_GRACE, task).await;
        }
    }

    let (stdout_bytes, stderr_bytes) = if timed_out {
        stdout_task.abort();
        stderr_task.abort();
        (Vec::new(), Vec::new())
    } else {
        let out_abort = stdout_task.abort_handle();
        let err_abort = stderr_task.abort_handle();
        let out = finish_capture(stdout_task, out_abort).await;
        let err = finish_capture(stderr_task, err_abort).await;
        (out, err)
    };

    Ok(ProcessRunResult {
        exit_code: status.and_then(|s| s.code()).unwrap_or(-1),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
    })
}

fn spawn_piped(spec: &ProcessRunSpec) -> std::io::Result<tokio::process::Child> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .env_remove("WAYLAND_SOCKET")
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }

    cmd.spawn()
}

async fn capture_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(pipe) = pipe {
        let mut limited = pipe.take(MAX_PROCESS_OUTPUT_BYTES as u64);
        let _ = limited.read_to_end(&mut buf).await;
    }
    buf
}

fn write_input(
    child: &mut tokio::process::Child,
    input: Option<String>,
) -> Option<tokio::task::JoinHandle<()>> {
    let input = input?;
    let mut stdin = child.stdin.take()?;
    Some(tokio::spawn(async move {
        let _ = stdin.write_all(input.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }))
}

async fn wait_for_exit(
    child: &mut tokio::process::Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status_res) => Ok(Some(status_res?)),
        Err(_) => {
            kill_process_tree(child);
            let _ = child.kill().await;
            let _ = tokio::time::timeout(POST_KILL_WAIT_GRACE, child.wait()).await;
            Ok(None)
        }
    }
}

#[cfg(unix)]
fn kill_process_group_id(raw_pid: i32) {
    if let Some(pgid) = rustix::process::Pid::from_raw(raw_pid) {
        let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
    }
}

#[cfg(not(unix))]
fn kill_process_group_id(_raw_pid: i32) {}

fn kill_process_tree(child: &tokio::process::Child) {
    if let Some(raw_pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
        kill_process_group_id(raw_pid);
    }
}

async fn finish_capture(
    task: tokio::task::JoinHandle<Vec<u8>>,
    abort: tokio::task::AbortHandle,
) -> Vec<u8> {
    match tokio::time::timeout(POST_EXIT_PIPE_DRAIN_GRACE, task).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            abort.abort();
            Vec::new()
        }
    }
}

static DETACHED_CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

/// Non-blockingly reaps any previously spawned detached child processes from
/// [`process_spawn_detached`] that have already exited, returning the number of reaped children.
pub fn reap_detached_children() -> usize {
    let mut guard = DETACHED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = guard.len();
    guard.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    before.saturating_sub(guard.len())
}

fn track_detached_child(child: Child) {
    let mut guard = DETACHED_CHILDREN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain_mut(|existing| matches!(existing.try_wait(), Ok(None)));
    guard.push(child);
}

/// Spawns a detached child process with null stdio, tracks it in the non-blocking child reaper
/// so short-lived processes never linger as zombies, and returns its OS PID.
///
/// # Errors
/// Returns [`ServiceError::Io`] if spawning fails.
pub fn process_spawn_detached(spec: &ProcessSpawnSpec) -> Result<u32, ServiceError> {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET");
    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }
    let child = cmd.spawn()?;
    let pid = child.id();
    track_detached_child(child);
    Ok(pid)
}

/// Copies `text` to the Wayland clipboard using `wl-copy` via stdin (never argv).
///
/// # Errors
/// Returns [`ServiceError`] if `wl-copy` fails or times out.
pub async fn clipboard_copy(text: &str) -> Result<(), ServiceError> {
    run_clipboard("wl-copy", Vec::new(), Some(text.to_owned())).await?;
    Ok(())
}

/// Reads the current Wayland clipboard text using `wl-paste --no-newline`.
///
/// # Errors
/// Returns [`ServiceError`] if `wl-paste` fails or times out.
pub async fn clipboard_read() -> Result<String, ServiceError> {
    run_clipboard("wl-paste", vec!["--no-newline".to_owned()], None).await
}

async fn run_clipboard(
    program: &str,
    args: Vec<String>,
    stdin: Option<String>,
) -> Result<String, ServiceError> {
    let res = process_run(ProcessRunSpec {
        program: program.to_owned(),
        args,
        stdin,
        timeout_ms: Some(3_000),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;
    if res.timed_out || res.exit_code != 0 {
        return Err(ServiceError::Dbus(format!(
            "{program} failed (code {}, timed_out={}): {}",
            res.exit_code,
            res.timed_out,
            res.stderr.trim()
        )));
    }
    Ok(res.stdout)
}
