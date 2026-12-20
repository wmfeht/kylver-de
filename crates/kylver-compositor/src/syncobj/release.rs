// SPDX-License-Identifier: MIT

use super::poll_fd_ready;
use smithay::{
    reexports::calloop::{
        self, EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
        generic::Generic,
    },
    wayland::drm_syncobj::DrmSyncPoint,
};
use std::{
    fmt, io,
    os::fd::{AsFd, OwnedFd},
};
use tracing::warn;

type ReleaseSignalFn = Box<dyn FnOnce() -> io::Result<()> + Send + 'static>;

/// Release-point signaling target stored inline for [`DrmSyncPoint`] (zero heap allocations)
/// or boxed for custom test/callback callers.
enum ReleaseSignaler {
    /// Direct DRM syncobj timeline point signaled via ioctl with zero heap allocation.
    DrmPoint(DrmSyncPoint),
    /// Custom callback invoked once when the release fence completes or on fail-safe drop.
    Callback(ReleaseSignalFn),
}

impl ReleaseSignaler {
    fn signal(self) -> io::Result<()> {
        match self {
            Self::DrmPoint(point) => point.signal(),
            Self::Callback(cb) => cb(),
        }
    }
}

/// Non-blocking watcher that signals a client's [`DrmSyncPoint`] release timeline point as soon as
/// an in-flight compositor `SYNC_FD` becomes readable (`POLLIN`).
///
/// Implements [`calloop::EventSource`] for zero-latency event-driven signaling, and also exposes
/// [`Self::poll_and_signal`] for frame-start polling in non-calloop backends.
///
/// Dropping a [`PendingReleaseSync`] before its `SYNC_FD` becomes ready automatically invokes the
/// release signaler as a fail-safe so waiting Wayland clients never deadlock on shutdown, unwind,
/// or removal from an event loop.
pub struct PendingReleaseSync {
    signaler: Option<ReleaseSignaler>,
    source: Option<Generic<OwnedFd>>,
    signaled: bool,
}

impl fmt::Debug for PendingReleaseSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingReleaseSync")
            .field("signaled", &self.signaled)
            .field("has_signaler", &self.signaler.is_some())
            .finish_non_exhaustive()
    }
}

impl PendingReleaseSync {
    /// Creates a new [`PendingReleaseSync`] watching `sync_fd` for `release_point` with zero heap
    /// allocations.
    #[must_use]
    pub fn new(release_point: DrmSyncPoint, sync_fd: OwnedFd) -> Self {
        Self {
            signaler: Some(ReleaseSignaler::DrmPoint(release_point)),
            source: Some(Generic::new(sync_fd, Interest::READ, Mode::Level)),
            signaled: false,
        }
    }

    /// Creates a new [`PendingReleaseSync`] watching `sync_fd` and invoking `on_signal` once when
    /// the fence becomes ready (or on [`Drop`] / [`Self::signal_now`] as a deadlock fail-safe).
    #[must_use]
    pub fn with_callback<F>(sync_fd: OwnedFd, on_signal: F) -> Self
    where
        F: FnOnce() -> io::Result<()> + Send + 'static,
    {
        Self {
            signaler: Some(ReleaseSignaler::Callback(Box::new(on_signal))),
            source: Some(Generic::new(sync_fd, Interest::READ, Mode::Level)),
            signaled: false,
        }
    }

    /// Returns `true` once the release point has been signaled.
    #[must_use]
    pub const fn is_signaled(&self) -> bool {
        self.signaled
    }

    /// Performs a non-blocking poll on the underlying `SYNC_FD`, signaling the release point if the
    /// GPU fence has completed.
    ///
    /// Returns `Ok(true)` if the release point is now signaled (either previously or on this call),
    /// or `Ok(false)` if the fence is still pending.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `poll(2)` or signaling the release point fails.
    pub fn poll_and_signal(&mut self) -> io::Result<bool> {
        self.wait_and_signal(0)
    }

    /// Waits up to `timeout_ms` milliseconds for the `SYNC_FD` to become ready and signals the
    /// release point if it completes within the timeout.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `poll(2)` or signaling the release point fails.
    pub fn wait_and_signal(&mut self, timeout_ms: u32) -> io::Result<bool> {
        if self.signaled {
            return Ok(true);
        }
        let Some(source) = self.source.as_ref() else {
            return Ok(true);
        };
        if poll_fd_ready(source.get_ref().as_fd(), Some(timeout_ms))? {
            self.signal_now()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Immediately signals the release point regardless of `SYNC_FD` readiness (for teardown or
    /// `GPU_LOST` recovery so waiting clients never deadlock).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if signaling the release point fails.
    pub fn signal_now(&mut self) -> io::Result<()> {
        if !self.signaled {
            self.signaled = true;
            if let Some(signaler) = self.signaler.take() {
                signaler.signal()?;
            }
        }
        Ok(())
    }

    /// Converts an unsignaled [`PendingReleaseSync`] into a flat [`QueuedReleaseSync`] entry
    /// without heap allocation, disarming `self`'s fail-safe [`Drop`].
    fn into_queued(mut self) -> Option<QueuedReleaseSync> {
        if self.signaled {
            return None;
        }
        self.signaled = true;
        let signaler = self.signaler.take()?;
        let sync_fd = self.source.take()?.unwrap();
        Some(QueuedReleaseSync {
            sync_fd,
            signaler: Some(signaler),
        })
    }
}

impl Drop for PendingReleaseSync {
    fn drop(&mut self) {
        if !self.signaled {
            log_drop_failure(
                self.signal_now(),
                "failed to signal explicit-sync release point on PendingReleaseSync drop",
            );
        }
    }
}

fn log_drop_failure(result: io::Result<()>, message: &'static str) {
    if let Err(err) = result {
        warn!(error = %err, "{message}");
    }
}

impl EventSource for PendingReleaseSync {
    type Event = ();
    type Metadata = ();
    type Ret = io::Result<()>;
    type Error = io::Error;

    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: C,
    ) -> Result<PostAction, Self::Error>
    where
        C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let Some(source) = self.source.as_mut() else {
            return Ok(PostAction::Remove);
        };
        let mut triggered = false;
        let action = source.process_events(readiness, token, |r, _| {
            if r.readable || r.error {
                triggered = true;
                Ok(PostAction::Remove)
            } else {
                Ok(PostAction::Continue)
            }
        })?;
        if triggered {
            self.signal_now()?;
            callback((), &mut ())?;
            return Ok(PostAction::Remove);
        }
        Ok(action)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source
            .as_mut()
            .map_or(Ok(()), |source| source.register(poll, token_factory))
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source
            .as_mut()
            .map_or(Ok(()), |source| source.reregister(poll, token_factory))
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source
            .as_mut()
            .map_or(Ok(()), |source| source.unregister(poll))
    }
}

/// Flat queue entry stored inline inside [`PendingReleaseSyncQueue`] without `calloop::Generic`,
/// `Arc`, or `Box` overhead on the DRM explicit-sync hot path.
struct QueuedReleaseSync {
    sync_fd: OwnedFd,
    signaler: Option<ReleaseSignaler>,
}

impl fmt::Debug for QueuedReleaseSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueuedReleaseSync")
            .field("has_signaler", &self.signaler.is_some())
            .finish_non_exhaustive()
    }
}

impl QueuedReleaseSync {
    fn poll_and_signal(&mut self) -> io::Result<bool> {
        if self.signaler.is_none() {
            return Ok(true);
        }
        if poll_fd_ready(self.sync_fd.as_fd(), Some(0))? {
            self.signal_now()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn signal_now(&mut self) -> io::Result<()> {
        if let Some(signaler) = self.signaler.take() {
            signaler.signal()?;
        }
        Ok(())
    }
}

impl Drop for QueuedReleaseSync {
    fn drop(&mut self) {
        if let Some(signaler) = self.signaler.take() {
            log_drop_failure(
                signaler.signal(),
                "failed to signal explicit-sync release point on PendingReleaseSyncQueue drop",
            );
        }
    }
}

/// Non-blocking queue of in-flight explicit-sync release entries polled at frame start.
///
/// Stores flat `(DrmSyncPoint, OwnedFd)` entries directly inside a reusable [`Vec`] so steady-state
/// composited frames incur zero per-frame heap allocations. Dropping the queue fail-safe signals
/// any remaining un-signaled release points so clients never deadlock.
#[derive(Debug, Default)]
pub struct PendingReleaseSyncQueue {
    pending: Vec<QueuedReleaseSync>,
}

impl PendingReleaseSyncQueue {
    /// Creates an empty [`PendingReleaseSyncQueue`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Enqueues a [`PendingReleaseSync`] watcher by moving its `SYNC_FD` and signaler into a flat
    /// queue entry (no-op if already signaled).
    pub fn push(&mut self, pending: PendingReleaseSync) {
        if let Some(entry) = pending.into_queued() {
            self.pending.push(entry);
        }
    }

    /// Directly enqueues a flat `(release_point, sync_fd)` entry with zero per-frame heap
    /// allocations (once the backing [`Vec`] reaches steady-state capacity).
    pub fn push_sync_point(&mut self, release_point: DrmSyncPoint, sync_fd: OwnedFd) {
        self.pending.push(QueuedReleaseSync {
            sync_fd,
            signaler: Some(ReleaseSignaler::DrmPoint(release_point)),
        });
    }

    /// Bridges a compositor release `SYNC_FD` into `release_point` without blocking or allocating.
    ///
    /// If `sync_fd` is already signaled, `release_point` is signaled immediately and `Ok(true)` is
    /// returned. Otherwise `(release_point, sync_fd)` is pushed directly onto this queue as a flat
    /// entry and `Ok(false)` is returned.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if polling `sync_fd` or immediately signaling `release_point`
    /// fails.
    pub fn enqueue_release_sync_file(
        &mut self,
        release_point: DrmSyncPoint,
        sync_fd: OwnedFd,
    ) -> io::Result<bool> {
        if poll_fd_ready(sync_fd.as_fd(), Some(0))? {
            release_point.signal()?;
            return Ok(true);
        }
        self.push_sync_point(release_point, sync_fd);
        Ok(false)
    }

    /// Non-blockingly polls all queued watchers, signaling any completed release timeline points
    /// and removing them from the queue. Returns the number of release points retired.
    pub fn poll_completed(&mut self) -> usize {
        if self.pending.is_empty() {
            return 0;
        }
        let mut retired = 0_usize;
        let mut idx = 0_usize;
        while idx < self.pending.len() {
            match self.pending[idx].poll_and_signal() {
                Ok(true) => {
                    let _ = self.pending.swap_remove(idx);
                    retired += 1;
                }
                Ok(false) => {
                    idx += 1;
                }
                Err(err) => {
                    warn!(error = %err, "failed to poll/signal pending explicit-sync release fence");
                    let _ = self.pending.swap_remove(idx);
                }
            }
        }
        retired
    }

    /// Immediately signals all remaining release points and clears the queue (used on compositor
    /// shutdown or `GPU_LOST` recovery).
    pub fn signal_all_and_clear(&mut self) {
        for mut item in self.pending.drain(..) {
            if let Err(err) = item.signal_now() {
                warn!(error = %err, "failed to force-signal explicit-sync release point");
            }
        }
    }

    /// Returns the number of in-flight release fences awaiting GPU completion.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Returns `true` if no release fences are pending.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use smithay::reexports::rustix::io::write as rustix_write;
    use smithay::reexports::rustix::pipe::pipe;

    fn check_already_signaled(queue: &mut PendingReleaseSyncQueue) {
        let (read_fd, _write_fd) = pipe().expect("create pipe");
        let count = Arc::new(AtomicUsize::new(0));
        let count_cb = Arc::clone(&count);
        let mut already = PendingReleaseSync::with_callback(read_fd, move || {
            count_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        already.signal_now().expect("manual signal");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        queue.push(already);
        assert!(queue.is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn pending_release_sync_queue_flat_entries_poll_partially_and_drop_safely() {
        // Empty queue returns 0 immediately without error.
        let mut queue = PendingReleaseSyncQueue::new();
        assert!(queue.is_empty());
        assert_eq!(queue.poll_completed(), 0);

        // Already-signaled PendingReleaseSync is ignored by push() and never double-signaled.
        check_already_signaled(&mut queue);

        // Partial completion retires only signaled entries, keeps unsignaled ones, and reuses Vec
        // capacity across steady-state frames without reallocating.
        let (read_a, write_a) = pipe().expect("pipe A");
        let (read_b, write_b) = pipe().expect("pipe B");
        let (read_c, _write_c) = pipe().expect("pipe C");
        let sig_a = Arc::new(AtomicUsize::new(0));
        let sig_b = Arc::new(AtomicUsize::new(0));
        let sig_c = Arc::new(AtomicUsize::new(0));
        let sig_a_cb = Arc::clone(&sig_a);
        let sig_b_cb = Arc::clone(&sig_b);
        let sig_c_cb = Arc::clone(&sig_c);

        queue.push(PendingReleaseSync::with_callback(read_a, move || {
            sig_a_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        queue.push(PendingReleaseSync::with_callback(read_b, move || {
            sig_b_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        queue.push(PendingReleaseSync::with_callback(read_c, move || {
            sig_c_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        assert_eq!(queue.len(), 3);
        let steady_capacity = queue.pending.capacity();

        // Non-blocking poll on unsignaled pipes retires nothing.
        assert_eq!(queue.poll_completed(), 0);
        assert_eq!(sig_a.load(Ordering::SeqCst), 0);
        assert_eq!(sig_b.load(Ordering::SeqCst), 0);
        assert_eq!(sig_c.load(Ordering::SeqCst), 0);

        // Signal B first (middle entry) to verify swap_remove retains A and C cleanly.
        assert_eq!(rustix_write(&write_b, &[1_u8]).expect("signal B"), 1);
        assert_eq!(queue.poll_completed(), 1);
        assert_eq!(queue.len(), 2);
        assert_eq!(sig_a.load(Ordering::SeqCst), 0);
        assert_eq!(sig_b.load(Ordering::SeqCst), 1);
        assert_eq!(sig_c.load(Ordering::SeqCst), 0);

        // Signal A next.
        assert_eq!(rustix_write(&write_a, &[1_u8]).expect("signal A"), 1);
        assert_eq!(queue.poll_completed(), 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(sig_a.load(Ordering::SeqCst), 1);
        assert_eq!(sig_c.load(Ordering::SeqCst), 0);

        // Capacity is retained for reuse without reallocation on subsequent frames.
        assert_eq!(queue.pending.capacity(), steady_capacity);

        // Dropping the queue without signal_all_and_clear() fail-safe signals C exactly once.
        drop(queue);
        assert_eq!(sig_a.load(Ordering::SeqCst), 1);
        assert_eq!(sig_b.load(Ordering::SeqCst), 1);
        assert_eq!(
            sig_c.load(Ordering::SeqCst),
            1,
            "dropping PendingReleaseSyncQueue must fail-safe signal remaining entries once"
        );
    }

    #[test]
    fn pending_release_sync_queue_error_in_signaler_removes_entry_without_double_signal() {
        let (read_fd, write_fd) = pipe().expect("create pipe");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = Arc::clone(&calls);

        let mut queue = PendingReleaseSyncQueue::new();
        queue.push(PendingReleaseSync::with_callback(read_fd, move || {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("simulated ioctl error"))
        }));

        assert_eq!(rustix_write(&write_fd, &[1_u8]).expect("signal pipe"), 1);
        // Error during signaler removes the entry, returns 0 retired, and does NOT double-signal
        // when the removed QueuedReleaseSync is dropped.
        assert_eq!(queue.poll_completed(), 0);
        assert!(queue.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
