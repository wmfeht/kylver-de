// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::watch;

use crate::ServiceError;

use super::process::{
    POST_EXIT_PIPE_DRAIN_GRACE, POST_KILL_WAIT_GRACE, ProcessGroupGuard, kill_process_tree,
};

const CHUNK_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BoundedExitReason {
    Exited,
    TimedOut,
    DrainTimedOut,
    Overflowed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoundedProcessResult {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub reason: BoundedExitReason,
    pub elapsed_ms: u64,
}

pub(crate) struct BoundedProcessSpec {
    pub command: Command,
    pub timeout: Duration,
    pub max_output_bytes: usize,
    pub cancel: watch::Receiver<bool>,
}

struct PipeState {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    stdout_buf: Vec<u8>,
    stderr_buf: Vec<u8>,
    max_bytes: usize,
}

impl PipeState {
    fn new(child: &mut Child, max_bytes: usize) -> Self {
        Self {
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            stdout_buf: Vec::new(),
            stderr_buf: Vec::new(),
            max_bytes,
        }
    }

    fn total_bytes(&self) -> usize {
        self.stdout_buf.len().saturating_add(self.stderr_buf.len())
    }

    fn open(&self) -> bool {
        self.stdout.is_some() || self.stderr.is_some()
    }

    fn record_chunk(&mut self, is_stdout: bool, chunk: &[u8]) -> bool {
        let next = self.total_bytes().saturating_add(chunk.len());
        if next > self.max_bytes {
            return false;
        }
        let target = if is_stdout {
            &mut self.stdout_buf
        } else {
            &mut self.stderr_buf
        };
        target.extend_from_slice(chunk);
        true
    }

    fn handle_read(&mut self, is_stdout: bool, chunk: std::io::Result<&[u8]>) -> bool {
        match chunk {
            Ok(data) if !data.is_empty() => self.record_chunk(is_stdout, data),
            _ => {
                if is_stdout {
                    self.stdout = None;
                } else {
                    self.stderr = None;
                }
                true
            }
        }
    }
}

struct PumpState {
    exit_code: Option<i32>,
    exited: bool,
    reason: BoundedExitReason,
}

impl PumpState {
    fn new() -> Self {
        Self {
            exit_code: None,
            exited: false,
            reason: BoundedExitReason::Exited,
        }
    }

    fn on_exit(
        &mut self,
        status: std::io::Result<std::process::ExitStatus>,
        pg_guard: &mut ProcessGroupGuard,
    ) {
        self.exited = true;
        pg_guard.disarm();
        self.exit_code = status.ok().and_then(|s| s.code());
    }

    fn on_read(&mut self, pipes: &mut PipeState, is_stdout: bool, chunk: std::io::Result<&[u8]>) {
        if !pipes.handle_read(is_stdout, chunk) {
            self.reason = BoundedExitReason::Overflowed;
        }
    }

    fn on_deadline(&mut self) {
        self.reason = if self.exited {
            BoundedExitReason::DrainTimedOut
        } else {
            BoundedExitReason::TimedOut
        };
    }

    fn done(&self, pipes: &PipeState) -> bool {
        self.reason != BoundedExitReason::Exited || (self.exited && !pipes.open())
    }
}

struct PumpIo<'a> {
    child: &'a mut Child,
    pg_guard: &'a mut ProcessGroupGuard,
    pipes: &'a mut PipeState,
    cancel: &'a mut watch::Receiver<bool>,
}

async fn read_next(
    pipe: &mut Option<impl AsyncRead + Unpin>,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    match pipe.as_mut() {
        Some(stream) => stream.read(buf).await,
        None => std::future::pending().await,
    }
}

async fn kill_and_reap(child: &mut Child, pg_guard: &mut ProcessGroupGuard) {
    kill_process_tree(child);
    let _ = child.kill().await;
    let _ = tokio::time::timeout(POST_KILL_WAIT_GRACE, child.wait()).await;
    pg_guard.disarm();
}

fn elapsed_ms_since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn build_result(pump: PumpState, start: Instant, pipes: PipeState) -> BoundedProcessResult {
    let exited = pump.reason == BoundedExitReason::Exited;
    BoundedProcessResult {
        exit_code: exited.then_some(pump.exit_code).flatten(),
        stdout: if exited { pipes.stdout_buf } else { Vec::new() },
        stderr: if exited { pipes.stderr_buf } else { Vec::new() },
        reason: pump.reason,
        elapsed_ms: elapsed_ms_since(start),
    }
}

async fn wait_cancel(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    while cancel.changed().await.is_ok() {
        if *cancel.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn drive_pump(io: &mut PumpIo<'_>, timeout: Duration) -> PumpState {
    let mut pump = PumpState::new();
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut out_chunk = [0u8; CHUNK_BYTES];
    let mut err_chunk = [0u8; CHUNK_BYTES];

    while !pump.done(io.pipes) {
        tokio::select! {
            () = wait_cancel(io.cancel) => {
                pump.reason = BoundedExitReason::Cancelled;
            }
            () = &mut deadline => {
                pump.on_deadline();
                break;
            }
            status = io.child.wait(), if !pump.exited => {
                pump.on_exit(status, io.pg_guard);
                let drain_until = (tokio::time::Instant::now() + POST_EXIT_PIPE_DRAIN_GRACE)
                    .min(deadline.deadline());
                deadline.as_mut().reset(drain_until);
            }
            res = read_next(&mut io.pipes.stdout, &mut out_chunk), if io.pipes.stdout.is_some() => {
                pump.on_read(io.pipes, true, res.map(|n| &out_chunk[..n]));
            }
            res = read_next(&mut io.pipes.stderr, &mut err_chunk), if io.pipes.stderr.is_some() => {
                pump.on_read(io.pipes, false, res.map(|n| &err_chunk[..n]));
            }
        }
    }
    pump
}

pub(crate) async fn run_bounded_process(
    mut spec: BoundedProcessSpec,
) -> Result<BoundedProcessResult, ServiceError> {
    let start = Instant::now();
    if *spec.cancel.borrow() {
        return Ok(BoundedProcessResult {
            exit_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            reason: BoundedExitReason::Cancelled,
            elapsed_ms: elapsed_ms_since(start),
        });
    }

    let mut child = spec.command.spawn().map_err(ServiceError::Io)?;
    let mut pg_guard = ProcessGroupGuard::new(&child);
    let mut pipes = PipeState::new(&mut child, spec.max_output_bytes);
    let mut io = PumpIo {
        child: &mut child,
        pg_guard: &mut pg_guard,
        pipes: &mut pipes,
        cancel: &mut spec.cancel,
    };
    let pump = drive_pump(&mut io, spec.timeout).await;
    if pump.reason != BoundedExitReason::Exited {
        kill_and_reap(&mut child, &mut pg_guard).await;
    }
    Ok(build_result(pump, start, pipes))
}
