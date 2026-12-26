// SPDX-License-Identifier: MIT

use crate::ServiceError;
use kylver_protocol::ipc::{SyncTargetMode, SyncToneOverride};
use kylver_tokens::ThemeTone;

use super::{SyncConfig, SyncService, TargetUserConfig, validation};

impl SyncService {
    pub fn set_enabled(&self, enabled: bool) -> Result<SyncConfig, ServiceError> {
        self.mutate_config(|cfg| {
            cfg.enabled = enabled;
            Ok(())
        })
    }

    pub fn set_auto_sync(&self, auto_sync_on_change: bool) -> Result<SyncConfig, ServiceError> {
        self.mutate_config(|cfg| {
            cfg.auto_sync_on_change = auto_sync_on_change;
            Ok(())
        })
    }

    pub fn set_global_tone(&self, tone: ThemeTone) -> Result<SyncConfig, ServiceError> {
        self.mutate_config(|cfg| {
            cfg.tone = tone;
            Ok(())
        })
    }

    pub fn set_target_mode(
        &self,
        target: &str,
        mode: SyncTargetMode,
    ) -> Result<SyncConfig, ServiceError> {
        self.update_target(target, |entry| entry.mode = Some(mode))
    }

    pub fn set_target_tone(
        &self,
        target: &str,
        tone: SyncToneOverride,
    ) -> Result<SyncConfig, ServiceError> {
        self.update_target(target, |entry| entry.tone = tone.as_tone())
    }

    fn update_target(
        &self,
        target: &str,
        update: impl FnOnce(&mut TargetUserConfig),
    ) -> Result<SyncConfig, ServiceError> {
        self.ensure_known_target(target)?;
        self.mutate_config(|cfg| {
            update(cfg.targets.entry(target.to_owned()).or_default());
            Ok(())
        })
    }

    pub fn set_target_setting(
        &self,
        target: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<SyncConfig, ServiceError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "setting key must not be empty".to_owned(),
            ));
        }

        let validated_value = {
            let state = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let plugin = state
                .plugins
                .get(target)
                .ok_or_else(|| ServiceError::Config(format!("unknown sync target `{target}`")))?;
            validation::validate_setting_update(target, key, &value, plugin)?
        };

        self.mutate_config(|cfg| {
            cfg.targets
                .entry(target.to_owned())
                .or_default()
                .settings
                .insert(key.to_owned(), validated_value);
            Ok(())
        })
    }

    pub fn reset_target_settings(&self, target: &str) -> Result<SyncConfig, ServiceError> {
        self.ensure_known_target(target)?;
        self.mutate_config(|cfg| {
            if let Some(entry) = cfg.targets.get_mut(target) {
                entry.settings.clear();
            }
            Ok(())
        })
    }

    fn ensure_known_target(&self, target: &str) -> Result<(), ServiceError> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "sync target ID must not be empty".to_owned(),
            ));
        }
        let exists = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .plugins
            .contains_key(trimmed);
        if !exists {
            return Err(ServiceError::Config(format!(
                "unknown sync target `{target}`"
            )));
        }
        Ok(())
    }

    fn mutate_config(
        &self,
        mutate: impl FnOnce(&mut SyncConfig) -> Result<(), ServiceError>,
    ) -> Result<SyncConfig, ServiceError> {
        let _cfg_guard = self
            .inner
            .config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut next = if let Some(path) = self.inner.config_path.as_deref() {
            match SyncConfig::load_from_path(path) {
                Ok(cfg) => cfg,
                Err(err) => {
                    self.record_config_error(path, &err);
                    return Err(err);
                }
            }
        } else {
            self.config()
        };
        mutate(&mut next)?;
        let next = next.normalized();
        if let Some(path) = self.inner.config_path.as_deref() {
            next.save_to_path(path)?;
        }
        let mut state = self
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.config = next.clone();
        state.config_error = None;
        Ok(next)
    }
}
