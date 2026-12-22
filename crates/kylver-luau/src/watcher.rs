// SPDX-License-Identifier: MIT

//! Recursive filesystem watcher (`notify`) for live `.luau` plugin hot-reload.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::error::LuauError;

/// Notification emitted by [`PluginWatcher`] when a `.luau` script or `manifest.toml` changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadEvent {
    /// Changed file path.
    pub path: PathBuf,
}

/// Watches plugin search roots recursively for `.luau` and `manifest.toml` edits, and watches
/// existing ancestors of missing roots so newly created plugin directories attach automatically.
pub struct PluginWatcher {
    watcher: RecommendedWatcher,
    rx: Receiver<ReloadEvent>,
    watched_roots: Vec<PathBuf>,
    pending_roots: Arc<Mutex<Vec<PathBuf>>>,
    parent_watches: BTreeSet<PathBuf>,
}

impl PluginWatcher {
    /// Starts watching every existing directory in `roots` recursively and tracks missing roots
    /// via non-recursive parent watches.
    ///
    /// # Errors
    /// Returns [`LuauError::Watcher`] if OS filesystem watcher initialization fails.
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, LuauError> {
        let (tx, rx) = mpsc::channel();
        let (watched_roots, pending) = classify_roots(roots);

        let pending_roots = Arc::new(Mutex::new(pending));
        let callback_pending = Arc::clone(&pending_roots);
        let mut watcher = notify::recommended_watcher(move |res| {
            forward_plugin_changes(res, &tx, &callback_pending);
        })
        .map_err(|err| LuauError::Watcher(err.to_string()))?;

        for root in &watched_roots {
            watcher
                .watch(root, RecursiveMode::Recursive)
                .map_err(|err| LuauError::Watcher(format!("watch {}: {err}", root.display())))?;
        }

        let mut this = Self {
            watcher,
            rx,
            watched_roots,
            pending_roots,
            parent_watches: BTreeSet::new(),
        };
        this.attach_parent_watches();
        Ok(this)
    }

    /// Returns the canonical root directories currently being watched.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        &self.watched_roots
    }

    /// Re-checks missing plugin roots, attaching recursive watches for any directory created
    /// since initialization and updating non-recursive parent watches for remaining roots.
    ///
    /// Returns `true` when at least one newly created plugin root directory was attached.
    pub fn refresh_watches(&mut self) -> bool {
        let (newly_present, still_pending) = self.partition_pending_roots();
        let mut attached = false;

        for root in newly_present {
            let canon = std::fs::canonicalize(&root).unwrap_or(root);
            if self.watched_roots.contains(&canon) {
                continue;
            }
            if self.watcher.watch(&canon, RecursiveMode::Recursive).is_ok() {
                self.watched_roots.push(canon);
                attached = true;
            } else if let Ok(mut pending) = self.pending_roots.lock() {
                pending.push(canon);
            }
        }

        if let Ok(mut pending) = self.pending_roots.lock() {
            pending.extend(still_pending);
        }
        self.attach_parent_watches();
        attached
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

    fn partition_pending_roots(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let snapshot = self
            .pending_roots
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        snapshot.into_iter().partition(|root| root.is_dir())
    }

    fn attach_parent_watches(&mut self) {
        let pending = self
            .pending_roots
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for root in pending {
            if let Some(ancestor) = nearest_existing_ancestor(&root) {
                let canon = std::fs::canonicalize(ancestor).unwrap_or_else(|_| ancestor.to_owned());
                if !self.parent_watches.contains(&canon)
                    && self
                        .watcher
                        .watch(&canon, RecursiveMode::NonRecursive)
                        .is_ok()
                {
                    self.parent_watches.insert(canon);
                }
            }
        }
    }
}

fn classify_roots(roots: impl IntoIterator<Item = PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut watched_roots = Vec::new();
    let mut pending = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in roots {
        let root = normalize_root(raw);
        if seen.insert(root.clone()) {
            record_root(root, &mut watched_roots, &mut pending);
        }
    }
    (watched_roots, pending)
}

fn record_root(root: PathBuf, watched_roots: &mut Vec<PathBuf>, pending: &mut Vec<PathBuf>) {
    if !root.is_dir() {
        pending.push(root);
        return;
    }
    let canon = std::fs::canonicalize(&root).unwrap_or(root);
    if !watched_roots.contains(&canon) {
        watched_roots.push(canon);
    }
}

fn normalize_root(root: PathBuf) -> PathBuf {
    let abs = if root.is_absolute() {
        root
    } else {
        std::env::current_dir().map_or(root.clone(), |cwd| cwd.join(root))
    };
    let mut tail = Vec::new();
    let mut cursor = abs.as_path();
    while !cursor.exists() {
        let Some(name) = cursor.file_name() else {
            return abs;
        };
        tail.push(name);
        let Some(parent) = cursor.parent() else {
            return abs;
        };
        cursor = parent;
    }
    let mut resolved = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

fn nearest_existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().skip(1).find(|dir| dir.is_dir())
}

fn forward_plugin_changes(
    result: notify::Result<Event>,
    tx: &mpsc::Sender<ReloadEvent>,
    pending_roots: &Arc<Mutex<Vec<PathBuf>>>,
) {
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
        if is_plugin_file(&path) || matches_pending_root(&path, pending_roots) {
            let _ = tx.send(ReloadEvent { path });
        }
    }
}

fn matches_pending_root(path: &Path, pending_roots: &Arc<Mutex<Vec<PathBuf>>>) -> bool {
    let pending = pending_roots.lock().ok();
    let Some(roots) = pending else {
        return false;
    };
    roots
        .iter()
        .any(|root| root.starts_with(path) || path.starts_with(root))
}

fn is_plugin_file(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) == Some("luau") {
        return true;
    }
    path.file_name().and_then(|n| n.to_str()) == Some("manifest.toml")
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_for_change(watcher: &mut PluginWatcher, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if watcher.refresh_watches() || watcher.poll_changed() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    fn wait_for_poll(watcher: &PluginWatcher, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if watcher.poll_changed() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    #[test]
    fn watches_missing_plugin_root_once_created() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let missing = tmp.path().join("kylver/layouts");
        let mut watcher = PluginWatcher::new(vec![missing.clone()]).expect("create watcher");
        assert!(watcher.watched_roots().is_empty());

        let plugin_dir = missing.join("custom");
        std::fs::create_dir_all(&plugin_dir).expect("create nested plugin dir");
        assert!(
            wait_for_poll(&watcher, Duration::from_secs(2)),
            "expected parent watch to emit reload event when missing root is created"
        );

        std::fs::write(plugin_dir.join("manifest.toml"), "id = \"user.custom\"\n")
            .expect("write manifest");
        std::fs::write(plugin_dir.join("layout.luau"), "return {}\n").expect("write script");

        assert!(
            watcher.refresh_watches(),
            "expected newly created root to attach"
        );
        let canon = std::fs::canonicalize(&missing).expect("canonical layouts root");
        assert_eq!(watcher.watched_roots(), &[canon]);

        let _ = watcher.poll_changed();
        std::fs::write(plugin_dir.join("layout.luau"), "return { v = 2 }\n")
            .expect("update script");
        assert!(
            wait_for_change(&mut watcher, Duration::from_secs(2)),
            "expected edit inside newly attached root to trigger reload"
        );
    }

    #[test]
    fn normalize_root_canonicalizes_symlinked_ancestor_prefix() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let real_home = tmp.path().join("real-home");
        std::fs::create_dir_all(&real_home).expect("create real home");
        let link_home = tmp.path().join("link-home");
        std::os::unix::fs::symlink(&real_home, &link_home).expect("symlink home");

        let via_link = link_home.join(".config/kylver/layouts");
        let normalized = normalize_root(via_link);
        let expected = std::fs::canonicalize(&real_home)
            .expect("canonical real home")
            .join(".config/kylver/layouts");
        assert_eq!(normalized, expected);

        let pending = Arc::new(Mutex::new(vec![normalized]));
        assert!(matches_pending_root(
            expected.parent().expect("parent"),
            &pending
        ));
    }

    #[test]
    fn pending_root_matcher_ignores_unrelated_siblings() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let missing = tmp.path().join("kylver/layouts");
        let pending = Arc::new(Mutex::new(vec![missing.clone()]));
        assert!(matches_pending_root(&tmp.path().join("kylver"), &pending));
        assert!(matches_pending_root(&missing, &pending));
        assert!(matches_pending_root(&missing.join("custom"), &pending));
        assert!(!matches_pending_root(&tmp.path().join("firefox"), &pending));
    }
}
