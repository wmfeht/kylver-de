//! `systemd-logind` system D-Bus bridge (`org.freedesktop.login1`) for session lock/unlock
//! signals, pre-suspend `"delay"` sleep inhibition, hardware lid/power `"block"` inhibitors, and
//! non-blocking system power actions (`Suspend`, `Reboot`, `PowerOff`).
//!
//! Runs a lightweight single-threaded background `tokio` runtime (`kylver-logind`) that degrades
//! gracefully to [`SleepInhibitState::Offline`] whenever `/run/dbus/system_bus_socket` is absent
//! or `org.freedesktop.login1` is unavailable (CI, containers, non-systemd environments).

use std::{
    collections::HashMap,
    fs,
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

use kylver_core::{Action, DpmsMode, LidCloseAction, PowerButtonAction};
use serde::Deserialize;
use tokio::sync::{mpsc as tokio_mpsc, watch};
use tracing::{debug, info, warn};
use zbus::{
    Address, Connection, Proxy,
    export::futures_core::Stream,
    fdo::{PropertiesChangedStream, PropertiesProxy},
    proxy::{CacheProperties, SignalStream},
    zvariant::{OwnedFd, OwnedObjectPath, Value},
};

use crate::{
    dbus::{DbusCommand, WakeCallback},
    dpms::DrmLockPowerPolicy,
    state::KylverState,
};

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

/// Configuration controlling `systemd-logind` pre-suspend locking and hardware switch block
/// inhibitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogindConfig {
    /// Automatically lock the session before system suspend on `PrepareForSleep(true)`.
    pub lock_on_sleep: bool,
    /// Hold a `"handle-lid-switch"` `"block"` inhibitor so `systemd-logind` does not race
    /// Kylver's laptop lid-close / clamshell policy.
    pub inhibit_lid_switch: bool,
    /// Hold a `"handle-power-key"` `"block"` inhibitor so `systemd-logind` does not race
    /// Kylver's hardware power button policy.
    pub inhibit_power_key: bool,
}

impl Default for LogindConfig {
    fn default() -> Self {
        Self {
            lock_on_sleep: true,
            inhibit_lid_switch: true,
            inhibit_power_key: true,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ShellConfigLogindEnvelope {
    lock: PartialLogindLockTable,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct PartialLogindLockTable {
    lock_on_sleep: bool,
    lid_close_action: LidCloseAction,
    power_button_action: PowerButtonAction,
}

impl Default for PartialLogindLockTable {
    fn default() -> Self {
        Self {
            lock_on_sleep: true,
            lid_close_action: LidCloseAction::LockAndSuspend,
            power_button_action: PowerButtonAction::ShowPowerMenu,
        }
    }
}

impl LogindConfig {
    /// Derives [`LogindConfig`] from lock-on-sleep and hardware switch action settings (mirroring
    /// `LockConfig` in `kylver-services`).
    #[must_use]
    pub const fn from_actions(
        lock_on_sleep: bool,
        lid_close_action: LidCloseAction,
        power_button_action: PowerButtonAction,
    ) -> Self {
        Self {
            lock_on_sleep,
            inhibit_lid_switch: !matches!(lid_close_action, LidCloseAction::Ignore),
            inhibit_power_key: !matches!(power_button_action, PowerButtonAction::Ignore),
        }
    }

    /// Parses `[lock]` fields (`lock_on_sleep`, `lid_close_action`, `power_button_action`) from a
    /// `shell.toml` string, returning defaults for any omitted fields.
    ///
    /// # Errors
    /// Returns an error if `raw` is not valid TOML or contains incompatible field types under
    /// `[lock]`.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let parsed: ShellConfigLogindEnvelope = toml::from_str(raw)?;
        Ok(Self::from_actions(
            parsed.lock.lock_on_sleep,
            parsed.lock.lid_close_action,
            parsed.lock.power_button_action,
        ))
    }

    /// Loads [`LogindConfig`] from `path`, falling back to [`Self::default`] when the file is
    /// absent or cannot be parsed.
    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        if !path.is_file() {
            return Self::default();
        }
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read shell.toml for logind inhibitor policy; using defaults"
                );
                return Self::default();
            }
        };
        match Self::from_toml_str(&raw) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse [lock] in shell.toml for logind policy; using defaults"
                );
                Self::default()
            }
        }
    }

    /// Loads [`LogindConfig`] from [`DrmLockPowerPolicy::default_config_path`], falling back to
    /// defaults when absent.
    #[must_use]
    pub fn load_default() -> Self {
        match DrmLockPowerPolicy::default_config_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::default(),
        }
    }

    /// Returns the colon-separated `what` string for the hardware switch `"block"` inhibitor, or
    /// `None` when both lid-switch and power-key inhibition are disabled.
    #[must_use]
    pub const fn hardware_inhibit_what(&self) -> Option<&'static str> {
        inhibit_what_string(self.inhibit_lid_switch, self.inhibit_power_key)
    }
}

/// Builds the `systemd-logind` `Inhibit` `what` string for hardware switch block inhibition.
///
/// - `(true, true)` → `Some("handle-lid-switch:handle-power-key")`
/// - `(true, false)` → `Some("handle-lid-switch")`
/// - `(false, true)` → `Some("handle-power-key")`
/// - `(false, false)` → `None`
#[must_use]
pub const fn inhibit_what_string(
    inhibit_lid_switch: bool,
    inhibit_power_key: bool,
) -> Option<&'static str> {
    match (inhibit_lid_switch, inhibit_power_key) {
        (true, true) => Some("handle-lid-switch:handle-power-key"),
        (true, false) => Some("handle-lid-switch"),
        (false, true) => Some("handle-power-key"),
        (false, false) => None,
    }
}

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

/// Parsed outcome from an `org.freedesktop.DBus.Properties.PropertiesChanged` signal emitted on
/// `/org/freedesktop/login1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidClosedPropertyChange {
    /// `changed_properties` contained [`LOGIND_LID_CLOSED_PROPERTY`] with a boolean value.
    Value(bool),
    /// `invalidated_properties` listed [`LOGIND_LID_CLOSED_PROPERTY`] without an inline value;
    /// callers should re-query `LidClosed` via `org.freedesktop.DBus.Properties.Get`.
    Invalidated,
    /// The signal targeted a different interface, lacked `LidClosed`, or carried a non-boolean
    /// value.
    Ignored,
}

/// Parses an `org.freedesktop.DBus.Properties.PropertiesChanged` payload from
/// `/org/freedesktop/login1` for [`LOGIND_MANAGER_INTERFACE`] / [`LOGIND_LID_CLOSED_PROPERTY`].
#[must_use]
pub fn parse_logind_lid_closed_properties_changed<'a>(
    interface_name: &str,
    changed_properties: &HashMap<&'a str, Value<'a>>,
    invalidated_properties: &[&'a str],
) -> LidClosedPropertyChange {
    if interface_name != LOGIND_MANAGER_INTERFACE {
        return LidClosedPropertyChange::Ignored;
    }
    if let Some(value) = changed_properties.get(LOGIND_LID_CLOSED_PROPERTY) {
        return match bool::try_from(value) {
            Ok(closed) => LidClosedPropertyChange::Value(closed),
            Err(_) => LidClosedPropertyChange::Ignored,
        };
    }
    if invalidated_properties.contains(&LOGIND_LID_CLOSED_PROPERTY) {
        return LidClosedPropertyChange::Invalidated;
    }
    LidClosedPropertyChange::Ignored
}

/// Events forwarded from the background `systemd-logind` system D-Bus task to the compositor main
/// loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogindEvent {
    /// Background task connected to `org.freedesktop.login1` and acquired the sleep inhibitor.
    Connected {
        /// Resolved `org.freedesktop.login1.Session` object path.
        session_path: String,
    },
    /// System D-Bus connection closed or became unavailable.
    Disconnected,
    /// `org.freedesktop.login1.Session.Lock` received (`loginctl lock-session`).
    Lock,
    /// Trusted `org.freedesktop.login1.Session.Unlock` received (`loginctl unlock-session`).
    Unlock,
    /// `org.freedesktop.login1.Manager.PrepareForSleep(before_sleep)` received.
    PrepareForSleep(bool),
    /// Authoritative `org.freedesktop.login1.Manager.LidClosed` snapshot queried on startup,
    /// system resume (`PrepareForSleep(false)`), or VT reactivation.
    LidClosedSynced(bool),
    /// Live `org.freedesktop.login1.Manager.LidClosed` transition received via
    /// `org.freedesktop.DBus.Properties.PropertiesChanged`.
    LidClosedChanged(bool),
    /// `org.freedesktop.login1.Manager.LidClosed` monitoring stopped (e.g. `PropertiesChanged`
    /// stream ended); compositor should fall back to `libinput` `Switch::Lid`.
    LidMonitoringUnavailable,
}

impl LogindEvent {
    /// Maps session/power lifecycle signals to their corresponding [`DbusCommand`] for diagnostic
    /// or event-bus interop.
    #[must_use]
    pub const fn to_dbus_command(&self) -> Option<DbusCommand> {
        match self {
            Self::Lock => Some(DbusCommand::LockSession),
            Self::Unlock => Some(DbusCommand::UnlockSession),
            Self::PrepareForSleep(true) => Some(DbusCommand::PrepareForSleep),
            Self::PrepareForSleep(false) => Some(DbusCommand::SystemResume),
            Self::Connected { .. }
            | Self::Disconnected
            | Self::LidClosedSynced(_)
            | Self::LidClosedChanged(_)
            | Self::LidMonitoringUnavailable => None,
        }
    }
}

/// Authoritative `org.freedesktop.login1.Manager.LidClosed` update surfaced by
/// [`LogindBridge::poll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogindLidUpdate {
    /// Snapshot queried on startup, `PrepareForSleep(false)` resume, or VT reactivation.
    Synced(bool),
    /// Live `PropertiesChanged` transition on `org.freedesktop.login1.Manager.LidClosed`.
    Changed(bool),
    /// `systemd-logind` disconnected or lid property monitoring stopped; fall back to `libinput`.
    Unavailable,
}

const fn merge_lid_update(
    prev: Option<LogindLidUpdate>,
    next: LogindLidUpdate,
) -> Option<LogindLidUpdate> {
    match (prev, next) {
        (Some(LogindLidUpdate::Changed(prev_closed)), LogindLidUpdate::Synced(next_closed))
            if prev_closed == next_closed =>
        {
            Some(LogindLidUpdate::Changed(prev_closed))
        }
        (_, other) => Some(other),
    }
}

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
            address: parsed_addr,
            config,
            event_tx,
            waker,
            control_rx,
            shutdown_rx,
            connected: Arc::clone(&connected),
            startup_settled: Arc::clone(&startup_settled),
        };

        runtime.spawn(async move {
            run_logind_task(ctx).await;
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
                LogindEvent::Lock => {
                    if !state.core.is_locked() {
                        state.dispatch(Action::LockSession);
                        outcome.locked_session = true;
                    }
                    state.needs_redraw = true;
                }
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
        if secure_action != SleepInhibitAction::Noop {
            outcome.handled_any = true;
            self.apply_coordinator_action(state, secure_action, &mut outcome);
        }

        let tick_action = self.coordinator.on_deadline_tick(now);
        if tick_action != SleepInhibitAction::Noop {
            outcome.handled_any = true;
            self.apply_coordinator_action(state, tick_action, &mut outcome);
        }

        outcome
    }

    fn apply_coordinator_action(
        &self,
        state: &mut KylverState,
        action: SleepInhibitAction,
        outcome: &mut LogindPollOutcome,
    ) {
        match action {
            SleepInhibitAction::Noop => {}
            SleepInhibitAction::TriggerLockAndWait => {
                if !state.core.is_locked() {
                    state.dispatch(Action::LockSession);
                    outcome.locked_session = true;
                }
                state.needs_redraw = true;
            }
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
    fn with_mock_channels_for_test(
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

struct LogindTaskContext {
    address: Address,
    config: LogindConfig,
    event_tx: mpsc::Sender<LogindEvent>,
    waker: Option<WakeCallback>,
    control_rx: tokio_mpsc::UnboundedReceiver<LogindControl>,
    shutdown_rx: watch::Receiver<bool>,
    connected: Arc<AtomicBool>,
    startup_settled: Arc<AtomicBool>,
}

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    let _ = shutdown_rx.wait_for(|&stop| stop).await;
}

async fn next_stream_item<S>(stream: &mut S) -> Option<S::Item>
where
    S: Stream + Unpin,
{
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn next_opt_stream_item<S>(stream: &mut Option<S>) -> Option<S::Item>
where
    S: Stream + Unpin,
{
    match stream.as_mut() {
        Some(s) => next_stream_item(s).await,
        None => std::future::pending().await,
    }
}

fn emit_event(
    event_tx: &mpsc::Sender<LogindEvent>,
    waker: Option<&WakeCallback>,
    event: LogindEvent,
) {
    let _ = event_tx.send(event);
    if let Some(cb) = waker {
        cb();
    }
}

async fn acquire_inhibitor(
    manager: &Proxy<'_>,
    what: &str,
    why: &str,
    mode: &str,
) -> zbus::Result<OwnedFd> {
    match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.call::<_, _, OwnedFd>("Inhibit", &(what, INHIBIT_WHO, why, mode)),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(zbus::Error::Failure(format!(
            "timed out acquiring systemd-logind {mode} inhibitor for {what}"
        ))),
    }
}

async fn discover_session_path(manager: &Proxy<'_>) -> OwnedObjectPath {
    let pid = std::process::id();
    if let Ok(Ok(path)) = tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.call::<_, _, OwnedObjectPath>("GetSessionByPID", &(pid,)),
    )
    .await
    {
        debug!(pid, path = path.as_str(), "resolved logind session by PID");
        return path;
    }

    if let Some(session_id) = std::env::var("XDG_SESSION_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        && let Ok(Ok(path)) = tokio::time::timeout(
            LOGIND_CONNECT_TIMEOUT,
            manager.call::<_, _, OwnedObjectPath>("GetSession", &(session_id.as_str(),)),
        )
        .await
    {
        debug!(
            session_id = %session_id,
            path = path.as_str(),
            "resolved logind session via $XDG_SESSION_ID"
        );
        return path;
    }

    debug!(
        path = LOGIND_SESSION_AUTO_PATH,
        "falling back to /org/freedesktop/login1/session/auto"
    );
    OwnedObjectPath::try_from(LOGIND_SESSION_AUTO_PATH).unwrap_or_else(|_| {
        OwnedObjectPath::from(zbus::zvariant::ObjectPath::from_static_str_unchecked("/"))
    })
}

async fn run_logind_task(mut ctx: LogindTaskContext) {
    let builder = match zbus::connection::Builder::address(ctx.address) {
        Ok(b) => b,
        Err(err) => {
            debug!(error = %err, "failed to create system D-Bus builder; logind bridge offline");
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
    };

    let conn: Connection = tokio::select! {
        () = wait_for_shutdown(&mut ctx.shutdown_rx) => {
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
        res = tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, builder.build()) => {
            match res {
                Ok(Ok(conn)) => conn,
                Ok(Err(err)) => {
                    debug!(error = %err, "system D-Bus unreachable; LogindBridge continuing offline");
                    ctx.startup_settled.store(true, Ordering::Release);
                    return;
                }
                Err(_) => {
                    warn!(
                        timeout_ms = LOGIND_CONNECT_TIMEOUT.as_millis(),
                        "timed out connecting to system D-Bus; LogindBridge continuing offline"
                    );
                    ctx.startup_settled.store(true, Ordering::Release);
                    return;
                }
            }
        }
    };

    let manager_builder = match zbus::proxy::Builder::<Proxy<'static>>::new(&conn)
        .destination(LOGIND_BUS_NAME)
        .and_then(|b| b.path(LOGIND_MANAGER_PATH))
        .and_then(|b| b.interface(LOGIND_MANAGER_INTERFACE))
    {
        Ok(b) => b.cache_properties(CacheProperties::No),
        Err(err) => {
            warn!(error = %err, "failed to configure logind Manager proxy; continuing offline");
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
    };

    let manager: Proxy<'static> =
        match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, manager_builder.build()).await {
            Ok(Ok(proxy)) => proxy,
            Ok(Err(err)) => {
                debug!(error = %err, "failed to build logind Manager proxy; continuing offline");
                ctx.startup_settled.store(true, Ordering::Release);
                return;
            }
            Err(_) => {
                warn!("timed out building logind Manager proxy; continuing offline");
                ctx.startup_settled.store(true, Ordering::Release);
                return;
            }
        };

    let mut sleep_inhibitor: Option<OwnedFd> = tokio::select! {
        () = wait_for_shutdown(&mut ctx.shutdown_rx) => {
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
        res = acquire_inhibitor(&manager, "sleep", SLEEP_INHIBIT_WHY, "delay") => {
            match res {
                Ok(fd) => Some(fd),
                Err(err) => {
                    debug!(
                        error = %err,
                        "org.freedesktop.login1 unavailable or sleep Inhibit failed; LogindBridge offline"
                    );
                    ctx.startup_settled.store(true, Ordering::Release);
                    return;
                }
            }
        }
    };

    let mut hw_inhibitor: Option<OwnedFd> = if let Some(what) = ctx.config.hardware_inhibit_what() {
        match acquire_inhibitor(&manager, what, HARDWARE_INHIBIT_WHY, "block").await {
            Ok(fd) => {
                debug!(
                    what,
                    "acquired systemd-logind hardware switch block inhibitor"
                );
                Some(fd)
            }
            Err(err) => {
                warn!(
                    what,
                    error = %err,
                    "failed to acquire hardware switch block inhibitor; continuing with sleep lock"
                );
                None
            }
        }
    } else {
        None
    };

    let session_path = discover_session_path(&manager).await;

    let mut prepare_for_sleep_stream = match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.receive_signal("PrepareForSleep"),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            warn!(error = %err, "failed to subscribe to PrepareForSleep; LogindBridge offline");
            drop(sleep_inhibitor);
            drop(hw_inhibitor);
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
        Err(_) => {
            warn!("timed out subscribing to PrepareForSleep; LogindBridge offline");
            drop(sleep_inhibitor);
            drop(hw_inhibitor);
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
    };

    // Subscribe to `PropertiesChanged` on `/org/freedesktop/login1` BEFORE reading the initial
    // `LidClosed` property so no transition between the initial query and subscription is lost.
    let mut props_changed_stream = subscribe_manager_properties_changed(&conn).await;
    let initial_lid_closed = if props_changed_stream.is_some() {
        query_lid_closed(&manager).await
    } else {
        None
    };
    if initial_lid_closed.is_none() {
        props_changed_stream = None;
    }

    let (mut lock_stream, mut unlock_stream) =
        subscribe_session_lock_signals(&conn, &session_path).await;

    ctx.connected.store(true, Ordering::Release);
    ctx.startup_settled.store(true, Ordering::Release);
    info!(
        session_path = session_path.as_str(),
        lock_on_sleep = ctx.config.lock_on_sleep,
        hw_inhibit = ctx.config.hardware_inhibit_what().unwrap_or("none"),
        initial_lid_closed = ?initial_lid_closed,
        "kylver systemd-logind bridge active"
    );
    emit_event(
        &ctx.event_tx,
        ctx.waker.as_ref(),
        LogindEvent::Connected {
            session_path: session_path.as_str().to_owned(),
        },
    );
    if let Some(closed) = initial_lid_closed {
        emit_event(
            &ctx.event_tx,
            ctx.waker.as_ref(),
            LogindEvent::LidClosedSynced(closed),
        );
    }

    loop {
        tokio::select! {
            () = wait_for_shutdown(&mut ctx.shutdown_rx) => {
                debug!("shutting down kylver systemd-logind bridge task");
                break;
            }
            maybe_ctrl = ctx.control_rx.recv() => {
                let Some(ctrl) = maybe_ctrl else {
                    break;
                };
                if matches!(ctrl, LogindControl::QueryLidClosed) {
                    if props_changed_stream.is_some()
                        && let Some(closed) = query_lid_closed(&manager).await
                    {
                        debug!(
                            lid_closed = closed,
                            "re-synced org.freedesktop.login1.Manager.LidClosed on demand"
                        );
                        emit_event(
                            &ctx.event_tx,
                            ctx.waker.as_ref(),
                            LogindEvent::LidClosedSynced(closed),
                        );
                    }
                    continue;
                }
                handle_logind_control(
                    &manager,
                    ctrl,
                    &mut sleep_inhibitor,
                    &mut hw_inhibitor,
                )
                .await;
            }
            maybe_sleep = next_stream_item(&mut prepare_for_sleep_stream) => {
                let Some(msg) = maybe_sleep else {
                    debug!("PrepareForSleep signal stream ended; LogindBridge going offline");
                    break;
                };
                match msg.body().deserialize::<bool>() {
                    Ok(before_sleep) => {
                        info!(before_sleep, "received org.freedesktop.login1.Manager.PrepareForSleep");
                        if !before_sleep
                            && props_changed_stream.is_some()
                            && let Some(closed) = query_lid_closed(&manager).await
                        {
                            debug!(
                                lid_closed = closed,
                                "re-synced org.freedesktop.login1.Manager.LidClosed after system resume"
                            );
                            emit_event(
                                &ctx.event_tx,
                                ctx.waker.as_ref(),
                                LogindEvent::LidClosedSynced(closed),
                            );
                        }
                        emit_event(
                            &ctx.event_tx,
                            ctx.waker.as_ref(),
                            LogindEvent::PrepareForSleep(before_sleep),
                        );
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to deserialize PrepareForSleep signal argument");
                    }
                }
            }
            maybe_props = next_opt_stream_item(&mut props_changed_stream) => {
                let Some(signal) = maybe_props else {
                    debug!("logind PropertiesChanged signal stream ended; falling back to libinput lid state");
                    props_changed_stream = None;
                    emit_event(
                        &ctx.event_tx,
                        ctx.waker.as_ref(),
                        LogindEvent::LidMonitoringUnavailable,
                    );
                    continue;
                };
                match signal.args() {
                    Ok(args) => {
                        match parse_logind_lid_closed_properties_changed(
                            args.interface_name().as_str(),
                            args.changed_properties(),
                            args.invalidated_properties(),
                        ) {
                            LidClosedPropertyChange::Value(closed) => {
                                info!(
                                    lid_closed = closed,
                                    "received org.freedesktop.login1.Manager.LidClosed property change"
                                );
                                emit_event(
                                    &ctx.event_tx,
                                    ctx.waker.as_ref(),
                                    LogindEvent::LidClosedChanged(closed),
                                );
                            }
                            LidClosedPropertyChange::Invalidated => {
                                if let Some(closed) = query_lid_closed(&manager).await {
                                    info!(
                                        lid_closed = closed,
                                        "re-queried invalidated org.freedesktop.login1.Manager.LidClosed property"
                                    );
                                    emit_event(
                                        &ctx.event_tx,
                                        ctx.waker.as_ref(),
                                        LogindEvent::LidClosedChanged(closed),
                                    );
                                }
                            }
                            LidClosedPropertyChange::Ignored => {}
                        }
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "failed to deserialize logind PropertiesChanged signal arguments"
                        );
                    }
                }
            }
            maybe_lock = next_opt_stream_item(&mut lock_stream) => {
                if maybe_lock.is_some() {
                    info!("received org.freedesktop.login1.Session.Lock");
                    emit_event(&ctx.event_tx, ctx.waker.as_ref(), LogindEvent::Lock);
                } else {
                    lock_stream = None;
                }
            }
            maybe_unlock = next_opt_stream_item(&mut unlock_stream) => {
                if maybe_unlock.is_some() {
                    info!("received org.freedesktop.login1.Session.Unlock");
                    emit_event(&ctx.event_tx, ctx.waker.as_ref(), LogindEvent::Unlock);
                } else {
                    unlock_stream = None;
                }
            }
        }
    }

    drop(sleep_inhibitor);
    drop(hw_inhibitor);
    ctx.connected.store(false, Ordering::Release);
    emit_event(&ctx.event_tx, ctx.waker.as_ref(), LogindEvent::Disconnected);
    drop(conn);
}

async fn subscribe_manager_properties_changed(
    conn: &Connection,
) -> Option<PropertiesChangedStream> {
    let builder = match PropertiesProxy::builder(conn)
        .destination(LOGIND_BUS_NAME)
        .and_then(|b| b.path(LOGIND_MANAGER_PATH))
    {
        Ok(b) => b.cache_properties(CacheProperties::No),
        Err(err) => {
            warn!(
                error = %err,
                "failed to configure logind PropertiesProxy; falling back to libinput lid state"
            );
            return None;
        }
    };

    let props = match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, builder.build()).await {
        Ok(Ok(proxy)) => proxy,
        Ok(Err(err)) => {
            warn!(
                error = %err,
                "failed to build logind PropertiesProxy; falling back to libinput lid state"
            );
            return None;
        }
        Err(_) => {
            warn!("timed out building logind PropertiesProxy; falling back to libinput lid state");
            return None;
        }
    };

    match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, props.receive_properties_changed()).await {
        Ok(Ok(stream)) => Some(stream),
        Ok(Err(err)) => {
            warn!(
                error = %err,
                "failed to subscribe to logind PropertiesChanged; falling back to libinput lid state"
            );
            None
        }
        Err(_) => {
            warn!(
                "timed out subscribing to logind PropertiesChanged; falling back to libinput lid state"
            );
            None
        }
    }
}

async fn query_lid_closed(manager: &Proxy<'_>) -> Option<bool> {
    match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.get_property::<bool>(LOGIND_LID_CLOSED_PROPERTY),
    )
    .await
    {
        Ok(Ok(closed)) => Some(closed),
        Ok(Err(err)) => {
            debug!(
                error = %err,
                "failed to read org.freedesktop.login1.Manager.LidClosed property"
            );
            None
        }
        Err(_) => {
            warn!("timed out reading org.freedesktop.login1.Manager.LidClosed property");
            None
        }
    }
}

async fn subscribe_session_lock_signals(
    conn: &Connection,
    session_path: &OwnedObjectPath,
) -> (Option<SignalStream<'static>>, Option<SignalStream<'static>>) {
    let session_builder = match zbus::proxy::Builder::<Proxy<'_>>::new(conn)
        .destination(LOGIND_BUS_NAME)
        .and_then(|b| b.path(session_path.clone()))
        .and_then(|b| b.interface(LOGIND_SESSION_INTERFACE))
    {
        Ok(b) => b.cache_properties(CacheProperties::No),
        Err(err) => {
            warn!(
                path = session_path.as_str(),
                error = %err,
                "failed to configure logind Session proxy"
            );
            return (None, None);
        }
    };

    let session: Proxy<'_> =
        match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, session_builder.build()).await {
            Ok(Ok(proxy)) => proxy,
            Ok(Err(err)) => {
                warn!(
                    path = session_path.as_str(),
                    error = %err,
                    "failed to build logind Session proxy"
                );
                return (None, None);
            }
            Err(_) => {
                warn!(
                    path = session_path.as_str(),
                    "timed out building logind Session proxy"
                );
                return (None, None);
            }
        };

    let lock_stream =
        match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, session.receive_signal("Lock")).await {
            Ok(Ok(stream)) => Some(stream),
            Ok(Err(err)) => {
                warn!(error = %err, "failed to subscribe to logind Session.Lock");
                None
            }
            Err(_) => {
                warn!("timed out subscribing to logind Session.Lock");
                None
            }
        };

    let unlock_stream = match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        session.receive_signal("Unlock"),
    )
    .await
    {
        Ok(Ok(stream)) => Some(stream),
        Ok(Err(err)) => {
            warn!(error = %err, "failed to subscribe to logind Session.Unlock");
            None
        }
        Err(_) => {
            warn!("timed out subscribing to logind Session.Unlock");
            None
        }
    };

    (lock_stream, unlock_stream)
}

fn spawn_power_rpc(manager: &Proxy<'static>, method: &'static str) {
    let manager = manager.clone();
    tokio::spawn(async move {
        if let Err(err) = manager.call::<_, _, ()>(method, &(true,)).await {
            warn!(
                method,
                error = %err,
                "org.freedesktop.login1.Manager power RPC failed"
            );
        }
    });
}

async fn handle_logind_control(
    manager: &Proxy<'static>,
    ctrl: LogindControl,
    sleep_inhibitor: &mut Option<OwnedFd>,
    hw_inhibitor: &mut Option<OwnedFd>,
) {
    match ctrl {
        LogindControl::ReleaseSleepInhibitor => {
            if sleep_inhibitor.take().is_some() {
                debug!("released systemd-logind sleep delay inhibitor FD");
            }
        }
        LogindControl::ReacquireSleepInhibitor => {
            if sleep_inhibitor.is_none() {
                match acquire_inhibitor(manager, "sleep", SLEEP_INHIBIT_WHY, "delay").await {
                    Ok(fd) => {
                        *sleep_inhibitor = Some(fd);
                        debug!("reacquired systemd-logind sleep delay inhibitor FD");
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "failed to reacquire systemd-logind sleep delay inhibitor FD"
                        );
                    }
                }
            }
        }
        LogindControl::UpdateHardwareInhibitor(what) => {
            if let Some(what_str) = what {
                // Acquire the replacement inhibitor FD before dropping the previous one so
                // lid/power switches are never briefly uninhibited during config updates.
                match acquire_inhibitor(manager, what_str, HARDWARE_INHIBIT_WHY, "block").await {
                    Ok(fd) => {
                        *hw_inhibitor = Some(fd);
                        debug!(
                            what = what_str,
                            "reconfigured systemd-logind hardware switch block inhibitor"
                        );
                    }
                    Err(err) => {
                        warn!(
                            what = what_str,
                            error = %err,
                            "failed to update hardware switch block inhibitor; retaining previous inhibitor"
                        );
                    }
                }
            } else {
                *hw_inhibitor = None;
            }
        }
        LogindControl::QueryLidClosed => {}
        LogindControl::Suspend => spawn_power_rpc(manager, "Suspend"),
        LogindControl::Reboot => spawn_power_rpc(manager, "Reboot"),
        LogindControl::PowerOff => spawn_power_rpc(manager, "PowerOff"),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::Write,
        os::{fd::AsFd, unix::net::UnixStream},
        time::{Duration, Instant},
    };

    use kylver_core::{
        Action, DpmsMode, LidCloseAction, PowerButtonAction, SessionLockPhase, Size,
    };
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection as WlConnection, Dispatch as WlDispatch, EventQueue, QueueHandle,
        protocol::{
            wl_buffer::{self, WlBuffer},
            wl_compositor::{self, WlCompositor},
            wl_output::{self, WlOutput as ClientOutput},
            wl_registry::{self, WlRegistry},
            wl_shm::{self, Format as ShmFormat, WlShm},
            wl_shm_pool::{self, WlShmPool},
            wl_surface::{self, WlSurface as ClientSurface},
        },
    };
    use wayland_protocols::ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    };

    use super::*;
    use crate::state::ClientState;

    #[test]
    fn sleep_inhibit_coordinator_already_locked_fast_releases_immediately() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(30);
        let mut coord = SleepInhibitCoordinator::new();
        assert_eq!(coord.state(), SleepInhibitState::Armed);
        assert_eq!(coord.next_deadline(t0), None);

        // Already locked & presented -> immediate ReleaseInhibitorNow without waiting.
        assert_eq!(
            coord.on_prepare_for_sleep(true, true, true, t0),
            SleepInhibitAction::ReleaseInhibitorNow
        );
        assert_eq!(coord.state(), SleepInhibitState::Suspended);
        assert_eq!(coord.next_deadline(t0), None);

        // Wake from suspend -> re-arm + wake displays.
        assert_eq!(
            coord.on_prepare_for_sleep(false, true, true, t1),
            SleepInhibitAction::ReacquireInhibitorAndWake
        );
        assert_eq!(coord.state(), SleepInhibitState::Armed);
    }

    #[test]
    fn sleep_inhibit_coordinator_waits_for_locked_secure_then_releases_and_rearms_on_wake() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(500);
        let t2 = t0 + Duration::from_secs(10);
        let mut coord = SleepInhibitCoordinator::new();

        // Unlocked -> enters WaitingForLock with 4 s deadline and triggers lock.
        assert_eq!(
            coord.on_prepare_for_sleep(true, false, true, t0),
            SleepInhibitAction::TriggerLockAndWait
        );
        assert_eq!(
            coord.state(),
            SleepInhibitState::WaitingForLock {
                deadline: t0 + DEFAULT_SLEEP_LOCK_TIMEOUT,
            }
        );
        assert_eq!(coord.next_deadline(t0), Some(DEFAULT_SLEEP_LOCK_TIMEOUT));
        assert_eq!(
            coord.next_deadline(t1),
            Some(DEFAULT_SLEEP_LOCK_TIMEOUT - Duration::from_millis(500))
        );

        // Still not secure / no frame submitted yet -> stays WaitingForLock.
        assert_eq!(
            coord.on_lock_secure_changed(false),
            SleepInhibitAction::Noop
        );
        assert_eq!(coord.on_deadline_tick(t1), SleepInhibitAction::Noop);
        assert!(matches!(
            coord.state(),
            SleepInhibitState::WaitingForLock { .. }
        ));

        // Lock becomes secure + frame submitted -> releases inhibitor and enters Suspended.
        assert_eq!(
            coord.on_lock_secure_changed(true),
            SleepInhibitAction::ReleaseInhibitorNow
        );
        assert_eq!(coord.state(), SleepInhibitState::Suspended);
        assert_eq!(coord.next_deadline(t1), None);

        // Subsequent lock_secure_changed or deadline ticks while Suspended are Noops.
        assert_eq!(coord.on_lock_secure_changed(true), SleepInhibitAction::Noop);
        assert_eq!(
            coord.on_deadline_tick(t0 + Duration::from_secs(10)),
            SleepInhibitAction::Noop
        );

        // Resume (`PrepareForSleep(false)`) -> re-arms and wakes DPMS.
        assert_eq!(
            coord.on_prepare_for_sleep(false, true, true, t2),
            SleepInhibitAction::ReacquireInhibitorAndWake
        );
        assert_eq!(coord.state(), SleepInhibitState::Armed);

        // Duplicate `PrepareForSleep(false)` when already Armed is idempotent.
        assert_eq!(
            coord.on_prepare_for_sleep(false, true, true, t2),
            SleepInhibitAction::Noop
        );
    }

    #[test]
    fn sleep_inhibit_coordinator_releases_at_4s_safety_deadline_timeout() {
        let t0 = Instant::now();
        let before_deadline = t0 + Duration::from_millis(3999);
        let at_deadline = t0 + Duration::from_secs(4);
        let after_deadline = t0 + Duration::from_secs(5);
        let mut coord = SleepInhibitCoordinator::new();

        assert_eq!(
            coord.on_prepare_for_sleep(true, false, true, t0),
            SleepInhibitAction::TriggerLockAndWait
        );
        assert_eq!(
            coord.on_deadline_tick(before_deadline),
            SleepInhibitAction::Noop
        );
        assert_eq!(
            coord.next_deadline(before_deadline),
            Some(Duration::from_millis(1))
        );

        // At 4 s deadline: unconditionally releases inhibitor while compositor stays censored.
        assert_eq!(
            coord.on_deadline_tick(at_deadline),
            SleepInhibitAction::ReleaseInhibitorNow
        );
        assert_eq!(coord.state(), SleepInhibitState::Suspended);
        assert_eq!(coord.next_deadline(after_deadline), None);
        assert_eq!(
            coord.on_deadline_tick(after_deadline),
            SleepInhibitAction::Noop
        );
    }

    #[test]
    fn sleep_inhibit_coordinator_handles_duplicate_prepare_for_sleep_idempotently() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        let expected_deadline = t0 + DEFAULT_SLEEP_LOCK_TIMEOUT;
        let mut coord = SleepInhibitCoordinator::new();

        assert_eq!(
            coord.on_prepare_for_sleep(true, false, true, t0),
            SleepInhibitAction::TriggerLockAndWait
        );
        assert_eq!(
            coord.state(),
            SleepInhibitState::WaitingForLock {
                deadline: expected_deadline,
            }
        );

        // Duplicate PrepareForSleep(true) while WaitingForLock must NOT reset deadline or re-trigger.
        assert_eq!(
            coord.on_prepare_for_sleep(true, false, true, t1),
            SleepInhibitAction::Noop
        );
        assert_eq!(
            coord.state(),
            SleepInhibitState::WaitingForLock {
                deadline: expected_deadline,
            }
        );

        // Transition to Suspended, then send duplicate PrepareForSleep(true) -> must NOT double release.
        assert_eq!(
            coord.on_lock_secure_changed(true),
            SleepInhibitAction::ReleaseInhibitorNow
        );
        assert_eq!(coord.state(), SleepInhibitState::Suspended);
        assert_eq!(
            coord.on_prepare_for_sleep(true, true, true, t1),
            SleepInhibitAction::Noop
        );
        assert_eq!(coord.state(), SleepInhibitState::Suspended);

        // Early resume from WaitingForLock also transitions cleanly back to Armed.
        assert_eq!(
            coord.on_prepare_for_sleep(false, false, true, t1),
            SleepInhibitAction::ReacquireInhibitorAndWake
        );
        assert_eq!(
            coord.on_prepare_for_sleep(true, false, true, t1),
            SleepInhibitAction::TriggerLockAndWait
        );
        assert_eq!(
            coord.on_prepare_for_sleep(false, false, true, t1 + Duration::from_millis(200)),
            SleepInhibitAction::ReacquireInhibitorAndWake
        );
        assert_eq!(coord.state(), SleepInhibitState::Armed);
    }

    #[test]
    fn sleep_inhibit_coordinator_lock_on_sleep_false_and_offline_behave_cleanly() {
        let t0 = Instant::now();

        // `!lock_on_sleep` releases immediately without locking even when unlocked.
        let mut coord = SleepInhibitCoordinator::new();
        assert_eq!(
            coord.on_prepare_for_sleep(true, false, false, t0),
            SleepInhibitAction::ReleaseInhibitorNow
        );
        assert_eq!(coord.state(), SleepInhibitState::Suspended);

        // Offline ignores all transitions until armed.
        let mut offline = SleepInhibitCoordinator::offline();
        assert_eq!(offline.state(), SleepInhibitState::Offline);
        assert_eq!(
            offline.on_prepare_for_sleep(true, false, true, t0),
            SleepInhibitAction::Noop
        );
        assert_eq!(
            offline.on_prepare_for_sleep(false, false, true, t0),
            SleepInhibitAction::Noop
        );
        assert_eq!(
            offline.on_lock_secure_changed(true),
            SleepInhibitAction::Noop
        );
        assert_eq!(offline.on_deadline_tick(t0), SleepInhibitAction::Noop);
        assert_eq!(offline.next_deadline(t0), None);

        offline.mark_armed();
        assert_eq!(offline.state(), SleepInhibitState::Armed);
        offline.mark_offline();
        assert_eq!(offline.state(), SleepInhibitState::Offline);
    }

    #[test]
    fn inhibit_what_string_and_logind_config_cover_all_combinations() {
        assert_eq!(
            inhibit_what_string(true, true),
            Some("handle-lid-switch:handle-power-key")
        );
        assert_eq!(inhibit_what_string(true, false), Some("handle-lid-switch"));
        assert_eq!(inhibit_what_string(false, true), Some("handle-power-key"));
        assert_eq!(inhibit_what_string(false, false), None);

        let default_cfg = LogindConfig::default();
        assert!(default_cfg.lock_on_sleep);
        assert_eq!(
            default_cfg.hardware_inhibit_what(),
            Some("handle-lid-switch:handle-power-key")
        );

        let lid_only =
            LogindConfig::from_actions(true, LidCloseAction::LockOnly, PowerButtonAction::Ignore);
        assert_eq!(lid_only.hardware_inhibit_what(), Some("handle-lid-switch"));

        let power_only =
            LogindConfig::from_actions(false, LidCloseAction::Ignore, PowerButtonAction::Suspend);
        assert!(!power_only.lock_on_sleep);
        assert_eq!(power_only.hardware_inhibit_what(), Some("handle-power-key"));

        let none =
            LogindConfig::from_actions(true, LidCloseAction::Ignore, PowerButtonAction::Ignore);
        assert_eq!(none.hardware_inhibit_what(), None);

        let parsed = LogindConfig::from_toml_str(
            r#"
[lock]
lock_on_sleep = false
lid_close_action = "ignore"
power_button_action = "lock"
"#,
        )
        .expect("parse [lock] TOML");
        assert!(!parsed.lock_on_sleep);
        assert!(!parsed.inhibit_lid_switch);
        assert!(parsed.inhibit_power_key);
        assert_eq!(parsed.hardware_inhibit_what(), Some("handle-power-key"));
    }

    #[test]
    fn logind_bridge_degrades_gracefully_offline_when_system_bus_absent_or_nonexistent() {
        let cfg = LogindConfig::default();

        // 1. Absent address -> immediate offline no-op, zero runtime spawned.
        let offline = LogindBridge::try_start_with_address(None, cfg, None);
        assert!(offline.is_startup_settled());
        assert!(!offline.is_connected());
        assert_eq!(offline.sleep_state(), SleepInhibitState::Offline);
        assert_eq!(offline.next_deadline(Instant::now()), None);
        assert!(!offline.suspend());
        assert!(!offline.reboot());
        assert!(!offline.power_off());
        drop(offline);

        // 2. Nonexistent socket -> non-blocking startup, settles offline promptly, non-blocking drop.
        let bogus_addr = "unix:path=/tmp/kylver-nonexistent-logind-test-socket-999999/system_bus";
        let start = Instant::now();
        let bridge = LogindBridge::try_start_with_address(Some(bogus_addr), cfg, None);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "LogindBridge::try_start_with_address must never block compositor startup"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while !bridge.is_startup_settled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            bridge.is_startup_settled(),
            "unreachable system D-Bus must settle promptly"
        );
        assert!(!bridge.is_connected());
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Offline);

        let drop_start = Instant::now();
        drop(bridge);
        assert!(
            drop_start.elapsed() < Duration::from_millis(250),
            "LogindBridge::drop must not block indefinitely"
        );
    }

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

    impl WlDispatch<WlCompositor, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl WlDispatch<ClientSurface, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &ClientSurface,
            _: wl_surface::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl WlDispatch<WlShm, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl WlDispatch<WlShmPool, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl WlDispatch<WlBuffer, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &WlBuffer,
            _: wl_buffer::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl WlDispatch<ClientOutput, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &ClientOutput,
            _: wl_output::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl WlDispatch<ExtSessionLockManagerV1, ()> for MinimalLockerClient {
        fn event(
            _: &mut Self,
            _: &ExtSessionLockManagerV1,
            _: ext_session_lock_manager_v1::Event,
            _: &(),
            _: &WlConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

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

    fn pump_locker(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &WlConnection,
        queue: &mut EventQueue<MinimalLockerClient>,
        client: &mut MinimalLockerClient,
    ) {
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

    #[test]
    fn logind_bridge_poll_drives_pre_suspend_lock_readiness_admin_unlock_and_power_rpcs() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "test-logind-poll".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (mut bridge, event_tx, mut control_rx) = LogindBridge::with_mock_channels_for_test(
            LogindConfig::default(),
            SleepInhibitState::Armed,
        );

        // 1. Power RPCs queue control messages non-blockingly.
        assert!(bridge.suspend());
        assert!(bridge.reboot());
        assert!(bridge.power_off());
        assert_eq!(control_rx.try_recv().ok(), Some(LogindControl::Suspend));
        assert_eq!(control_rx.try_recv().ok(), Some(LogindControl::Reboot));
        assert_eq!(control_rx.try_recv().ok(), Some(LogindControl::PowerOff));

        // 2. PrepareForSleep(true) while unlocked locks session and holds inhibitor until BOTH
        //    `is_session_lock_secure()` AND `frame_submitted_while_locked` are true.
        let t0 = Instant::now();
        event_tx
            .send(LogindEvent::PrepareForSleep(true))
            .expect("send PrepareForSleep(true)");
        let out = bridge.poll(&mut state, false, t0);
        assert!(out.handled_any);
        assert!(out.locked_session);
        assert!(!out.released_sleep_inhibitor);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
        assert!(matches!(
            bridge.sleep_state(),
            SleepInhibitState::WaitingForLock { .. }
        ));
        assert!(control_rx.try_recv().is_err());

        // Connect locker, confirm lock, and commit lock surface -> `is_session_lock_secure() == true`.
        let (srv_l1, cli_l1) = UnixStream::pair().expect("locker pair");
        display
            .handle()
            .insert_client(srv_l1, Arc::new(ClientState::default()))
            .expect("insert locker");
        let l1_conn = WlConnection::from_socket(cli_l1).expect("locker conn");
        let mut l1_queue = l1_conn.new_event_queue::<MinimalLockerClient>();
        let l1_qh = l1_queue.handle();
        let _reg = l1_conn.display().get_registry(&l1_qh, ());
        let mut l1 = MinimalLockerClient::default();
        pump_locker(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);

        let mgr = l1.lock_manager.clone().expect("lock manager");
        let comp = l1.compositor.clone().expect("compositor");
        let shm = l1.shm.clone().expect("shm");
        let out_res = l1.output.clone().expect("output");
        let lock_res = mgr.lock(&l1_qh, ());
        pump_locker(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert_eq!(l1.locked_events, 0);
        assert!(state.mark_all_outputs_locked_frame_presented());
        pump_locker(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert_eq!(l1.locked_events, 1);
        let surf = comp.create_surface(&l1_qh, ());
        let role = lock_res.get_lock_surface(&surf, &out_res, &l1_qh, ());
        pump_locker(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        let &(serial, w, h) = l1.configures.last().expect("configure");
        let (_f, _p, buf) = make_shm_buffer(&shm, &l1_qh, w, h);
        role.ack_configure(serial);
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        pump_locker(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert!(state.is_session_lock_secure());

        // Lock surface committed, but DRM has NOT yet submitted a locked frame -> still waits!
        let t1 = t0 + Duration::from_millis(100);
        let out_pre_frame = bridge.poll(&mut state, false, t1);
        assert!(!out_pre_frame.released_sleep_inhibitor);
        assert!(control_rx.try_recv().is_err());

        // Locked DRM frame submitted -> releases sleep inhibitor FD immediately!
        let t2 = t0 + Duration::from_millis(120);
        let out_post_frame = bridge.poll(&mut state, true, t2);
        assert!(out_post_frame.released_sleep_inhibitor);
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Suspended);
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(LogindControl::ReleaseSleepInhibitor)
        );

        // 3. System resume (`PrepareForSleep(false)`) -> wakes DPMS and reacquires sleep inhibitor.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        assert!(!state.core.is_dpms_on());
        let t3 = t0 + Duration::from_secs(60);
        event_tx
            .send(LogindEvent::PrepareForSleep(false))
            .expect("send PrepareForSleep(false)");
        let out_resume = bridge.poll(&mut state, true, t3);
        assert!(out_resume.resumed_from_sleep);
        assert!(state.core.is_dpms_on());
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Armed);
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(LogindControl::ReacquireSleepInhibitor)
        );

        // 4. Trusted `LogindEvent::Unlock` (`loginctl unlock-session`) sends `finished()` to the
        //    active `ExtSessionLockV1` and unlocks cleanly.
        event_tx
            .send(LogindEvent::Unlock)
            .expect("send LogindEvent::Unlock");
        let out_unlock = bridge.poll(&mut state, true, t3);
        assert!(out_unlock.admin_unlocked);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
        pump_locker(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert_eq!(l1.finished_events, 1);

        // 5. `LogindEvent::Lock` locks again, and 4 s timeout releases sleep inhibitor while
        //    keeping the compositor censored if no locker commits in time.
        event_tx
            .send(LogindEvent::Lock)
            .expect("send LogindEvent::Lock");
        let out_lock = bridge.poll(&mut state, false, t3);
        assert!(out_lock.locked_session);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

        event_tx
            .send(LogindEvent::PrepareForSleep(true))
            .expect("send second PrepareForSleep(true)");
        let _ = bridge.poll(&mut state, false, t3);
        assert!(matches!(
            bridge.sleep_state(),
            SleepInhibitState::WaitingForLock { .. }
        ));
        let out_timeout = bridge.poll(&mut state, false, t3 + DEFAULT_SLEEP_LOCK_TIMEOUT);
        assert!(out_timeout.released_sleep_inhibitor);
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Suspended);
        assert_eq!(
            state.core.session_lock_phase(),
            SessionLockPhase::Locking,
            "timeout must release sleep inhibitor while keeping compositor locked & censored"
        );
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(LogindControl::ReleaseSleepInhibitor)
        );

        // 6. Disconnected clears cached session_path and transitions coordinator to Offline.
        assert_eq!(bridge.session_path(), Some(LOGIND_SESSION_AUTO_PATH));
        event_tx
            .send(LogindEvent::Disconnected)
            .expect("send Disconnected");
        let out_disc = bridge.poll(&mut state, false, t3 + DEFAULT_SLEEP_LOCK_TIMEOUT);
        assert!(out_disc.handled_any);
        assert_eq!(bridge.session_path(), None);
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Offline);
    }

    #[test]
    fn logind_event_maps_to_expected_dbus_commands() {
        assert_eq!(
            LogindEvent::Lock.to_dbus_command(),
            Some(DbusCommand::LockSession)
        );
        assert_eq!(
            LogindEvent::Unlock.to_dbus_command(),
            Some(DbusCommand::UnlockSession)
        );
        assert_eq!(
            LogindEvent::PrepareForSleep(true).to_dbus_command(),
            Some(DbusCommand::PrepareForSleep)
        );
        assert_eq!(
            LogindEvent::PrepareForSleep(false).to_dbus_command(),
            Some(DbusCommand::SystemResume)
        );
        assert_eq!(
            LogindEvent::Connected {
                session_path: LOGIND_SESSION_AUTO_PATH.to_owned()
            }
            .to_dbus_command(),
            None
        );
        assert_eq!(LogindEvent::Disconnected.to_dbus_command(), None);
        assert_eq!(LogindEvent::LidClosedSynced(true).to_dbus_command(), None);
        assert_eq!(LogindEvent::LidClosedChanged(false).to_dbus_command(), None);
        assert_eq!(
            LogindEvent::LidMonitoringUnavailable.to_dbus_command(),
            None
        );
    }

    #[test]
    fn parse_logind_lid_closed_properties_changed_handles_values_invalidation_and_unrelated_signals()
     {
        // Explicit `LidClosed = true` / `false` on `org.freedesktop.login1.Manager`.
        let changed_true = HashMap::from([(LOGIND_LID_CLOSED_PROPERTY, Value::from(true))]);
        assert_eq!(
            parse_logind_lid_closed_properties_changed(
                LOGIND_MANAGER_INTERFACE,
                &changed_true,
                &[]
            ),
            LidClosedPropertyChange::Value(true)
        );

        let changed_false = HashMap::from([
            ("PreparingForSleep", Value::from(false)),
            (LOGIND_LID_CLOSED_PROPERTY, Value::from(false)),
        ]);
        assert_eq!(
            parse_logind_lid_closed_properties_changed(
                LOGIND_MANAGER_INTERFACE,
                &changed_false,
                &[],
            ),
            LidClosedPropertyChange::Value(false)
        );

        // Unrelated properties and empty payloads are ignored.
        let unrelated = HashMap::from([
            ("PreparingForSleep", Value::from(true)),
            ("BlockInhibited", Value::from("handle-lid-switch")),
        ]);
        assert_eq!(
            parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &unrelated, &[]),
            LidClosedPropertyChange::Ignored
        );
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        assert_eq!(
            parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &empty, &[]),
            LidClosedPropertyChange::Ignored
        );

        // Invalidated `LidClosed` triggers a follow-up `Get` re-query; unrelated invalidations
        // are ignored.
        assert_eq!(
            parse_logind_lid_closed_properties_changed(
                LOGIND_MANAGER_INTERFACE,
                &empty,
                &[LOGIND_LID_CLOSED_PROPERTY],
            ),
            LidClosedPropertyChange::Invalidated
        );
        assert_eq!(
            parse_logind_lid_closed_properties_changed(
                LOGIND_MANAGER_INTERFACE,
                &empty,
                &["BlockInhibited"],
            ),
            LidClosedPropertyChange::Ignored
        );

        // Non-boolean `LidClosed` payload is rejected cleanly without panicking.
        let wrong_type = HashMap::from([(LOGIND_LID_CLOSED_PROPERTY, Value::from("closed"))]);
        assert_eq!(
            parse_logind_lid_closed_properties_changed(LOGIND_MANAGER_INTERFACE, &wrong_type, &[]),
            LidClosedPropertyChange::Ignored
        );

        // Wrong D-Bus interface is always ignored even when `LidClosed` key is present.
        assert_eq!(
            parse_logind_lid_closed_properties_changed(
                LOGIND_SESSION_INTERFACE,
                &changed_true,
                &[LOGIND_LID_CLOSED_PROPERTY],
            ),
            LidClosedPropertyChange::Ignored
        );
    }

    #[test]
    fn logind_bridge_poll_tracks_lid_closed_sync_signals_vt_refresh_and_disconnect() {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "test-logind-lid".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Offline bridge never queues refresh commands and reports no cached lid state.
        let offline = LogindBridge::offline(LogindConfig::default());
        assert_eq!(offline.lid_closed(), None);
        assert!(!offline.request_lid_state_refresh());

        let (mut bridge, event_tx, mut control_rx) = LogindBridge::with_mock_channels_for_test(
            LogindConfig::default(),
            SleepInhibitState::Armed,
        );
        assert_eq!(bridge.lid_closed(), None);

        // On-demand VT refresh queues `QueryLidClosed`.
        assert!(bridge.request_lid_state_refresh());
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(LogindControl::QueryLidClosed)
        );

        let t0 = Instant::now();

        // Startup initial sync (`LidClosed = true`).
        event_tx
            .send(LogindEvent::LidClosedSynced(true))
            .expect("send initial LidClosedSynced(true)");
        let out_init = bridge.poll(&mut state, false, t0);
        assert!(out_init.handled_any);
        assert_eq!(out_init.lid_update, Some(LogindLidUpdate::Synced(true)));
        assert_eq!(bridge.lid_closed(), Some(true));

        // Live `PropertiesChanged` transition (`LidClosed = false`).
        event_tx
            .send(LogindEvent::LidClosedChanged(false))
            .expect("send LidClosedChanged(false)");
        let out_open = bridge.poll(&mut state, false, t0 + Duration::from_secs(1));
        assert_eq!(out_open.lid_update, Some(LogindLidUpdate::Changed(false)));
        assert_eq!(bridge.lid_closed(), Some(false));

        // Coalescing within one poll: a live close followed by a matching sync retains `Changed`
        // so lid-close policy is not downgraded, while a subsequent `Changed(false)` supersedes
        // an earlier `Changed(true)`.
        event_tx
            .send(LogindEvent::LidClosedChanged(true))
            .expect("send LidClosedChanged(true)");
        event_tx
            .send(LogindEvent::LidClosedSynced(true))
            .expect("send matching LidClosedSynced(true)");
        let out_coalesce = bridge.poll(&mut state, false, t0 + Duration::from_secs(2));
        assert_eq!(
            out_coalesce.lid_update,
            Some(LogindLidUpdate::Changed(true))
        );
        assert_eq!(bridge.lid_closed(), Some(true));

        // Resume sequence: `LidClosedSynced(false)` + `PrepareForSleep(false)` delivered together
        // wakes DPMS and exposes the authoritative lid-open sync in the same poll.
        event_tx
            .send(LogindEvent::PrepareForSleep(true))
            .expect("send PrepareForSleep(true)");
        let _ = bridge.poll(&mut state, false, t0 + Duration::from_secs(3));
        let _ = bridge.poll(
            &mut state,
            false,
            t0 + Duration::from_secs(3) + DEFAULT_SLEEP_LOCK_TIMEOUT,
        );
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Suspended);
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(LogindControl::ReleaseSleepInhibitor)
        );
        state.dispatch(Action::SetDpms(DpmsMode::Off));

        event_tx
            .send(LogindEvent::LidClosedSynced(false))
            .expect("send resume LidClosedSynced(false)");
        event_tx
            .send(LogindEvent::PrepareForSleep(false))
            .expect("send PrepareForSleep(false)");
        let out_resume = bridge.poll(&mut state, false, t0 + Duration::from_secs(60));
        assert!(out_resume.resumed_from_sleep);
        assert_eq!(out_resume.lid_update, Some(LogindLidUpdate::Synced(false)));
        assert_eq!(bridge.lid_closed(), Some(false));
        assert!(state.core.is_dpms_on());
        assert_eq!(
            control_rx.try_recv().ok(),
            Some(LogindControl::ReacquireSleepInhibitor)
        );

        // Losing `PropertiesChanged` monitoring clears cached lid state and notifies caller to
        // fall back to libinput without taking sleep inhibition offline.
        event_tx
            .send(LogindEvent::LidMonitoringUnavailable)
            .expect("send LidMonitoringUnavailable");
        let out_unavail = bridge.poll(&mut state, false, t0 + Duration::from_secs(61));
        assert_eq!(out_unavail.lid_update, Some(LogindLidUpdate::Unavailable));
        assert_eq!(bridge.lid_closed(), None);
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Armed);

        // Re-sync then full disconnect also emits `Unavailable` and clears lid state.
        event_tx
            .send(LogindEvent::LidClosedSynced(true))
            .expect("send LidClosedSynced(true)");
        let _ = bridge.poll(&mut state, false, t0 + Duration::from_secs(62));
        assert_eq!(bridge.lid_closed(), Some(true));

        event_tx
            .send(LogindEvent::Disconnected)
            .expect("send Disconnected");
        let out_disc = bridge.poll(&mut state, false, t0 + Duration::from_secs(63));
        assert_eq!(out_disc.lid_update, Some(LogindLidUpdate::Unavailable));
        assert_eq!(bridge.lid_closed(), None);
        assert_eq!(bridge.sleep_state(), SleepInhibitState::Offline);
    }
}
