// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, Command};
use tokio::task::JoinHandle;

use super::dump::parse_pw_dump_audio_values;
use super::{ChangeCallback, ParsedPwDump, PipeWireService, query_pw_dump_audio};

const MONITOR_READ_BUF_BYTES: usize = 16 * 1024;
const MAX_MONITOR_BUFFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_MONITOR_STDERR_BYTES: usize = 4 * 1024;
const STDERR_WAIT_TIMEOUT: Duration = Duration::from_millis(250);
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(3);
const MAX_CONNECTED_POLL_DELAY: Duration = Duration::from_secs(15);
const MAX_DISCONNECTED_RETRY_DELAY: Duration = Duration::from_secs(30);
const TRACKED_INTERFACE_TYPES: &[&str] = &[
    "PipeWire:Interface:Node",
    "PipeWire:Interface:Client",
    "PipeWire:Interface:Metadata",
    "PipeWire:Interface:Device",
    "PipeWire:Interface:Link",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MonitorExit {
    Stopped,
    FallbackPoll,
    Disconnected { saw_batch: bool },
}

pub(super) struct JsonArrayStreamParser {
    buf: Vec<u8>,
    scan_pos: usize,
    depth: usize,
    in_string: bool,
    escape: bool,
    array_start: Option<usize>,
}

impl JsonArrayStreamParser {
    pub(super) fn new() -> Self {
        Self {
            buf: Vec::new(),
            scan_pos: 0,
            depth: 0,
            in_string: false,
            escape: false,
            array_start: None,
        }
    }

    pub(super) fn push(&mut self, chunk: &[u8]) -> Result<Vec<Vec<Value>>, &'static str> {
        if self.buf.len().saturating_add(chunk.len()) > MAX_MONITOR_BUFFER_BYTES {
            self.reset();
            return Err("pw-dump monitor buffer exceeded limit");
        }
        self.buf.extend_from_slice(chunk);

        let mut batches = Vec::new();
        while self.scan_pos < self.buf.len() {
            let byte = self.buf[self.scan_pos];
            self.scan_pos += 1;
            if let Some(end) = self.advance_byte(byte, self.scan_pos - 1) {
                let start = self.array_start.take().unwrap_or(0);
                let parsed: Vec<Value> = serde_json::from_slice(&self.buf[start..=end])
                    .map_err(|_| "invalid JSON batch from pw-dump --monitor")?;
                batches.push(parsed);
                self.buf.drain(..=end);
                self.scan_pos = 0;
            }
        }

        if self.array_start.is_none() && self.scan_pos == self.buf.len() {
            self.buf.clear();
            self.scan_pos = 0;
        }
        Ok(batches)
    }

    fn advance_byte(&mut self, byte: u8, idx: usize) -> Option<usize> {
        if self.in_string {
            if self.escape {
                self.escape = false;
            } else if byte == b'\\' {
                self.escape = true;
            } else if byte == b'"' {
                self.in_string = false;
            }
            return None;
        }
        match byte {
            b'"' if self.depth > 0 => {
                self.in_string = true;
            }
            b'[' => {
                if self.depth == 0 {
                    self.array_start = Some(idx);
                }
                self.depth += 1;
            }
            b']' if self.depth > 0 => {
                self.depth -= 1;
                if self.depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
        None
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.scan_pos = 0;
        self.depth = 0;
        self.in_string = false;
        self.escape = false;
        self.array_start = None;
    }
}

#[derive(Default)]
pub(super) struct PwDumpAccumulator {
    objects: BTreeMap<u32, Value>,
}

impl PwDumpAccumulator {
    pub(super) fn apply_batch(&mut self, batch: Vec<Value>) -> bool {
        let mut changed = false;
        for entry in batch {
            let Some(id) = entry
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
            else {
                continue;
            };
            if entry.get("info").is_some_and(Value::is_null) {
                changed |= self.objects.remove(&id).is_some();
                continue;
            }
            match entry.get("type").and_then(Value::as_str) {
                Some(kind) if !TRACKED_INTERFACE_TYPES.contains(&kind) => {
                    changed |= self.objects.remove(&id).is_some();
                    continue;
                }
                None if !self.objects.contains_key(&id) => continue,
                _ => {}
            }
            let merged = merge_object(self.objects.get(&id), entry);
            if self.objects.get(&id) == Some(&merged) {
                continue;
            }
            self.objects.insert(id, merged);
            changed = true;
        }
        changed
    }

    pub(super) fn parse_audio(&self) -> ParsedPwDump {
        parse_pw_dump_audio_values(self.objects.values())
    }
}

fn merge_object(existing: Option<&Value>, next: Value) -> Value {
    let Some(prev) = existing else {
        return next;
    };
    let prev_type = prev.get("type").and_then(Value::as_str);
    let next_type = next.get("type").and_then(Value::as_str);
    if let (Some(pt), Some(nt)) = (prev_type, next_type)
        && pt != nt
    {
        return next;
    }
    let (Some(prev_obj), Value::Object(patch)) = (prev.as_object(), next) else {
        return Value::Null;
    };
    let mut merged = prev_obj.clone();
    merge_json_object(&mut merged, patch);
    Value::Object(merged)
}

fn merge_json_object(dst: &mut Map<String, Value>, patch: Map<String, Value>) {
    for (key, value) in patch {
        if value.is_null() {
            dst.remove(&key);
            continue;
        }
        match (dst.get_mut(&key), value) {
            (Some(Value::Object(dst_obj)), Value::Object(patch_obj)) => {
                merge_json_object(dst_obj, patch_obj);
            }
            (_, val) => {
                dst.insert(key, val);
            }
        }
    }
}

pub(super) async fn run_monitor_loop(
    service: &PipeWireService,
    running: &Arc<AtomicBool>,
    on_change: &ChangeCallback,
) {
    let mut retry_delay = INITIAL_RETRY_DELAY;
    let mut monitor_supported = true;

    while running.load(Ordering::Acquire) && service.inner.live.load(Ordering::Acquire) {
        if monitor_supported {
            match run_monitor_session(service, running, on_change).await {
                MonitorExit::Stopped => break,
                MonitorExit::FallbackPoll => {
                    monitor_supported = false;
                    retry_delay = INITIAL_RETRY_DELAY;
                }
                MonitorExit::Disconnected { saw_batch } => {
                    retry_delay = if saw_batch {
                        INITIAL_RETRY_DELAY
                    } else {
                        (retry_delay * 2).min(MAX_DISCONNECTED_RETRY_DELAY)
                    };
                }
            }
            if !running.load(Ordering::Acquire) || !service.inner.live.load(Ordering::Acquire) {
                break;
            }
            if wait_or_stop(service, retry_delay).await {
                break;
            }
            continue;
        }

        match query_pw_dump_audio(&service.inner.pw_dump_program).await {
            Ok(parsed) => {
                let (next, changed) = service.apply_dump(parsed);
                if changed {
                    retry_delay = INITIAL_RETRY_DELAY;
                    on_change(next);
                } else {
                    retry_delay = (retry_delay * 2).min(MAX_CONNECTED_POLL_DELAY);
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "PipeWire unavailable; backing off");
                retry_delay = (retry_delay * 2).min(MAX_DISCONNECTED_RETRY_DELAY);
            }
        }
        tokio::select! {
            stopped = wait_or_stop(service, retry_delay) => {
                if stopped {
                    break;
                }
            }
            () = service.inner.refresh_wake.notified() => {
                retry_delay = INITIAL_RETRY_DELAY;
            }
        }
    }
    service.inner.monitor_active.store(false, Ordering::Release);
}

async fn wait_or_stop(service: &PipeWireService, delay: Duration) -> bool {
    tokio::select! {
        () = tokio::time::sleep(delay) => false,
        () = service.inner.stop_wake.notified() => true,
    }
}

pub(super) async fn run_monitor_session(
    service: &PipeWireService,
    running: &Arc<AtomicBool>,
    on_change: &ChangeCallback,
) -> MonitorExit {
    let mut cmd = Command::new(&service.inner.pw_dump_program);
    cmd.args(["--monitor", "--no-colors"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::parent_death::configure_parent_death_signal(cmd.as_std_mut());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            tracing::debug!(error = %err, "pw-dump --monitor unavailable; falling back to polling");
            return MonitorExit::FallbackPoll;
        }
    };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return MonitorExit::FallbackPoll;
    };
    let mut stderr_task = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(read_bounded_stderr(stderr)));

    service.bump_generation();
    service.inner.monitor_active.store(true, Ordering::Release);
    let mut state = MonitorSessionState::default();
    let mut buf = vec![0_u8; MONITOR_READ_BUF_BYTES];

    let exit = loop {
        if !running.load(Ordering::Acquire) || !service.inner.live.load(Ordering::Acquire) {
            break MonitorExit::Stopped;
        }
        let read_res = tokio::select! {
            () = service.inner.stop_wake.notified() => break MonitorExit::Stopped,
            res = stdout.read(&mut buf) => res,
        };
        match read_res {
            Ok(0) => break classify_eof_exit(state.saw_batch, &mut child, &mut stderr_task).await,
            Ok(n) => {
                if let Some(exit) = state.apply_chunk(&buf[..n], service, on_change) {
                    break exit;
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "pw-dump --monitor read error");
                break MonitorExit::Disconnected {
                    saw_batch: state.saw_batch,
                };
            }
        }
    };

    service.inner.monitor_active.store(false, Ordering::Release);
    if let Some(task) = stderr_task.take() {
        task.abort();
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    exit
}

struct MonitorSessionState {
    parser: JsonArrayStreamParser,
    accumulator: PwDumpAccumulator,
    saw_batch: bool,
}

impl Default for MonitorSessionState {
    fn default() -> Self {
        Self {
            parser: JsonArrayStreamParser::new(),
            accumulator: PwDumpAccumulator::default(),
            saw_batch: false,
        }
    }
}

impl MonitorSessionState {
    fn apply_chunk(
        &mut self,
        chunk: &[u8],
        service: &PipeWireService,
        on_change: &ChangeCallback,
    ) -> Option<MonitorExit> {
        let batches = match self.parser.push(chunk) {
            Ok(batches) => batches,
            Err(err) => {
                tracing::debug!(error = err, "resetting pw-dump --monitor session");
                return Some(MonitorExit::Disconnected {
                    saw_batch: self.saw_batch,
                });
            }
        };
        for batch in batches {
            self.saw_batch = true;
            if self.accumulator.apply_batch(batch) {
                let (next, changed) = service.apply_dump(self.accumulator.parse_audio());
                if changed {
                    on_change(next);
                }
            }
        }
        None
    }
}

async fn read_bounded_stderr(mut stderr: ChildStderr) -> String {
    let mut collected = Vec::new();
    let mut chunk = [0_u8; 512];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = MAX_MONITOR_STDERR_BYTES.saturating_sub(collected.len());
                if room > 0 {
                    collected.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&collected).into_owned()
}

async fn classify_eof_exit(
    saw_batch: bool,
    child: &mut Child,
    stderr_task: &mut Option<JoinHandle<String>>,
) -> MonitorExit {
    if saw_batch {
        return MonitorExit::Disconnected { saw_batch: true };
    }
    let status = tokio::time::timeout(STDERR_WAIT_TIMEOUT, child.wait())
        .await
        .ok()
        .and_then(Result::ok);
    let stderr_text = match stderr_task.take() {
        Some(task) => tokio::time::timeout(STDERR_WAIT_TIMEOUT, task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    };
    if is_monitor_unsupported(&stderr_text) {
        tracing::debug!(stderr = %stderr_text.trim(), ?status, "pw-dump --monitor unsupported; falling back to polling");
        MonitorExit::FallbackPoll
    } else {
        tracing::debug!(stderr = %stderr_text.trim(), ?status, "pw-dump --monitor exited before initial batch; will retry");
        MonitorExit::Disconnected { saw_batch: false }
    }
}

pub(super) fn is_monitor_unsupported(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    [
        "unrecognized option",
        "unknown option",
        "invalid option",
        "no such option",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}
