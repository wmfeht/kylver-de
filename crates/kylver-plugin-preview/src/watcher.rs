// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Reload(Vec<PathBuf>),
}

pub struct PreviewWatcher {
    _watcher: Option<RecommendedWatcher>,
    rx: Receiver<PathBuf>,
    tracked_files: Vec<PathBuf>,
    last_mtimes: BTreeMap<PathBuf, Option<SystemTime>>,
    last_emit: Option<Instant>,
    debounce: Duration,
}

impl PreviewWatcher {
    pub fn new(plugin_dir: &Path, extra_files: impl IntoIterator<Item = PathBuf>) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let tracked_files = collect_tracked_files(plugin_dir, extra_files);
        let last_mtimes = snapshot_mtimes(&tracked_files);

        let watch_dir = plugin_dir.to_path_buf();
        let extras_for_cb: Vec<PathBuf> = tracked_files.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !is_relevant_kind(&event.kind) {
                return;
            }
            for path in event.paths {
                let matches_extra = extras_for_cb.iter().any(|p| p == &path);
                let inside_plugin = path.starts_with(&watch_dir) && is_plugin_source(&path);
                if matches_extra || inside_plugin {
                    let _ = tx.send(path);
                }
            }
        })
        .ok()
        .and_then(|mut w| {
            w.watch(plugin_dir, RecursiveMode::Recursive).ok()?;
            for file in &tracked_files {
                if let Some(parent) = file.parent()
                    && parent != plugin_dir
                    && parent.is_dir()
                {
                    let _ = w.watch(parent, RecursiveMode::NonRecursive);
                }
            }
            Some(w)
        });

        Ok(Self {
            _watcher: watcher,
            rx,
            tracked_files,
            last_mtimes,
            last_emit: None,
            debounce: Duration::from_millis(80),
        })
    }

    pub fn poll(&mut self) -> Option<WatchEvent> {
        let mut changed_paths = Vec::new();
        while let Ok(path) = self.rx.try_recv() {
            if !changed_paths.contains(&path) {
                changed_paths.push(path);
            }
        }

        // Also compare mtimes so atomic rename saves and tmpfs filesystems without inotify
        // always trigger hot-reload cleanly.
        let current = snapshot_mtimes(&self.tracked_files);
        for (path, mtime) in &current {
            if self.last_mtimes.get(path) != Some(mtime) && !changed_paths.contains(path) {
                changed_paths.push(path.clone());
            }
        }

        if changed_paths.is_empty() {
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
        Some(WatchEvent::Reload(changed_paths))
    }

    pub fn update_extra_file(&mut self, plugin_dir: &Path, extra_file: Option<PathBuf>) {
        self.tracked_files = collect_tracked_files(plugin_dir, extra_file);
        self.last_mtimes = snapshot_mtimes(&self.tracked_files);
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
        if !files.contains(&extra) {
            files.push(extra);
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
