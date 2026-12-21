// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_protocol::ipc::{SyncCommand, SyncRunReport, SyncToneOverride};

use super::{SyncRuntimeInputs, SyncService, detect_target, resolve_mode_and_active};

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
                if self.is_target_active_and_enabled(target) {
                    let _ = self.run(Some(target), false, inputs)?;
                }
                Ok(serde_json::to_value(self.status_snapshot())?)
            }
            SyncCommand::SetTone { target, tone } => {
                let report = self.change_tone(target.as_deref(), *tone, inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::SetSetting { target, key, value } => {
                self.set_target_setting(target, key, value.clone())?;
                let report = self.run_if_active(target, inputs)?;
                Ok(serde_json::to_value(report)?)
            }
            SyncCommand::ResetSettings { target } => {
                self.reset_target_settings(target)?;
                let report = self.run_if_active(target, inputs)?;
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

    fn change_tone(
        &self,
        target: Option<&str>,
        tone: SyncToneOverride,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncRunReport, ServiceError> {
        if let Some(target) = target {
            self.set_target_tone(target, tone)?;
            return self.run_if_active(target, inputs);
        }
        let Some(resolved) = tone.as_tone() else {
            return Err(ServiceError::InvalidArgs(
                "tone \"inherit\" is only valid for a specific target, not the global tone"
                    .to_owned(),
            ));
        };
        self.set_global_tone(resolved)?;
        self.run(None, false, inputs)
    }

    fn run_if_active(
        &self,
        target: &str,
        inputs: &SyncRuntimeInputs,
    ) -> Result<SyncRunReport, ServiceError> {
        if self.is_target_active_and_enabled(target) {
            self.run(Some(target), false, inputs)
        } else {
            Ok(SyncRunReport::default())
        }
    }

    fn is_target_active_and_enabled(&self, target_id: &str) -> bool {
        let (enabled, user_mode, plugin) = {
            let state = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.config.enabled,
                state.config.targets.get(target_id).and_then(|u| u.mode),
                state.plugins.get(target_id).cloned(),
            )
        };
        if !enabled {
            return false;
        }
        let Some(plugin) = plugin else {
            return false;
        };
        let detected = detect_target(
            &plugin.manifest().detect,
            self.inner.detector.as_ref(),
            &self.inner.xdg,
        );
        let (_mode, active) =
            resolve_mode_and_active(plugin.manifest().default_mode, user_mode, detected);
        active
    }
}
