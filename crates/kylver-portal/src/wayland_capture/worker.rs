//! Worker command and socket polling. Only this thread dispatches Wayland events.
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::{Errno, read as rustix_read, write as rustix_write},
};
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};
use tracing::{debug, warn};
use wayland_client::{
    DispatchError, EventQueue,
    backend::{ReadEventsGuard, WaylandError},
};

use super::*;

struct WorkerAliveGuard {
    alive: Arc<AtomicBool>,
}

impl Drop for WorkerAliveGuard {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
    }
}

pub(super) fn signal_eventfd(fd: &OwnedFd) {
    let one = 1_u64.to_ne_bytes();
    loop {
        match rustix_write(fd, &one) {
            Ok(_) | Err(Errno::AGAIN) => break,
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }
    }
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut buf = [0_u8; 8];
    loop {
        match rustix_read(fd, &mut buf) {
            Ok(_) => continue,
            Err(Errno::INTR) => continue,
            Err(Errno::AGAIN) | Err(_) => break,
        }
    }
}

fn duration_to_timespec(dur: Duration) -> Timespec {
    Timespec::try_from(dur).unwrap_or(Timespec {
        tv_sec: i64::MAX,
        tv_nsec: 0,
    })
}

/// Drains all queued commands from `cmd_rx`. Returns `false` when the worker should shut down.
fn drain_worker_commands(
    cmd_rx: &mut mpsc::UnboundedReceiver<WorkerCommand>,
    state: &mut CaptureClientState,
    qh: &QueueHandle<CaptureClientState>,
) -> bool {
    loop {
        match cmd_rx.try_recv() {
            Ok(WorkerCommand::Snapshot(request)) => state.start_snapshot(request, qh),
            Ok(WorkerCommand::CancelSnapshot { snapshot_id }) => {
                state.cancel_snapshot(snapshot_id);
            }
            Ok(WorkerCommand::Session(cmd)) => {
                state.handle_session_command(cmd, qh);
            }
            Ok(WorkerCommand::Shutdown) | Err(mpsc::error::TryRecvError::Disconnected) => {
                return false;
            }
            Err(mpsc::error::TryRecvError::Empty) => return true,
        }
    }
}

pub(super) const MAX_PREPARE_READ_ATTEMPTS: usize = 16;

fn flush_nonblocking(conn: &Connection) -> Result<bool, DispatchError> {
    match conn.flush() {
        Ok(()) => Ok(false),
        Err(WaylandError::Io(io_err))
            if io_err.kind() == io::ErrorKind::WouldBlock
                || io_err.kind() == io::ErrorKind::Interrupted =>
        {
            Ok(true)
        }
        Err(err) => Err(DispatchError::Backend(err)),
    }
}

pub(super) fn prepare_read_with<T, FStep>(mut step: FStep) -> Result<(T, bool), DispatchError>
where
    FStep: FnMut() -> Result<(Option<T>, bool), DispatchError>,
{
    for _ in 0..MAX_PREPARE_READ_ATTEMPTS {
        let (maybe_guard, flush_pending) = step()?;
        if let Some(read_guard) = maybe_guard {
            return Ok((read_guard, flush_pending));
        }
    }

    Err(DispatchError::Backend(WaylandError::Io(io::Error::other(
        "Wayland prepare_read() repeatedly returned None after dispatch_pending",
    ))))
}

/// Dispatches all pending Wayland events, flushes outgoing requests, and acquires a
/// [`ReadEventsGuard`] for the next `poll()` wait.
///
/// Boundedly loops if `prepare_read()` returns `None` (indicating events are already buffered in
/// `event_queue`) so the caller never enters a tight busy-spin.
pub(super) fn prepare_read_after_dispatch<D>(
    conn: &Connection,
    event_queue: &mut EventQueue<D>,
    state: &mut D,
) -> Result<(ReadEventsGuard, bool), DispatchError> {
    prepare_read_with(|| {
        let _ = event_queue.dispatch_pending(state)?;
        let flush_pending = flush_nonblocking(conn)?;
        Ok((event_queue.prepare_read(), flush_pending))
    })
}

pub(super) struct Worker {
    pub(super) ready_tx: std::sync::mpsc::SyncSender<Result<(), CaptureError>>,
    #[cfg(test)]
    pub(super) poll_iterations: Arc<AtomicU64>,
    pub(super) alive: Arc<AtomicBool>,
    pub(super) wakeup_fd: Arc<OwnedFd>,
    pub(super) cmd_rx: mpsc::UnboundedReceiver<WorkerCommand>,
}

impl Worker {
    pub(super) fn run(mut self, conn: &Connection, catalog: Arc<RwLock<CaptureCatalog>>) {
        let _alive_guard = WorkerAliveGuard {
            alive: Arc::clone(&self.alive),
        };

        let mut event_queue: EventQueue<CaptureClientState> = conn.new_event_queue();
        let qh = event_queue.handle();
        let mut state = CaptureClientState::new(catalog);

        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        // Two initial roundtrips: first discovers globals & binds them, second collects initial
        // wl_output / zxdg_output_v1 / ext_foreign_toplevel_list_v1 events.
        if let Err(err) = event_queue.roundtrip(&mut state) {
            let _ = self
                .ready_tx
                .send(Err(CaptureError::Connect(err.to_string())));
            return;
        }
        state.bind_missing_xdg_outputs(&qh);
        if let Err(err) = event_queue.roundtrip(&mut state) {
            let _ = self
                .ready_tx
                .send(Err(CaptureError::Connect(err.to_string())));
            return;
        }

        let _ = self.ready_tx.send(Ok(()));

        // Level-triggered kernel poll(2) loop: guarantees the worker blocks at 0% CPU whenever no
        // Wayland bytes, commands, or retry deadlines are pending, and exits cleanly on peer EOF.
        loop {
            // Drain eventfd BEFORE draining cmd_rx so concurrent senders can never lose a wakeup.
            drain_eventfd(&self.wakeup_fd);
            if !drain_worker_commands(&mut self.cmd_rx, &mut state, &qh) {
                state.teardown_all(StopReason::Requested);
                let _ = conn.flush();
                break;
            }

            state.fire_due_retries(Instant::now(), &qh);

            if !self.wait_for_events(conn, &mut event_queue, &mut state) {
                state.teardown_all(StopReason::Disconnected);
                break;
            }
        }
    }

    fn wait_for_events(
        &self,
        conn: &Connection,
        event_queue: &mut EventQueue<CaptureClientState>,
        state: &mut CaptureClientState,
    ) -> bool {
        let (read_guard, flush_pending) =
            match prepare_read_after_dispatch(conn, event_queue, state) {
                Ok(prepared) => prepared,
                Err(err) => {
                    debug!(error = %err, "Wayland worker ending before poll");
                    return false;
                }
            };

        let poll_timeout = if let Some(deadline) = state.earliest_retry_deadline() {
            let now = Instant::now();
            if deadline <= now {
                drop(read_guard);
                state.fire_due_retries(now, &event_queue.handle());
                return true;
            }
            Some(duration_to_timespec(
                deadline.saturating_duration_since(now),
            ))
        } else {
            None
        };

        #[cfg(test)]
        self.poll_iterations.fetch_add(1, Ordering::Relaxed);

        let events = match self.poll_fds(&read_guard, flush_pending, poll_timeout.as_ref()) {
            Ok(events) => events,
            Err(Errno::INTR) => {
                drop(read_guard);
                return true;
            }
            Err(err) => {
                drop(read_guard);
                warn!(error = %err, "Wayland poll() failed");
                return false;
            }
        };
        dispatch_ready(read_guard, events, event_queue, state)
    }

    fn poll_fds(
        &self,
        read_guard: &ReadEventsGuard,
        flush_pending: bool,
        timeout: Option<&Timespec>,
    ) -> Result<(PollFlags, PollFlags), Errno> {
        let wl_fd = read_guard.connection_fd();
        let mut wl_events = PollFlags::IN;
        if flush_pending {
            wl_events |= PollFlags::OUT;
        }
        let mut poll_fds = [
            PollFd::new(&wl_fd, wl_events),
            PollFd::new(&self.wakeup_fd, PollFlags::IN),
        ];
        poll(&mut poll_fds, timeout)?;
        Ok((poll_fds[0].revents(), poll_fds[1].revents()))
    }
}

fn dispatch_ready(
    read_guard: ReadEventsGuard,
    (wl_revents, wakeup_revents): (PollFlags, PollFlags),
    event_queue: &mut EventQueue<CaptureClientState>,
    state: &mut CaptureClientState,
) -> bool {
    if wakeup_revents.intersects(PollFlags::ERR | PollFlags::NVAL | PollFlags::HUP) {
        drop(read_guard);
        warn!(
            ?wakeup_revents,
            "Wayland worker wakeup eventfd closed unexpectedly"
        );

        return false;
    }

    if wl_revents.contains(PollFlags::NVAL) {
        drop(read_guard);
        debug!("Wayland socket fd invalidated");

        return false;
    }

    if wl_revents.contains(PollFlags::IN) {
        if !read_pending(read_guard, event_queue, state) {
            return false;
        }
        if wl_revents.intersects(PollFlags::HUP | PollFlags::ERR) {
            debug!(?wl_revents, "Wayland socket hangup/error after read");

            return false;
        }
    } else {
        drop(read_guard);
        if wl_revents.intersects(PollFlags::HUP | PollFlags::ERR) {
            debug!(?wl_revents, "Wayland socket hangup/error");

            return false;
        }
    }
    true
}

fn read_pending(
    read_guard: ReadEventsGuard,
    event_queue: &mut EventQueue<CaptureClientState>,
    state: &mut CaptureClientState,
) -> bool {
    match read_guard.read() {
        Ok(_) => {
            if let Err(err) = event_queue.dispatch_pending(state) {
                debug!(error = %err, "Wayland dispatch_pending failed after read");

                return false;
            }
        }
        Err(WaylandError::Io(io_err))
            if io_err.kind() == io::ErrorKind::WouldBlock
                || io_err.kind() == io::ErrorKind::Interrupted => {}
        Err(err) => {
            debug!(error = %err, "Wayland socket read ended");

            return false;
        }
    }
    true
}
