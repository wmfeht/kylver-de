// SPDX-License-Identifier: MIT

//! Deadline-bound pipe I/O for clipboard snapshots and pastes.
use super::{MAX_PERSISTED_MIMES, SnapshotWorkerJob, enforce_snapshot_bounds, zero_bytes};
use smithay::reexports::rustix::{
    event::{PollFd, PollFlags, Timespec, poll as rustix_poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{Errno, read as rustix_read, write as rustix_write},
};
use std::{
    os::fd::OwnedFd,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// Poll slice used inside the single snapshot worker thread so generation cancellation and
/// compositor shutdown wake promptly.
const SNAPSHOT_POLL_SLICE: Duration = Duration::from_millis(10);

/// Maximum bytes read from a single pipe per poll slice so fast writers cannot starve peer pipes,
/// deadline checks, or generation cancellation.
const MAX_SNAPSHOT_READ_BYTES_PER_SLICE: usize = 64 * 1024;

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

/// Outcome of a bounded non-blocking write to a clipboard consumer pipe fd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardWriteOutcome {
    /// All payload bytes were written and the write end was closed cleanly.
    Completed {
        /// Total bytes written to the consumer pipe.
        bytes_written: usize,
    },
    /// Consumer closed the read end (`EPIPE` / `POLLERR` / `POLLHUP`) before completion.
    BrokenPipe,
    /// Consumer failed to drain the pipe before the write deadline expired.
    TimedOut,
    /// Another OS I/O error occurred (including failing to set `O_NONBLOCK` or `POLLNVAL`).
    IoError,
}

/// Writes `data` to `fd` using fail-closed non-blocking I/O (`O_NONBLOCK`) and `poll(2)` up to
/// `timeout`, guaranteeing a stalled, trickle, or broken paste consumer never blocks indefinitely.
#[must_use]
pub fn write_fd_nonblocking_bounded(
    data: &[u8],
    fd: OwnedFd,
    timeout: Duration,
) -> ClipboardWriteOutcome {
    let Ok(flags) = fcntl_getfl(&fd) else {
        return ClipboardWriteOutcome::IoError;
    };
    if fcntl_setfl(&fd, flags | OFlags::NONBLOCK).is_err() {
        return ClipboardWriteOutcome::IoError;
    }

    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    let mut offset = 0usize;

    while offset < data.len() {
        if Instant::now() >= deadline {
            return ClipboardWriteOutcome::TimedOut;
        }
        match write_chunk(&fd, &data[offset..], deadline) {
            Ok(written) => offset = offset.saturating_add(written),
            Err(outcome) => return outcome,
        }
    }

    ClipboardWriteOutcome::Completed {
        bytes_written: offset,
    }
}

fn write_chunk(
    fd: &OwnedFd,
    data: &[u8],
    deadline: Instant,
) -> Result<usize, ClipboardWriteOutcome> {
    match rustix_write(fd, data) {
        Ok(0) | Err(Errno::PIPE) => Err(ClipboardWriteOutcome::BrokenPipe),
        Ok(written) => Ok(written),
        Err(Errno::INTR) => Ok(0),
        Err(Errno::AGAIN) => wait_for_writer(fd, deadline).map(|()| 0),
        Err(_) => Err(ClipboardWriteOutcome::IoError),
    }
}

fn wait_for_writer(fd: &OwnedFd, deadline: Instant) -> Result<(), ClipboardWriteOutcome> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(ClipboardWriteOutcome::TimedOut);
    }
    let ts = duration_to_timespec(remaining);
    let mut poll_fds = [PollFd::new(fd, PollFlags::OUT)];
    match rustix_poll(&mut poll_fds, Some(&ts)) {
        Ok(0) => Err(ClipboardWriteOutcome::TimedOut),
        Ok(_) => writer_status(poll_fds[0].revents()),
        Err(Errno::INTR) => Ok(()),
        Err(_) => Err(ClipboardWriteOutcome::IoError),
    }
}

fn writer_status(revents: PollFlags) -> Result<(), ClipboardWriteOutcome> {
    if revents.contains(PollFlags::NVAL) {
        return Err(ClipboardWriteOutcome::IoError);
    }
    if revents.intersects(PollFlags::ERR | PollFlags::HUP) && !revents.contains(PollFlags::OUT) {
        return Err(ClipboardWriteOutcome::BrokenPipe);
    }
    Ok(())
}

pub(super) struct SnapshotControl<'a> {
    pub generation: u64,
    pub active_generation: &'a AtomicU64,
    pub shutdown: &'a AtomicBool,
}

impl SnapshotControl<'_> {
    pub fn cancelled(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
            || self.active_generation.load(Ordering::Acquire) != self.generation
    }
}

struct SnapshotReader<'a> {
    control: &'a SnapshotControl<'a>,
    deadline: Instant,
    max_mime_bytes: usize,
    max_total_bytes: usize,
    total: usize,
    scratch: [u8; 16 * 1024],
}

struct ActiveSnapshotPipe {
    mime: String,
    fd: Option<OwnedFd>,
    buf: Vec<u8>,
    done: bool,
    failed: bool,
}

impl ActiveSnapshotPipe {
    fn fail_and_zero(&mut self, total_buffered_bytes: &mut usize) {
        *total_buffered_bytes = total_buffered_bytes.saturating_sub(self.buf.len());
        zero_bytes(&mut self.buf);
        self.buf.clear();
        self.failed = true;
        self.fd = None;
    }

    fn complete(&self) -> bool {
        self.done && !self.failed && !self.buf.is_empty()
    }
}

impl SnapshotReader<'_> {
    fn read_slice(&mut self, entry: &mut ActiveSnapshotPipe, revents: PollFlags) {
        let mut slice_read = 0usize;
        while slice_read < MAX_SNAPSHOT_READ_BYTES_PER_SLICE {
            if self.control.cancelled() || Instant::now() >= self.deadline {
                break;
            }
            let Some(ref fd) = entry.fd else {
                break;
            };
            match rustix_read(fd, &mut self.scratch) {
                Ok(0) => {
                    entry.done = true;
                    entry.fd = None;
                    break;
                }
                Ok(n) => {
                    if !self.append(entry, n) {
                        break;
                    }
                    slice_read = slice_read.saturating_add(n);
                }
                Err(Errno::INTR) => continue,
                Err(err) => {
                    self.handle_read_error(entry, err, revents);
                    break;
                }
            }
        }
    }

    fn handle_read_error(
        &mut self,
        entry: &mut ActiveSnapshotPipe,
        err: Errno,
        revents: PollFlags,
    ) {
        if err != Errno::AGAIN || revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
            entry.fail_and_zero(&mut self.total);
        }
    }

    fn append(&mut self, entry: &mut ActiveSnapshotPipe, n: usize) -> bool {
        let exceeds_mime = entry.buf.len().saturating_add(n) > self.max_mime_bytes;
        let exceeds_total = self.total.saturating_add(n) > self.max_total_bytes;
        if exceeds_mime || exceeds_total {
            entry.fail_and_zero(&mut self.total);
            return false;
        }
        entry.buf.extend_from_slice(&self.scratch[..n]);
        self.total = self.total.saturating_add(n);
        true
    }

    fn read_ready(
        &mut self,
        entries: &mut [ActiveSnapshotPipe],
        indices: Vec<usize>,
        flags: Vec<PollFlags>,
    ) {
        for (idx, revents) in indices.into_iter().zip(flags) {
            if !revents.is_empty() && entries[idx].fd.is_some() {
                self.read_slice(&mut entries[idx], revents);
            }
        }
    }

    fn finish(&mut self, entries: Vec<ActiveSnapshotPipe>) -> Vec<(String, Vec<u8>)> {
        zero_bytes(&mut self.scratch);

        let mut completed = Vec::with_capacity(entries.len());
        for mut entry in entries {
            entry.fd = None;
            if entry.complete() {
                completed.push((entry.mime, entry.buf));
            } else {
                entry.fail_and_zero(&mut self.total);
            }
        }

        enforce_snapshot_bounds(
            completed,
            MAX_PERSISTED_MIMES,
            self.max_mime_bytes,
            self.max_total_bytes,
        )
    }
}

fn poll_entries(
    entries: &[ActiveSnapshotPipe],
    active_indices: &[usize],
    remaining: Duration,
) -> Result<Vec<PollFlags>, Errno> {
    let slice = remaining.min(SNAPSHOT_POLL_SLICE);
    let ts = duration_to_timespec(slice);
    let mut poll_fds: Vec<PollFd<'_>> = active_indices
        .iter()
        .filter_map(|&idx| {
            entries[idx]
                .fd
                .as_ref()
                .map(|fd| PollFd::new(fd, PollFlags::IN))
        })
        .collect();
    match rustix_poll(&mut poll_fds, Some(&ts)) {
        Ok(0) | Err(Errno::INTR) => Ok(Vec::new()),
        Ok(_) => Ok(poll_fds.iter().map(PollFd::revents).collect()),
        Err(err) => Err(err),
    }
}

pub(super) fn read_snapshot_pipes_bounded(
    job: SnapshotWorkerJob,
    control: &SnapshotControl<'_>,
) -> Vec<(String, Vec<u8>)> {
    let SnapshotWorkerJob {
        pipes,
        timeout,
        max_mime_bytes,
        max_total_bytes,
        ..
    } = job;
    let mut entries: Vec<ActiveSnapshotPipe> = pipes
        .into_iter()
        .map(|(mime, fd)| ActiveSnapshotPipe {
            mime,
            fd: Some(fd),
            buf: Vec::new(),
            done: false,
            failed: false,
        })
        .collect();

    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    let mut reader = SnapshotReader {
        control,
        deadline,
        max_mime_bytes,
        max_total_bytes,
        scratch: [0; 16 * 1024],
        total: 0,
    };
    loop {
        if control.cancelled() {
            for entry in &mut entries {
                entry.fail_and_zero(&mut reader.total);
            }
            zero_bytes(&mut reader.scratch);
            return Vec::new();
        }

        let active_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| e.fd.as_ref().map(|_| idx))
            .collect();
        if active_indices.is_empty() {
            break;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }

        let Ok(flags) = poll_entries(&entries, &active_indices, remaining) else {
            break;
        };
        reader.read_ready(&mut entries, active_indices, flags);
    }
    reader.finish(entries)
}
