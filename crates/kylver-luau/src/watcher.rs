// SPDX-License-Identifier: MIT

//! Recursive filesystem watcher (`notify`) for live `.luau` plugin hot-reload.

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::LuauError;

/// Notification emitted by [`PluginWatcher`] when a `.luau` script or `manifest.toml` changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadEvent {
    /// Changed file path.
    pub path: PathBuf,
}

/// Watches plugin search roots recursively for `.luau` and `manifest.toml` edits.
pub struct PluginWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<ReloadEvent>,
    watched_roots: Vec<PathBuf>,
}

impl PluginWatcher {
    /// Starts watching every existing directory in `roots` recursively.
    ///
    /// # Errors
    /// Returns [`LuauError::Watcher`] if OS filesystem watcher initialization fails.
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, LuauError> {
        let (tx, rx) = mpsc::channel();
        let mut watched_roots = Vec::new();
        for root in roots {
            if root.is_dir() {
                watched_roots.push(std::fs::canonicalize(&root).unwrap_or(root));
            }
        }

        let mut watcher = notify::recommended_watcher(move |res| forward_plugin_changes(res, &tx))
            .map_err(|err| LuauError::Watcher(err.to_string()))?;

        for root in &watched_roots {
            watcher
                .watch(root, RecursiveMode::Recursive)
                .map_err(|err| LuauError::Watcher(format!("watch {}: {err}", root.display())))?;
        }

        Ok(Self {
            _watcher: watcher,
            rx,
            watched_roots,
        })
    }

    /// Returns the canonical root directories currently being watched.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        &self.watched_roots
    }

    /// Drains all pending reload events without blocking; returns `true` if at least one plugin
    /// file changed since the last poll.
    #[must_use]
    pub fn poll_changed(&self) -> bool {
        let mut changed = false;
        while self.rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }
}

fn forward_plugin_changes(result: notify::Result<Event>, tx: &mpsc::Sender<ReloadEvent>) {
    let Ok(event) = result else {
        return;
    };
    if !matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) {
        return;
    }
    for path in event.paths {
        if is_plugin_file(&path) {
            let _ = tx.send(ReloadEvent { path });
        }
    }
}

fn is_plugin_file(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) == Some("luau") {
        return true;
    }
    path.file_name().and_then(|n| n.to_str()) == Some("manifest.toml")
}
