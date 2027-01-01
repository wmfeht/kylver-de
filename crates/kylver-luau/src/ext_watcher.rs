// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::{error::LuauError, ext_manifest::ExtensionManifest, ext_runtime::ExtensionManager};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionReloadEvent {
    pub path: PathBuf,
    pub extension_dir: Option<PathBuf>,
    pub extension_id: Option<String>,
}

#[cfg(unix)]
type DirIdentity = (u64, u64);

#[cfg(not(unix))]
type DirIdentity = ();

pub struct ExtensionWatcher {
    watcher: RecommendedWatcher,
    rx: Receiver<ExtensionReloadEvent>,
    configured_roots: Vec<PathBuf>,
    active_roots: Vec<PathBuf>,
    watched_root_ids: HashMap<PathBuf, DirIdentity>,
    watched_parents: HashSet<PathBuf>,
    shared_configured_roots: Arc<Mutex<Vec<PathBuf>>>,
    shared_active_roots: Arc<Mutex<Vec<PathBuf>>>,
    needs_rewatch: Arc<AtomicBool>,
}

impl ExtensionWatcher {
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> Result<Self, LuauError> {
        let (tx, rx) = mpsc::channel();
        let configured_roots = normalize_configured_roots(roots);
        let shared_configured_roots = Arc::new(Mutex::new(configured_roots.clone()));
        let shared_active_roots = Arc::new(Mutex::new(Vec::new()));
        let needs_rewatch = Arc::new(AtomicBool::new(false));

        let configured_cb = Arc::clone(&shared_configured_roots);
        let active_cb = Arc::clone(&shared_active_roots);
        let rewatch_cb = Arc::clone(&needs_rewatch);
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !is_relevant_event_kind(&event.kind) {
                return;
            }
            for path in event.paths {
                let is_root_event = {
                    let configured = configured_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    is_configured_root_or_ancestor(&path, &configured)
                };
                if is_root_event {
                    rewatch_cb.store(true, Ordering::Release);
                    let _ = tx.send(ExtensionReloadEvent {
                        path,
                        extension_dir: None,
                        extension_id: None,
                    });
                    continue;
                }
                if !is_extension_source_file(&path) {
                    continue;
                }
                let extension_dir = {
                    let active = active_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    find_owning_extension_dir(&path, &active)
                };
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

        let mut this = Self {
            watcher,
            rx,
            configured_roots,
            active_roots: Vec::new(),
            watched_root_ids: HashMap::new(),
            watched_parents: HashSet::new(),
            shared_configured_roots,
            shared_active_roots,
            needs_rewatch,
        };
        this.refresh_watches()?;
        Ok(this)
    }

    #[must_use]
    pub fn take_needs_rewatch(&self) -> bool {
        self.needs_rewatch.swap(false, Ordering::AcqRel)
    }

    pub fn refresh_roots(
        &mut self,
        roots: impl IntoIterator<Item = PathBuf>,
    ) -> Result<bool, LuauError> {
        let next = normalize_configured_roots(roots);
        if next != self.configured_roots {
            self.configured_roots = next;
            *self
                .shared_configured_roots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = self.configured_roots.clone();
        }
        self.refresh_watches()
    }

    pub fn refresh_watches(&mut self) -> Result<bool, LuauError> {
        // Watch ancestors before roots so a root created or swapped mid-refresh cannot be missed.
        let mut changed = self.reconcile_parent_watches();
        changed |= self.reconcile_root_watches()?;
        Ok(changed)
    }

    fn reconcile_root_watches(&mut self) -> Result<bool, LuauError> {
        let mut desired: HashMap<PathBuf, DirIdentity> = HashMap::new();
        let mut ordered_active = Vec::new();
        for root in &self.configured_roots {
            if let Some((canon, id)) = inspect_dir_identity(root)
                && !desired.contains_key(&canon)
            {
                desired.insert(canon.clone(), id);
                ordered_active.push(canon);
            }
        }

        let mut changed = false;
        let previous = std::mem::take(&mut self.watched_root_ids);
        for (old_root, old_id) in &previous {
            match desired.get(old_root) {
                Some(new_id) if new_id == old_id => {
                    self.watched_root_ids.insert(old_root.clone(), *old_id);
                }
                _ => {
                    let _ = self.watcher.unwatch(old_root);
                    changed = true;
                }
            }
        }

        for (root, id) in desired {
            if self.watched_root_ids.contains_key(&root) {
                continue;
            }
            match self.watcher.watch(&root, RecursiveMode::Recursive) {
                Ok(()) => {
                    self.watched_root_ids.insert(root, id);
                    changed = true;
                }
                Err(err) if !root.is_dir() => {
                    tracing::debug!(root = %root.display(), error = %err, "root disappeared before watch attached");
                    changed = true;
                }
                Err(err) => {
                    return Err(LuauError::Watcher(format!(
                        "watch {}: {err}",
                        root.display()
                    )));
                }
            }
        }

        self.active_roots = ordered_active;
        *self
            .shared_active_roots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.active_roots.clone();
        Ok(changed)
    }

    fn reconcile_parent_watches(&mut self) -> bool {
        let mut desired_parents = HashSet::new();
        for root in &self.configured_roots {
            if let Some(ancestor) = nearest_existing_parent(root) {
                desired_parents.insert(ancestor);
            }
        }

        let mut changed = false;
        let stale: Vec<PathBuf> = self
            .watched_parents
            .difference(&desired_parents)
            .cloned()
            .collect();
        for old in stale {
            let _ = self.watcher.unwatch(&old);
            self.watched_parents.remove(&old);
            changed = true;
        }
        for parent in desired_parents {
            if self.watched_parents.contains(&parent) {
                continue;
            }
            if self
                .watcher
                .watch(&parent, RecursiveMode::NonRecursive)
                .is_ok()
            {
                self.watched_parents.insert(parent);
                changed = true;
            }
        }
        changed
    }

    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        &self.active_roots
    }

    #[must_use]
    pub fn try_recv(&self) -> Option<ExtensionReloadEvent> {
        self.rx.try_recv().ok()
    }

    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<ExtensionReloadEvent> {
        self.rx.recv_timeout(timeout).ok()
    }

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

fn normalize_configured_roots(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut normalized = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let resolved = normalize_root_path(&root);
        if seen.insert(resolved.clone()) {
            normalized.push(resolved);
        }
    }
    normalized
}

fn normalize_root_path(root: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(root) {
        return canon;
    }
    let mut suffix = Vec::new();
    let mut cursor = root;
    while !cursor.as_os_str().is_empty() {
        if let Ok(canon) = std::fs::canonicalize(cursor) {
            let mut out = canon;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cursor.file_name() else {
            break;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            break;
        };
        cursor = parent;
    }
    root.to_path_buf()
}

fn nearest_existing_parent(root: &Path) -> Option<PathBuf> {
    let mut cursor = root.parent()?;
    loop {
        if cursor.is_dir() {
            return Some(std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf()));
        }
        cursor = cursor.parent()?;
    }
}

#[cfg(unix)]
fn inspect_dir_identity(root: &Path) -> Option<(PathBuf, DirIdentity)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(root).ok()?;
    if !meta.is_dir() {
        return None;
    }
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Some((canon, (meta.dev(), meta.ino())))
}

#[cfg(not(unix))]
fn inspect_dir_identity(root: &Path) -> Option<(PathBuf, DirIdentity)> {
    if !root.is_dir() {
        return None;
    }
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Some((canon, ()))
}

fn is_configured_root_or_ancestor(path: &Path, configured_roots: &[PathBuf]) -> bool {
    configured_roots.iter().any(|root| {
        if path == root {
            return true;
        }
        root.starts_with(path)
    })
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn wait_for_event<F>(watcher: &mut ExtensionWatcher, mut pred: F) -> bool
    where
        F: FnMut(&ExtensionReloadEvent) -> bool,
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Some(ev) = watcher.recv_timeout(Duration::from_millis(100)) {
                if watcher.take_needs_rewatch() {
                    let _ = watcher.refresh_watches();
                }
                if pred(&ev) {
                    return true;
                }
                for extra in watcher.drain_events() {
                    if pred(&extra) {
                        return true;
                    }
                }
            }
        }
        false
    }

    #[test]
    fn watcher_survives_directory_rename_swap_and_detects_new_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("search_providers");
        let backup = tmp.path().join("search_providers.old");
        let staging = tmp.path().join("search_providers.new");

        // Start watching before root exists.
        let mut watcher = ExtensionWatcher::new([root.clone()]).expect("create watcher");
        assert!(watcher.watched_roots().is_empty());

        fs::create_dir_all(root.join("kylver.demo")).expect("mkdir demo");
        fs::write(
            root.join("kylver.demo/manifest.toml"),
            "id = \"kylver.demo\"\n",
        )
        .expect("write manifest");
        assert!(wait_for_event(&mut watcher, |ev| ev.path == root
            || ev.path.ends_with("manifest.toml")));
        let _ = watcher.refresh_watches();
        assert_eq!(watcher.watched_roots().len(), 1);

        // Simulate atomic_sync_dir rename swap replacing root's inode.
        fs::create_dir_all(staging.join("kylver.demo")).expect("mkdir staging");
        fs::write(staging.join("kylver.demo/init.luau"), "return {}\n").expect("write v1");
        fs::rename(&root, &backup).expect("move old root");
        fs::rename(&staging, &root).expect("swap new root");
        fs::remove_dir_all(&backup).expect("drop old root");
        assert!(wait_for_event(&mut watcher, |ev| ev.path == root));
        let _ = watcher.refresh_watches();

        // Edits inside the newly swapped root must still fire events.
        fs::write(root.join("kylver.demo/init.luau"), "return { v = 2 }\n").expect("write v2");
        assert!(wait_for_event(&mut watcher, |ev| ev
            .path
            .ends_with("init.luau")));
    }
}
