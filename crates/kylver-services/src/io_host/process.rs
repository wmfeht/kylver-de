// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::process::{Child, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::ServiceError;

pub const DEFAULT_PROCESS_TIMEOUT_MS: u64 = 5_000;
pub const MAX_PROCESS_TIMEOUT_MS: u64 = 30_000;
const MAX_PROCESS_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub(super) const POST_EXIT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
pub(super) const POST_KILL_WAIT_GRACE: Duration = Duration::from_millis(500);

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

pub(super) struct ProcessGroupGuard {
    pgid: Option<i32>,
    armed: bool,
}

impl ProcessGroupGuard {
    pub(super) fn new(child: &tokio::process::Child) -> Self {
        Self {
            pgid: child.id().and_then(|id| i32::try_from(id).ok()),
            armed: true,
        }
    }

    pub(super) fn kill(&mut self) {
        if self.armed
            && let Some(raw_pid) = self.pgid
        {
            kill_process_group_id(raw_pid);
        }
        self.armed = false;
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunSpec {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub stdin: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRunResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessSpawnSpec {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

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

fn build_piped_command(spec: &ProcessRunSpec) -> Command {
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
        .env_remove("__GL_4718a5")
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    crate::parent_death::configure_parent_death_signal(cmd.as_std_mut());

    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }

    cmd
}

fn spawn_piped(spec: &ProcessRunSpec) -> std::io::Result<tokio::process::Child> {
    build_piped_command(spec).spawn()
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

pub(super) fn kill_process_tree(child: &tokio::process::Child) {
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

fn build_detached_command(spec: &ProcessSpawnSpec) -> std::process::Command {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .env_remove("__GL_4718a5");
    if let Some(cwd) = &spec.cwd
        && !cwd.trim().is_empty()
    {
        cmd.current_dir(cwd);
    }
    if !spec.env.is_empty() {
        cmd.envs(&spec.env);
    }
    cmd
}

pub fn process_spawn_detached(spec: &ProcessSpawnSpec) -> Result<u32, ServiceError> {
    let child = build_detached_command(spec).spawn()?;
    let pid = child.id();
    track_detached_child(child);
    Ok(pid)
}

pub async fn clipboard_copy(text: &str) -> Result<(), ServiceError> {
    run_clipboard("wl-copy", Vec::new(), Some(text.to_owned())).await?;
    Ok(())
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn io_host_commands_strip_nvidia_workaround_before_spec_env() {
        let piped = build_piped_command(&ProcessRunSpec {
            program: "true".to_owned(),
            args: Vec::new(),
            stdin: None,
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: None,
        });
        assert!(
            piped
                .as_std()
                .get_envs()
                .any(|(k, v)| k == OsStr::new("__GL_4718a5") && v.is_none()),
            "spawn_piped must strip inherited __GL_4718a5"
        );

        let detached = build_detached_command(&ProcessSpawnSpec {
            program: "true".to_owned(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        });
        assert!(
            detached
                .get_envs()
                .any(|(k, v)| k == OsStr::new("__GL_4718a5") && v.is_none()),
            "process_spawn_detached must strip inherited __GL_4718a5"
        );
    }
}
