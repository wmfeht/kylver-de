// SPDX-License-Identifier: MIT

use super::*;

/// Identifies which of the 4 ordered idle timer stages fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdleNotificationKind {
    /// Stage 1: backlight dimming / screensaver idle threshold.
    #[serde(alias = "screensaver")]
    Dim,
    /// Stage 2: display power-off (DPMS) idle threshold.
    Dpms,
    /// Stage 3: session lock idle threshold.
    Lock,
    /// Stage 4: automatic system suspend idle threshold.
    Suspend,
}

impl IdleNotificationKind {
    /// All 4 ordered idle stages.
    pub const ALL: [Self; 4] = [Self::Dim, Self::Dpms, Self::Lock, Self::Suspend];

    /// Legacy screensaver constructor alias mapping to [`Self::Dim`].
    #[must_use]
    pub const fn screensaver() -> Self {
        Self::Dim
    }

    /// Returns the canonical lowercase stage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dim => "dim",
            Self::Dpms => "dpms",
            Self::Lock => "lock",
            Self::Suspend => "suspend",
        }
    }
}

/// Side-effect emitted by [`IdleStateMachine`] transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleAction {
    /// Dim the display backlight to `target_percent` (`1..=100`).
    DimBacklight {
        /// Target brightness percentage (`1..=100`).
        target_percent: u32,
    },
    /// Restore display backlight brightness after dimming ends.
    RestoreBacklight,
    /// Power display outputs off via compositor DPMS.
    DpmsOff,
    /// Power display outputs back on via compositor DPMS.
    DpmsOn,
    /// Lock the active session.
    Lock,
    /// Suspend the system via `org.freedesktop.login1.Manager.Suspend(true)`.
    Suspend,
}

/// Pure, deterministic 4-stage state machine for idle dim/DPMS/lock/suspend transitions and
/// inhibit suppression.
#[derive(Clone, Debug)]
pub struct IdleStateMachine {
    config: IdleMonitorConfig,
    stay_awake: bool,
    stay_awake_state_loaded: bool,
    stay_awake_state_path: String,
    active_inhibitors: u32,
    app_inhibitors: Vec<AppInhibitor>,
    on_battery: bool,
    dimmed: bool,
    dpms_off: bool,
    locked: bool,
    suspend_triggered: bool,
    dim_idle: bool,
    dpms_idle: bool,
    lock_idle: bool,
    suspend_idle: bool,
    last_event: String,
    last_event_at: String,
}

impl IdleStateMachine {
    /// Creates a new state machine initialized with `config`.
    #[must_use]
    pub fn new(config: IdleMonitorConfig) -> Self {
        Self::with_stay_awake_path(config, default_stay_awake_path())
    }

    /// Creates a new state machine recording an explicit `stay_awake_path` in status output.
    #[must_use]
    pub fn with_stay_awake_path(config: IdleMonitorConfig, stay_awake_path: PathBuf) -> Self {
        Self {
            config,
            stay_awake: false,
            stay_awake_state_loaded: true,
            stay_awake_state_path: stay_awake_path.to_string_lossy().into_owned(),
            active_inhibitors: 0,
            app_inhibitors: Vec::new(),
            on_battery: false,
            dimmed: false,
            dpms_off: false,
            locked: false,
            suspend_triggered: false,
            dim_idle: false,
            dpms_idle: false,
            lock_idle: false,
            suspend_idle: false,
            last_event: "service-ready".to_owned(),
            last_event_at: Utc::now().to_rfc3339(),
        }
    }

    /// Returns the active [`IdleMonitorConfig`].
    #[must_use]
    pub const fn config(&self) -> IdleMonitorConfig {
        self.config
    }

    /// Returns `true` when locked.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    /// Returns `true` when backlight dimming is active.
    #[must_use]
    pub const fn is_dimmed(&self) -> bool {
        self.dimmed
    }

    /// Returns `true` when displays are powered off via DPMS.
    #[must_use]
    pub const fn is_dpms_off(&self) -> bool {
        self.dpms_off
    }

    /// Returns `true` when the system is currently running on battery power.
    #[must_use]
    pub const fn is_on_battery(&self) -> bool {
        self.on_battery
    }

    /// Returns `true` when dimming, DPMS-off, or the lock screen is active.
    #[must_use]
    pub const fn is_screensaver_or_lock_active(&self) -> bool {
        self.dimmed || self.dpms_off || self.locked
    }

    /// Returns `true` when idle actions must be suppressed (`stay_awake` OR active inhibitors OR
    /// `!config.enabled`).
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.stay_awake
            || self.active_inhibitors > 0
            || !self.app_inhibitors.is_empty()
            || !self.config.enabled
    }

    /// Builds the current [`IdleMonitorStatus`] snapshot.
    #[must_use]
    pub fn status(&self) -> IdleMonitorStatus {
        self.status_with_overrides(
            self.stay_awake,
            self.active_inhibitors,
            IdleProcessesStatus::default(),
        )
    }

    /// Builds [`IdleMonitorStatus`] using explicit effective `stay_awake`/`active_inhibitors` and
    /// live process flags without mutating state.
    #[must_use]
    pub fn status_with_overrides(
        &self,
        stay_awake: bool,
        active_inhibitors: u32,
        processes: IdleProcessesStatus,
    ) -> IdleMonitorStatus {
        let enabled = self.monitor_enabled(stay_awake, active_inhibitors);
        let first_idle = self.config.first_idle_timeout();
        let screensaver_delay =
            IdleMonitorConfig::delay_after_first_idle(self.config.screensaver_secs, first_idle);
        let lock_delay =
            IdleMonitorConfig::delay_after_first_idle(self.config.lock_secs, first_idle);
        let idle = self.dim_idle || self.dpms_idle || self.lock_idle || self.suspend_idle;
        let in_idle_cycle = idle || self.is_screensaver_or_lock_active();

        IdleMonitorStatus {
            enabled,
            stay_awake,
            stay_awake_state_loaded: self.stay_awake_state_loaded,
            stay_awake_state_path: self.stay_awake_state_path.clone(),
            app_inhibitors: self.app_inhibitors.clone(),
            idle,
            in_idle_cycle,
            screensaver_started: self.dimmed,
            dimmed: self.dimmed,
            dpms_off: self.dpms_off,
            locked: self.locked,
            screensaver: self.config.screensaver_secs,
            dpms_secs: self.config.dpms_secs,
            lock: self.config.lock_secs,
            suspend_secs: self.config.suspend_secs,
            dim_percent: self.config.dim_percent,
            suspend_on_battery_only: self.config.suspend_on_battery_only,
            on_battery: self.on_battery,
            screensaver_delay,
            lock_delay,
            timers: self.timer_status(enabled),
            processes,
            last_event: self.last_event.clone(),
            last_event_at: self.last_event_at.clone(),
        }
    }

    fn monitor_enabled(&self, stay_awake: bool, active_inhibitors: u32) -> bool {
        let app_inhibited = !self.app_inhibitors.is_empty() || active_inhibitors > 0;

        self.stay_awake_state_loaded && self.config.enabled && !stay_awake && !app_inhibited
    }

    fn timer_status(&self, enabled: bool) -> IdleTimersStatus {
        IdleTimersStatus {
            idle_monitor_rearm: false,
            screensaver: enabled && self.config.screensaver_secs > 0 && !self.dimmed,
            dpms: enabled && self.config.dpms_secs > 0 && !self.dpms_off,
            lock: enabled && self.config.lock_secs > 0 && !self.locked,
            suspend: enabled && self.suspend_armed(),
            screensaver_launch_grace: false,
        }
    }

    fn suspend_armed(&self) -> bool {
        self.config.suspend_secs > 0 && !self.suspend_triggered && self.suspend_allowed()
    }

    fn suspend_allowed(&self) -> bool {
        !self.config.suspend_on_battery_only || self.on_battery
    }

    fn record_event(&mut self, event: impl Into<String>) {
        self.last_event = event.into();
        self.last_event_at = Utc::now().to_rfc3339();
    }

    fn wake_display_actions(&mut self) -> Vec<IdleAction> {
        let mut actions = Vec::new();
        if self.dpms_off {
            self.dpms_off = false;
            actions.push(IdleAction::DpmsOn);
        }
        if self.dimmed {
            self.dimmed = false;
            actions.push(IdleAction::RestoreBacklight);
        }
        actions
    }

    fn stage_disabled(&self, kind: IdleNotificationKind) -> bool {
        self.is_inhibited() || self.config.timeout_secs(kind) == 0
    }

    fn wake_disabled_stages(&mut self) -> Vec<IdleAction> {
        let mut actions = Vec::new();
        if self.stage_disabled(IdleNotificationKind::Dpms) && self.dpms_off {
            self.dpms_off = false;
            actions.push(IdleAction::DpmsOn);
        }
        if self.stage_disabled(IdleNotificationKind::Dim) && self.dimmed {
            self.dimmed = false;
            actions.push(IdleAction::RestoreBacklight);
        }
        actions
    }

    /// Updates the configuration, returning any immediate wake actions (e.g. waking DPMS or
    /// restoring dimmed backlight when disabled) and whether any timer deadlines changed.
    pub fn set_config(&mut self, next: IdleMonitorConfig) -> (Vec<IdleAction>, bool) {
        let timers_changed = self.config.timers_changed(&next);
        let policy_changed = self.config.dim_percent != next.dim_percent
            || self.config.suspend_on_battery_only != next.suspend_on_battery_only;
        self.config = next;

        let actions = self.wake_disabled_stages();
        if timers_changed {
            self.clear_idle_flags();
            self.record_event(format!(
                "idle-config: enabled={} dim={} dpms={} lock={} suspend={}",
                next.enabled,
                next.screensaver_secs,
                next.dpms_secs,
                next.lock_secs,
                next.suspend_secs
            ));
        } else if policy_changed {
            self.record_event(format!(
                "idle-policy: dim_percent={} suspend_on_battery_only={}",
                next.dim_percent, next.suspend_on_battery_only
            ));
        }

        (actions, timers_changed)
    }

    /// Returns `true` when the suspend idle stage has already fired `idled` in the current cycle.
    #[must_use]
    pub const fn is_suspend_idle(&self) -> bool {
        self.suspend_idle
    }

    fn clear_idle_flags(&mut self) {
        self.dim_idle = false;
        self.dpms_idle = false;
        self.lock_idle = false;
        self.suspend_idle = false;
        self.suspend_triggered = false;
    }

    /// Updates `stay_awake` and `active_inhibitors` from [`IdleSnapshot`]. Returns
    /// `(actions, changed)`.
    pub fn set_inhibit_state(
        &mut self,
        stay_awake: bool,
        active_inhibitors: u32,
    ) -> (Vec<IdleAction>, bool) {
        let was_inhibited = self.is_inhibited();
        let changed = self.stay_awake != stay_awake || self.active_inhibitors != active_inhibitors;
        self.stay_awake = stay_awake;
        self.active_inhibitors = active_inhibitors;
        if changed {
            self.record_event(format!(
                "stay-awake: {}",
                if stay_awake { "enabled" } else { "disabled" }
            ));
        }
        let actions = if self.is_inhibited() {
            self.wake_display_actions()
        } else {
            if was_inhibited {
                self.clear_idle_flags();
            }
            Vec::new()
        };
        let any = changed || !actions.is_empty();
        (actions, any)
    }

    /// Updates the list of active D-Bus `org.freedesktop.ScreenSaver` app inhibitors. Returns
    /// `(actions, changed)`.
    pub fn set_app_inhibitors(&mut self, inhibitors: Vec<AppInhibitor>) -> (Vec<IdleAction>, bool) {
        let changed = self.app_inhibitors != inhibitors;
        if !changed {
            return (Vec::new(), false);
        }
        let was_inhibited = self.is_inhibited();
        let apps = if inhibitors.is_empty() {
            "none".to_owned()
        } else {
            inhibitors
                .iter()
                .map(|i| i.app.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.app_inhibitors = inhibitors;
        self.record_event(format!("app-inhibitors: {apps}"));
        let actions = if self.is_inhibited() {
            self.wake_display_actions()
        } else {
            if was_inhibited {
                self.clear_idle_flags();
            }
            Vec::new()
        };
        (actions, true)
    }

    /// Updates live AC vs battery state (controlling `suspend_on_battery_only`). Returns `true`
    /// when power source changed.
    pub fn set_on_battery(&mut self, on_battery: bool) -> bool {
        if self.on_battery == on_battery {
            return false;
        }
        self.on_battery = on_battery;
        if self.entered_battery_suspend_window() {
            self.suspend_idle = false;
            self.suspend_triggered = false;
        }
        self.record_event(if on_battery {
            "power: battery"
        } else {
            "power: ac"
        });
        true
    }

    fn entered_battery_suspend_window(&self) -> bool {
        self.on_battery && self.config.suspend_on_battery_only && self.suspend_idle
    }

    /// Updates external lock state (e.g. cleared when the lock screen unlocks). Returns whether
    /// state changed.
    pub fn set_locked(&mut self, locked: bool) -> bool {
        let changed = self.locked != locked;
        self.locked = locked;
        if !locked {
            self.lock_idle = false;
        }
        if changed {
            self.record_event(if locked { "locked" } else { "unlocked" });
        }
        changed
    }

    /// Updates external compositor DPMS power state (`dpms_off == true` when all displays are off).
    /// Returns whether state changed.
    pub fn set_dpms_off(&mut self, dpms_off: bool) -> bool {
        if self.dpms_off == dpms_off {
            return false;
        }
        self.dpms_off = dpms_off;
        if !dpms_off {
            self.dpms_idle = false;
        }
        self.record_event(if dpms_off {
            "dpms-off-external"
        } else {
            "dpms-on-external"
        });
        true
    }

    /// Handles an explicit `org.freedesktop.ScreenSaver.SimulateUserActivity()` wake request,
    /// resetting idle cycle flags and waking DPMS/dimming if active (without unlocking a locked
    /// session).
    pub fn simulate_user_activity(&mut self) -> Vec<IdleAction> {
        self.dim_idle = false;
        self.dpms_idle = false;
        self.lock_idle = false;
        self.suspend_idle = false;
        self.suspend_triggered = false;
        let actions = self.wake_display_actions();
        if !actions.is_empty() {
            self.record_event("simulate-user-activity");
        }
        actions
    }

    /// Handles an idle/resume timer transition for `kind`.
    ///
    /// When multiple stages share the exact same non-zero timeout (for example
    /// `dpms_secs == lock_secs == 300`), tied stages execute in deterministic safety order:
    /// `Dim` -> `Lock` -> `DpmsOff` -> `Suspend`.
    pub fn handle_notification(
        &mut self,
        kind: IdleNotificationKind,
        idled: bool,
    ) -> Vec<IdleAction> {
        self.set_stage_idle(kind, idled);
        if !idled {
            self.suspend_triggered = false;
            let actions = self.wake_display_actions();
            if !actions.is_empty() {
                self.record_event("user-resumed");
            }
            return actions;
        }

        if self.is_inhibited() {
            return Vec::new();
        }

        let threshold = self.config.timeout_secs(kind);
        if threshold == 0 {
            return Vec::new();
        }

        self.actions_at_deadline(threshold)
    }

    fn set_stage_idle(&mut self, kind: IdleNotificationKind, idled: bool) {
        match kind {
            IdleNotificationKind::Dim => self.dim_idle = idled,
            IdleNotificationKind::Dpms => self.dpms_idle = idled,
            IdleNotificationKind::Lock => self.lock_idle = idled,
            IdleNotificationKind::Suspend => self.suspend_idle = idled,
        }
    }

    fn actions_at_deadline(&mut self, threshold: u64) -> Vec<IdleAction> {
        // Evaluate all stages matching this exact deadline in deterministic priority order:
        // Dim -> Lock -> DpmsOff -> Suspend (so `lock == dpms` always emits `Lock` before
        // `DpmsOff`, and subsequent notifications for the same deadline are idempotent no-ops).
        let mut actions = Vec::new();

        if self.config.screensaver_secs == threshold && !self.dimmed {
            self.dimmed = true;
            self.dim_idle = true;
            let target_percent = self
                .config
                .dim_percent
                .clamp(MIN_IDLE_DIM_PERCENT, MAX_IDLE_DIM_PERCENT);
            self.record_event("dim-start");
            actions.push(IdleAction::DimBacklight { target_percent });
        }

        if self.config.lock_secs == threshold && !self.locked {
            self.locked = true;
            self.lock_idle = true;
            self.record_event("lock-system");
            actions.push(IdleAction::Lock);
        }

        if self.config.dpms_secs == threshold && !self.dpms_off {
            self.dpms_off = true;
            self.dpms_idle = true;
            self.record_event("dpms-off");
            actions.push(IdleAction::DpmsOff);
        }

        self.suspend_at_deadline(threshold, &mut actions);
        actions
    }

    fn suspend_at_deadline(&mut self, threshold: u64, actions: &mut Vec<IdleAction>) {
        if self.config.suspend_secs == threshold && !self.suspend_triggered {
            self.suspend_idle = true;
            if self.suspend_allowed() {
                self.suspend_triggered = true;
                self.record_event("suspend-system");
                actions.push(IdleAction::Suspend);
            } else {
                self.record_event("suspend-suppressed-ac");
            }
        }
    }
}
