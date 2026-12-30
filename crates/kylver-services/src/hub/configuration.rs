// SPDX-License-Identifier: MIT

use super::{ServiceHub, ServiceHubInner, ServiceSlice};
use crate::{IdleSnapshot, ServiceError, ShellConfig};

impl ServiceHubInner {
    pub(super) fn reload_config(&self) -> ShellConfig {
        let layers = self.paths.shell_config_layers();
        if layers.is_empty() {
            return self.snapshot().config;
        }
        let loaded = match ShellConfig::load_layered_with_errors(&layers) {
            Ok(loaded) => loaded,
            Err(err) => {
                tracing::warn!(target: "kylver_services",
                    error = %err,
                    "ignoring invalid layered shell.toml during reload"
                );
                return self.snapshot().config;
            }
        };
        for err in &loaded.errors {
            tracing::warn!(target: "kylver_services",
                path = %err.path.display(),
                error = %err.message,
                unparseable = err.unparseable,
                "shell.toml layer contains errors during reload"
            );
        }
        if loaded.errors.iter().any(|err| err.unparseable) {
            return self.snapshot().config;
        }
        self.apply_config(&loaded.config);
        loaded.config
    }

    fn apply_config(&self, next: &ShellConfig) {
        let mut launcher_refresh_needed = false;
        let mut notifications_changed = false;
        let mut updates_changed = false;
        self.mutate_slices(|snap| {
            if snap.config == *next {
                return Vec::new();
            }
            launcher_refresh_needed = snap.config.launcher.max_recent != next.launcher.max_recent
                || snap.config.launcher.hidden_apps != next.launcher.hidden_apps;
            notifications_changed = snap.config.notifications != next.notifications;
            updates_changed = snap.config.updates != next.updates;
            let slug = &snap.theme.active_preset;
            let variant_changed = snap.config.theme_variant(slug) != next.theme_variant(slug);
            snap.config = next.clone();
            let mut changed = vec![ServiceSlice::Config];
            if variant_changed {
                snap.theme = snap.next_theme(self.theme.snapshot());
                changed.push(ServiceSlice::Theme);
            }
            changed
        });
        if notifications_changed {
            self.notifications.update_config(next.notifications.clone());
        }
        if updates_changed {
            self.updates.apply_config(next.updates);
            let _ = self.updates.refresh_from_disk();
        }
        if launcher_refresh_needed {
            self.refresh_launcher();
        }
    }
}

impl ServiceHub {
    #[must_use]
    pub fn has_shell_config_path(&self) -> bool {
        self.inner.paths.shell_config.is_some()
    }

    pub fn reload_config(&self) -> ShellConfig {
        self.inner.reload_config()
    }

    pub fn set_config(&self, config: ShellConfig) {
        self.inner.apply_config(&config);
    }

    pub fn update_muted_app(&self, key: &str, muted: bool) -> Result<ShellConfig, ServiceError> {
        if let Some(path) = self.inner.paths.shell_config.as_deref() {
            let system_muted: Vec<String> = (!self.inner.paths.system_shell_configs.is_empty())
                .then(|| ShellConfig::load_layered(&self.inner.paths.system_shell_configs).ok())
                .flatten()
                .map(|cfg| cfg.notifications.muted_apps)
                .unwrap_or_default();
            ShellConfig::update_muted_apps_atomic(path, key, muted, &system_muted)?;
            return Ok(self.inner.reload_config());
        }
        let _ = self.inner.notifications.set_app_muted(key, muted);
        Ok(self.snapshot().config)
    }

    pub fn set_app_hidden(&self, desktop_id: &str, hidden: bool) -> Result<bool, ServiceError> {
        let target = desktop_id.trim();
        if target.is_empty() {
            return Ok(false);
        }
        let was_hidden = self.snapshot().config.launcher.is_app_hidden(target);
        if let Some(path) = self.inner.paths.shell_config.as_deref() {
            let system_hidden = self.system_hidden_apps();
            ShellConfig::update_hidden_apps_atomic(path, target, hidden, &system_hidden)?;
            let _ = self.inner.reload_config();
        } else {
            self.set_app_hidden_in_memory(target, hidden);
        }
        if hidden {
            self.unpin_hidden_app(target)?;
        }
        Ok(was_hidden != hidden)
    }

    fn system_hidden_apps(&self) -> Vec<String> {
        (!self.inner.paths.system_shell_configs.is_empty())
            .then(|| ShellConfig::load_layered(&self.inner.paths.system_shell_configs).ok())
            .flatten()
            .map(|cfg| cfg.launcher.hidden_apps)
            .unwrap_or_default()
    }

    fn set_app_hidden_in_memory(&self, target: &str, hidden: bool) {
        let mut next = self.snapshot().config;
        if hidden {
            next.launcher.hidden_apps.push(target.to_owned());
        } else {
            next.launcher
                .hidden_apps
                .retain(|entry| entry.trim() != target);
        }
        self.inner.apply_config(&next.normalized());
    }

    fn unpin_hidden_app(&self, target: &str) -> Result<(), ServiceError> {
        let item_id = format!("apps.{target}");
        if self.snapshot().launcher.pins.is_pinned(&item_id) {
            let _ = self.unpin_item(&item_id)?;
        }
        Ok(())
    }

    pub fn update_config<F>(&self, mutate: F) -> Result<ShellConfig, ServiceError>
    where
        F: FnOnce(&mut ShellConfig),
    {
        let base = self.snapshot().config;
        let mut next = base.clone();
        mutate(&mut next);
        let next = next.normalized();
        if let Some(path) = self.inner.paths.shell_config.as_deref() {
            let system_base = (!self.inner.paths.system_shell_configs.is_empty())
                .then(|| ShellConfig::load_layered(&self.inner.paths.system_shell_configs).ok())
                .flatten();
            ShellConfig::save_diff_atomic_layered(path, &base, &next, system_base.as_ref())?;
            return Ok(self.inner.reload_config());
        }
        self.inner.apply_config(&next);
        Ok(next)
    }

    pub fn set_stay_awake(&self, enabled: bool) -> Result<IdleSnapshot, ServiceError> {
        let handle = self.inner.runtime_handle.clone();
        let idle = self.inner.idle.clone();
        let next = if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || handle.block_on(idle.set_inhibited(enabled)))
                    .join()
                    .unwrap_or_else(|_| {
                        Err(ServiceError::Config("idle worker panicked".to_owned()))
                    })
            })?
        } else {
            handle.block_on(idle.set_inhibited(enabled))?
        };
        self.inner
            .set_slice(ServiceSlice::Idle, |snap| &mut snap.idle, next.clone());
        Ok(next)
    }
}
