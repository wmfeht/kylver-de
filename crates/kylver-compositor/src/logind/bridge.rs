// SPDX-License-Identifier: MIT

use super::*;

/// Non-blocking `systemd-logind` system D-Bus bridge managing session `Lock`/`Unlock` signals,
/// pre-suspend `"delay"` sleep inhibition, hardware lid/power `"block"` inhibitors, authoritative
/// `LidClosed` state monitoring, and system power RPCs (`Suspend`, `Reboot`, `PowerOff`).
pub struct LogindBridge {
    runtime: Option<tokio::runtime::Runtime>,
    shutdown_tx: watch::Sender<bool>,
    connected: Arc<AtomicBool>,
    startup_settled: Arc<AtomicBool>,
    event_rx: mpsc::Receiver<LogindEvent>,
    control_tx: Option<tokio_mpsc::UnboundedSender<LogindControl>>,
    coordinator: SleepInhibitCoordinator,
    config: LogindConfig,
    session_path: Option<String>,
    lid_closed: Option<bool>,
}

impl LogindBridge {
    /// Starts the background `systemd-logind` bridge against the system D-Bus (`DBUS_SYSTEM_BUS_ADDRESS`
    /// if set, otherwise `/run/dbus/system_bus_socket`), degrading silently to
    /// [`SleepInhibitState::Offline`] when the system bus socket is absent.
    #[must_use]
    pub fn try_start(config: LogindConfig, waker: Option<WakeCallback>) -> Self {
        let env_addr = std::env::var("DBUS_SYSTEM_BUS_ADDRESS")
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());

        if let Some(addr) = env_addr {
            return Self::try_start_with_address(Some(addr.as_str()), config, waker);
        }

        if !Path::new(DEFAULT_SYSTEM_BUS_SOCKET).exists() {
            debug!(
                socket = DEFAULT_SYSTEM_BUS_SOCKET,
                "system D-Bus socket absent; LogindBridge running in offline no-op mode"
            );
            return Self::offline(config);
        }

        let default_addr = format!("unix:path={DEFAULT_SYSTEM_BUS_SOCKET}");
        Self::try_start_with_address(Some(default_addr.as_str()), config, waker)
    }

    /// Starts the background `systemd-logind` bridge against an explicit D-Bus address (or `None`
    /// for immediate offline no-op mode without spawning a background runtime).
    #[must_use]
    pub fn try_start_with_address(
        address: Option<&str>,
        config: LogindConfig,
        waker: Option<WakeCallback>,
    ) -> Self {
        let Some(raw_addr) = address.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::offline(config);
        };

        let parsed_addr = match Address::try_from(raw_addr) {
            Ok(addr) => addr,
            Err(err) => {
                warn!(
                    address = raw_addr,
                    error = %err,
                    "invalid system D-Bus address; LogindBridge running in offline no-op mode"
                );
                return Self::offline(config);
            }
        };

        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(2)
            .thread_name("kylver-logind")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to build tokio runtime for LogindBridge; continuing offline"
                );
                return Self::offline(config);
            }
        };

        let (event_tx, event_rx) = mpsc::channel();
        let (control_tx, control_rx) = tokio_mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let connected = Arc::new(AtomicBool::new(false));
        let startup_settled = Arc::new(AtomicBool::new(false));

        let ctx = LogindTaskContext {
            config,
            event_tx,
            waker,
            control_rx,
            shutdown_rx,
            connected: Arc::clone(&connected),
            startup_settled: Arc::clone(&startup_settled),
        };

        runtime.spawn(async move {
            task::run_logind_task(parsed_addr, ctx).await;
        });

        Self {
            runtime: Some(runtime),
            shutdown_tx,
            connected,
            startup_settled,
            event_rx,
            control_tx: Some(control_tx),
            coordinator: SleepInhibitCoordinator::offline(),
            config,
            session_path: None,
            lid_closed: None,
        }
    }

    /// Creates an immediate offline [`LogindBridge`] that performs no D-Bus I/O and spawns no
    /// background runtime.
    #[must_use]
    pub fn offline(config: LogindConfig) -> Self {
        let (_event_tx, event_rx) = mpsc::channel();
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        Self {
            runtime: None,
            shutdown_tx,
            connected: Arc::new(AtomicBool::new(false)),
            startup_settled: Arc::new(AtomicBool::new(true)),
            event_rx,
            control_tx: None,
            coordinator: SleepInhibitCoordinator::offline(),
            config,
            session_path: None,
            lid_closed: None,
        }
    }

    /// Returns `true` when the background `org.freedesktop.login1` connection is active.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Returns `true` once the initial connection attempt has either connected or settled offline.
    #[must_use]
    pub fn is_startup_settled(&self) -> bool {
        self.startup_settled.load(Ordering::Acquire)
    }

    /// Returns the current [`SleepInhibitState`] tracked by [`SleepInhibitCoordinator`].
    #[must_use]
    pub const fn sleep_state(&self) -> SleepInhibitState {
        self.coordinator.state()
    }

    /// Returns the resolved `org.freedesktop.login1.Session` object path once connected.
    #[must_use]
    pub fn session_path(&self) -> Option<&str> {
        self.session_path.as_deref()
    }

    /// Returns the active [`LogindConfig`].
    #[must_use]
    pub const fn config(&self) -> LogindConfig {
        self.config
    }

    /// Updates [`LogindConfig`] dynamically and refreshes the hardware switch `"block"` inhibitor
    /// on the background task if lid/power inhibition changed.
    pub fn set_config(&mut self, config: LogindConfig) {
        let prev_hw = self.config.hardware_inhibit_what();
        let next_hw = config.hardware_inhibit_what();
        self.config = config;
        if prev_hw != next_hw {
            self.send_control(LogindControl::UpdateHardwareInhibitor(next_hw));
        }
    }

    /// Returns the remaining duration until the 4 s pre-suspend lock safety deadline if waiting to
    /// release the sleep delay inhibitor, so backend event loops can sleep without busy-polling.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.coordinator.next_deadline(now)
    }

    /// Queues a non-blocking `org.freedesktop.login1.Manager.Suspend(true)` RPC on the background
    /// task.
    ///
    /// Returns `true` if queued, or `false` when offline.
    pub fn suspend(&self) -> bool {
        self.send_control(LogindControl::Suspend)
    }

    /// Queues a non-blocking `org.freedesktop.login1.Manager.Reboot(true)` RPC on the background
    /// task.
    ///
    /// Returns `true` if queued, or `false` when offline.
    pub fn reboot(&self) -> bool {
        self.send_control(LogindControl::Reboot)
    }

    /// Returns the last authoritative `org.freedesktop.login1.Manager.LidClosed` state reported
    /// by `systemd-logind`, or `None` when offline or unavailable.
    #[must_use]
    pub const fn lid_closed(&self) -> Option<bool> {
        self.lid_closed
    }

    /// Queues a non-blocking re-query of `org.freedesktop.login1.Manager.LidClosed` on the
    /// background task (e.g. after VT reactivation).
    ///
    /// Returns `true` if queued, or `false` when offline.
    pub fn request_lid_state_refresh(&self) -> bool {
        self.send_control(LogindControl::QueryLidClosed)
    }

    /// Queues a non-blocking `org.freedesktop.login1.Manager.PowerOff(true)` RPC on the background
    /// task.
    ///
    /// Returns `true` if queued, or `false` when offline.
    pub fn power_off(&self) -> bool {
        self.send_control(LogindControl::PowerOff)
    }

    /// Drains queued `systemd-logind` events, drives [`SleepInhibitCoordinator`] using
    /// `state.is_session_lock_secure() && frame_submitted_while_locked`, handles trusted `Lock` /
    /// admin `Unlock` / `PrepareForSleep` / resume DPMS wake / authoritative `LidClosed` updates,
    /// and ticks the 4 s safety deadline.
    pub fn poll(
        &mut self,
        state: &mut KylverState,
        frame_submitted_while_locked: bool,
        now: Instant,
    ) -> LogindPollOutcome {
        let _ = state.poll_session_lock();
        let mut outcome = LogindPollOutcome::default();

        while let Ok(event) = self.event_rx.try_recv() {
            outcome.handled_any = true;
            match event {
                LogindEvent::Connected { session_path } => {
                    self.session_path = Some(session_path);
                    self.coordinator.mark_armed();
                }
                LogindEvent::Disconnected => {
                    self.session_path = None;
                    self.lid_closed = None;
                    self.coordinator.mark_offline();
                    outcome.lid_update =
                        merge_lid_update(outcome.lid_update, LogindLidUpdate::Unavailable);
                }
                LogindEvent::Lock => Self::lock_session(state, &mut outcome),
                LogindEvent::Unlock => {
                    if state.admin_unlock_from_logind() {
                        outcome.admin_unlocked = true;
                    }
                }
                LogindEvent::PrepareForSleep(before_sleep) => {
                    let already_secure =
                        state.is_session_lock_secure() && frame_submitted_while_locked;
                    let action = self.coordinator.on_prepare_for_sleep(
                        before_sleep,
                        already_secure,
                        self.config.lock_on_sleep,
                        now,
                    );
                    self.apply_coordinator_action(state, action, &mut outcome);
                }
                LogindEvent::LidClosedSynced(closed) => {
                    self.lid_closed = Some(closed);
                    outcome.lid_update =
                        merge_lid_update(outcome.lid_update, LogindLidUpdate::Synced(closed));
                }
                LogindEvent::LidClosedChanged(closed) => {
                    self.lid_closed = Some(closed);
                    outcome.lid_update =
                        merge_lid_update(outcome.lid_update, LogindLidUpdate::Changed(closed));
                }
                LogindEvent::LidMonitoringUnavailable => {
                    self.lid_closed = None;
                    outcome.lid_update =
                        merge_lid_update(outcome.lid_update, LogindLidUpdate::Unavailable);
                }
            }
        }

        // Check lock readiness BEFORE safety deadline so a timely commit + presented locked frame
        // never logs a false timeout warning.
        let secure_and_presented = state.is_session_lock_secure() && frame_submitted_while_locked;
        let secure_action = self
            .coordinator
            .on_lock_secure_changed(secure_and_presented);
        self.apply_pending_action(state, secure_action, &mut outcome);
        let tick_action = self.coordinator.on_deadline_tick(now);
        self.apply_pending_action(state, tick_action, &mut outcome);
        outcome
    }

    fn lock_session(state: &mut KylverState, outcome: &mut LogindPollOutcome) {
        if !state.core.is_locked() {
            state.dispatch(Action::LockSession);
            outcome.locked_session = true;
        }
        state.needs_redraw = true;
    }

    fn apply_pending_action(
        &self,
        state: &mut KylverState,
        action: SleepInhibitAction,
        outcome: &mut LogindPollOutcome,
    ) {
        if action != SleepInhibitAction::Noop {
            outcome.handled_any = true;
            self.apply_coordinator_action(state, action, outcome);
        }
    }

    fn apply_coordinator_action(
        &self,
        state: &mut KylverState,
        action: SleepInhibitAction,
        outcome: &mut LogindPollOutcome,
    ) {
        match action {
            SleepInhibitAction::Noop => {}
            SleepInhibitAction::TriggerLockAndWait => Self::lock_session(state, outcome),
            SleepInhibitAction::ReleaseInhibitorNow => {
                let _ = self.send_control(LogindControl::ReleaseSleepInhibitor);
                outcome.released_sleep_inhibitor = true;
            }
            SleepInhibitAction::ReacquireInhibitorAndWake => {
                let _ = self.send_control(LogindControl::ReacquireSleepInhibitor);
                state.dispatch(Action::SetDpms(DpmsMode::On));
                state.needs_redraw = true;
                outcome.resumed_from_sleep = true;
            }
        }
    }

    fn send_control(&self, ctrl: LogindControl) -> bool {
        match self.control_tx {
            Some(ref tx) => tx.send(ctrl).is_ok(),
            None => false,
        }
    }

    #[cfg(test)]
    pub(super) fn with_mock_channels_for_test(
        config: LogindConfig,
        initial_state: SleepInhibitState,
    ) -> (
        Self,
        mpsc::Sender<LogindEvent>,
        tokio_mpsc::UnboundedReceiver<LogindControl>,
    ) {
        let (event_tx, event_rx) = mpsc::channel();
        let (control_tx, control_rx) = tokio_mpsc::unbounded_channel();
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let bridge = Self {
            runtime: None,
            shutdown_tx,
            connected: Arc::new(AtomicBool::new(initial_state != SleepInhibitState::Offline)),
            startup_settled: Arc::new(AtomicBool::new(true)),
            event_rx,
            control_tx: Some(control_tx),
            coordinator: SleepInhibitCoordinator::with_timeout(
                initial_state,
                DEFAULT_SLEEP_LOCK_TIMEOUT,
            ),
            config,
            session_path: Some(LOGIND_SESSION_AUTO_PATH.to_owned()),
            lid_closed: None,
        };
        (bridge, event_tx, control_rx)
    }
}

impl Drop for LogindBridge {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.control_tx = None;
        if let Some(runtime) = self.runtime.take() {
            // Bounded shutdown gives the background task a brief window to drop held inhibitor
            // FDs cleanly without ever blocking compositor exit indefinitely.
            runtime.shutdown_timeout(LOGIND_SHUTDOWN_TIMEOUT);
        }
    }
}
