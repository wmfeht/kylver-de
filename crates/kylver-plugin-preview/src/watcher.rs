// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Reload(Vec<PathBuf>),
}

pub struct PreviewWatcher {
    watcher: Option<RecommendedWatcher>,
    plugin_dir: PathBuf,
    watched_extra_dirs: BTreeSet<PathBuf>,
    extras_shared: Arc<RwLock<Vec<PathBuf>>>,
    rx: Receiver<PathBuf>,
    tracked_files: Vec<PathBuf>,
    last_mtimes: BTreeMap<PathBuf, Option<SystemTime>>,
    pending_paths: Vec<PathBuf>,
    last_emit: Option<Instant>,
    debounce: Duration,
}

impl PreviewWatcher {
    pub fn new(plugin_dir: &Path, extra_files: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let tracked_files = collect_tracked_files(plugin_dir, extra_files);
        let last_mtimes = snapshot_mtimes(&tracked_files);
        let extras_shared = Arc::new(RwLock::new(tracked_files.clone()));

        let watch_dir = plugin_dir.to_path_buf();
        let extras_for_cb = Arc::clone(&extras_shared);
        let mut watched_extra_dirs = BTreeSet::new();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !is_relevant_kind(&event.kind) {
                return;
            }
            let extras = extras_for_cb
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for path in event.paths {
                let matches_extra = extras.iter().any(|p| p == &path);
                let inside_plugin = path.starts_with(&watch_dir) && is_plugin_source(&path);
                if matches_extra || inside_plugin {
                    let _ = tx.send(path);
                }
            }
        })
        .ok()
        .and_then(|mut w| {
            w.watch(plugin_dir, RecursiveMode::Recursive).ok()?;
            sync_extra_dir_watches(&mut w, plugin_dir, &tracked_files, &mut watched_extra_dirs);
            Some(w)
        });

        Ok(Self {
            watcher,
            plugin_dir: plugin_dir.to_path_buf(),
            watched_extra_dirs,
            extras_shared,
            rx,
            tracked_files,
            last_mtimes,
            pending_paths: Vec::new(),
            last_emit: None,
            debounce: Duration::from_millis(80),
        })
    }

    pub fn poll(&mut self) -> Option<WatchEvent> {
        while let Ok(path) = self.rx.try_recv() {
            if !self.pending_paths.contains(&path) {
                self.pending_paths.push(path);
            }
        }

        // Also compare mtimes so atomic rename saves and tmpfs filesystems without inotify
        // always trigger hot-reload cleanly.
        let current = snapshot_mtimes(&self.tracked_files);
        for (path, mtime) in &current {
            if self.last_mtimes.get(path) != Some(mtime) && !self.pending_paths.contains(path) {
                self.pending_paths.push(path.clone());
            }
        }

        if self.pending_paths.is_empty() {
            return None;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_emit
            && now.duration_since(prev) < self.debounce
        {
            return None;
        }
        self.last_mtimes = current;
        self.last_emit = Some(now);
        Some(WatchEvent::Reload(std::mem::take(&mut self.pending_paths)))
    }

    pub fn update_extra_file(&mut self, plugin_dir: &Path, extra_file: Option<PathBuf>) {
        self.plugin_dir = plugin_dir.to_path_buf();
        self.tracked_files = collect_tracked_files(plugin_dir, extra_file);
        self.last_mtimes = snapshot_mtimes(&self.tracked_files);
        *self
            .extras_shared
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.tracked_files.clone();
        if let Some(watcher) = self.watcher.as_mut() {
            sync_extra_dir_watches(
                watcher,
                plugin_dir,
                &self.tracked_files,
                &mut self.watched_extra_dirs,
            );
        }
    }

    pub fn verify_accessible(&self) -> Result<()> {
        for path in &self.tracked_files {
            if path.exists() {
                let _ = std::fs::metadata(path)
                    .with_context(|| format!("failed to stat watched file {}", path.display()))?;
            }
        }
        Ok(())
    }
}

fn sync_extra_dir_watches(
    watcher: &mut RecommendedWatcher,
    plugin_dir: &Path,
    tracked_files: &[PathBuf],
    watched_extra_dirs: &mut BTreeSet<PathBuf>,
) {
    let desired: BTreeSet<PathBuf> = tracked_files
        .iter()
        .filter_map(|file| {
            let parent = file.parent()?;
            (parent != plugin_dir && parent.is_dir()).then(|| parent.to_path_buf())
        })
        .collect();
    for stale in watched_extra_dirs.difference(&desired) {
        let _ = watcher.unwatch(stale);
    }
    for added in desired.difference(watched_extra_dirs) {
        let _ = watcher.watch(added, RecursiveMode::NonRecursive);
    }
    *watched_extra_dirs = desired;
}

fn canonicalize_or_raw(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

fn collect_tracked_files(
    plugin_dir: &Path,
    extra_files: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut files = vec![
        plugin_dir.join("manifest.toml"),
        plugin_dir.join("init.luau"),
        plugin_dir.join("decoration.luau"),
        plugin_dir.join("preview.json"),
        plugin_dir.join("preview.toml"),
    ];
    for extra in extra_files {
        let normalized = canonicalize_or_raw(extra);
        if !files.contains(&normalized) {
            files.push(normalized);
        }
    }
    files
}

fn snapshot_mtimes(files: &[PathBuf]) -> BTreeMap<PathBuf, Option<SystemTime>> {
    files
        .iter()
        .map(|path| {
            let mtime = std::fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok());
            (path.clone(), mtime)
        })
        .collect()
}

fn is_relevant_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

fn is_plugin_source(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("luau" | "lua" | "toml" | "json")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_tracked_files_canonicalizes_existing_extra_and_keeps_missing_raw() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let plugin_dir = tmp.path().join("plugin");
        let sub_dir = tmp.path().join("sub");
        std::fs::create_dir_all(&plugin_dir).expect("mkdir plugin");
        std::fs::create_dir_all(&sub_dir).expect("mkdir sub");
        let real_extra = tmp.path().join("data.json");
        std::fs::write(&real_extra, "{}").expect("write extra");
        let non_canonical = sub_dir.join("..").join("data.json");
        let missing = tmp.path().join("does-not-exist.json");

        let tracked = collect_tracked_files(&plugin_dir, vec![non_canonical, missing.clone()]);
        let expected = std::fs::canonicalize(&real_extra).expect("canonical extra");
        assert!(tracked.contains(&expected));
        assert!(tracked.contains(&missing));
    }
}
