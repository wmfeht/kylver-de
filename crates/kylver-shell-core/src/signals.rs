// SPDX-License-Identifier: MIT

//! Async-signal-safe POSIX termination signal watcher (`SIGTERM`, `SIGINT`, `SIGHUP`) for
//! `kylver-shell`.
//!
//! Uses `signal-hook`'s safe atomic flag + self-pipe registration over a non-blocking, `CLOEXEC`
//! `UnixStream::pair()` so [`crate::ShellHost`] can register the read descriptor directly on its
//! `calloop::EventLoop` via `calloop::generic::Generic` with zero polling overhead and zero
//! `unsafe` code.

use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::io::{FdFlags, fcntl_setfd};
use signal_hook::SigId;
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};

/// POSIX termination signal recognized by [`ShutdownSignalWatcher`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReceivedSignal {
    /// `SIGTERM` — standard graceful termination request (e.g. from `systemd` or compositor).
    Term,
    /// `SIGINT` — interactive interrupt signal (`Ctrl+C`).
    Int,
    /// `SIGHUP` — controlling terminal / session hangup.
    Hup,
}

impl ReceivedSignal {
    /// Returns the canonical POSIX signal name (e.g. `"SIGTERM"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Term => "SIGTERM",
            Self::Int => "SIGINT",
            Self::Hup => "SIGHUP",
        }
    }
}

/// Self-pipe handle allowing tests to inject synthetic [`ReceivedSignal`] wakeups into a
/// [`ShutdownSignalWatcher`] without sending process-wide POSIX signals.
#[derive(Debug)]
pub struct SignalTrigger {
    write_end: UnixStream,
    term: Arc<AtomicBool>,
    int: Arc<AtomicBool>,
    hup: Arc<AtomicBool>,
}

impl SignalTrigger {
    /// Marks `signal` as pending and writes a wakeup byte to the paired watcher's pipe.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if writing the wakeup byte fails with an error other than
    /// [`ErrorKind::WouldBlock`].
    pub fn trigger(&self, signal: ReceivedSignal) -> io::Result<()> {
        match signal {
            ReceivedSignal::Term => self.term.store(true, Ordering::Release),
            ReceivedSignal::Int => self.int.store(true, Ordering::Release),
            ReceivedSignal::Hup => self.hup.store(true, Ordering::Release),
        }
        match (&self.write_end).write(b"S") {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == ErrorKind::WouldBlock => Ok(()),
            Err(err) => Err(err),
        }
    }
}

/// Safe `signal-hook` self-pipe watcher for `SIGTERM`, `SIGINT`, and `SIGHUP`.
///
/// Dropping this watcher automatically unregisters every installed `signal-hook` handler.
#[derive(Debug)]
pub struct ShutdownSignalWatcher {
    read_end: UnixStream,
    term: Arc<AtomicBool>,
    int: Arc<AtomicBool>,
    hup: Arc<AtomicBool>,
    sig_ids: Vec<SigId>,
}

impl ShutdownSignalWatcher {
    /// Installs async-signal-safe handlers for `SIGTERM`, `SIGINT`, and `SIGHUP` backed by a
    /// non-blocking `CLOEXEC` Unix socketpair.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if creating the socketpair, configuring flags, or registering
    /// any `signal-hook` handler fails. Any handlers installed prior to a failure are
    /// automatically unregistered via [`Drop`].
    pub fn install() -> io::Result<Self> {
        let (read_end, write_end) = create_nonblocking_cloexec_pair()?;
        let mut watcher = Self {
            read_end,
            term: Arc::new(AtomicBool::new(false)),
            int: Arc::new(AtomicBool::new(false)),
            hup: Arc::new(AtomicBool::new(false)),
            sig_ids: Vec::with_capacity(6),
        };

        let entries = [
            (SIGTERM, Arc::clone(&watcher.term)),
            (SIGINT, Arc::clone(&watcher.int)),
            (SIGHUP, Arc::clone(&watcher.hup)),
        ];

        for (sig, flag) in entries {
            // Register the atomic flag BEFORE the pipe write so the flag is guaranteed to be
            // visible by the time the wakeup byte wakes the event loop.
            let flag_id = signal_hook::flag::register(sig, flag)?;
            watcher.sig_ids.push(flag_id);

            let pipe_writer = write_end.try_clone()?;
            let pipe_id = signal_hook::low_level::pipe::register(sig, pipe_writer)?;
            watcher.sig_ids.push(pipe_id);
        }

        Ok(watcher)
    }

    /// Creates a self-pipe [`ShutdownSignalWatcher`] and paired [`SignalTrigger`] without
    /// modifying process-wide POSIX signal handlers (ideal for deterministic parallel tests).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if creating or configuring the Unix socketpair fails.
    pub fn new_pipe_only() -> io::Result<(Self, SignalTrigger)> {
        let (read_end, write_end) = create_nonblocking_cloexec_pair()?;
        let term = Arc::new(AtomicBool::new(false));
        let int = Arc::new(AtomicBool::new(false));
        let hup = Arc::new(AtomicBool::new(false));

        let trigger = SignalTrigger {
            write_end,
            term: Arc::clone(&term),
            int: Arc::clone(&int),
            hup: Arc::clone(&hup),
        };
        let watcher = Self {
            read_end,
            term,
            int,
            hup,
            sig_ids: Vec::new(),
        };
        Ok((watcher, trigger))
    }

    /// Duplicates the non-blocking read descriptor for registration with
    /// `calloop::generic::Generic`.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if duplicating the descriptor fails.
    pub fn poll_fd(&self) -> io::Result<OwnedFd> {
        let dup = self.read_end.as_fd().try_clone_to_owned()?;
        let _ = fcntl_setfd(&dup, FdFlags::CLOEXEC);
        Ok(dup)
    }

    /// Drains all queued wakeup bytes from the self-pipe and returns the highest-priority
    /// pending [`ReceivedSignal`], if any.
    #[must_use]
    pub fn drain_signal(&self) -> Option<ReceivedSignal> {
        self.drain_signal_status().0
    }

    /// Drains all queued wakeup bytes from the self-pipe and returns `(signal, eof)`.
    ///
    /// `eof` is `true` when the write end of the pipe has been closed (`read` returned `0`),
    /// allowing level-triggered `calloop` sources to return `PostAction::Remove` instead of
    /// busy-spinning.
    #[must_use]
    pub fn drain_signal_status(&self) -> (Option<ReceivedSignal>, bool) {
        let mut drained_any = false;
        let mut eof = false;
        let mut buf = [0_u8; 64];
        loop {
            match (&self.read_end).read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(_) => drained_any = true,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        (self.take_pending_signal(drained_any), eof)
    }

    fn take_pending_signal(&self, drained_any: bool) -> Option<ReceivedSignal> {
        // Only clear the highest-priority pending flag on each drain.
        if self.term.swap(false, Ordering::AcqRel) {
            Some(ReceivedSignal::Term)
        } else if self.int.swap(false, Ordering::AcqRel) {
            Some(ReceivedSignal::Int)
        } else if self.hup.swap(false, Ordering::AcqRel) {
            Some(ReceivedSignal::Hup)
        } else if drained_any {
            Some(ReceivedSignal::Term)
        } else {
            None
        }
    }
}

impl Drop for ShutdownSignalWatcher {
    fn drop(&mut self) {
        for sig_id in self.sig_ids.drain(..) {
            signal_hook::low_level::unregister(sig_id);
        }
    }
}

fn create_nonblocking_cloexec_pair() -> io::Result<(UnixStream, UnixStream)> {
    let (read_end, write_end) = UnixStream::pair()?;
    read_end.set_nonblocking(true)?;
    write_end.set_nonblocking(true)?;
    let _ = fcntl_setfd(&read_end, FdFlags::CLOEXEC);
    let _ = fcntl_setfd(&write_end, FdFlags::CLOEXEC);
    Ok((read_end, write_end))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use calloop::generic::Generic;
    use calloop::{EventLoop, Interest, Mode, PostAction};

    use super::*;

    #[test]
    fn received_signal_reports_canonical_posix_names() {
        assert_eq!(ReceivedSignal::Term.as_str(), "SIGTERM");
        assert_eq!(ReceivedSignal::Int.as_str(), "SIGINT");
        assert_eq!(ReceivedSignal::Hup.as_str(), "SIGHUP");
    }

    #[test]
    fn pipe_only_watcher_wakes_calloop_generic_source_for_term_int_and_hup() {
        let (watcher, trigger) = ShutdownSignalWatcher::new_pipe_only().expect("pipe-only watcher");
        let watcher = Arc::new(watcher);
        assert_eq!(watcher.drain_signal(), None);

        let mut event_loop: EventLoop<Vec<ReceivedSignal>> =
            EventLoop::try_new().expect("create calloop");
        let poll_fd = watcher.poll_fd().expect("poll_fd");
        let watcher_cb = Arc::clone(&watcher);
        event_loop
            .handle()
            .insert_source(
                Generic::new(poll_fd, Interest::READ, Mode::Level),
                move |_, _, received: &mut Vec<ReceivedSignal>| {
                    if let Some(sig) = watcher_cb.drain_signal() {
                        received.push(sig);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .expect("insert signal generic source");

        let mut received = Vec::new();
        for expected in [
            ReceivedSignal::Term,
            ReceivedSignal::Int,
            ReceivedSignal::Hup,
        ] {
            trigger.trigger(expected).expect("trigger synthetic signal");
            event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut received)
                .expect("dispatch signal");
        }

        assert_eq!(
            received,
            vec![
                ReceivedSignal::Term,
                ReceivedSignal::Int,
                ReceivedSignal::Hup,
            ]
        );
        assert_eq!(watcher.drain_signal(), None);
    }

    #[test]
    fn install_registers_and_unregisters_signal_handlers_cleanly() {
        let watcher = ShutdownSignalWatcher::install().expect("install signal watcher");
        assert_eq!(watcher.sig_ids.len(), 6);
        let _fd = watcher.poll_fd().expect("clone poll_fd");
        assert_eq!(watcher.drain_signal(), None);
        drop(watcher);
    }

    #[test]
    fn dropped_trigger_reports_eof_without_spurious_signal() {
        let (watcher, trigger) = ShutdownSignalWatcher::new_pipe_only().expect("pipe-only watcher");
        assert_eq!(watcher.drain_signal_status(), (None, false));
        drop(trigger);
        assert_eq!(watcher.drain_signal_status(), (None, true));
    }
}
