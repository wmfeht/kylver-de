// SPDX-License-Identifier: MIT

use super::{ServiceHub, ServiceHubInner, ServiceSlice};
use crate::{IdleSnapshot, ServiceError, ShellConfig};

impl ServiceHubInner {
    pub(super) fn reload_config(&self) -> ShellConfig {
        let layers = self.paths.shell_config_layers();
        if layers.is_empty() {
            return self.snapshot().config;
        }
        if let Some(user_path) = self.paths.shell_config.as_deref().filter(|p| p.is_file())
            && let Err(err) = ShellConfig::load_from_path(user_path)
        {
            tracing::warn!(target: "kylver_services",
                path = %user_path.display(),
                error = %err,
                "ignoring invalid shell.toml during reload"
            );
            return self.snapshot().config;
        }
        let next = match ShellConfig::load_layered(&layers) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(target: "kylver_services",
                    error = %err,
                    "ignoring invalid layered shell.toml during reload"
                );
                return self.snapshot().config;
            }
        };
        self.apply_config(&next);
        next
    }

    fn apply_config(&self, next: &ShellConfig) {
        let mut max_recent_changed = false;
        let mut notifications_changed = false;
        self.mutate_slices(|snap| {
            if snap.config == *next {
                return Vec::new();
            }
            max_recent_changed = snap.config.launcher.max_recent != next.launcher.max_recent;
            notifications_changed = snap.config.notifications != next.notifications;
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
        if max_recent_changed {
            self.refresh_launcher();
        }
    }
}

impl ServiceHub {
    /// Reloads `shell.toml` from disk (keeping the previous config if the file is malformed) and
    /// wakes [`ServiceSlice::Config`] subscribers when values change.
    pub fn reload_config(&self) -> ShellConfig {
        self.inner.reload_config()
    }

    /// Replaces the in-memory [`ShellConfig`] snapshot directly (without touching disk) and wakes
    /// [`ServiceSlice::Config`] subscribers when values change.
    pub fn set_config(&self, config: ShellConfig) {
        self.inner.apply_config(&config);
    }

    /// Mutates the active [`ShellConfig`], persists it atomically to `shell.toml` when a config
    /// path is configured, updates dependent services, and wakes [`ServiceSlice::Config`]
    /// subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `shell.toml` fails.
    pub fn update_config<F>(&self, mutate: F) -> Result<ShellConfig, ServiceError>
    where
        F: FnOnce(&mut ShellConfig),
    {
        let base = self.snapshot().config;
        let mut next = base.clone();
        mutate(&mut next);
        let next = next.normalized();
        if let Some(path) = self.inner.paths.shell_config.as_deref() {
            ShellConfig::save_diff_atomic(path, &base, &next)?;
            return Ok(self.inner.reload_config());
        }
        self.inner.apply_config(&next);
        Ok(next)
    }

    /// Enables or disables idle inhibition (`stay_awake`), persisting the stay-awake indicator
    /// flag file when configured and immediately waking [`ServiceSlice::Idle`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the stay-awake flag file fails.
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
