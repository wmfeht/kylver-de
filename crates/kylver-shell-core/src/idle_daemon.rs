// SPDX-License-Identifier: MIT

//! Live idle automation pipeline (`ext-idle-notify-v1` timer coordination, non-blocking backlight
//! dimming/restore, DPMS/lock orchestration, and `org.freedesktop.login1` suspend) for
//! `kylver-shell`.
//!
//! [`IdleDaemon`] bridges:
//! - [`IdleStateMachine`] (4-stage `Dim -> Dpms -> Lock -> Suspend` transitions),
//! - `ext-idle-notify-v1` timer registration and config hot-reload re-arming ([`IdleTimerSink`]),
//! - non-blocking sysfs backlight dimming and safe pre-dim restoration ([`BacklightDimmer`]),
//! - `kylver_shell_manager_v1` v4 `set_dpms` / `request_lock` commands ([`IdleCommandSink`]), and
//! - asynchronous `org.freedesktop.login1.Manager.Suspend(true)` calls over system D-Bus.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kylver_services::idle::LockStatusSnapshot;
use kylver_services::{
    BacklightStatus, BatteryState, IdleAction, IdleConfig, IdleMonitorConfig, IdleMonitorStatus,
    IdleNotificationKind, IdleService, IdleSnapshot, IdleStateMachine, PowerSnapshot, ServiceHub,
    read_backlight_status, set_backlight_percent,
};

use crate::surface::DpmsMode;

/// System D-Bus well-known name for `systemd-logind`.
pub const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
/// System D-Bus object path for `systemd-logind`'s manager interface.
pub const LOGIND_OBJECT_PATH: &str = "/org/freedesktop/login1";
/// System D-Bus interface name for `systemd-logind`'s manager interface.
pub const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";
/// Bounded timeout for connecting to system D-Bus and invoking `login1.Manager.Suspend(true)`.
pub const LOGIND_SUSPEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Tolerance (in percentage points) when comparing current sysfs brightness against our written
/// dimmed percentage to absorb integer rounding on coarse backlight controllers.
const BRIGHTNESS_ROUNDING_TOLERANCE: u32 = 1;

/// Returns `true` when `power` indicates the machine is currently running on battery power.
#[must_use]
pub fn is_power_on_battery(power: &PowerSnapshot) -> bool {
    power.on_battery
        || (power.battery.is_present
            && matches!(
                power.battery.state,
                BatteryState::Discharging | BatteryState::PendingDischarge | BatteryState::Empty
            ))
}

/// Requests system suspend via `org.freedesktop.login1.Manager.Suspend(true)` on system D-Bus
/// within a bounded [`LOGIND_SUSPEND_TIMEOUT`].
///
/// The compositor's `PrepareForSleep` handler locks the session before suspend completes when
/// `lock.lock_on_sleep` is enabled.
///
/// # Errors
/// Returns a human-readable error if connecting to system D-Bus, creating the proxy, or calling
/// `Suspend(true)` fails or times out.
pub async fn suspend_via_logind() -> Result<(), String> {
    tokio::time::timeout(LOGIND_SUSPEND_TIMEOUT, async {
        let conn = zbus::Connection::system()
            .await
            .map_err(|err| format!("failed to connect to system D-Bus: {err}"))?;
        let proxy = zbus::Proxy::new(
            &conn,
            LOGIND_BUS_NAME,
            LOGIND_OBJECT_PATH,
            LOGIND_MANAGER_INTERFACE,
        )
        .await
        .map_err(|err| format!("failed to create logind Manager proxy: {err}"))?;
        proxy
            .call_method("Suspend", &(true,))
            .await
            .map_err(|err| format!("logind Manager.Suspend(true) failed: {err}"))?;
        Ok(())
    })
    .await
    .map_err(|_| {
        format!(
            "logind Manager.Suspend(true) timed out after {}s",
            LOGIND_SUSPEND_TIMEOUT.as_secs()
        )
    })?
}

/// Abstraction over primary display backlight reads and writes for [`BacklightDimmer`].
pub trait BacklightController: Send + Sync {
    /// Reads current display backlight availability and brightness percentage (`1..=100`).
    fn read_status(&self) -> BacklightStatus;

    /// Sets primary display backlight brightness percentage (`1..=100`).
    ///
    /// # Errors
    /// Returns an error string if writing brightness fails or no backlight exists.
    fn set_percent(&self, percent: u32) -> Result<BacklightStatus, String>;
}

/// Production [`BacklightController`] delegating to Linux `/sys/class/backlight/*` (with
/// `brightnessctl` fallback via `kylver-services`).
#[derive(Clone, Copy, Debug, Default)]
pub struct SysfsBacklightController;

impl BacklightController for SysfsBacklightController {
    fn read_status(&self) -> BacklightStatus {
        read_backlight_status()
    }

    fn set_percent(&self, percent: u32) -> Result<BacklightStatus, String> {
        set_backlight_percent(percent)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DimRestoreState {
    pre_dim_percent: Option<u32>,
    dimmed_to_percent: Option<u32>,
}

/// Thread-safe, epoch-serialized backlight dimming helper that saves `pre_dim_percent` before
/// dimming and restores it on user activity unless the user manually raised brightness higher in
/// the meantime.
///
/// An [`AtomicU64`] epoch plus an internal I/O serialization mutex guarantee that a delayed
/// background `dim_to` task spawned on the blocking pool can never race ahead of or overwrite a
/// newer `restore` (or vice versa).
#[derive(Clone)]
pub struct BacklightDimmer {
    controller: Arc<dyn BacklightController>,
    io_lock: Arc<Mutex<()>>,
    state: Arc<Mutex<DimRestoreState>>,
    epoch: Arc<AtomicU64>,
}

impl std::fmt::Debug for BacklightDimmer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("BacklightDimmer")
            .field("pre_dim_percent", &state.pre_dim_percent)
            .field("dimmed_to_percent", &state.dimmed_to_percent)
            .field("epoch", &self.epoch.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl BacklightDimmer {
    /// Creates a [`BacklightDimmer`] backed by Linux sysfs (`/sys/class/backlight/*`).
    #[must_use]
    pub fn sysfs() -> Self {
        Self::new(Arc::new(SysfsBacklightController))
    }

    /// Creates a [`BacklightDimmer`] backed by an explicit [`BacklightController`].
    #[must_use]
    pub fn new(controller: Arc<dyn BacklightController>) -> Self {
        Self {
            controller,
            io_lock: Arc::new(Mutex::new(())),
            state: Arc::new(Mutex::new(DimRestoreState::default())),
            epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Advances the operation epoch synchronously (called on the event-loop thread before
    /// spawning a blocking backlight task) and returns the new epoch token.
    pub fn advance_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    /// Returns the current operation epoch token.
    #[must_use]
    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Returns the currently saved `pre_dim_percent`, if dimmed.
    #[must_use]
    pub fn saved_pre_dim_percent(&self) -> Option<u32> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pre_dim_percent
    }

    /// Reads current brightness, saves `pre_dim_percent` (if not already saved), and dims to
    /// `min(current, target_percent)`.
    ///
    /// No-ops cleanly when `!backlight.available`. Returns `Some(written_percent)` if brightness
    /// was lowered.
    pub fn dim_to(&self, target_percent: u32) -> Option<u32> {
        let expected_epoch = self.advance_epoch();
        self.dim_to_if_epoch(target_percent, expected_epoch)
    }

    /// Epoch-guarded, I/O-serialized dim operation executed on a blocking worker thread.
    ///
    /// Returns `None` immediately if a newer dim/restore superseded `expected_epoch`, if no
    /// backlight is available, if brightness is already at or below `target_percent`, or if
    /// writing brightness fails (without recording `pre_dim_percent` on failure).
    pub fn dim_to_if_epoch(&self, target_percent: u32, expected_epoch: u64) -> Option<u32> {
        let _io_guard = self
            .io_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.epoch.load(Ordering::Acquire) != expected_epoch {
            return None;
        }
        let current = self.controller.read_status();
        if !current.available {
            return None;
        }
        let clamped_target = target_percent.clamp(1, 100);
        let effective_target = current.percent.min(clamped_target);
        if effective_target >= current.percent {
            return None;
        }

        match self.controller.set_percent(effective_target) {
            Ok(updated) => {
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.pre_dim_percent.is_none() {
                    guard.pre_dim_percent = Some(current.percent);
                }
                guard.dimmed_to_percent = Some(updated.percent);
                Some(updated.percent)
            }
            Err(err) => {
                tracing::warn!(
                    target = effective_target,
                    error = %err,
                    "failed to dim display backlight"
                );
                None
            }
        }
    }

    /// Restores the saved `pre_dim_percent` on user activity unless the backlight is unavailable
    /// or the user manually raised brightness higher in the meantime.
    ///
    /// Returns `Some(restored_percent)` when brightness was restored.
    pub fn restore(&self) -> Option<u32> {
        let expected_epoch = self.advance_epoch();
        self.restore_if_epoch(expected_epoch)
    }

    /// Epoch-guarded, I/O-serialized restore operation executed on a blocking worker thread.
    ///
    /// Serializes strictly after any in-flight `dim_to_if_epoch` and skips execution if a newer
    /// dim/restore superseded `expected_epoch`.
    pub fn restore_if_epoch(&self, expected_epoch: u64) -> Option<u32> {
        let _io_guard = self
            .io_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.epoch.load(Ordering::Acquire) != expected_epoch {
            return None;
        }

        let saved = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = *guard;
            *guard = DimRestoreState::default();
            prev
        };

        let pre_dim = saved.pre_dim_percent?;
        let current = self.controller.read_status();
        if !current.available {
            return None;
        }

        // Respect manual user brightness raises performed while dimmed.
        if current.percent >= pre_dim {
            return None;
        }
        if let Some(dimmed_to) = saved.dimmed_to_percent
            && current.percent > dimmed_to.saturating_add(BRIGHTNESS_ROUNDING_TOLERANCE)
        {
            return None;
        }

        match self.controller.set_percent(pre_dim) {
            Ok(updated) => Some(updated.percent),
            Err(err) => {
                tracing::warn!(
                    target = pre_dim,
                    error = %err,
                    "failed to restore display backlight"
                );
                None
            }
        }
    }
}

/// Sink for arming or clearing `ext-idle-notify-v1` idle timeout objects on the Wayland client.
pub trait IdleTimerSink {
    /// Registers (or re-arms) an idle timeout for `kind` at `timeout_ms`, destroying any prior
    /// notification object cleanly first.
    fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool;

    /// Destroys and clears any active idle notification object for `kind`.
    fn clear_idle_timeout(&mut self, kind: IdleNotificationKind);
}

/// Sink executing compositor and OS side-effects emitted by [`IdleDaemon`].
pub trait IdleCommandSink {
    /// Requests display output DPMS power change (`DpmsMode::Off` / `DpmsMode::On`).
    fn set_dpms(&mut self, mode: DpmsMode, output_name: Option<&str>);

    /// Requests compositor-supervised session lock.
    fn request_lock(&mut self);

    /// Requests system suspend (`org.freedesktop.login1.Manager.Suspend(true)`).
    fn request_suspend(&mut self);
}

/// Coordinates 4-stage idle transitions (`Dim -> Dpms -> Lock -> Suspend`), `ext-idle-notify-v1`
/// timer arming on startup and config hot-reload, non-blocking backlight dim/restore, DPMS/lock
/// synchronization, and logind suspend.
#[derive(Debug)]
pub struct IdleDaemon {
    state_machine: IdleStateMachine,
    dimmer: BacklightDimmer,
    armed_timeouts: [Option<u32>; 4],
    timers_armed: bool,
    lock_status: LockStatusSnapshot,
    output_dpms: BTreeMap<String, bool>,
}

impl IdleDaemon {
    /// Creates an [`IdleDaemon`] initialized from `config` using Linux sysfs backlight control.
    #[must_use]
    pub fn new(config: &IdleConfig, stay_awake_path: PathBuf) -> Self {
        Self::with_backlight(config, stay_awake_path, Arc::new(SysfsBacklightController))
    }

    /// Creates an [`IdleDaemon`] with an explicit [`BacklightController`] (ideal for unit tests).
    #[must_use]
    pub fn with_backlight(
        config: &IdleConfig,
        stay_awake_path: PathBuf,
        backlight: Arc<dyn BacklightController>,
    ) -> Self {
        let monitor_cfg = IdleMonitorConfig::from_idle_config(config);
        Self {
            state_machine: IdleStateMachine::with_stay_awake_path(monitor_cfg, stay_awake_path),
            dimmer: BacklightDimmer::new(backlight),
            armed_timeouts: [None; 4],
            timers_armed: false,
            lock_status: LockStatusSnapshot::default(),
            output_dpms: BTreeMap::new(),
        }
    }

    /// Returns a reference to the underlying [`IdleStateMachine`].
    #[must_use]
    pub const fn state_machine(&self) -> &IdleStateMachine {
        &self.state_machine
    }

    /// Returns the shared [`BacklightDimmer`].
    #[must_use]
    pub const fn dimmer(&self) -> &BacklightDimmer {
        &self.dimmer
    }

    /// Returns the live [`IdleMonitorStatus`] snapshot.
    #[must_use]
    pub fn status(&self) -> IdleMonitorStatus {
        self.state_machine.status()
    }

    /// Returns the live compositor [`LockStatusSnapshot`].
    #[must_use]
    pub const fn lock_status(&self) -> LockStatusSnapshot {
        self.lock_status
    }

    /// Returns the currently armed `ext-idle-notify-v1` timeout (in ms) for `kind`, if any.
    #[must_use]
    pub const fn armed_timeout_ms(&self, kind: IdleNotificationKind) -> Option<u32> {
        self.armed_timeouts[stage_index(kind)]
    }

    /// Arms or clears all 4 `ext-idle-notify-v1` stages according to the active
    /// [`IdleMonitorConfig`].
    pub fn arm_timers(&mut self, sink: &mut impl IdleTimerSink) {
        let cfg = self.state_machine.config();
        for kind in IdleNotificationKind::ALL {
            let idx = stage_index(kind);
            if let Some(ms) = cfg.timeout_ms_for(kind) {
                let armed = sink.register_idle_timeout(kind, ms);
                self.armed_timeouts[idx] = armed.then_some(ms);
            } else {
                sink.clear_idle_timeout(kind);
                self.armed_timeouts[idx] = None;
            }
        }
        self.timers_armed = true;
    }

    /// Applies an updated [`IdleConfig`] from `shell.toml` hot-reload, re-arming
    /// `ext-idle-notify-v1` timers whenever any timeout changes and returning any immediate wake
    /// actions.
    pub fn on_config_changed(
        &mut self,
        next: &IdleConfig,
        timer_sink: &mut impl IdleTimerSink,
    ) -> Vec<IdleAction> {
        let mut monitor_cfg = IdleMonitorConfig::from_idle_config(next);
        monitor_cfg.enabled = self.state_machine.config().enabled;
        let (actions, timers_changed) = self.state_machine.set_config(monitor_cfg);
        if timers_changed || !self.timers_armed {
            self.arm_timers(timer_sink);
        }
        actions
    }

    /// Synchronizes `stay_awake`, `active_inhibitors`, and `app_inhibitors` from [`IdleSnapshot`],
    /// returning `(actions, needs_rearm)`.
    ///
    /// `needs_rearm` is `true` whenever idle monitoring transitions from inhibited to uninhibited
    /// so the caller immediately re-arms all `ext-idle-notify-v1` timers for a fresh idle period.
    pub fn on_idle_snapshot(&mut self, snapshot: &IdleSnapshot) -> (Vec<IdleAction>, bool) {
        let was_inhibited = self.state_machine.is_inhibited();
        let mut actions = Vec::new();
        let (inhibit_actions, _) = self
            .state_machine
            .set_inhibit_state(snapshot.stay_awake, snapshot.active_inhibitors);
        actions.extend(inhibit_actions);
        let (app_actions, _) = self
            .state_machine
            .set_app_inhibitors(snapshot.app_inhibitors.clone());
        actions.extend(app_actions);
        let needs_rearm = was_inhibited && !self.state_machine.is_inhibited();
        (actions, needs_rearm)
    }

    /// Synchronizes live AC vs battery status from [`PowerSnapshot`] for
    /// `suspend_on_battery_only`, returning `(changed, needs_rearm)`.
    ///
    /// `needs_rearm` is `true` when unplugging AC (`false -> true`) while the suspend stage was
    /// already `idled` on AC power so re-arming `ext-idle-notify-v1` timers gives a fresh suspend
    /// countdown on battery.
    pub fn on_power_snapshot(&mut self, power: &PowerSnapshot) -> (bool, bool) {
        let was_on_battery = self.state_machine.is_on_battery();
        let was_suspend_idle = self.state_machine.is_suspend_idle();
        let on_battery = is_power_on_battery(power);
        let changed = self.state_machine.set_on_battery(on_battery);
        let cfg = self.state_machine.config();
        let needs_rearm = !was_on_battery
            && on_battery
            && was_suspend_idle
            && cfg.suspend_on_battery_only
            && cfg.suspend_secs > 0;
        (changed, needs_rearm)
    }

    /// Handles an `ext-idle-notify-v1` `idled` or `resumed` event for `kind`.
    pub fn on_idle_notification(
        &mut self,
        kind: IdleNotificationKind,
        idled: bool,
    ) -> Vec<IdleAction> {
        self.state_machine.handle_notification(kind, idled)
    }

    /// Handles `org.freedesktop.ScreenSaver.SimulateUserActivity()`.
    pub fn on_simulate_user_activity(&mut self) -> Vec<IdleAction> {
        self.state_machine.simulate_user_activity()
    }

    /// Updates tracked DPMS state when `kylver_shell_manager_v1.dpms_changed` arrives.
    pub fn on_dpms_changed(&mut self, output_name: &str, powered: bool) -> LockStatusSnapshot {
        if !output_name.trim().is_empty() {
            self.output_dpms.insert(output_name.to_owned(), powered);
        }
        let any_powered = if self.output_dpms.is_empty() {
            powered
        } else {
            self.output_dpms.values().any(|&on| on)
        };
        self.lock_status.dpms_on = any_powered;
        let _ = self.state_machine.set_dpms_off(!any_powered);
        self.lock_status
    }

    /// Updates tracked lock and security readiness when `kylver_shell_manager_v1.lock_state_changed`
    /// arrives.
    pub fn on_lock_state_changed(&mut self, locked: bool, secure: bool) -> LockStatusSnapshot {
        self.lock_status.locked = locked;
        self.lock_status.secure = locked && secure;
        let _ = self.state_machine.set_locked(locked);
        self.lock_status
    }

    /// Synchronizes coarse lock/DPMS state from a `kylver_shell_v1.state_snapshot`.
    pub fn sync_from_compositor_snapshot(
        &mut self,
        locked: bool,
        dpms_on: bool,
    ) -> LockStatusSnapshot {
        self.lock_status.locked = locked;
        if !locked {
            self.lock_status.secure = false;
        }
        self.lock_status.dpms_on = dpms_on;
        let _ = self.state_machine.set_locked(locked);
        let _ = self.state_machine.set_dpms_off(!dpms_on);
        self.lock_status
    }

    /// Executes `actions` without blocking the Wayland loop: backlight dimming/restoration runs on
    /// `hub`'s blocking thread pool with epoch-ordered serialization while DPMS, lock, and async
    /// suspend dispatch through `sink`.
    pub fn execute_actions_async(
        &self,
        actions: &[IdleAction],
        hub: &ServiceHub,
        sink: &mut impl IdleCommandSink,
    ) {
        for &action in actions {
            match action {
                IdleAction::DimBacklight { target_percent } => {
                    let expected_epoch = self.dimmer.advance_epoch();
                    let dimmer = self.dimmer.clone();
                    drop(hub.spawn_blocking(move || {
                        let _ = dimmer.dim_to_if_epoch(target_percent, expected_epoch);
                    }));
                }
                IdleAction::RestoreBacklight => {
                    let expected_epoch = self.dimmer.advance_epoch();
                    let dimmer = self.dimmer.clone();
                    drop(hub.spawn_blocking(move || {
                        let _ = dimmer.restore_if_epoch(expected_epoch);
                    }));
                }
                IdleAction::DpmsOff => sink.set_dpms(DpmsMode::Off, None),
                IdleAction::DpmsOn => sink.set_dpms(DpmsMode::On, None),
                IdleAction::Lock => sink.request_lock(),
                IdleAction::Suspend => sink.request_suspend(),
            }
        }
    }

    /// Executes `actions` synchronously (used in deterministic unit tests).
    pub fn execute_actions_sync(&self, actions: &[IdleAction], sink: &mut impl IdleCommandSink) {
        for &action in actions {
            match action {
                IdleAction::DimBacklight { target_percent } => {
                    let _ = self.dimmer.dim_to(target_percent);
                }
                IdleAction::RestoreBacklight => {
                    let _ = self.dimmer.restore();
                }
                IdleAction::DpmsOff => sink.set_dpms(DpmsMode::Off, None),
                IdleAction::DpmsOn => sink.set_dpms(DpmsMode::On, None),
                IdleAction::Lock => sink.request_lock(),
                IdleAction::Suspend => sink.request_suspend(),
            }
        }
    }

    /// Publishes the latest [`IdleMonitorStatus`] and [`LockStatusSnapshot`] to `idle_service` so
    /// Luau extensions (`ServiceDomain::Idle` and `ServiceDomain::Lock`) and
    /// `org.freedesktop.ScreenSaver.GetActive()` stay up to date.
    pub fn sync_to_service(&self, idle_service: &IdleService) {
        idle_service.update_monitor_status(self.status());
        idle_service.update_lock_status(self.lock_status);
    }
}

const fn stage_index(kind: IdleNotificationKind) -> usize {
    match kind {
        IdleNotificationKind::Dim => 0,
        IdleNotificationKind::Dpms => 1,
        IdleNotificationKind::Lock => 2,
        IdleNotificationKind::Suspend => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_services::{AppInhibitor, BatterySnapshot};

    #[derive(Default)]
    struct MockBacklight {
        state: Mutex<BacklightStatus>,
        writes: Mutex<Vec<u32>>,
    }

    impl MockBacklight {
        fn with_device(device: Option<String>, percent: u32) -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(BacklightStatus {
                    available: device.is_some(),
                    percent,
                    device,
                }),
                writes: Mutex::new(Vec::new()),
            })
        }

        fn available(percent: u32) -> Arc<Self> {
            Self::with_device(Some("mock_bl0".to_owned()), percent)
        }

        fn unavailable() -> Arc<Self> {
            Self::with_device(None, 100)
        }

        fn simulate_manual_change(&self, percent: u32) {
            self.state.lock().expect("state").percent = percent;
        }

        fn current_percent(&self) -> u32 {
            self.state.lock().expect("state").percent
        }

        fn recorded_writes(&self) -> Vec<u32> {
            self.writes.lock().expect("writes").clone()
        }
    }

    impl BacklightController for MockBacklight {
        fn read_status(&self) -> BacklightStatus {
            self.state.lock().expect("state").clone()
        }

        fn set_percent(&self, percent: u32) -> Result<BacklightStatus, String> {
            let mut guard = self.state.lock().expect("state");
            if !guard.available {
                return Err("no backlight".to_owned());
            }
            guard.percent = percent.clamp(1, 100);
            self.writes.lock().expect("writes").push(guard.percent);
            Ok(guard.clone())
        }
    }

    #[derive(Default)]
    struct RecordingTimerSink {
        registered: Vec<(IdleNotificationKind, u32)>,
        cleared: Vec<IdleNotificationKind>,
    }

    impl IdleTimerSink for RecordingTimerSink {
        fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
            self.registered.push((kind, timeout_ms));
            true
        }

        fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
            self.cleared.push(kind);
        }
    }

    #[derive(Default)]
    struct RecordingCommandSink {
        dpms_calls: Vec<(DpmsMode, Option<String>)>,
        lock_calls: usize,
        suspend_calls: usize,
    }

    impl IdleCommandSink for RecordingCommandSink {
        fn set_dpms(&mut self, mode: DpmsMode, output_name: Option<&str>) {
            self.dpms_calls.push((mode, output_name.map(str::to_owned)));
        }

        fn request_lock(&mut self) {
            self.lock_calls += 1;
        }

        fn request_suspend(&mut self) {
            self.suspend_calls += 1;
        }
    }

    #[test]
    fn backlight_dimmer_saves_restores_and_respects_manual_user_raise() {
        let bl = MockBacklight::available(80);
        let dimmer = BacklightDimmer::new(Arc::clone(&bl) as Arc<dyn BacklightController>);

        // Normal dim -> restore cycle.
        assert_eq!(dimmer.dim_to(20), Some(20));
        assert_eq!(dimmer.saved_pre_dim_percent(), Some(80));
        assert_eq!(bl.current_percent(), 20);
        assert_eq!(dimmer.restore(), Some(80));
        assert_eq!(bl.current_percent(), 80);
        assert_eq!(dimmer.saved_pre_dim_percent(), None);

        // User manually raises brightness to 65% while dimmed: restore MUST NOT overwrite it.
        assert_eq!(dimmer.dim_to(20), Some(20));
        assert_eq!(bl.current_percent(), 20);
        bl.simulate_manual_change(65);
        assert_eq!(dimmer.restore(), None);
        assert_eq!(bl.current_percent(), 65);

        // User manually raises brightness above pre-dim level (95%): restore MUST NOT lower it.
        assert_eq!(dimmer.dim_to(20), Some(20));
        bl.simulate_manual_change(95);
        assert_eq!(dimmer.restore(), None);
        assert_eq!(bl.current_percent(), 95);

        // Already dimmer than target_percent (10% < 20%): dimming must never brighten screen.
        bl.simulate_manual_change(10);
        assert_eq!(dimmer.dim_to(20), None);
        assert_eq!(bl.current_percent(), 10);
        assert_eq!(dimmer.restore(), None);

        assert_eq!(bl.recorded_writes(), vec![20, 80, 20, 20]);
    }

    #[test]
    fn backlight_dimmer_is_noop_when_unavailable() {
        let bl = MockBacklight::unavailable();
        let dimmer = BacklightDimmer::new(Arc::clone(&bl) as Arc<dyn BacklightController>);
        assert_eq!(dimmer.dim_to(20), None);
        assert_eq!(dimmer.restore(), None);
        assert!(bl.recorded_writes().is_empty());
    }

    fn arm_and_reload_timers(bl: &Arc<MockBacklight>) -> IdleDaemon {
        let initial_cfg = IdleConfig {
            screensaver_secs: 150,
            dim_percent: 20,
            dpms_secs: 300,
            lock_secs: 300,
            suspend_secs: 0,
            suspend_on_battery_only: true,
        };
        let mut daemon = IdleDaemon::with_backlight(
            &initial_cfg,
            PathBuf::from("/tmp/stay-awake"),
            Arc::clone(bl) as Arc<dyn BacklightController>,
        );
        let mut timer_sink = RecordingTimerSink::default();
        daemon.arm_timers(&mut timer_sink);

        assert_eq!(
            timer_sink.registered,
            vec![
                (IdleNotificationKind::Dim, 150_000),
                (IdleNotificationKind::Dpms, 300_000),
                (IdleNotificationKind::Lock, 300_000),
            ]
        );
        assert_eq!(timer_sink.cleared, vec![IdleNotificationKind::Suspend]);

        // Hot-reload config with new timeouts + auto-suspend enabled.
        timer_sink.registered.clear();
        timer_sink.cleared.clear();
        let updated_cfg = IdleConfig {
            screensaver_secs: 60,
            dim_percent: 25,
            dpms_secs: 120,
            lock_secs: 180,
            suspend_secs: 600,
            suspend_on_battery_only: true,
        };
        let immediate = daemon.on_config_changed(&updated_cfg, &mut timer_sink);
        assert!(immediate.is_empty());
        assert_eq!(
            timer_sink.registered,
            vec![
                (IdleNotificationKind::Dim, 60_000),
                (IdleNotificationKind::Dpms, 120_000),
                (IdleNotificationKind::Lock, 180_000),
                (IdleNotificationKind::Suspend, 600_000),
            ]
        );
        daemon
    }

    #[test]
    fn idle_daemon_rearms_timers_on_config_hot_reload_and_runs_four_stages() {
        let bl = MockBacklight::available(75);
        let mut daemon = arm_and_reload_timers(&bl);

        // Execute 4 stages while on AC -> suspend suppressed; then switch to battery -> suspend fires.
        let mut cmd_sink = RecordingCommandSink::default();
        let a1 = daemon.on_idle_notification(IdleNotificationKind::Dim, true);
        daemon.execute_actions_sync(&a1, &mut cmd_sink);
        assert_eq!(bl.current_percent(), 25);

        let a2 = daemon.on_idle_notification(IdleNotificationKind::Dpms, true);
        daemon.execute_actions_sync(&a2, &mut cmd_sink);
        assert_eq!(cmd_sink.dpms_calls, vec![(DpmsMode::Off, None)]);

        let a3 = daemon.on_idle_notification(IdleNotificationKind::Lock, true);
        daemon.execute_actions_sync(&a3, &mut cmd_sink);
        assert_eq!(cmd_sink.lock_calls, 1);

        let a4_ac = daemon.on_idle_notification(IdleNotificationKind::Suspend, true);
        daemon.execute_actions_sync(&a4_ac, &mut cmd_sink);
        assert_eq!(cmd_sink.suspend_calls, 0);

        let battery_power = PowerSnapshot {
            available: true,
            on_battery: true,
            battery: BatterySnapshot {
                is_present: true,
                state: BatteryState::Discharging,
                ..BatterySnapshot::default()
            },
            ..PowerSnapshot::default()
        };
        let (power_changed, power_rearm) = daemon.on_power_snapshot(&battery_power);
        assert!(power_changed);
        assert!(
            power_rearm,
            "switching AC -> battery while suspend_idle must request timer re-arm"
        );
        let a4_batt = daemon.on_idle_notification(IdleNotificationKind::Suspend, true);
        daemon.execute_actions_sync(&a4_batt, &mut cmd_sink);
        assert_eq!(cmd_sink.suspend_calls, 1);

        // App inhibitor wakes DPMS & restores backlight.
        let (wake, needs_rearm_on_inhibit) = daemon.on_idle_snapshot(&IdleSnapshot {
            stay_awake: false,
            active_inhibitors: 1,
            app_inhibitors: vec![AppInhibitor {
                app: "mpv".to_owned(),
                reason: "Video".to_owned(),
            }],
        });
        assert!(!needs_rearm_on_inhibit);
        daemon.execute_actions_sync(&wake, &mut cmd_sink);
        assert_eq!(bl.current_percent(), 75);
        assert_eq!(
            cmd_sink.dpms_calls,
            vec![(DpmsMode::Off, None), (DpmsMode::On, None)]
        );

        // Ending inhibition must request timer re-arm for a fresh idle cycle.
        let (end_actions, needs_rearm_on_end) = daemon.on_idle_snapshot(&IdleSnapshot::default());
        assert!(end_actions.is_empty());
        assert!(needs_rearm_on_end);
    }

    #[test]
    fn backlight_dimmer_skips_stale_epoch_and_does_not_save_on_write_failure() {
        struct FailingBacklight {
            fail_writes: Mutex<bool>,
            state: Mutex<BacklightStatus>,
            writes: Mutex<Vec<u32>>,
        }

        impl BacklightController for FailingBacklight {
            fn read_status(&self) -> BacklightStatus {
                self.state.lock().expect("state").clone()
            }

            fn set_percent(&self, percent: u32) -> Result<BacklightStatus, String> {
                if *self.fail_writes.lock().expect("fail_writes") {
                    return Err("permission denied".to_owned());
                }
                let mut guard = self.state.lock().expect("state");
                guard.percent = percent.clamp(1, 100);
                self.writes.lock().expect("writes").push(guard.percent);
                Ok(guard.clone())
            }
        }

        let bl = Arc::new(FailingBacklight {
            fail_writes: Mutex::new(true),
            state: Mutex::new(BacklightStatus {
                available: true,
                percent: 80,
                device: Some("mock_bl0".to_owned()),
            }),
            writes: Mutex::new(Vec::new()),
        });
        let dimmer = BacklightDimmer::new(Arc::clone(&bl) as Arc<dyn BacklightController>);

        // Failed `set_percent` must NOT record `pre_dim_percent`.
        assert_eq!(dimmer.dim_to(20), None);
        assert_eq!(dimmer.saved_pre_dim_percent(), None);
        assert_eq!(bl.state.lock().expect("state").percent, 80);

        // Now allow writes and simulate a dim task whose epoch is superseded by a newer restore.
        *bl.fail_writes.lock().expect("fail_writes") = false;
        let stale_dim_epoch = dimmer.advance_epoch();
        let restore_epoch = dimmer.advance_epoch();
        assert_eq!(dimmer.current_epoch(), restore_epoch);

        // Restore runs first at `restore_epoch` (nothing dimmed yet).
        assert_eq!(dimmer.restore_if_epoch(restore_epoch), None);
        // Delayed stale dim task wakes up later and must be skipped without dimming!
        assert_eq!(dimmer.dim_to_if_epoch(20, stale_dim_epoch), None);
        assert_eq!(bl.state.lock().expect("state").percent, 80);
        assert_eq!(dimmer.saved_pre_dim_percent(), None);
        assert!(bl.writes.lock().expect("writes").is_empty());

        // A valid current-epoch dim -> restore still succeeds cleanly.
        let dim_epoch = dimmer.advance_epoch();
        assert_eq!(dimmer.dim_to_if_epoch(20, dim_epoch), Some(20));
        assert_eq!(dimmer.saved_pre_dim_percent(), Some(80));
        let final_restore_epoch = dimmer.advance_epoch();
        assert_eq!(dimmer.restore_if_epoch(final_restore_epoch), Some(80));
        assert_eq!(bl.writes.lock().expect("writes").as_slice(), &[20, 80]);
    }

    #[test]
    fn idle_daemon_tracks_dpms_and_lock_state_events_and_syncs_service() {
        let mut daemon = IdleDaemon::new(&IdleConfig::default(), PathBuf::from("/tmp/stay-awake"));
        let svc = IdleService::offline();

        let locked = daemon.on_lock_state_changed(true, true);
        assert!(locked.locked);
        assert!(locked.secure);
        assert!(locked.dpms_on);

        let dpms_off = daemon.on_dpms_changed("eDP-1", false);
        assert!(!dpms_off.dpms_on);
        assert!(daemon.status().dpms_off);

        daemon.sync_to_service(&svc);
        assert_eq!(svc.lock_status(), dpms_off);
        assert!(svc.monitor_status().locked);
        assert!(svc.monitor_status().dpms_off);
    }
}
