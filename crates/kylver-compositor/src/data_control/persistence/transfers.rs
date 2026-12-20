// SPDX-License-Identifier: MIT

//! Clipboard transfer jobs and worker lifetimes.
use super::bounded_io::{SnapshotControl, read_snapshot_pipes_bounded};
use super::*;

/// Maximum number of concurrent background paste-writer threads serving
/// [`SelectionOrigin::CompositorPersisted`] transfers.
const MAX_CONCURRENT_PASTE_WRITERS: usize = 8;

/// Bounded RAII guard decrementing an active-writer counter when a paste-writer thread finishes.
struct WriterSlotGuard {
    active_writers: Arc<AtomicUsize>,
}

impl Drop for WriterSlotGuard {
    fn drop(&mut self) {
        self.active_writers.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Work item dispatched to the single background snapshot worker thread.
pub(in crate::data_control) struct SnapshotWorkerJob {
    pub generation: u64,
    pub pipes: Vec<(String, OwnedFd)>,
    pub timeout: Duration,
    pub max_mime_bytes: usize,
    pub max_total_bytes: usize,
}

/// Completed eager snapshot delivered from the background worker back to [`ClipboardPersistenceStore`].
pub(super) struct CompletedSnapshot {
    pub generation: u64,
    pub payloads: Vec<(String, Vec<u8>)>,
}

impl ClipboardPersistenceStore {
    /// Ensures the single background snapshot worker thread is spawned and returns its job sender.
    pub(super) fn ensure_worker(&mut self) -> Option<&mpsc::Sender<SnapshotWorkerJob>> {
        if self.worker_tx.is_none() {
            let (job_tx, job_rx) = mpsc::channel::<SnapshotWorkerJob>();
            let completed_tx = self.completed_tx_template.clone();
            let active_gen = Arc::clone(&self.active_generation);
            let shutdown = Arc::clone(&self.shutdown);
            match thread::Builder::new()
                .name("kylver-clip-snap".to_owned())
                .spawn(move || snapshot_worker_main(job_rx, completed_tx, active_gen, shutdown))
            {
                Ok(handle) => {
                    self.worker_thread = Some(handle);
                    self.worker_tx = Some(job_tx);
                }
                Err(err) => {
                    warn!(error = %err, "failed to spawn clipboard snapshot worker thread");
                    return None;
                }
            }
        }
        self.worker_tx.as_ref()
    }

    /// Dispatches a non-blocking bounded paste writer for `(generation, mime_type)` into `fd`
    /// using O(1) `Arc` sharing (zero payload copy on the compositor thread).
    ///
    /// Returns `true` if a matching cached payload was handed off to a background writer thread.
    pub fn spawn_paste_writer(&self, generation: u64, mime_type: &str, fd: OwnedFd) -> bool {
        let Some(bytes) = self.payload_for(generation, mime_type) else {
            return false;
        };
        let acquired = self
            .active_paste_writers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_CONCURRENT_PASTE_WRITERS).then_some(count + 1)
            })
            .is_ok();
        if !acquired {
            warn!(
                max_writers = MAX_CONCURRENT_PASTE_WRITERS,
                "dropping clipboard paste write: concurrent writer limit reached"
            );
            return false;
        }

        let active_writers = Arc::clone(&self.active_paste_writers);
        let mime_owned = mime_type.to_owned();
        if let Err(err) = thread::Builder::new()
            .name("kylver-clip-write".to_owned())
            .spawn(move || {
                let _guard = WriterSlotGuard { active_writers };
                let outcome = write_fd_nonblocking_bounded(&bytes, fd, CLIPBOARD_WRITE_TIMEOUT);
                match outcome {
                    ClipboardWriteOutcome::Completed { bytes_written } => {
                        debug!(
                            mime = %mime_owned,
                            bytes_written,
                            "served persisted clipboard paste"
                        );
                    }
                    ClipboardWriteOutcome::BrokenPipe => {
                        debug!(mime = %mime_owned, "clipboard paste consumer closed pipe early");
                    }
                    ClipboardWriteOutcome::TimedOut => {
                        warn!(
                            mime = %mime_owned,
                            timeout_ms = CLIPBOARD_WRITE_TIMEOUT.as_millis(),
                            "timed out writing persisted clipboard payload to stalled consumer"
                        );
                    }
                    ClipboardWriteOutcome::IoError => {
                        debug!(mime = %mime_owned, "I/O error writing persisted clipboard payload");
                    }
                }
            })
        {
            self.active_paste_writers.fetch_sub(1, Ordering::AcqRel);
            warn!(error = %err, "failed to spawn clipboard paste writer thread");
            return false;
        }
        true
    }
}

/// Background worker loop streaming clipboard snapshot pipes with bounded concurrency (1 thread),
/// generation cancellation, and strict per-MIME / total live-buffer byte caps.
fn snapshot_worker_main(
    job_rx: mpsc::Receiver<SnapshotWorkerJob>,
    completed_tx: mpsc::Sender<CompletedSnapshot>,
    active_generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
) {
    while let Ok(mut job) = job_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        // Coalesce rapid clipboard spam: keep the latest capture job, dropping superseded pipes.
        while let Ok(newer) = job_rx.try_recv() {
            job = newer;
        }

        let control = SnapshotControl {
            generation: job.generation,
            active_generation: &active_generation,
            shutdown: &shutdown,
        };
        if control.cancelled() {
            continue;
        }
        let payloads = read_snapshot_pipes_bounded(job, &control);
        if control.cancelled() {
            let mut discarded = payloads;
            zero_payload_vec(&mut discarded);
            continue;
        }
        if completed_tx
            .send(CompletedSnapshot {
                generation: control.generation,
                payloads,
            })
            .is_err()
        {
            break;
        }
    }
}
