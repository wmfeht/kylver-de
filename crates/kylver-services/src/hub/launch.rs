// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use super::{ServiceHub, ServiceHubInner, ServiceSlice};
use crate::launcher::{LoadFromParams, remove_recent_file};
use crate::{
    CommandHistoryStore, LauncherRefreshReport, LauncherSnapshot, OpenWindowEntry, PinStore,
    RecentFilesStatus, RemovedPin, ServiceError, ThemePaletteSummary, scan_path_executables_from,
};

impl ServiceHubInner {
    pub(super) fn refresh_launcher(&self) {
        let _ = self.refresh_launcher_with_report();
    }

    pub(super) fn refresh_launcher_with_report(&self) -> LauncherRefreshReport {
        let max_recent = self.snapshot().config.launcher.max_recent;
        let theme_entries = self.theme.available_theme_palettes();
        let theme_names: Vec<String> = theme_entries.iter().map(|(slug, _)| slug.clone()).collect();
        let theme_palettes: BTreeMap<String, ThemePaletteSummary> =
            theme_entries.into_iter().collect();
        let disk_command_history = self
            .paths
            .command_history
            .as_deref()
            .map(CommandHistoryStore::load_from_path);
        let path_executables = scan_path_executables_from(&self.paths.path_dirs);
        let mut errors = self.collect_app_dir_errors();
        let loaded_pins = self.load_pins_checked(&mut errors);
        let pins_failed = loaded_pins.is_none();
        let mut next = LauncherSnapshot::load_from_with_loaded_pins(LoadFromParams {
            app_dirs: &self.paths.app_dirs,
            pins: loaded_pins,
            recent_xbel_path: self.paths.recent_xbel.as_deref(),
            max_recent,
            windows: &[],
            icon_cache: Some(&self.icon_cache),
            theme_names: &theme_names,
        })
        .with_theme_palettes(theme_palettes)
        .with_command_runner_data(
            disk_command_history.clone().unwrap_or_default(),
            path_executables,
        );
        if next.recent_files_status == RecentFilesStatus::Unavailable {
            errors.push("could not read recently-used.xbel".to_owned());
        }
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            // Sync open_windows from the live compositor snapshot under the write lock so
            // concurrent compositor updates during disk scanning are never clobbered.
            next.open_windows = snap
                .compositor
                .visible_windows()
                .into_iter()
                .map(OpenWindowEntry::from)
                .collect();
            if disk_command_history.is_none() {
                next.command_history = snap.launcher.command_history.clone();
            }
            if pins_failed {
                next.pins = snap.launcher.pins.clone();
            }
            if *snap.launcher == next {
                false
            } else {
                snap.launcher = Arc::new(next.clone());
                true
            }
        });
        LauncherRefreshReport {
            completed: true,
            apps: next.apps.len(),
            windows: next.open_windows.len(),
            recent: next.recent_files.len(),
            recent_status: next.recent_files_status,
            errors,
        }
    }

    fn collect_app_dir_errors(&self) -> Vec<String> {
        self.paths
            .app_dirs
            .iter()
            .filter_map(|dir| {
                let err = std::fs::read_dir(dir).err()?;
                (err.kind() != std::io::ErrorKind::NotFound)
                    .then(|| format!("could not read app directory {}: {err}", dir.display()))
            })
            .collect()
    }

    fn load_pins_checked(&self, errors: &mut Vec<String>) -> Option<PinStore> {
        let Some(pins_path) = self.paths.pins.as_deref() else {
            return Some(PinStore::default());
        };
        match PinStore::load(pins_path) {
            Ok(store) => Some(store),
            Err(err) => {
                errors.push(format!("could not read pins.toml: {err}"));
                None
            }
        }
    }
}

impl ServiceHub {
    /// Rescans desktop applications, `pins.toml`, and `recently-used.xbel`, waking
    /// [`ServiceSlice::Launcher`] subscribers if anything changed.
    pub fn refresh_launcher(&self) {
        self.inner.refresh_launcher();
    }

    pub fn refresh_launcher_with_report(&self) -> LauncherRefreshReport {
        self.inner.refresh_launcher_with_report()
    }

    pub fn remove_recent_file(&self, path: &Path) -> Result<bool, ServiceError> {
        let removed_disk = match self.inner.paths.recent_xbel.as_deref() {
            Some(xbel_path) => remove_recent_file(xbel_path, path)?,
            None => false,
        };
        let mut removed_mem = false;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            let before = snap.launcher.recent_files.len();
            let mut next_files = snap.launcher.recent_files.clone();
            next_files.retain(|entry| entry.path != path);
            if next_files.len() == before {
                return false;
            }
            removed_mem = true;
            let launcher = Arc::make_mut(&mut snap.launcher);
            launcher.recent_files = next_files;
            if launcher.recent_files.is_empty()
                && launcher.recent_files_status == RecentFilesStatus::Loaded
            {
                launcher.recent_files_status = RecentFilesStatus::Empty;
            }
            true
        });
        Ok(removed_disk || removed_mem)
    }

    /// Replaces the in-memory [`LauncherSnapshot`] directly (ideal for deterministic offline
    /// previews and tests) and wakes [`ServiceSlice::Launcher`] subscribers.
    pub fn set_launcher_snapshot(&self, launcher: LauncherSnapshot) {
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if *snap.launcher == launcher {
                return false;
            }
            snap.launcher = Arc::new(launcher);
            true
        });
    }

    /// Pins `item_id`, persists `pins.toml` when a pins path is configured, and wakes
    /// [`ServiceSlice::Launcher`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn pin_item(&self, item_id: &str) -> Result<bool, ServiceError> {
        self.update_pins(|pins| pins.pin(item_id))
    }

    /// Unpins `item_id`, persists `pins.toml` when a pins path is configured, and wakes
    /// [`ServiceSlice::Launcher`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn unpin_item(&self, item_id: &str) -> Result<bool, ServiceError> {
        self.update_pins(|pins| pins.unpin(item_id))
    }

    pub fn restore_pin(&self, removed: &RemovedPin) -> Result<bool, ServiceError> {
        self.update_pins(|pins| pins.restore_item(removed))
    }

    fn update_pins(
        &self,
        update: impl FnOnce(&mut PinStore) -> bool,
    ) -> Result<bool, ServiceError> {
        let mut changed = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            let mut next_pins = snap.launcher.pins.clone();
            if update(&mut next_pins) {
                changed = true;
                store_to_save = Some(next_pins.clone());
                Arc::make_mut(&mut snap.launcher).pins = next_pins;
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(changed)
    }

    /// Toggles pin state for `item_id`, persists `pins.toml` when configured, and returns whether
    /// `item_id` is now pinned. Invalid IDs (empty or `"root"`) are ignored as no-ops.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn toggle_pin(&self, item_id: &str) -> Result<bool, ServiceError> {
        let trimmed = item_id.trim();
        if trimmed.is_empty() || trimmed == "root" {
            return Ok(false);
        }
        let mut now_pinned = false;

        self.update_pins(|pins| {
            let before = pins.is_pinned(trimmed);
            now_pinned = pins.toggle(trimmed);
            now_pinned != before
        })?;
        Ok(now_pinned)
    }

    /// Records a command executed via the `>` command runner into
    /// [`LauncherSnapshot::command_history`], wakes [`ServiceSlice::Launcher`] subscribers, and
    /// persists `command-history.json` atomically when a path is configured (remaining purely
    /// in-memory in [`ServiceHub::offline`] mode).
    ///
    /// Returns `Ok(false)` without mutating or writing when `command` is empty after trimming.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `command-history.json` fails.
    pub fn record_command_history(
        &self,
        command: &str,
        terminal: bool,
    ) -> Result<bool, ServiceError> {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut recorded = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            let mut next_history = snap.launcher.command_history.clone();
            if next_history.record(command, terminal, now_unix) {
                recorded = true;
                store_to_save = Some(next_history.clone());
                Arc::make_mut(&mut snap.launcher).command_history = next_history;
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) =
            (store_to_save, self.inner.paths.command_history.as_deref())
        {
            store.save_to_path(path)?;
        }
        Ok(recorded)
    }

    /// Clears all entries from [`LauncherSnapshot::command_history`], wakes
    /// [`ServiceSlice::Launcher`] subscribers if any entries were removed, and persists the empty
    /// store to `command-history.json` when a path is configured (remaining purely in-memory in
    /// [`ServiceHub::offline`] mode).
    ///
    /// Returns the number of cleared entries.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `command-history.json` fails.
    pub fn clear_command_history(&self) -> Result<usize, ServiceError> {
        let mut removed = 0;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            removed = snap.launcher.command_history.len();
            if removed > 0 {
                let launcher = Arc::make_mut(&mut snap.launcher);
                launcher.command_history.clear();
                store_to_save = Some(launcher.command_history.clone());
                true
            } else {
                store_to_save = Some(CommandHistoryStore::default());
                false
            }
        });
        if let (Some(store), Some(path)) =
            (store_to_save, self.inner.paths.command_history.as_deref())
        {
            store.save_to_path(path)?;
        }
        Ok(removed)
    }
}
