// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionLockPhase {
    #[default]
    Unlocked,
    Locking,
    Locked,
    LockedCrashed,
}

impl SessionLockPhase {
    #[must_use]
    pub const fn is_locked(self) -> bool {
        !matches!(self, Self::Unlocked)
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpmsMode {
    On,
    Off,
    Toggle,
}

impl DpmsMode {
    #[must_use]
    pub const fn resolve(self, currently_on: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Toggle => !currently_on,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Toggle => "toggle",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LidCloseAction {
    #[default]
    #[serde(alias = "lock_and_suspend")]
    LockAndSuspend,
    #[serde(alias = "disable_internal_panel")]
    DisableInternalPanel,
    #[serde(alias = "lock_only")]
    LockOnly,
    Ignore,
}

impl LidCloseAction {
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerButtonAction {
    #[default]
    #[serde(alias = "show_power_menu")]
    ShowPowerMenu,
    Suspend,
    Lock,
    Shutdown,
    Ignore,
}

impl PowerButtonAction {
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
