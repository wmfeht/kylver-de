// SPDX-License-Identifier: MIT

//! `systemd-logind` system D-Bus bridge (`org.freedesktop.login1`) for session lock/unlock
//! signals, pre-suspend `"delay"` sleep inhibition, hardware lid/power `"block"` inhibitors, and
//! non-blocking system power actions (`Suspend`, `Reboot`, `PowerOff`).
//!
//! Runs a lightweight single-threaded background `tokio` runtime (`kylver-logind`) that degrades
//! gracefully to [`SleepInhibitState::Offline`] whenever `/run/dbus/system_bus_socket` is absent
//! or `org.freedesktop.login1` is unavailable (CI, containers, non-systemd environments).

use std::{
    future::poll_fn,
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use kylver_core::{Action, DpmsMode};
use tokio::sync::{mpsc as tokio_mpsc, watch};
use tracing::{debug, info, warn};
use zbus::{
    Address, Connection, Proxy,
    export::futures_core::Stream,
    fdo::{PropertiesChangedStream, PropertiesProxy},
    proxy::{CacheProperties, SignalStream},
    zvariant::{OwnedFd, OwnedObjectPath},
};

use crate::{dbus::WakeCallback, state::KylverState};

/// Well-known system D-Bus name for `systemd-logind`.
pub const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";

/// D-Bus object path for `org.freedesktop.login1.Manager`.
pub const LOGIND_MANAGER_PATH: &str = "/org/freedesktop/login1";

/// D-Bus interface name for `org.freedesktop.login1.Manager`.
pub const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";

/// D-Bus property name on `org.freedesktop.login1.Manager` reporting whether the laptop lid is
/// currently closed.
pub const LOGIND_LID_CLOSED_PROPERTY: &str = "LidClosed";

/// D-Bus interface name for `org.freedesktop.login1.Session`.
pub const LOGIND_SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";

/// Fallback `systemd-logind` session object path used when PID and `$XDG_SESSION_ID` lookup both
/// fail.
pub const LOGIND_SESSION_AUTO_PATH: &str = "/org/freedesktop/login1/session/auto";

/// Default system D-Bus Unix socket path on Linux.
pub const DEFAULT_SYSTEM_BUS_SOCKET: &str = "/run/dbus/system_bus_socket";

/// Default safety deadline (`4 s`, strictly below `systemd-logind`'s `5 s` `InhibitDelayMaxSec`
/// default) after which the sleep delay inhibitor FD is unconditionally released while keeping
/// displays censored solid black.
pub const DEFAULT_SLEEP_LOCK_TIMEOUT: Duration = Duration::from_secs(4);

/// Upper bound on establishing the background system D-Bus connection and initial inhibitor RPCs.
const LOGIND_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Upper bound on waiting for the background task to drop inhibitor FDs cleanly during [`Drop`].
const LOGIND_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(50);

/// Inhibitor application identifier passed to `org.freedesktop.login1.Manager.Inhibit`.
const INHIBIT_WHO: &str = "kylver";

/// Human-readable reason for the `"sleep"` `"delay"` inhibitor.
const SLEEP_INHIBIT_WHY: &str = "Lock screen before system suspend";

/// Human-readable reason for the hardware lid/power `"block"` inhibitor.
const HARDWARE_INHIBIT_WHY: &str = "Compositor manages lid switch and power button";

mod config;
pub use config::{LogindConfig, inhibit_what_string};

/// Pure state of the pre-suspend `"delay"` sleep inhibitor handshake with `systemd-logind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepInhibitState {
    /// Holding a valid `"delay"` sleep inhibitor FD; ready for the next suspend cycle.
    Armed,
    /// `PrepareForSleep(true)` received; waiting for `LockedSecure` + submitted locked frame (or
    /// `deadline`) before releasing the sleep inhibitor FD.
    WaitingForLock {
        /// Monotonic safety deadline (`now + 4 s`) at which the inhibitor is released while
        /// keeping all outputs censored solid black.
        deadline: Instant,
    },
    /// Inhibitor FD released; kernel suspend is in progress until `PrepareForSleep(false)`.
    Suspended,
    /// System D-Bus / `org.freedesktop.login1` is unavailable (CI / container / offline).
    Offline,
}

/// Side-effect instruction emitted by [`SleepInhibitCoordinator`] transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepInhibitAction {
    /// No compositor or `logind` action required.
    Noop,
    /// Trigger `Action::LockSession` and keep holding the `"delay"` sleep inhibitor FD until
    /// `LockedSecure` + locked frame submission or the 4 s safety deadline.
    TriggerLockAndWait,
    /// Drop the held `"delay"` sleep inhibitor FD immediately so kernel suspend can proceed.
    ReleaseInhibitorNow,
    /// Reacquire a fresh `"delay"` sleep inhibitor FD and wake displays (`Action::SetDpms(On)`).
    ReacquireInhibitorAndWake,
}

/// Pure, deterministic state machine coordinating `org.freedesktop.login1.Manager.PrepareForSleep`
/// with compositor session-lock readiness independently of `zbus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SleepInhibitCoordinator {
    state: SleepInhibitState,
    lock_timeout: Duration,
}

impl Default for SleepInhibitCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl SleepInhibitCoordinator {
    /// Creates an armed coordinator with [`DEFAULT_SLEEP_LOCK_TIMEOUT`] (`4 s`).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_timeout(SleepInhibitState::Armed, DEFAULT_SLEEP_LOCK_TIMEOUT)
    }

    /// Creates an offline coordinator (used before system D-Bus connects or when `logind` is
    /// unavailable).
    #[must_use]
    pub const fn offline() -> Self {
        Self::with_timeout(SleepInhibitState::Offline, DEFAULT_SLEEP_LOCK_TIMEOUT)
    }

    /// Creates a coordinator starting in `state` with an explicit pre-suspend `lock_timeout`.
    #[must_use]
    pub const fn with_timeout(state: SleepInhibitState, lock_timeout: Duration) -> Self {
        Self {
            state,
            lock_timeout,
        }
    }

    /// Returns the current [`SleepInhibitState`].
    #[must_use]
    pub const fn state(&self) -> SleepInhibitState {
        self.state
    }

    /// Returns the configured pre-suspend lock readiness safety timeout.
    #[must_use]
    pub const fn lock_timeout(&self) -> Duration {
        self.lock_timeout
    }

    /// Marks the coordinator as [`SleepInhibitState::Armed`] once the system D-Bus bridge has
    /// connected and acquired the initial `"delay"` sleep inhibitor FD.
    pub const fn mark_armed(&mut self) {
        if matches!(self.state, SleepInhibitState::Offline) {
            self.state = SleepInhibitState::Armed;
        }
    }

    /// Marks the coordinator as [`SleepInhibitState::Offline`] when system D-Bus disconnects.
    pub const fn mark_offline(&mut self) {
        self.state = SleepInhibitState::Offline;
    }

    /// Returns the remaining time until the pre-suspend safety deadline if currently waiting in
    /// [`SleepInhibitState::WaitingForLock`], so event loops can wake without busy-polling.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        match self.state {
            SleepInhibitState::WaitingForLock { deadline } => {
                Some(deadline.saturating_duration_since(now))
            }
            SleepInhibitState::Armed
            | SleepInhibitState::Suspended
            | SleepInhibitState::Offline => None,
        }
    }

    /// Handles an incoming `org.freedesktop.login1.Manager.PrepareForSleep(before_sleep)` signal.
    ///
    /// - When `before_sleep` is `true`:
    ///   - Duplicate signals while already [`SleepInhibitState::WaitingForLock`] or
    ///     [`SleepInhibitState::Suspended`] are idempotent (`Noop`; deadline is preserved and no
    ///     double-release occurs).
    ///   - If `!lock_on_sleep` or `already_secure`: transitions to [`SleepInhibitState::Suspended`]
    ///     and returns [`SleepInhibitAction::ReleaseInhibitorNow`].
    ///   - Otherwise: enters [`SleepInhibitState::WaitingForLock`] with `deadline = now +
    ///     lock_timeout` and returns [`SleepInhibitAction::TriggerLockAndWait`].
    /// - When `before_sleep` is `false` (system resume):
    ///   - Transitions [`SleepInhibitState::Suspended`] or [`SleepInhibitState::WaitingForLock`]
    ///     back to [`SleepInhibitState::Armed`] and returns
    ///     [`SleepInhibitAction::ReacquireInhibitorAndWake`].
    pub fn on_prepare_for_sleep(
        &mut self,
        before_sleep: bool,
        already_secure: bool,
        lock_on_sleep: bool,
        now: Instant,
    ) -> SleepInhibitAction {
        if matches!(self.state, SleepInhibitState::Offline) {
            return SleepInhibitAction::Noop;
        }

        if before_sleep {
            match self.state {
                SleepInhibitState::Armed => {
                    if !lock_on_sleep || already_secure {
                        self.state = SleepInhibitState::Suspended;
                        SleepInhibitAction::ReleaseInhibitorNow
                    } else {
                        self.state = SleepInhibitState::WaitingForLock {
                            deadline: now + self.lock_timeout,
                        };
                        SleepInhibitAction::TriggerLockAndWait
                    }
                }
                SleepInhibitState::WaitingForLock { .. }
                | SleepInhibitState::Suspended
                | SleepInhibitState::Offline => SleepInhibitAction::Noop,
            }
        } else {
            match self.state {
                SleepInhibitState::Suspended | SleepInhibitState::WaitingForLock { .. } => {
                    self.state = SleepInhibitState::Armed;
                    SleepInhibitAction::ReacquireInhibitorAndWake
                }
                SleepInhibitState::Armed | SleepInhibitState::Offline => SleepInhibitAction::Noop,
            }
        }
    }

    /// Evaluates whether lock readiness (`is_session_lock_secure() && frame_submitted_while_locked`)
    /// has been satisfied while waiting to suspend.
    pub fn on_lock_secure_changed(&mut self, secure: bool) -> SleepInhibitAction {
        if secure && matches!(self.state, SleepInhibitState::WaitingForLock { .. }) {
            self.state = SleepInhibitState::Suspended;
            SleepInhibitAction::ReleaseInhibitorNow
        } else {
            SleepInhibitAction::Noop
        }
    }

    /// Evaluates the 4 s safety ceiling while waiting for lock readiness before suspend.
    ///
    /// If `now >= deadline`, logs a warning, transitions to [`SleepInhibitState::Suspended`], and
    /// returns [`SleepInhibitAction::ReleaseInhibitorNow`] while the compositor keeps every output
    /// censored solid black.
    pub fn on_deadline_tick(&mut self, now: Instant) -> SleepInhibitAction {
        if let SleepInhibitState::WaitingForLock { deadline } = self.state
            && now >= deadline
        {
            warn!(
                "pre-suspend lock readiness timed out; releasing sleep inhibitor while keeping screen censored"
            );
            self.state = SleepInhibitState::Suspended;
            return SleepInhibitAction::ReleaseInhibitorNow;
        }
        SleepInhibitAction::Noop
    }
}

mod events;
use events::merge_lid_update;
pub use events::{
    LidClosedPropertyChange, LogindEvent, LogindLidUpdate,
    parse_logind_lid_closed_properties_changed,
};

/// Control commands sent non-blockingly from the compositor main loop to the background
/// `systemd-logind` task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogindControl {
    /// Drop the held `"sleep"` `"delay"` inhibitor FD so kernel suspend can proceed.
    ReleaseSleepInhibitor,
    /// Reacquire the `"sleep"` `"delay"` inhibitor FD after system resume.
    ReacquireSleepInhibitor,
    /// Reconfigure the hardware switch `"block"` inhibitor (`lid` / `power` keys).
    UpdateHardwareInhibitor(Option<&'static str>),
    /// Re-query `org.freedesktop.login1.Manager.LidClosed` (e.g. after VT reactivation).
    QueryLidClosed,
    /// Invoke `org.freedesktop.login1.Manager.Suspend(true)`.
    Suspend,
    /// Invoke `org.freedesktop.login1.Manager.Reboot(true)`.
    Reboot,
    /// Invoke `org.freedesktop.login1.Manager.PowerOff(true)`.
    PowerOff,
}

/// Summary of actions taken during a single [`LogindBridge::poll`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogindPollOutcome {
    /// Whether any `logind` event or coordinator transition was processed.
    pub handled_any: bool,
    /// Whether `Action::LockSession` was dispatched to [`KylverState`].
    pub locked_session: bool,
    /// Whether [`KylverState::admin_unlock_from_logind`] unlocked the session.
    pub admin_unlocked: bool,
    /// Whether the `"delay"` sleep inhibitor FD release was sent to the background task.
    pub released_sleep_inhibitor: bool,
    /// Whether system resume reacquired the sleep inhibitor and dispatched
    /// `Action::SetDpms(DpmsMode::On)`.
    pub resumed_from_sleep: bool,
    /// Latest authoritative `org.freedesktop.login1.Manager.LidClosed` update (or loss of
    /// monitoring) processed during this poll.
    pub lid_update: Option<LogindLidUpdate>,
}

mod bridge;
pub use bridge::LogindBridge;

struct LogindTaskContext {
    config: LogindConfig,
    event_tx: mpsc::Sender<LogindEvent>,
    waker: Option<WakeCallback>,
    control_rx: tokio_mpsc::UnboundedReceiver<LogindControl>,
    shutdown_rx: watch::Receiver<bool>,
    connected: Arc<AtomicBool>,
    startup_settled: Arc<AtomicBool>,
}

mod task;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod locker {
    use std::{
        fs::File,
        io::Write,
        os::{fd::AsFd, unix::net::UnixStream},
        sync::Arc,
    };

    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection as WlConnection, Dispatch as WlDispatch, EventQueue, QueueHandle,
        protocol::{
            wl_buffer::WlBuffer,
            wl_compositor::WlCompositor,
            wl_output::WlOutput as ClientOutput,
            wl_registry::{self, WlRegistry},
            wl_shm::{Format as ShmFormat, WlShm},
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface as ClientSurface,
        },
    };
    use wayland_protocols::ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    };

    use crate::state::{ClientState, KylverState};

    #[derive(Default)]
    struct MinimalLockerClient {
        compositor: Option<WlCompositor>,
        shm: Option<WlShm>,
        output: Option<ClientOutput>,
        lock_manager: Option<ExtSessionLockManagerV1>,
        locked_events: u32,
        finished_events: u32,
        configures: Vec<(u32, u32, u32)>,
    }

    impl WlDispatch<WlRegistry, ()> for MinimalLockerClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &WlConnection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" if state.compositor.is_none() => {
                        state.compositor =
                            Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                    }
                    "wl_shm" if state.shm.is_none() => {
                        state.shm =
                            Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                    }
                    "wl_output" if state.output.is_none() => {
                        state.output =
                            Some(registry.bind::<ClientOutput, _, _>(name, version.min(4), qh, ()));
                    }
                    "ext_session_lock_manager_v1" if state.lock_manager.is_none() => {
                        state.lock_manager = Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    wayland_client::delegate_noop!(MinimalLockerClient: ignore WlCompositor);
    wayland_client::delegate_noop!(MinimalLockerClient: ignore ClientSurface);
    wayland_client::delegate_noop!(MinimalLockerClient: ignore WlShm);
    wayland_client::delegate_noop!(MinimalLockerClient: ignore WlShmPool);
    wayland_client::delegate_noop!(MinimalLockerClient: ignore WlBuffer);
    wayland_client::delegate_noop!(MinimalLockerClient: ignore ClientOutput);
    wayland_client::delegate_noop!(MinimalLockerClient: ignore ExtSessionLockManagerV1);

    impl WlDispatch<ExtSessionLockV1, ()> for MinimalLockerClient {
        fn event(
            state: &mut Self,
            _: &ExtSessionLockV1,
            event: ext_session_lock_v1::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_session_lock_v1::Event::Locked => state.locked_events += 1,
                ext_session_lock_v1::Event::Finished => state.finished_events += 1,
                _ => {}
            }
        }
    }

    impl WlDispatch<ExtSessionLockSurfaceV1, ()> for MinimalLockerClient {
        fn event(
            state: &mut Self,
            _: &ExtSessionLockSurfaceV1,
            event: ext_session_lock_surface_v1::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_session_lock_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } = event
            {
                state.configures.push((serial, width, height));
            }
        }
    }

    pub(super) struct Locker {
        client: MinimalLockerClient,
        _registry: WlRegistry,
        qh: QueueHandle<MinimalLockerClient>,
        queue: EventQueue<MinimalLockerClient>,
        conn: WlConnection,
    }

    impl Locker {
        pub(super) fn connect(display: &mut Display<KylverState>) -> Self {
            let (srv_l1, cli_l1) = UnixStream::pair().expect("locker pair");
            display
                .handle()
                .insert_client(srv_l1, Arc::new(ClientState::default()))
                .expect("insert locker");
            let l1_conn = WlConnection::from_socket(cli_l1).expect("locker conn");
            let l1_queue = l1_conn.new_event_queue::<MinimalLockerClient>();
            let l1_qh = l1_queue.handle();
            let registry = l1_conn.display().get_registry(&l1_qh, ());
            let l1 = MinimalLockerClient::default();
            Self {
                client: l1,
                _registry: registry,
                qh: l1_qh,
                queue: l1_queue,
                conn: l1_conn,
            }
        }

        fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
            let Self {
                client,
                queue,
                conn,
                ..
            } = self;
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                let _ = queue.dispatch_pending(client);
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                let _ = queue.dispatch_pending(client);
            }
        }

        pub(super) fn confirm_lock(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
        ) -> LockSurface {
            self.pump(display, state);

            let mgr = self.client.lock_manager.clone().expect("lock manager");
            let comp = self.client.compositor.clone().expect("compositor");
            let shm = self.client.shm.clone().expect("shm");
            let out_res = self.client.output.clone().expect("output");
            let lock_res = mgr.lock(&self.qh, ());
            self.pump(display, state);
            assert_eq!(self.client.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            self.pump(display, state);
            assert_eq!(self.client.locked_events, 1);
            let surf = comp.create_surface(&self.qh, ());
            let role = lock_res.get_lock_surface(&surf, &out_res, &self.qh, ());
            self.pump(display, state);
            let &(serial, w, h) = self.client.configures.last().expect("configure");
            let (file, pool, buf) = make_shm_buffer(&shm, &self.qh, w, h);
            role.ack_configure(serial);
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            self.pump(display, state);
            assert!(state.is_session_lock_secure());
            LockSurface {
                _buffer: buf,
                _pool: pool,
                _file: file,
                _role: role,
                _surface: surf,
                _lock: lock_res,
                _output: out_res,
                _shm: shm,
                _compositor: comp,
                _manager: mgr,
            }
        }

        pub(super) fn assert_finished(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
        ) {
            self.pump(display, state);
            assert_eq!(self.client.finished_events, 1);
        }
    }

    // Keep the client resources alive through unlock and the subsequent timeout cycle.
    pub(super) struct LockSurface {
        _buffer: WlBuffer,
        _pool: WlShmPool,
        _file: File,
        _role: ExtSessionLockSurfaceV1,
        _surface: ClientSurface,
        _lock: ExtSessionLockV1,
        _output: ClientOutput,
        _shm: WlShm,
        _compositor: WlCompositor,
        _manager: ExtSessionLockManagerV1,
    }

    fn make_shm_buffer(
        shm: &WlShm,
        qh: &QueueHandle<MinimalLockerClient>,
        width: u32,
        height: u32,
    ) -> (File, WlShmPool, WlBuffer) {
        let stride = i32::try_from(width * 4).expect("stride fits i32");
        let size = i32::try_from(width * height * 4).expect("size fits i32");
        let mut file = tempfile::tempfile().expect("create shm tempfile");
        let pixels = vec![0xFF_u8; usize::try_from(size).expect("size fits usize")];
        file.write_all(&pixels).expect("write shm pixels");
        file.flush().expect("flush shm file");
        let pool = shm.create_pool(file.as_fd(), size, qh, ());
        let buffer = pool.create_buffer(
            0,
            i32::try_from(width).expect("w fits i32"),
            i32::try_from(height).expect("h fits i32"),
            stride,
            ShmFormat::Xrgb8888,
            qh,
            (),
        );
        (file, pool, buffer)
    }
}
