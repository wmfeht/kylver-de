// SPDX-License-Identifier: MIT

//! Pipe-backed release fence and calloop readiness checks.
use kylver_compositor::syncobj::{PendingReleaseSync, PendingReleaseSyncQueue};
use smithay::reexports::{
    calloop::{EventLoop, EventSource, Poll, PostAction, Readiness, Token, TokenFactory},
    rustix::{io::write as rustix_write, pipe::pipe as rustix_pipe},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct ProbeWrapper {
    inner: PendingReleaseSync,
    non_readable_checked: Arc<AtomicUsize>,
}

impl EventSource for ProbeWrapper {
    type Event = ();
    type Metadata = ();
    type Ret = std::io::Result<()>;
    type Error = std::io::Error;

    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: C,
    ) -> Result<PostAction, Self::Error>
    where
        C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        if self.non_readable_checked.fetch_add(1, Ordering::SeqCst) == 0 {
            let mut hits = 0_usize;
            let action = self.inner.process_events(
                Readiness {
                    readable: false,
                    writable: true,
                    error: false,
                },
                token,
                |(), &mut ()| {
                    hits += 1;
                    Ok(())
                },
            )?;
            assert_eq!(action, PostAction::Continue);
            assert_eq!(hits, 0);
            assert!(!self.inner.is_signaled());
        }
        self.inner.process_events(readiness, token, callback)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> smithay::reexports::calloop::Result<()> {
        self.inner.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> smithay::reexports::calloop::Result<()> {
        self.inner.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> smithay::reexports::calloop::Result<()> {
        self.inner.unregister(poll)
    }
}

fn counted_release(read_fd: std::os::fd::OwnedFd, signals: Arc<AtomicUsize>) -> PendingReleaseSync {
    PendingReleaseSync::with_callback(read_fd, move || {
        signals.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

pub(super) fn poll_signals_once() {
    let (read_fd, write_fd) = rustix_pipe().expect("create pipe");
    let signals = Arc::new(AtomicUsize::new(0));
    let mut pending = counted_release(read_fd, Arc::clone(&signals));

    assert!(!pending.is_signaled());
    assert!(!pending.poll_and_signal().expect("poll empty pipe"));
    assert_eq!(signals.load(Ordering::SeqCst), 0);

    signal_pipe(&write_fd);
    assert!(pending.poll_and_signal().expect("poll signaled pipe"));
    assert!(pending.is_signaled());
    assert_eq!(signals.load(Ordering::SeqCst), 1);

    // Subsequent polls and drop are idempotent (never double-signal).
    assert!(pending.poll_and_signal().expect("re-poll already signaled"));
    drop(pending);
    assert_eq!(signals.load(Ordering::SeqCst), 1);
}

pub(super) fn drop_signals_pending() {
    let (read_fd, _write_fd) = rustix_pipe().expect("create pipe");
    let signals = Arc::new(AtomicUsize::new(0));
    let pending = counted_release(read_fd, Arc::clone(&signals));
    assert_eq!(signals.load(Ordering::SeqCst), 0);
    drop(pending);
    assert_eq!(
        signals.load(Ordering::SeqCst),
        1,
        "dropping an unsignaled PendingReleaseSync must fail-safe signal once"
    );
}

pub(super) fn dispatch_readable_fence() {
    let (read_fd, write_fd) = rustix_pipe().expect("create pipe");
    let signals = Arc::new(AtomicUsize::new(0));
    let signals_cb = Arc::clone(&signals);
    let non_readable_checked = Arc::new(AtomicUsize::new(0));
    let pending = counted_release(read_fd, signals_cb);

    let mut event_loop: EventLoop<'static, usize> =
        EventLoop::try_new().expect("create calloop EventLoop");
    let token = event_loop
        .handle()
        .insert_source(
            ProbeWrapper {
                inner: pending,
                non_readable_checked: Arc::clone(&non_readable_checked),
            },
            |(), &mut (), fired: &mut usize| {
                *fired += 1;
                Ok(())
            },
        )
        .expect("insert ProbeWrapper into calloop");

    let mut fired_count = 0_usize;
    event_loop
        .dispatch(Some(Duration::ZERO), &mut fired_count)
        .expect("dispatch with empty pipe");
    assert_eq!(fired_count, 0);
    assert_eq!(signals.load(Ordering::SeqCst), 0);

    // Write 1 byte: ProbeWrapper first feeds a matching-token non-readable/non-error Readiness
    // (must return Continue with 0 signals), then forwards the real readable Readiness (must
    // signal once and remove itself).
    let written = rustix_write(&write_fd, &[1_u8]).expect("write readiness byte");
    assert_eq!(written, 1);
    event_loop
        .dispatch(Some(Duration::from_millis(50)), &mut fired_count)
        .expect("dispatch with readable pipe");
    assert_eq!(non_readable_checked.load(Ordering::SeqCst), 1);
    assert_eq!(fired_count, 1);
    assert_eq!(signals.load(Ordering::SeqCst), 1);

    // Confirm the source was removed (removing an already-removed token is a clean no-op) and a
    // subsequent dispatch does not re-fire.
    event_loop.handle().remove(token);
    event_loop
        .dispatch(Some(Duration::ZERO), &mut fired_count)
        .expect("second dispatch after removal");
    assert_eq!(fired_count, 1);
    assert_eq!(signals.load(Ordering::SeqCst), 1);
}

pub(super) fn drain_queue() {
    let (read_a, write_a) = rustix_pipe().expect("pipe A");
    let (read_b, _write_b) = rustix_pipe().expect("pipe B");
    let sig_a = Arc::new(AtomicUsize::new(0));
    let sig_b = Arc::new(AtomicUsize::new(0));
    let sig_a_cb = Arc::clone(&sig_a);
    let sig_b_cb = Arc::clone(&sig_b);

    let mut queue = PendingReleaseSyncQueue::new();
    assert!(queue.is_empty());
    queue.push(counted_release(read_a, sig_a_cb));
    queue.push(counted_release(read_b, sig_b_cb));
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.poll_completed(), 0);
    assert_signal_counts(&sig_a, &sig_b, 0, 0);

    let _ = rustix_write(&write_a, &[1_u8]).expect("signal pipe A");
    assert_eq!(queue.poll_completed(), 1);
    assert_eq!(queue.len(), 1);
    assert_signal_counts(&sig_a, &sig_b, 1, 0);

    queue.signal_all_and_clear();
    assert!(queue.is_empty());
    assert_signal_counts(&sig_a, &sig_b, 1, 1);
}

fn signal_pipe(write_fd: &std::os::fd::OwnedFd) {
    let written = rustix_write(write_fd, &[1_u8]).expect("signal pipe");
    assert_eq!(written, 1);
}

fn assert_signal_counts(sig_a: &AtomicUsize, sig_b: &AtomicUsize, a: usize, b: usize) {
    assert_eq!(sig_a.load(Ordering::SeqCst), a);
    assert_eq!(sig_b.load(Ordering::SeqCst), b);
}
