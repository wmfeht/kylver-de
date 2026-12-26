// SPDX-License-Identifier: MIT

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use kylver_luau::KeybindOverrides;
use kylver_protocol::ipc::{ControlRequest, InputCommand, SyncCommand};
use kylver_services::{ShellConfig, SyncConfig};
use kylver_tokens::{InputConfig, InputConfigStore};

use crate::host::config_health::{
    ConfigFileKind, ConfigFileStatus, ConfigHealth, backup_and_reset_file,
};
use crate::host::{HostResult, LiveSettingsHost};

#[derive(Default)]
pub(super) struct ConfigCache {
    health: ConfigHealth,
    last_good_shell: Option<ShellConfig>,
    last_good_keybinds: Option<KeybindOverrides>,
    last_good_input: Option<InputConfig>,
    last_good_sync: Option<SyncConfig>,
}

pub(super) enum SavedConfig<'a> {
    Shell(&'a ShellConfig),
    Keybinds(&'a KeybindOverrides),
    Input(&'a InputConfig),
    Sync(&'a SyncConfig),
}

impl LiveSettingsHost {
    pub(super) fn config_health_snapshot(&self) -> ConfigHealth {
        self.config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .health
            .clone()
    }

    pub(super) fn record_config_status(&self, kind: ConfigFileKind, status: ConfigFileStatus) {
        self.config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .health
            .set(kind, status);
    }

    pub(super) fn record_saved(&self, saved: SavedConfig<'_>) {
        let mut cache = self
            .config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let kind = match saved {
            SavedConfig::Shell(cfg) => {
                cache.last_good_shell = Some(cfg.clone().normalized());
                ConfigFileKind::Shell
            }
            SavedConfig::Keybinds(overrides) => {
                cache.last_good_keybinds = Some(overrides.clone().normalized());
                ConfigFileKind::Keybinds
            }
            SavedConfig::Input(config) => {
                cache.last_good_input = Some(config.clone().normalized());
                ConfigFileKind::Input
            }
            SavedConfig::Sync(config) => {
                cache.last_good_sync = Some(config.clone().normalized());
                ConfigFileKind::Sync
            }
        };
        cache.health.set(kind, ConfigFileStatus::Ok);
    }

    pub(super) fn last_good_shell_config(&self) -> Option<ShellConfig> {
        self.config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_good_shell
            .clone()
    }

    pub(super) fn config_file_path(&self, kind: ConfigFileKind) -> Option<PathBuf> {
        match kind {
            ConfigFileKind::Shell => self.service_paths.shell_config.clone(),
            ConfigFileKind::Keybinds => self.keybinds_path.clone(),
            ConfigFileKind::Input => self.input_config_paths().1,
            ConfigFileKind::Sync => self.sync_config_path.clone(),
        }
    }

    pub(super) fn load_shell_config_tracked(&self) -> ShellConfig {
        let layers = self.service_paths.shell_config_layers();
        if layers.is_empty() {
            self.record_config_status(ConfigFileKind::Shell, ConfigFileStatus::Missing);
            return self
                .config_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last_good_shell
                .clone()
                .unwrap_or_default();
        }
        let Ok(loaded) = ShellConfig::load_layered_with_errors(&layers) else {
            return self
                .config_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .last_good_shell
                .clone()
                .unwrap_or_default();
        };
        let user_path = self.service_paths.shell_config.as_deref();
        let layer_err = user_path
            .and_then(|p| loaded.errors.iter().find(|e| e.path == p))
            .or_else(|| loaded.errors.first());

        let mut cache = self
            .config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(err) = layer_err {
            cache.health.set(
                ConfigFileKind::Shell,
                ConfigFileStatus::ParseError {
                    path: err.path.clone(),
                    message: err.message.clone(),
                },
            );
            return cache.last_good_shell.clone().unwrap_or(loaded.config);
        }
        let status = if user_path.is_some_and(Path::is_file) {
            ConfigFileStatus::Ok
        } else {
            ConfigFileStatus::Missing
        };
        cache.health.set(ConfigFileKind::Shell, status);
        cache.last_good_shell = Some(loaded.config.clone());
        loaded.config
    }

    pub(super) fn load_keybind_overrides_tracked(&self) -> KeybindOverrides {
        let Some(path) = self.keybinds_path.as_deref() else {
            self.record_config_status(ConfigFileKind::Keybinds, ConfigFileStatus::Missing);
            return KeybindOverrides::default();
        };
        match read_toml_file(path, |raw| {
            KeybindOverrides::from_toml_str(raw).map_err(|e| e.to_string())
        }) {
            Ok(Some(overrides)) => {
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache
                    .health
                    .set(ConfigFileKind::Keybinds, ConfigFileStatus::Ok);
                cache.last_good_keybinds = Some(overrides.clone());
                overrides
            }
            Ok(None) => {
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache
                    .health
                    .set(ConfigFileKind::Keybinds, ConfigFileStatus::Missing);
                let defaults = KeybindOverrides::default();
                cache.last_good_keybinds = Some(defaults.clone());
                defaults
            }
            Err(message) => {
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.health.set(
                    ConfigFileKind::Keybinds,
                    ConfigFileStatus::ParseError {
                        path: path.to_path_buf(),
                        message,
                    },
                );
                cache.last_good_keybinds.clone().unwrap_or_default()
            }
        }
    }

    pub(super) fn load_keybind_overrides_for_write(&self) -> Result<KeybindOverrides, String> {
        let Some(path) = self.keybinds_path.as_deref() else {
            return Err("Could not determine keybinds.toml path".to_owned());
        };
        match read_toml_file(path, |raw| {
            KeybindOverrides::from_toml_str(raw).map_err(|e| e.to_string())
        }) {
            Ok(Some(overrides)) => {
                self.record_config_status(ConfigFileKind::Keybinds, ConfigFileStatus::Ok);
                Ok(overrides)
            }
            Ok(None) => {
                self.record_config_status(ConfigFileKind::Keybinds, ConfigFileStatus::Missing);
                Ok(KeybindOverrides::default())
            }
            Err(message) => {
                let status = ConfigFileStatus::ParseError {
                    path: path.to_path_buf(),
                    message,
                };
                let err = status
                    .write_guard_error(ConfigFileKind::Keybinds)
                    .unwrap_or_default();
                self.record_config_status(ConfigFileKind::Keybinds, status);
                Err(err)
            }
        }
    }

    pub(super) fn load_input_config_tracked(&self) -> InputConfig {
        let (system_paths, user_path) = self.input_config_paths();
        let Some(path) = user_path.as_deref() else {
            let config = InputConfigStore::load_from_layers(system_paths, None)
                .snapshot()
                .config;
            self.record_config_status(ConfigFileKind::Input, ConfigFileStatus::Missing);
            return config;
        };
        match InputConfigStore::load_user_override(path) {
            Ok(ov) => {
                let status = if ov.is_some() {
                    ConfigFileStatus::Ok
                } else {
                    ConfigFileStatus::Missing
                };
                let config = InputConfigStore::load_from_layers(system_paths, user_path)
                    .snapshot()
                    .config;
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.health.set(ConfigFileKind::Input, status);
                cache.last_good_input = Some(config.clone());
                config
            }
            Err(err) => {
                let fallback_sys = InputConfigStore::load_from_layers(system_paths, None)
                    .snapshot()
                    .config;
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.health.set(
                    ConfigFileKind::Input,
                    ConfigFileStatus::ParseError {
                        path: path.to_path_buf(),
                        message: err.to_string(),
                    },
                );
                cache.last_good_input.clone().unwrap_or(fallback_sys)
            }
        }
    }

    pub(super) fn refresh_sync_config_health(&self) {
        let Some(path) = self.sync_config_path.as_deref() else {
            self.record_config_status(ConfigFileKind::Sync, ConfigFileStatus::Missing);
            return;
        };
        match read_toml_file(path, |raw| {
            SyncConfig::from_toml_str(raw).map_err(|e| e.to_string())
        }) {
            Ok(Some(cfg)) => {
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.health.set(ConfigFileKind::Sync, ConfigFileStatus::Ok);
                cache.last_good_sync = Some(cfg);
            }
            Ok(None) => {
                let mut cache = self
                    .config_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache
                    .health
                    .set(ConfigFileKind::Sync, ConfigFileStatus::Missing);
                cache.last_good_sync = Some(SyncConfig::default());
            }
            Err(message) => {
                self.record_config_status(
                    ConfigFileKind::Sync,
                    ConfigFileStatus::ParseError {
                        path: path.to_path_buf(),
                        message,
                    },
                );
            }
        }
    }

    pub(in crate::host) fn guard_config_write(&self, kind: ConfigFileKind) -> HostResult {
        let Some(path) = self.config_file_path(kind) else {
            return Ok(());
        };
        let status = inspect_config_file(kind, &path);
        let guard_err = status.write_guard_error(kind);
        self.record_user_config_status(kind, &path, status);
        if let Some(err) = guard_err {
            return Err(err);
        }
        Ok(())
    }

    fn record_user_config_status(
        &self,
        kind: ConfigFileKind,
        user_path: &Path,
        status: ConfigFileStatus,
    ) {
        let mut cache = self
            .config_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if should_preserve_shell_layer_error(kind, user_path, &status, &cache.health) {
            return;
        }
        cache.health.set(kind, status);
    }

    pub(super) fn backup_and_reset_config_impl(&self, kind: ConfigFileKind) -> HostResult<String> {
        let Some(path) = self.config_file_path(kind) else {
            return Err(format!("Could not determine {} path", kind.file_name()));
        };
        if kind == ConfigFileKind::Shell {
            self.guard_shell_layer_reset(&path)?;
        }
        let default_toml = default_toml_for(kind)?;
        let backup_path = backup_and_reset_file(&path, default_toml.as_bytes())?;
        self.reset_cache_and_reload(kind);
        Ok(match backup_path {
            Some(backup) => format!(
                "Backed up {} to {} and reset to defaults",
                kind.file_name(),
                backup.display()
            ),
            None => format!("Reset {} to defaults", kind.file_name()),
        })
    }

    fn guard_shell_layer_reset(&self, user_path: &Path) -> HostResult {
        if user_path == Path::new(kylver_services::SYSTEM_SHELL_CONFIG_PATH) {
            return Err(format!(
                "Refusing to reset immutable system file {}",
                user_path.display()
            ));
        }
        let _ = self.load_shell_config_tracked();
        let health = self.config_health_snapshot();
        if let Some((err_path, _)) = health.error_for(ConfigFileKind::Shell)
            && err_path != user_path
        {
            return Err(format!(
                "Refusing to reset {}: malformed layer is {}",
                user_path.display(),
                err_path.display()
            ));
        }
        Ok(())
    }

    fn reset_cache_and_reload(&self, kind: ConfigFileKind) {
        match kind {
            ConfigFileKind::Shell => {
                self.record_saved(SavedConfig::Shell(&ShellConfig::default()));
                let _ = self.send_ipc(&ControlRequest::ShellReload);
            }
            ConfigFileKind::Keybinds => {
                self.record_saved(SavedConfig::Keybinds(&KeybindOverrides::default()));
                let _ = self.send_ipc(&ControlRequest::WorkflowReload);
            }
            ConfigFileKind::Input => {
                self.record_saved(SavedConfig::Input(&InputConfig::default()));
                let _ = self.send_ipc(&ControlRequest::Input {
                    command: InputCommand::Reload,
                });
            }
            ConfigFileKind::Sync => {
                let _ = self.sync_service.reload_config();
                self.record_saved(SavedConfig::Sync(&SyncConfig::default()));
                let _ = self.send_ipc(&ControlRequest::Sync {
                    command: SyncCommand::Reload,
                });
            }
        }
    }
}

pub(in crate::host) fn config_health(host: &LiveSettingsHost) -> ConfigHealth {
    host.config_health_snapshot()
}

pub(in crate::host) fn backup_and_reset_config(
    host: &LiveSettingsHost,
    kind: ConfigFileKind,
) -> HostResult<String> {
    host.backup_and_reset_config_impl(kind)
}

fn should_preserve_shell_layer_error(
    kind: ConfigFileKind,
    user_path: &Path,
    status: &ConfigFileStatus,
    health: &ConfigHealth,
) -> bool {
    if kind != ConfigFileKind::Shell {
        return false;
    }
    if status.is_error() {
        return false;
    }
    health
        .error_for(ConfigFileKind::Shell)
        .is_some_and(|(err_path, _)| err_path != user_path)
}

fn inspect_config_file(kind: ConfigFileKind, path: &Path) -> ConfigFileStatus {
    match kind {
        ConfigFileKind::Shell => to_status(path, ShellConfig::inspect_user_file(path)),
        ConfigFileKind::Keybinds => to_status(
            path,
            read_toml_file(path, |raw| {
                KeybindOverrides::from_toml_str(raw).map_err(|e| e.to_string())
            }),
        ),
        ConfigFileKind::Input => to_status(path, InputConfigStore::load_user_override(path)),
        ConfigFileKind::Sync => to_status(
            path,
            read_toml_file(path, |raw| {
                SyncConfig::from_toml_str(raw).map_err(|e| e.to_string())
            }),
        ),
    }
}

fn to_status<T, E: std::fmt::Display>(path: &Path, res: Result<Option<T>, E>) -> ConfigFileStatus {
    match res {
        Ok(Some(_)) => ConfigFileStatus::Ok,
        Ok(None) => ConfigFileStatus::Missing,
        Err(err) => ConfigFileStatus::ParseError {
            path: path.to_path_buf(),
            message: err.to_string(),
        },
    }
}

fn read_toml_file<T>(
    path: &Path,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<Option<T>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    parse(&raw).map(Some)
}

fn default_toml_for(kind: ConfigFileKind) -> Result<String, String> {
    match kind {
        ConfigFileKind::Shell => ShellConfig::default()
            .to_toml_string_pretty()
            .map_err(|err| format!("Failed to serialize default shell.toml: {err}")),
        ConfigFileKind::Keybinds => KeybindOverrides::default()
            .to_toml_string_pretty()
            .map_err(|err| format!("Failed to serialize default keybinds.toml: {err}")),
        ConfigFileKind::Input => InputConfig::default()
            .to_toml_string_pretty()
            .map_err(|err| format!("Failed to serialize default input.toml: {err}")),
        ConfigFileKind::Sync => SyncConfig::default()
            .to_toml_string_pretty()
            .map_err(|err| format!("Failed to serialize default sync.toml: {err}")),
    }
}
