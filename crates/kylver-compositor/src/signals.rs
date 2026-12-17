// SPDX-License-Identifier: MIT

//! Async-signal-safe POSIX shutdown signal watcher (`SIGTERM`, `SIGINT`, `SIGHUP`) backed by a
//! non-blocking `UnixStream::pair()` self-pipe and `signal-hook` (100% safe Rust, zero `unsafe`).
//!
//! Using a self-pipe via [`signal_hook::low_level::pipe::register`] guarantees reliable signal
//! delivery even when background `tokio`, Vulkan, or PipeWire worker threads are running and
//! might mask `signalfd`.

use std::{
    fmt,
    io::{ErrorKind, Read},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Context;
use rustix::io::{FdFlags, fcntl_setfd};
use signal_hook::{
    SigId,
    consts::signal::{SIGHUP, SIGINT, SIGTERM},
    flag, low_level,
};

/// POSIX termination signal received by [`ShutdownSignalWatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReceivedSignal {
    /// `SIGTERM`: graceful shutdown requested by `systemd`, a display manager, or `kill`.
    Term,
    /// `SIGINT`: interactive interrupt (for example `Ctrl+C` in a nested dev session or TTY).
    Int,
    /// `SIGHUP`: controlling terminal or display manager hangup.
    Hup,
}

impl ReceivedSignal {
    /// Returns the canonical POSIX signal name (`"SIGTERM"`, `"SIGINT"`, or `"SIGHUP"`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Term => "SIGTERM",
            Self::Int => "SIGINT",
            Self::Hup => "SIGHUP",
        }
    }
}

impl fmt::Display for ReceivedSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Async-signal-safe watcher for `SIGTERM`, `SIGINT`, and `SIGHUP`.
///
/// Signal handlers set an atomic flag and write a wakeup byte into an internal non-blocking,
/// `FD_CLOEXEC` [`UnixStream`] pair. Callers can either poll [`Self::poll_fd`] in `calloop` /
/// `epoll` with zero CPU wakeups, or poll [`Self::drain_signal`] directly in frame loops (such as
/// `winit`). All signal handlers are automatically unregistered on [`Drop`].
pub struct ShutdownSignalWatcher {
    read_end: UnixStream,
    term_flag: Arc<AtomicBool>,
    int_flag: Arc<AtomicBool>,
    hup_flag: Arc<AtomicBool>,
    sig_ids: Vec<SigId>,
}

impl fmt::Debug for ShutdownSignalWatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShutdownSignalWatcher")
            .field("registered_handlers", &self.sig_ids.len())
            .field("term_pending", &self.term_flag.load(Ordering::Relaxed))
            .field("int_pending", &self.int_flag.load(Ordering::Relaxed))
            .field("hup_pending", &self.hup_flag.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ShutdownSignalWatcher {
    /// Registers async-signal-safe handlers for `SIGTERM`, `SIGINT`, and `SIGHUP`.
    ///
    /// # Errors
    /// Returns an error if creating or configuring the self-pipe fails, or if `signal-hook` fails
    /// to register any of the three POSIX signals.
    pub fn new() -> anyhow::Result<Self> {
        Self::with_signals(Some(SIGTERM), Some(SIGINT), Some(SIGHUP))
    }

    /// Registers a single custom signal as `ReceivedSignal::Term` for hermetic cross-module tests.
    #[cfg(test)]
    pub(crate) fn for_test_signal(sig: i32) -> anyhow::Result<Self> {
        Self::with_signals(Some(sig), None, None)
    }

    /// Registers handlers for optional custom signal numbers (used by [`Self::new`] for
    /// `SIGTERM`/`SIGINT`/`SIGHUP` and by hermetic unit tests with `SIGUSR1`/`SIGUSR2`).
    fn with_signals(
        term_sig: Option<i32>,
        int_sig: Option<i32>,
        hup_sig: Option<i32>,
    ) -> anyhow::Result<Self> {
        let (read_end, write_end) =
            UnixStream::pair().context("failed to create shutdown signal self-pipe")?;

        configure_pipe_end(&read_end, "read")?;
        configure_pipe_end(&write_end, "write")?;

        let mut watcher = Self {
            read_end,
            term_flag: Arc::new(AtomicBool::new(false)),
            int_flag: Arc::new(AtomicBool::new(false)),
            hup_flag: Arc::new(AtomicBool::new(false)),
            sig_ids: Vec::with_capacity(6),
        };

        // Register each atomic flag BEFORE its pipe writer so that once a byte reaches `read_end`,
        // the corresponding flag is guaranteed to be visible after draining the pipe.
        // Because `watcher` already owns `sig_ids`, any mid-way error cleanly unregisters prior
        // handlers via `Drop`.
        if let Some(sig) = term_sig {
            let writer = write_end
                .try_clone()
                .context("failed to clone signal self-pipe writer for SIGTERM")?;
            configure_pipe_end(&writer, "SIGTERM write")?;
            watcher.register_one(sig, ReceivedSignal::Term, writer)?;
        }
        if let Some(sig) = int_sig {
            let writer = write_end
                .try_clone()
                .context("failed to clone signal self-pipe writer for SIGINT")?;
            configure_pipe_end(&writer, "SIGINT write")?;
            watcher.register_one(sig, ReceivedSignal::Int, writer)?;
        }
        if let Some(sig) = hup_sig {
            watcher.register_one(sig, ReceivedSignal::Hup, write_end)?;
        }

        Ok(watcher)
    }

    fn register_one(
        &mut self,
        signal_num: i32,
        received: ReceivedSignal,
        writer: UnixStream,
    ) -> anyhow::Result<()> {
        let flag_ref = match received {
            ReceivedSignal::Term => &self.term_flag,
            ReceivedSignal::Int => &self.int_flag,
            ReceivedSignal::Hup => &self.hup_flag,
        };
        let flag_id = flag::register(signal_num, Arc::clone(flag_ref))
            .with_context(|| format!("failed to register {received} atomic flag handler"))?;
        self.sig_ids.push(flag_id);

        let pipe_id = low_level::pipe::register(signal_num, writer)
            .with_context(|| format!("failed to register {received} self-pipe handler"))?;
        self.sig_ids.push(pipe_id);
        Ok(())
    }

    /// Clones the read-end file descriptor for zero-CPU `calloop::generic::Generic` / `epoll`
    /// readiness registration.
    ///
    /// # Errors
    /// Returns an error if duplicating the underlying file descriptor fails.
    pub fn poll_fd(&self) -> anyhow::Result<OwnedFd> {
        self.read_end
            .as_fd()
            .try_clone_to_owned()
            .context("failed to clone shutdown signal poll fd")
    }

    /// Drains pending wakeup bytes from the self-pipe without blocking and returns the next
    /// received shutdown signal, if any.
    ///
    /// Safe to invoke from both `calloop` readiness callbacks and `winit` frame loops.
    #[must_use]
    pub fn drain_signal(&self) -> Option<ReceivedSignal> {
        // Always drain the pipe FIRST so level-triggered `epoll` / `calloop` sources clear
        // cleanly and any flag set before the pipe write is observed below.
        let mut buf = [0_u8; 64];
        loop {
            match (&self.read_end).read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        if self.term_flag.swap(false, Ordering::AcqRel) {
            return Some(ReceivedSignal::Term);
        }
        if self.int_flag.swap(false, Ordering::AcqRel) {
            return Some(ReceivedSignal::Int);
        }
        if self.hup_flag.swap(false, Ordering::AcqRel) {
            return Some(ReceivedSignal::Hup);
        }
        None
    }
}

impl Drop for ShutdownSignalWatcher {
    fn drop(&mut self) {
        for sig_id in self.sig_ids.drain(..) {
            low_level::unregister(sig_id);
        }
    }
}

fn configure_pipe_end(stream: &UnixStream, role: &str) -> anyhow::Result<()> {
    stream
        .set_nonblocking(true)
        .with_context(|| format!("failed to mark signal self-pipe {role} end non-blocking"))?;
    fcntl_setfd(stream, FdFlags::CLOEXEC)
        .with_context(|| format!("failed to set FD_CLOEXEC on signal self-pipe {role} end"))?;
    Ok(())
}

/// Serializes unit tests across modules that send real process-wide `SIGUSR1` / `SIGUSR2` signals.
#[cfg(test)]
pub(crate) static SIGNAL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use rustix::{
        io::{FdFlags, fcntl_getfd},
        process::{Signal, getpid, kill_process},
    };
    use signal_hook::consts::signal::{SIGUSR1, SIGUSR2};
    use smithay::reexports::{
        calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic},
        rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll},
    };

    use super::{ReceivedSignal, SIGNAL_TEST_LOCK, ShutdownSignalWatcher};

    #[test]
    fn default_watcher_initializes_cloexec_nonblocking_and_drains_empty() {
        let watcher = ShutdownSignalWatcher::new().expect("create shutdown signal watcher");
        assert_eq!(watcher.drain_signal(), None);

        let fd = watcher.poll_fd().expect("clone poll fd");
        let flags = fcntl_getfd(&fd).expect("query fd flags");
        assert!(
            flags.contains(FdFlags::CLOEXEC),
            "poll fd must preserve FD_CLOEXEC"
        );

        let mut poll_fds = [PollFd::new(&fd, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let ready = rustix_poll(&mut poll_fds, Some(&timeout)).expect("poll idle fd");
        assert_eq!(ready, 0, "idle signal pipe must not report readable");
        drop(watcher);
    }

    #[test]
    fn real_signal_delivery_wakes_poll_fd_and_distinguishes_variants() {
        let _guard = SIGNAL_TEST_LOCK.lock().expect("lock signal test");
        let watcher = ShutdownSignalWatcher::with_signals(Some(SIGUSR1), Some(SIGUSR2), None)
            .expect("register USR1/USR2 watcher");
        let poll_fd = watcher.poll_fd().expect("clone poll fd");

        kill_process(getpid(), Signal::USR1).expect("send SIGUSR1 to self");

        let mut poll_fds = [PollFd::new(&poll_fd, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        let ready = rustix_poll(&mut poll_fds, Some(&timeout)).expect("poll for SIGUSR1");
        assert!(ready > 0, "signal self-pipe must wake poll_fd on SIGUSR1");
        assert_eq!(watcher.drain_signal(), Some(ReceivedSignal::Term));
        assert_eq!(
            watcher.drain_signal(),
            None,
            "second drain must return None after consuming signal"
        );

        kill_process(getpid(), Signal::USR2).expect("send SIGUSR2 to self");
        let mut poll_fds = [PollFd::new(&poll_fd, PollFlags::IN)];
        let ready = rustix_poll(&mut poll_fds, Some(&timeout)).expect("poll for SIGUSR2");
        assert!(ready > 0, "signal self-pipe must wake poll_fd on SIGUSR2");
        assert_eq!(watcher.drain_signal(), Some(ReceivedSignal::Int));
        assert_eq!(watcher.drain_signal(), None);
    }

    #[test]
    fn signal_watcher_integrates_with_calloop_generic_source() {
        let _guard = SIGNAL_TEST_LOCK.lock().expect("lock signal test");
        let watcher = ShutdownSignalWatcher::with_signals(None, None, Some(SIGUSR1))
            .expect("register HUP-mapped USR1 watcher");
        let poll_fd = watcher.poll_fd().expect("clone poll fd");

        let mut event_loop: EventLoop<'static, Option<ReceivedSignal>> =
            EventLoop::try_new().expect("create calloop EventLoop");
        let watcher_ref = &watcher;
        event_loop
            .handle()
            .insert_source(
                Generic::new(poll_fd, Interest::READ, Mode::Level),
                |_, _, _| Ok(PostAction::Continue),
            )
            .expect("insert signal fd source");

        kill_process(getpid(), Signal::USR1).expect("send SIGUSR1 to self");

        let mut received: Option<ReceivedSignal> = None;
        let deadline = Instant::now() + Duration::from_secs(1);
        while received.is_none() && Instant::now() < deadline {
            event_loop
                .dispatch(Some(Duration::from_millis(50)), &mut received)
                .expect("dispatch calloop");
            received = watcher_ref.drain_signal();
        }
        assert_eq!(received, Some(ReceivedSignal::Hup));
        assert_eq!(received.map(ReceivedSignal::name), Some("SIGHUP"));
        assert_eq!(ReceivedSignal::Term.to_string(), "SIGTERM");
        assert_eq!(ReceivedSignal::Int.to_string(), "SIGINT");
        assert_eq!(ReceivedSignal::Hup.to_string(), "SIGHUP");
    }
}
