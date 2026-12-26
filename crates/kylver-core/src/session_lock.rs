// SPDX-License-Identifier: MIT

//! Pure session lock phase, display power management (DPMS), and hardware switch policy types.

use serde::{Deserialize, Serialize};

/// Pure lifecycle phase of the compositor's `ext-session-lock-v1` session lock.
///
/// Once locked (`Locking`, `Locked`, or `LockedCrashed`), the compositor enforces scene censoring,
/// exclusive lock-surface input routing, and reducer mutation lockdown until an explicit unlock
/// transition (`Action::SessionUnlocked`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionLockPhase {
    /// Session is unlocked and normal desktop compositing & input routing are active.
    #[default]
    Unlocked,
    /// Lock requested (built-in locker spawning or external client locking); scene is already
    /// censored.
    Locking,
    /// Compositor has confirmed `ext_session_lock_v1::Locked` and the active locker owns lock
    /// surfaces.
    Locked,
    /// Owning locker died without `unlock_and_destroy`; scene stays censored solid black while the
    /// supervisor respawns the built-in locker.
    LockedCrashed,
}

impl SessionLockPhase {
    /// Returns `true` for any locked phase (`Locking`, `Locked`, or `LockedCrashed`).
    #[must_use]
    pub const fn is_locked(self) -> bool {
        !matches!(self, Self::Unlocked)
    }

    /// Returns the canonical wire/diagnostic string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unlocked => "unlocked",
            Self::Locking => "locking",
            Self::Locked => "locked",
            Self::LockedCrashed => "locked-crashed",
        }
    }
}

/// Requested Display Power Management Signaling (DPMS) power transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpmsMode {
    /// Power display outputs on.
    On,
    /// Power display outputs off (DPMS standby/off).
    Off,
    /// Invert the current display output power state.
    Toggle,
}

impl DpmsMode {
    /// Resolves the target powered state given the current `currently_on` power state.
    #[must_use]
    pub const fn resolve(self, currently_on: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Toggle => !currently_on,
        }
    }

    /// Returns the canonical wire/diagnostic string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Toggle => "toggle",
        }
    }
}

/// Policy executed when a laptop lid-close hardware switch event is received (`lock.lid_close_action`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LidCloseAction {
    /// Lock the session and suspend the system (switches to disabling the internal panel when
    /// docked with an external monitor unless explicitly overridden).
    #[default]
    #[serde(alias = "lock_and_suspend")]
    LockAndSuspend,
    /// Disable only the internal laptop panel (clamshell mode) while keeping external outputs live.
    #[serde(alias = "disable_internal_panel")]
    DisableInternalPanel,
    /// Lock the session without suspending.
    #[serde(alias = "lock_only")]
    LockOnly,
    /// Ignore lid-close events.
    Ignore,
}

impl LidCloseAction {
    /// Returns the canonical kebab-case config/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LockAndSuspend => "lock-and-suspend",
            Self::DisableInternalPanel => "disable-internal-panel",
            Self::LockOnly => "lock-only",
            Self::Ignore => "ignore",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LidCloseOutcome {
    LockAndSuspend,
    DisableInternalPanel,
    LockOnly,
    Ignore,
}

#[must_use]
pub const fn evaluate_lid_close_policy(
    action: LidCloseAction,
    has_external_display: bool,
) -> LidCloseOutcome {
    match action {
        LidCloseAction::LockAndSuspend => {
            if has_external_display {
                LidCloseOutcome::DisableInternalPanel
            } else {
                LidCloseOutcome::LockAndSuspend
            }
        }
        LidCloseAction::DisableInternalPanel => {
            if has_external_display {
                LidCloseOutcome::DisableInternalPanel
            } else {
                LidCloseOutcome::LockOnly
            }
        }
        LidCloseAction::LockOnly => LidCloseOutcome::LockOnly,
        LidCloseAction::Ignore => LidCloseOutcome::Ignore,
    }
}

/// Policy executed when the hardware power button (`XF86PowerOff`) is pressed (`lock.power_button_action`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerButtonAction {
    /// Open the interactive shell power menu.
    #[default]
    #[serde(alias = "show_power_menu")]
    ShowPowerMenu,
    /// Suspend the system immediately.
    Suspend,
    /// Lock the session immediately.
    Lock,
    /// Shut down the system cleanly.
    Shutdown,
    /// Ignore hardware power button presses.
    Ignore,
}

impl PowerButtonAction {
    /// Returns the canonical kebab-case config/wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShowPowerMenu => "show-power-menu",
            Self::Suspend => "suspend",
            Self::Lock => "lock",
            Self::Shutdown => "shutdown",
            Self::Ignore => "ignore",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_lock_phase_defaults_to_unlocked_and_reports_is_locked() {
        assert_eq!(SessionLockPhase::default(), SessionLockPhase::Unlocked);
        assert!(!SessionLockPhase::Unlocked.is_locked());
        assert!(SessionLockPhase::Locking.is_locked());
        assert!(SessionLockPhase::Locked.is_locked());
        assert!(SessionLockPhase::LockedCrashed.is_locked());

        assert_eq!(SessionLockPhase::Unlocked.as_str(), "unlocked");
        assert_eq!(SessionLockPhase::Locking.as_str(), "locking");
        assert_eq!(SessionLockPhase::Locked.as_str(), "locked");
        assert_eq!(SessionLockPhase::LockedCrashed.as_str(), "locked-crashed");
    }

    #[test]
    fn dpms_mode_resolves_target_power_state() {
        assert!(DpmsMode::On.resolve(false));
        assert!(DpmsMode::On.resolve(true));
        assert!(!DpmsMode::Off.resolve(false));
        assert!(!DpmsMode::Off.resolve(true));
        assert!(!DpmsMode::Toggle.resolve(true));
        assert!(DpmsMode::Toggle.resolve(false));
        assert_eq!(DpmsMode::On.as_str(), "on");
        assert_eq!(DpmsMode::Off.as_str(), "off");
        assert_eq!(DpmsMode::Toggle.as_str(), "toggle");
    }

    #[test]
    fn switch_action_defaults_and_canonical_names() {
        assert_eq!(LidCloseAction::default(), LidCloseAction::LockAndSuspend);
        assert_eq!(LidCloseAction::LockAndSuspend.as_str(), "lock-and-suspend");
        assert_eq!(
            LidCloseAction::DisableInternalPanel.as_str(),
            "disable-internal-panel"
        );
        assert_eq!(LidCloseAction::LockOnly.as_str(), "lock-only");
        assert_eq!(LidCloseAction::Ignore.as_str(), "ignore");

        assert_eq!(
            PowerButtonAction::default(),
            PowerButtonAction::ShowPowerMenu
        );
        assert_eq!(PowerButtonAction::ShowPowerMenu.as_str(), "show-power-menu");
        assert_eq!(PowerButtonAction::Suspend.as_str(), "suspend");
        assert_eq!(PowerButtonAction::Lock.as_str(), "lock");
        assert_eq!(PowerButtonAction::Shutdown.as_str(), "shutdown");
        assert_eq!(PowerButtonAction::Ignore.as_str(), "ignore");
    }

    #[test]
    fn lid_close_policy_evaluation_matches_external_display_presence() {
        for (action, has_external, expected) in [
            (
                LidCloseAction::LockAndSuspend,
                false,
                LidCloseOutcome::LockAndSuspend,
            ),
            (
                LidCloseAction::LockAndSuspend,
                true,
                LidCloseOutcome::DisableInternalPanel,
            ),
            (
                LidCloseAction::DisableInternalPanel,
                false,
                LidCloseOutcome::LockOnly,
            ),
            (
                LidCloseAction::DisableInternalPanel,
                true,
                LidCloseOutcome::DisableInternalPanel,
            ),
            (LidCloseAction::LockOnly, false, LidCloseOutcome::LockOnly),
            (LidCloseAction::LockOnly, true, LidCloseOutcome::LockOnly),
            (LidCloseAction::Ignore, false, LidCloseOutcome::Ignore),
            (LidCloseAction::Ignore, true, LidCloseOutcome::Ignore),
        ] {
            assert_eq!(
                evaluate_lid_close_policy(action, has_external),
                expected,
                "{action:?}, has_external={has_external}"
            );
        }
    }
}
