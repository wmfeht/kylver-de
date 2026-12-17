// SPDX-License-Identifier: MIT

//! Recursive filesystem watcher (`notify`) for live `.luau` shell extension hot-reload.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::{error::LuauError, ext_manifest::ExtensionManifest, ext_runtime::ExtensionManager};

/// Notification emitted by [`ExtensionWatcher`] when a `.luau` script or `manifest.toml` inside
/// a watched extension root changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionReloadEvent {
    /// Specific `.luau` or `manifest.toml` file path that changed.
    pub path: PathBuf,
    /// Ancestor extension directory containing `manifest.toml`, if discoverable.
    pub extension_dir: Option<PathBuf>,
    /// Extension ID parsed from the owning `manifest.toml`, if readable.
    pub extension_id: Option<String>,
}

/// Recursive `inotify` watcher monitoring bundled and user extension directories for live
/// `.luau` hot-reload.
pub struct ExtensionWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<ExtensionReloadEvent>,
    watched_roots: Vec<PathBuf>,
}

impl ExtensionWatcher {
    /// Starts watching all existing directories in `roots` recursively for `.luau` and
    /// `manifest.toml` changes.
    ///
    /// # Errors
    /// Returns [`LuauError::Watcher`] if OS watcher setup fails.
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, LuauError> {
        let (tx, rx) = mpsc::channel();
        let watched_roots: Vec<_> = roots
            .into_iter()
            .filter(|root| root.is_dir())
            .map(|root| std::fs::canonicalize(&root).unwrap_or(root))
            .collect();

        let roots_for_cb = watched_roots.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !is_relevant_event_kind(&event.kind) {
                return;
            }
            for path in event.paths {
                if !is_extension_source_file(&path) {
                    continue;
                }
                let extension_dir = find_owning_extension_dir(&path, &roots_for_cb);
                let extension_id = extension_dir
                    .as_ref()
                    .and_then(|dir| ExtensionManifest::from_file(&dir.join("manifest.toml")).ok())
                    .map(|m| m.id);
                let _ = tx.send(ExtensionReloadEvent {
                    path,
                    extension_dir,
                    extension_id,
                });
            }
        })
        .map_err(|e| LuauError::Watcher(e.to_string()))?;

        for root in &watched_roots {
            watcher
                .watch(root, RecursiveMode::Recursive)
                .map_err(|e| LuauError::Watcher(format!("watch {}: {e}", root.display())))?;
        }

        Ok(Self {
            _watcher: watcher,
            rx,
            watched_roots,
        })
    }

    /// Returns the list of canonical root directories currently being watched.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        &self.watched_roots
    }

    /// Non-blocking poll for the next pending reload event.
    #[must_use]
    pub fn try_recv(&self) -> Option<ExtensionReloadEvent> {
        self.rx.try_recv().ok()
    }

    /// Waits up to `timeout` for a reload event.
    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<ExtensionReloadEvent> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// Drains all currently queued reload events, deduplicating rapid write bursts per extension.
    #[must_use]
    pub fn drain_events(&self) -> Vec<ExtensionReloadEvent> {
        let mut events = Vec::new();
        let mut seen_keys = HashSet::new();
        while let Ok(ev) = self.rx.try_recv() {
            let key = ev
                .extension_id
                .clone()
                .unwrap_or_else(|| ev.path.to_string_lossy().into_owned());
            if seen_keys.insert(key) {
                events.push(ev);
            }
        }
        events
    }

    /// Drains pending reload events and hot-reloads each affected extension inside `manager`.
    pub fn apply_pending_reloads(
        &self,
        manager: &mut ExtensionManager,
    ) -> Vec<Result<String, LuauError>> {
        let events = self.drain_events();
        let mut results = Vec::new();
        let mut reloaded_ids = HashSet::new();

        for ev in events {
            let ext_id = ev
                .extension_id
                .or_else(|| manager.extension_id_for_path(&ev.path));
            let Some(id) = ext_id else {
                continue;
            };
            if !reloaded_ids.insert(id.clone()) {
                continue;
            }
            match manager.reload_extension(&id) {
                Ok(()) => results.push(Ok(id)),
                Err(err) => results.push(Err(err)),
            }
        }
        results
    }
}

fn is_relevant_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

fn is_extension_source_file(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if file_name == "manifest.toml" {
        return true;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("luau"))
}

fn find_owning_extension_dir(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let mut cursor = path.parent()?;
    loop {
        if cursor.join("manifest.toml").is_file() {
            return Some(cursor.to_path_buf());
        }
        if roots.iter().any(|r| r == cursor) {
            return None;
        }
        cursor = cursor.parent()?;
    }
}
