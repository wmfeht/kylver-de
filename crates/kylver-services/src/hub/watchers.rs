// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{ServiceHub, ServiceHubInner};
use crate::{
    DEFAULT_DEBOUNCE, WatchTarget, dir_watch_targets, duration_until_next_minute,
    duration_until_next_second, file_watch_targets, spawn_debounced_watcher,
};

impl ServiceHub {
    /// Starts background service workers:
    /// - Second-aligned wall-clock ticker (`ServiceSlice::Clock`)
    /// - `notify` watcher on `shell.toml` (`ServiceSlice::Config`)
    /// - `notify` watcher on system/user `theme.toml` (`ServiceSlice::Theme`)
    /// - `notify` watcher on `pins.toml`, `recently-used.xbel`, and `.desktop` dirs
    ///   (`ServiceSlice::Launcher`)
    ///
    /// Safe to call more than once; subsequent calls are no-ops until [`Self::stop`] is called.
    pub fn start_background_watchers(&self) {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return;
        }

        self.start_clock();
        self.watch(
            file_watch_targets(&self.inner.paths.shell_config_layers()),
            "shell.toml",
            |inner| {
                let _ = inner.reload_config();
            },
        );

        self.watch_themes();
        self.watch_launcher();
        if !self.inner.sync.is_offline() {
            self.start_sync_worker();
            self.watch_sync();
        }
    }

    fn watch_themes(&self) {
        let theme_paths = self.inner.theme.watched_paths().to_vec();
        let mut theme_targets = file_watch_targets(&theme_paths);
        theme_targets.extend(dir_watch_targets(self.inner.theme.themes_dirs()));
        self.watch(theme_targets, "theme.toml", |inner| {
            let (_, theme_changed) = inner.reload_theme_with_changed();
            if theme_changed {
                inner.refresh_launcher();
            }
        });

        let mut wallpaper_targets = Vec::new();
        add_plugin_dirs(&mut wallpaper_targets, self.inner.theme.wallpaper_dirs());
        self.watch(wallpaper_targets, "wallpapers", |inner| {
            let _ = inner.refresh_wallpaper_catalog();
        });

        let mut decorations = Vec::new();
        add_plugin_dirs(&mut decorations, &self.inner.paths.decoration_dirs);
        self.watch(decorations, "decorations", |inner| {
            let _ = inner.reload_decorations();
        });
    }

    fn watch_launcher(&self) {
        let mut launcher_targets = Vec::new();
        if let Some(pins_path) = self.inner.paths.pins.clone() {
            launcher_targets.push(WatchTarget::file(pins_path));
        }
        if let Some(overrides_path) = self.inner.paths.app_overrides.clone() {
            launcher_targets.push(WatchTarget::file(overrides_path));
        }
        if let Some(recent_path) = self.inner.paths.recent_xbel.clone() {
            launcher_targets.push(WatchTarget::file(recent_path));
        }
        launcher_targets.extend(dir_watch_targets(&self.inner.paths.app_dirs));
        self.watch(
            launcher_targets,
            "launcher",
            ServiceHubInner::refresh_launcher,
        );
    }

    fn watch(
        &self,
        targets: Vec<WatchTarget>,
        name: &'static str,
        on_change: fn(&ServiceHubInner),
    ) {
        if targets.is_empty() {
            return;
        }
        let inner = Arc::clone(&self.inner);
        match spawn_debounced_watcher(
            &self.inner.runtime_handle,
            targets,
            DEFAULT_DEBOUNCE,
            Arc::clone(&self.inner.running),
            move || on_change(&inner),
        ) {
            Ok(guard) => self.record_watcher(guard),
            Err(err) => {
                tracing::warn!(target: "kylver_services", error = %err, "failed to start {name} watcher")
            }
        }
    }

    pub fn set_clock_seconds_needed(&self, needed: bool) {
        let prev = self
            .inner
            .clock_seconds_needed
            .swap(needed, Ordering::AcqRel);
        if prev != needed {
            self.inner.clock_wake.notify_one();
        }
    }

    #[must_use]
    pub fn clock_seconds_needed(&self) -> bool {
        self.inner.clock_seconds_needed.load(Ordering::Acquire)
    }

    fn start_clock(&self) {
        let rt = &self.inner.runtime_handle;
        let inner = Arc::clone(&self.inner);
        let running = Arc::clone(&self.inner.running);
        let task = rt.spawn(async move {
            while running.load(Ordering::Acquire) {
                let wait = if inner.clock_seconds_needed.load(Ordering::Acquire) {
                    duration_until_next_second()
                } else {
                    duration_until_next_minute()
                };
                tokio::select! {
                    () = tokio::time::sleep(wait) => {
                        if !running.load(Ordering::Acquire) {
                            break;
                        }
                        inner.refresh_clock();
                    }
                    () = inner.clock_wake.notified() => {
                        if !running.load(Ordering::Acquire) {
                            break;
                        }
                        if inner.clock_seconds_needed.load(Ordering::Acquire) {
                            inner.refresh_clock();
                        }
                    }
                }
            }
        });
        self.record_task(task);
    }

    fn watch_sync(&self) {
        let (sync_cfg_path, sync_dirs) = self.inner.sync.watched_paths();
        let mut sync_targets = Vec::new();
        if let Some(cfg_path) = sync_cfg_path {
            sync_targets.push(WatchTarget::file(cfg_path));
        }
        if let Some(input_path) = self.inner.paths.input_config.clone() {
            sync_targets.push(WatchTarget::file(input_path));
        }
        add_plugin_dirs(&mut sync_targets, &sync_dirs);
        self.watch(sync_targets, "external sync", |inner| {
            inner.request_sync(true)
        });
    }

    fn start_sync_worker(&self) {
        let rt = &self.inner.runtime_handle;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
        *self
            .inner
            .sync_trigger_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);

        let inner = Arc::clone(&self.inner);
        self.record_task(rt.spawn(inner.debounce_sync(rx)));
    }
}

impl ServiceHubInner {
    async fn debounce_sync(self: Arc<Self>, mut rx: tokio::sync::mpsc::UnboundedReceiver<bool>) {
        let mut pending = false;
        let mut needs_reload = false;
        let sleep = tokio::time::sleep(Duration::from_secs(3600));
        tokio::pin!(sleep);

        while self.running.load(Ordering::Acquire) {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(reload_flag) = msg else { break };
                    needs_reload |= reload_flag;
                    pending = true;
                    let delay = Duration::from_millis(self.sync.config().debounce_ms);
                    sleep.as_mut().reset(tokio::time::Instant::now() + delay);
                }
                () = &mut sleep, if pending => {
                    pending = false;
                    let do_reload = std::mem::take(&mut needs_reload);
                    if !self.running.load(Ordering::Acquire) {
                        break;
                    }
                    let inner = Arc::clone(&self);
                    let _ = self.runtime_handle
                        .spawn_blocking(move || inner.run_background_sync(do_reload))
                        .await;
                }
            }
        }
    }

    fn run_background_sync(&self, do_reload: bool) {
        if do_reload {
            if let Err(err) = self.sync.reload_config() {
                let path = self
                    .sync
                    .config_error()
                    .map(|(p, _)| p.display().to_string());
                tracing::warn!(target: "kylver_services",
                    path = path.as_deref().unwrap_or("sync.toml"),
                    error = %err,
                    "ignoring invalid sync.toml during reload; pausing automatic sync writes"
                );
            }
            self.sync.reload_plugins();
        }
        let _ = self.input_store.reload();
        if self.sync.config_error().is_some() {
            return;
        }
        let cfg = self.sync.config();
        if !cfg.enabled || !cfg.auto_sync_on_change {
            return;
        }
        let inputs = self.sync_runtime_inputs();
        if let Err(err) = self.sync.run(None, false, &inputs) {
            tracing::warn!(target: "kylver_services",
                error = %err,
                "background external theme sync pass failed"
            );
        }
    }
}

fn add_plugin_dirs(targets: &mut Vec<WatchTarget>, dirs: &[PathBuf]) {
    for dir in dirs {
        targets.push(WatchTarget::dir(dir.clone()));
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let sub = entry.path();
            if sub.is_dir() {
                targets.push(WatchTarget::dir(sub));
            }
        }
    }
}
