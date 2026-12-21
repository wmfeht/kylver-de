// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use crate::ServiceError;
use kylver_protocol::ipc::{SyncCommand, SyncRunReport, SyncToneOverride};

use super::{SyncRuntimeInputs, SyncService, detect_target, resolve_mode_and_active};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoSyncDecision {
    Run,
    Defer,
    SkipPaused,
    SkipInactive,
}

impl SyncService {
    /// Dispatches a protocol [`SyncCommand`] (from `ControlRequest::Sync`) and serializes the
    /// structured response DTO to [`serde_json::Value`].
    ///
    /// Validates semantic invariants via [`SyncCommand::validate`] first (for example rejecting
    /// global `SetTone { target: None, tone: SyncToneOverride::Inherit }`).
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] on invalid command arguments or semantic invariant
    /// violations, [`ServiceError::Config`] for unknown targets, or underlying execution errors.
    pub fn handle_ipc_command(
        &self,
        cmd: &SyncCommand,
        inputs: &SyncRuntimeInputs,
    ) -> Result<serde_json::Value, ServiceError> {
        cmd.validate()
            .map_err(|msg| ServiceError::InvalidArgs(msg.to_owned()))?;

        match cmd {
            SyncCommand::List | SyncCommand::Status => {
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
            SyncCommand::Preview { target } => {
                let report = self.preview(target.as_deref(), inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::Run { target, force } => {
                let report = self.run(target.as_deref(), *force, inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::SetMode { target, mode } => {
                self.set_target_mode(target, *mode)?;
                let _ = self.run_if_auto_sync(Some(target), inputs)?;
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
            SyncCommand::SetTone { target, tone } => {
                let report = self.change_tone(target.as_deref(), *tone, inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::SetSetting { target, key, value } => {
                self.set_target_setting(target, key, value.clone())?;
                let report = self.run_if_auto_sync(Some(target), inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::ResetSettings { target } => {
                self.reset_target_settings(target)?;
                let report = self.run_if_auto_sync(Some(target), inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::Revert { target, mode } => {
                let outcome = self.revert_with_mode(target, *mode)?;
                Ok(serde_json::to_value(outcome)?)
            }
            SyncCommand::Reload => {
                let _ = self.reload_config();
                self.reload_plugins();
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
        }
    }

    pub fn should_auto_sync(&self, target_id: Option<&str>) -> bool {
        self.auto_sync_decision(target_id) == AutoSyncDecision::Run
    }

    pub fn run_if_auto_sync(
        &self,
        target: Option<&str>,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncRunReport, ServiceError> {
        match self.auto_sync_decision(target) {
            AutoSyncDecision::Run => self.run(target, false, inputs),
            AutoSyncDecision::Defer => {
                self.set_pending_state(target, true)?;
                Ok(SyncRunReport::default())
            }
            AutoSyncDecision::SkipPaused => Ok(SyncRunReport::default()),
            AutoSyncDecision::SkipInactive => {
                if target.is_some() {
                    self.set_pending_state(target, false)?;
                }
                Ok(SyncRunReport::default())
            }
        }
    }

    #[must_use]
    pub fn has_pending_changes(&self) -> bool {
        self.try_reload_ledger();
        let state = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.ledger.pending_global || !state.ledger.pending_targets.is_empty()
    }

    #[must_use]
    pub fn pending_targets(&self) -> BTreeSet<String> {
        self.try_reload_ledger();
        self.inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger
            .pending_targets
            .clone()
    }

    fn change_tone(
        &self,
        target: Option<&str>,
        tone: SyncToneOverride,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncRunReport, ServiceError> {
        if let Some(target) = target {
            self.set_target_tone(target, tone)?;
            return self.run_if_auto_sync(Some(target), inputs);
        }
        let Some(resolved) = tone.as_tone() else {
            return Err(ServiceError::InvalidArgs(
                "tone \"inherit\" is only valid for a specific target, not the global tone"
                    .to_owned(),
            ));
        };
        self.set_global_tone(resolved)?;
        self.run_if_auto_sync(None, inputs)
    }

    fn auto_sync_decision(&self, target_id: Option<&str>) -> AutoSyncDecision {
        let (enabled, auto_sync_on_change, user_mode, plugin) = {
            let state = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let enabled = state.config.enabled && state.config_error.is_none();
            let auto_sync_on_change = state.config.auto_sync_on_change;
            let Some(id) = target_id else {
                return decision_for(enabled, auto_sync_on_change, true);
            };
            (
                enabled,
                auto_sync_on_change,
                state.config.targets.get(id).and_then(|u| u.mode),
                state.plugins.get(id).cloned(),
            )
        };
        let Some(plugin) = plugin else {
            return AutoSyncDecision::SkipInactive;
        };
        let detected = detect_target(
            &plugin.manifest().detect,
            self.inner.detector.as_ref(),
            &self.inner.xdg,
        );
        let (_mode, active) =
            resolve_mode_and_active(plugin.manifest().default_mode, user_mode, detected);
        decision_for(enabled, auto_sync_on_change, active)
    }

    fn set_pending_state(&self, target: Option<&str>, pending: bool) -> Result<(), ServiceError> {
        let _exec_guard = self
            .inner
            .exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.reload_ledger_from_disk()?;
        let mut ledger = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ledger
            .clone();
        let changed = match (target, pending) {
            (None, true) => !std::mem::replace(&mut ledger.pending_global, true),
            (None, false) => std::mem::take(&mut ledger.pending_global),
            (Some(id), true) => ledger.pending_targets.insert(id.to_owned()),
            (Some(id), false) => ledger.pending_targets.remove(id),
        };
        if changed {
            self.save_ledger(ledger)?;
        }
        Ok(())
    }
}

const fn decision_for(enabled: bool, auto_sync_on_change: bool, active: bool) -> AutoSyncDecision {
    if !active {
        AutoSyncDecision::SkipInactive
    } else if !enabled {
        AutoSyncDecision::SkipPaused
    } else if auto_sync_on_change {
        AutoSyncDecision::Run
    } else {
        AutoSyncDecision::Defer
    }
}
