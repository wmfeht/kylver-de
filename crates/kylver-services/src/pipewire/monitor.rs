// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::dump::parse_pw_dump_audio_values;
use super::{ChangeCallback, ParsedPwDump, PipeWireService, query_pw_dump_audio};

const MONITOR_READ_BUF_BYTES: usize = 16 * 1024;
const MAX_MONITOR_BUFFER_BYTES: usize = 16 * 1024 * 1024;
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(3);
const MAX_CONNECTED_POLL_DELAY: Duration = Duration::from_secs(15);
const MAX_DISCONNECTED_RETRY_DELAY: Duration = Duration::from_secs(30);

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
            if entry.get("type").is_none() && entry.get("info").is_some_and(Value::is_null) {
                changed |= self.objects.remove(&id).is_some();
                continue;
            }
            if entry.get("type").is_none() {
                continue;
            }
            let merged = merge_object(self.objects.get(&id), entry);
            self.objects.insert(id, merged);
            changed = true;
        }
        changed
    }

    pub(super) fn parse_audio(&self) -> ParsedPwDump {
        parse_pw_dump_audio_values(self.objects.values())
    }
}

fn merge_object(existing: Option<&Value>, mut next: Value) -> Value {
    let Some(prev) = existing else {
        return next;
    };
    let kind = next.get("type").and_then(Value::as_str);
    if kind == Some("PipeWire:Interface:Node") {
        let next_missing_params = next.get("info").and_then(|i| i.get("params")).is_none();
        if next_missing_params
            && let Some(prev_params) = prev.get("info").and_then(|i| i.get("params")).cloned()
            && let Some(info_obj) = next.get_mut("info").and_then(Value::as_object_mut)
        {
            info_obj.insert("params".to_owned(), prev_params);
        }
    } else if kind == Some("PipeWire:Interface:Metadata")
        && next.get("props").is_none()
        && let Some(prev_props) = prev.get("props").cloned()
        && let Some(obj) = next.as_object_mut()
    {
        obj.insert("props".to_owned(), prev_props);
    }
    next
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

async fn run_monitor_session(
    service: &PipeWireService,
    running: &Arc<AtomicBool>,
    on_change: &ChangeCallback,
) -> MonitorExit {
    let mut child = match Command::new(&service.inner.pw_dump_program)
        .args(["--monitor", "--no-colors"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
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

    service.inner.monitor_active.store(true, Ordering::Release);
    let mut parser = JsonArrayStreamParser::new();
    let mut accumulator = PwDumpAccumulator::default();
    let mut buf = vec![0_u8; MONITOR_READ_BUF_BYTES];
    let mut saw_batch = false;

    let exit = loop {
        if !running.load(Ordering::Acquire) || !service.inner.live.load(Ordering::Acquire) {
            break MonitorExit::Stopped;
        }
        tokio::select! {
            () = service.inner.stop_wake.notified() => {
                break MonitorExit::Stopped;
            }
            read_res = stdout.read(&mut buf) => {
                match read_res {
                    Ok(0) => {
                        break if saw_batch {
                            MonitorExit::Disconnected { saw_batch: true }
                        } else {
                            MonitorExit::FallbackPoll
                        };
                    }
                    Ok(n) => match parser.push(&buf[..n]) {
                        Ok(batches) => {
                            for batch in batches {
                                saw_batch = true;
                                if accumulator.apply_batch(batch) {
                                    let (next, changed) = service.apply_dump(accumulator.parse_audio());
                                    if changed {
                                        on_change(next);
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::debug!(error = err, "resetting pw-dump --monitor session");
                            break MonitorExit::Disconnected { saw_batch };
                        }
                    },
                    Err(err) => {
                        tracing::debug!(error = %err, "pw-dump --monitor read error");
                        break MonitorExit::Disconnected { saw_batch };
                    }
                }
            }
        }
    };

    service.inner.monitor_active.store(false, Ordering::Release);
    let _ = child.kill().await;
    let _ = child.wait().await;
    exit
}
