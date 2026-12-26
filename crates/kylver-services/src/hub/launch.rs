// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{ServiceHub, ServiceHubInner, ServiceSlice};
use crate::launcher::{AppOverride, AppOverrideStore, LoadFromParams, remove_recent_file};
use crate::{
    CommandHistoryStore, LauncherRefreshReport, LauncherSnapshot, OpenWindowEntry, PinStore,
    RecentFilesStatus, RemovedPin, ServiceError, ThemePaletteSummary, scan_path_executables_from,
};

struct StoreAccess<'a, S> {
    lock: &'a std::sync::Mutex<()>,
    write_rev: &'a std::sync::atomic::AtomicU64,
    path: Option<&'a Path>,
    extract: fn(&crate::ShellSnapshot) -> S,
    save: fn(&S, &Path) -> Result<(), ServiceError>,
    apply: fn(&mut LauncherSnapshot, S) -> bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RefreshRevs {
    pub(super) pins: Option<u64>,
    pub(super) overrides: Option<u64>,
}

fn load_store_checked<T: Default>(
    path: Option<&Path>,
    label: &str,
    load: fn(&Path) -> Result<T, ServiceError>,
    errors: &mut Vec<String>,
) -> Option<T> {
    let Some(path) = path else {
        return Some(T::default());
    };
    match load(path) {
        Ok(store) => Some(store),
        Err(err) => {
            errors.push(format!("could not read {label}: {err}"));
            None
        }
    }
}

fn default_file_index_roots(home: &Path) -> Vec<std::path::PathBuf> {
    let candidates = [
        home.join("Documents"),
        home.join("Downloads"),
        home.join("Desktop"),
        home.join("Pictures"),
        home.join("Music"),
        home.join("Videos"),
    ];
    let existing: Vec<std::path::PathBuf> = candidates.into_iter().filter(|p| p.is_dir()).collect();
    if existing.is_empty() {
        vec![home.to_path_buf()]
    } else {
        existing
    }
}

fn is_shelf_blocked(pins: &PinStore, tree: &crate::MenuTree, item_id: &str) -> bool {
    if pins.is_pinned(item_id) {
        return false;
    }
    if tree.get(item_id).is_none() {
        return false;
    }
    !pins.can_pin_on_shelf(tree)
}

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
        let pins_rev_before = self.pins_write_rev.load(Ordering::Acquire);
        let loaded_pins = load_store_checked(
            self.paths.pins.as_deref(),
            "pins.toml",
            PinStore::load,
            &mut errors,
        );
        let overrides_rev_before = self.app_overrides_write_rev.load(Ordering::Acquire);
        let loaded_overrides = load_store_checked(
            self.paths.app_overrides.as_deref(),
            "app-overrides.toml",
            AppOverrideStore::load,
            &mut errors,
        );
        let revs = RefreshRevs {
            pins: loaded_pins.is_some().then_some(pins_rev_before),
            overrides: loaded_overrides.is_some().then_some(overrides_rev_before),
        };
        let mut next = LauncherSnapshot::load_from_with_loaded_pins(LoadFromParams {
            app_dirs: &self.paths.app_dirs,
            pins: loaded_pins,
            app_overrides: loaded_overrides,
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
        )
        .with_launcher_history(self.launcher_history.clone());
        if next.recent_files_status == RecentFilesStatus::Unavailable {
            errors.push("could not read recently-used.xbel".to_owned());
        }
        self.apply_launcher_refresh(&mut next, disk_command_history.is_none(), revs);
        LauncherRefreshReport {
            completed: true,
            apps: next.apps.len(),
            windows: next.open_windows.len(),
            recent: next.recent_files.len(),
            recent_status: next.recent_files_status,
            errors,
        }
    }

    pub(super) fn apply_launcher_refresh(
        &self,
        next: &mut LauncherSnapshot,
        keep_command_history: bool,
        revs: RefreshRevs,
    ) {
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            // Sync open_windows from the live compositor snapshot under the write lock so
            // concurrent compositor updates during disk scanning are never clobbered.
            next.open_windows = snap
                .compositor
                .visible_windows()
                .into_iter()
                .map(OpenWindowEntry::from)
                .collect();
            if keep_command_history {
                next.command_history = snap.launcher.command_history.clone();
            }
            if next.file_index.is_empty() && !snap.launcher.file_index.is_empty() {
                next.file_index = snap.launcher.file_index.clone();
            }
            let mut reapply_overrides = false;
            if revs.pins != Some(self.pins_write_rev.load(Ordering::Acquire)) {
                next.pins = snap.launcher.pins.clone();
                reapply_overrides = true;
            }
            if revs.overrides != Some(self.app_overrides_write_rev.load(Ordering::Acquire)) {
                next.app_overrides = snap.launcher.app_overrides.clone();
                reapply_overrides = true;
            }
            if reapply_overrides {
                next.apply_app_overrides();
            }
            if *snap.launcher == *next {
                false
            } else {
                snap.launcher = Arc::new(next.clone());
                true
            }
        });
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

    pub fn spawn_file_index_scan(&self) {
        let hub = self.clone();
        drop(self.spawn_blocking(move || {
            let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
                return;
            };
            let roots = default_file_index_roots(&home);
            let index = crate::launcher::FileIndex::scan_roots(
                &roots,
                Some(&home),
                &crate::launcher::FileIndexLimits::default(),
            );
            hub.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
                if snap.launcher.file_index == index {
                    return false;
                }
                Arc::make_mut(&mut snap.launcher).file_index = index;
                true
            });
        }));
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
        let trimmed = item_id.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        self.update_pin_respecting_shelf(trimmed, "add", |pins| pins.pin(trimmed))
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
        let trimmed = removed.id.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        self.update_pin_respecting_shelf(trimmed, "restore", |pins| pins.restore_item(removed))
    }

    /// Moves `id` by `delta` within its container and persists atomically to `pins.toml`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn move_pin(&self, id: &str, delta: isize) -> Result<bool, ServiceError> {
        self.update_pins(|pins| pins.move_within_container(id, delta))
    }

    /// Places `id` before or after `target_id` and persists atomically to `pins.toml`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn reorder_pin(
        &self,
        id: &str,
        target_id: &str,
        after: bool,
    ) -> Result<bool, ServiceError> {
        self.update_pins(|pins| pins.place_relative_to_item(id, target_id, after))
    }

    pub fn record_launcher_activation(&self, desktop_id: &str) -> bool {
        if !self.inner.launcher_history.record(desktop_id) {
            return false;
        }
        self.inner.mutate_slice(ServiceSlice::Launcher, |_| true);
        true
    }

    pub fn clear_launcher_history(&self) {
        self.inner.launcher_history.clear();
        self.inner.mutate_slice(ServiceSlice::Launcher, |_| true);
    }

    pub fn set_app_override(
        &self,
        desktop_id: &str,
        value: AppOverride,
    ) -> Result<bool, ServiceError> {
        self.update_app_overrides(|store| store.set(desktop_id, value))
    }

    pub fn clear_app_override(&self, desktop_id: &str) -> Result<bool, ServiceError> {
        self.update_app_overrides(|store| store.clear(desktop_id))
    }

    fn update_app_overrides(
        &self,
        update: impl FnOnce(&mut AppOverrideStore) -> bool,
    ) -> Result<bool, ServiceError> {
        let store = StoreAccess {
            lock: &self.inner.app_overrides_write_lock,
            write_rev: &self.inner.app_overrides_write_rev,
            path: self.inner.paths.app_overrides.as_deref(),
            extract: |snap| snap.launcher.app_overrides.clone(),
            save: AppOverrideStore::save,
            apply: |launcher, committed| {
                if launcher.app_overrides == committed {
                    return false;
                }
                launcher.app_overrides = committed;
                launcher.apply_app_overrides();
                true
            },
        };
        self.commit_launcher_store(store, update)
    }

    fn update_pins(
        &self,
        update: impl FnOnce(&mut PinStore) -> bool,
    ) -> Result<bool, ServiceError> {
        self.update_pins_checked(|pins, _| update(pins))
    }

    fn update_pins_checked(
        &self,
        update: impl FnOnce(&mut PinStore, &crate::MenuTree) -> bool,
    ) -> Result<bool, ServiceError> {
        let store = StoreAccess {
            lock: &self.inner.pins_write_lock,
            write_rev: &self.inner.pins_write_rev,
            path: self.inner.paths.pins.as_deref(),
            extract: |snap| snap.launcher.pins.clone(),
            save: PinStore::save,
            apply: |launcher, committed| {
                if launcher.pins == committed {
                    return false;
                }
                launcher.pins = committed;
                launcher.apply_app_overrides();
                true
            },
        };
        self.commit_launcher_store(store, |candidate| {
            let snap = self.snapshot();
            update(candidate, &snap.launcher.menu_tree)
        })
    }

    fn commit_launcher_store<S: Clone + PartialEq>(
        &self,
        store: StoreAccess<'_, S>,
        update: impl FnOnce(&mut S) -> bool,
    ) -> Result<bool, ServiceError> {
        let notification = {
            let _guard = store
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut candidate = (store.extract)(&self.snapshot());
            if !update(&mut candidate) {
                return Ok(false);
            }
            if let Some(path) = store.path {
                (store.save)(&candidate, path)?;
            }
            self.inner.apply_slice_update(|snap| {
                store.write_rev.fetch_add(1, Ordering::Release);
                let launcher = Arc::make_mut(&mut snap.launcher);
                if (store.apply)(launcher, candidate) {
                    vec![ServiceSlice::Launcher]
                } else {
                    Vec::new()
                }
            })
        };
        if let Some((updated, changed_slices)) = notification {
            self.inner.notify_subscribers(&updated, &changed_slices);
        }
        Ok(true)
    }

    fn update_pin_respecting_shelf(
        &self,
        trimmed_id: &str,
        verb: &str,
        update: impl FnOnce(&mut PinStore) -> bool,
    ) -> Result<bool, ServiceError> {
        let mut shelf_full = false;
        let changed = self.update_pins_checked(|pins, tree| {
            if is_shelf_blocked(pins, tree, trimmed_id) {
                shelf_full = true;
                return false;
            }
            update(pins)
        })?;
        if shelf_full {
            return Err(ServiceError::Config(format!(
                "Pin shelf is full ({}/{}). Unpin an item to {verb} another.",
                crate::MAX_PIN_SHORTCUT_SLOTS,
                crate::MAX_PIN_SHORTCUT_SLOTS
            )));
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
        self.update_pin_respecting_shelf(trimmed, "add", |pins| {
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
