//! Live `notify` filesystem watcher for layered `theme.toml` and `themes/*.toml` hot-reloads in
//! `kylver-compositor`.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// Watches layered `theme.toml` files and `themes/` directories for live compositor reloads.
pub struct ThemeWatcher {
    _watcher: RecommendedWatcher,
    rx: Receiver<PathBuf>,
    watched_roots: Vec<PathBuf>,
}

impl ThemeWatcher {
    /// Starts watching `theme_files` (`theme.toml`) and `themes_dirs` (`themes/*.toml`), falling
    /// back to the nearest existing ancestor directory when a target does not yet exist on disk.
    ///
    /// # Errors
    /// Returns an error string if the OS filesystem watcher fails to initialize.
    pub fn new(theme_files: Vec<PathBuf>, themes_dirs: Vec<PathBuf>) -> Result<Self, String> {
        let mut root_set = HashSet::new();
        let mut watched_roots = Vec::new();

        for target in theme_files.iter().chain(themes_dirs.iter()) {
            if let Some(root) = nearest_existing_dir(target) {
                let canonical = std::fs::canonicalize(&root).unwrap_or(root);
                if root_set.insert(canonical.clone()) {
                    watched_roots.push(canonical);
                }
            }
        }

        let norm_files: Vec<PathBuf> = theme_files
            .into_iter()
            .map(canonicalize_best_effort)
            .collect();
        let norm_dirs: Vec<PathBuf> = themes_dirs
            .into_iter()
            .map(canonicalize_best_effort)
            .collect();

        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            ) {
                return;
            }
            for path in event.paths {
                if matches_theme_path(&path, &norm_files, &norm_dirs) {
                    let _ = tx.send(path);
                }
            }
        })
        .map_err(|err| err.to_string())?;

        for root in &watched_roots {
            if let Err(err) = watcher.watch(root, RecursiveMode::Recursive) {
                tracing::warn!(
                    root = %root.display(),
                    error = %err,
                    "failed to watch theme directory"
                );
            }
        }

        Ok(Self {
            _watcher: watcher,
            rx,
            watched_roots,
        })
    }

    /// Returns the canonical root directories currently registered with `notify`.
    #[must_use]
    pub fn watched_roots(&self) -> &[PathBuf] {
        &self.watched_roots
    }

    /// Drains all pending events without blocking; returns `true` if at least one watched theme
    /// file changed since the last poll.
    #[must_use]
    pub fn poll_changed(&self) -> bool {
        let mut changed = false;
        while self.rx.try_recv().is_ok() {
            changed = true;
        }
        changed
    }

    /// Discards all currently queued change notifications (e.g. after self-initiated persistence).
    pub fn drain(&self) {
        while self.rx.try_recv().is_ok() {}
    }
}

fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut current = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(candidate) = current {
        if candidate.is_dir() {
            return Some(candidate.to_path_buf());
        }
        current = candidate.parent();
    }
    None
}

fn canonicalize_best_effort(path: PathBuf) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(&path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path
}

fn matches_theme_path(path: &Path, theme_files: &[PathBuf], themes_dirs: &[PathBuf]) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    // Ignore hidden atomic-write temporary files such as `.theme.toml.tmp.1234`.
    if file_name.starts_with('.') {
        return false;
    }
    let normalized = canonicalize_best_effort(path.to_path_buf());
    if theme_files.iter().any(|target| target == &normalized) {
        return true;
    }
    if normalized.extension().and_then(|e| e.to_str()) != Some("toml") {
        return false;
    }
    themes_dirs.iter().any(|dir| normalized.starts_with(dir))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn watches_theme_toml_and_custom_themes_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let theme_toml = tmp.path().join("theme.toml");
        let themes_dir = tmp.path().join("themes");
        std::fs::create_dir_all(&themes_dir).expect("mkdir themes");

        let watcher = ThemeWatcher::new(vec![theme_toml.clone()], vec![themes_dir.clone()])
            .expect("create watcher");

        // Writing a hidden temp file must not trigger a reload event.
        let hidden = tmp.path().join(".theme.toml.tmp.1");
        std::fs::write(&hidden, "preset = \"nord\"\n").expect("write hidden");
        std::thread::sleep(Duration::from_millis(40));
        assert!(!watcher.poll_changed());

        // Writing theme.toml must trigger a reload event.
        std::fs::write(&theme_toml, "preset = \"everforest\"\n").expect("write theme.toml");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !watcher.poll_changed() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for theme.toml event"
            );
            std::thread::sleep(Duration::from_millis(15));
        }

        // Writing a custom theme inside themes/ must also trigger a reload event.
        let custom = themes_dir.join("everforest.toml");
        std::fs::write(&custom, "name = \"everforest\"\n").expect("write custom theme");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !watcher.poll_changed() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for themes/everforest.toml event"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}
