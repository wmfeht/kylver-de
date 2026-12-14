//! Live `notify` filesystem watcher for layered config files (`theme.toml`, `input.toml`,
//! `keybinds.toml`, `layouts.toml`, `shell.toml`) and `themes/*.toml` hot-reloads in
//! `kylver-compositor`.
//!
//! All `inotify` watches are strictly **`RecursiveMode::NonRecursive`** on each target's
//! immediate parent directory (or nearest existing ancestor when a target layer such as
//! `~/.local/share/kylver` does not yet exist on disk). Shared XDG roots like `~/.local/share`,
//! `/usr/local/share`, or `/etc` are NEVER walked recursively; watches are dynamically promoted
//! to newly created intermediate/target subdirectories as they appear.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        mpsc::{self, Receiver},
    },
    time::SystemTime,
};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::ModifyKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchEvent {
    /// A watched target file or `themes/*.toml` file was created, modified, renamed, or removed.
    ContentChanged,
    /// A missing intermediate or target directory was created, renamed, or removed; watches must
    /// be resynchronized on the polling thread (never inside the `notify` callback thread).
    TopologyChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

#[derive(Debug, Clone, Default)]
struct MatchTargets {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

struct WatcherInner {
    watcher: RecommendedWatcher,
    active_watches: BTreeMap<PathBuf, (u64, u64)>,
    last_snapshot: BTreeMap<PathBuf, FileFingerprint>,
}

/// Watches layered config files and `themes/` directories non-recursively for live compositor
/// hot-reloads, dynamically promoting ancestor fallback watches as missing directories appear.
pub struct ThemeWatcher {
    inner: Mutex<WatcherInner>,
    match_targets: Arc<RwLock<MatchTargets>>,
    rx: Receiver<WatchEvent>,
    norm_files: Vec<PathBuf>,
    norm_dirs: Vec<PathBuf>,
}

impl ThemeWatcher {
    /// Starts watching `theme_files` and `themes_dirs` (`themes/*.toml`) using strictly
    /// non-recursive directory watches, falling back to the nearest existing ancestor directory
    /// when a target does not yet exist on disk.
    ///
    /// # Errors
    /// Returns an error string if the OS filesystem watcher fails to initialize.
    pub fn new(theme_files: Vec<PathBuf>, themes_dirs: Vec<PathBuf>) -> Result<Self, String> {
        let norm_files: Vec<PathBuf> = theme_files
            .iter()
            .map(|p| normalize_target_path(p))
            .collect();
        let norm_dirs: Vec<PathBuf> = themes_dirs
            .iter()
            .map(|p| normalize_target_path(p))
            .collect();

        let match_targets = Arc::new(RwLock::new(build_match_targets(&norm_files, &norm_dirs)));
        let cb_targets = Arc::clone(&match_targets);
        let (tx, rx) = mpsc::channel();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                return;
            };
            if !is_actionable_event_kind(&event.kind) {
                return;
            }
            let targets = cb_targets
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut sent_topology = false;
            let mut sent_content = false;
            for path in event.paths {
                let normalized = normalize_target_path(&path);
                if !sent_topology && is_target_ancestor(&normalized, &targets.files, &targets.dirs)
                {
                    let _ = tx.send(WatchEvent::TopologyChanged);
                    sent_topology = true;
                }
                if !sent_content
                    && matches_theme_content(&normalized, &targets.files, &targets.dirs)
                {
                    let _ = tx.send(WatchEvent::ContentChanged);
                    sent_content = true;
                }
            }
        })
        .map_err(|err| err.to_string())?;

        let last_snapshot = capture_target_snapshot(&norm_files, &norm_dirs);
        let mut inner = WatcherInner {
            watcher,
            active_watches: BTreeMap::new(),
            last_snapshot,
        };
        sync_non_recursive_watches(&mut inner, &match_targets, &norm_files, &norm_dirs);

        Ok(Self {
            inner: Mutex::new(inner),
            match_targets,
            rx,
            norm_files,
            norm_dirs,
        })
    }

    /// Returns the canonical directories currently registered with `notify` (all watched with
    /// [`RecursiveMode::NonRecursive`]).
    #[must_use]
    pub fn watched_roots(&self) -> Vec<PathBuf> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_watches.keys().cloned().collect()
    }

    /// Drains all pending events without blocking; promotes/demotes non-recursive ancestor watches
    /// if directory topology changed and returns `true` if at least one watched target file or
    /// `themes/*.toml` entry changed since the last poll.
    #[must_use]
    pub fn poll_changed(&self) -> bool {
        let mut saw_content = false;
        let mut saw_topology = false;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                WatchEvent::ContentChanged => saw_content = true,
                WatchEvent::TopologyChanged => saw_topology = true,
            }
        }

        if !saw_content && !saw_topology {
            return false;
        }

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if saw_topology {
            sync_non_recursive_watches(
                &mut guard,
                &self.match_targets,
                &self.norm_files,
                &self.norm_dirs,
            );
            let next_snapshot = capture_target_snapshot(&self.norm_files, &self.norm_dirs);
            if next_snapshot != guard.last_snapshot {
                saw_content = true;
                guard.last_snapshot = next_snapshot;
            }
        } else if saw_content {
            guard.last_snapshot = capture_target_snapshot(&self.norm_files, &self.norm_dirs);
        }

        saw_content
    }

    /// Discards all currently queued change notifications (e.g. after self-initiated persistence)
    /// while still synchronizing any directory watch promotions.
    pub fn drain(&self) {
        let mut saw_topology = false;
        while let Ok(ev) = self.rx.try_recv() {
            if matches!(ev, WatchEvent::TopologyChanged) {
                saw_topology = true;
            }
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if saw_topology {
            sync_non_recursive_watches(
                &mut guard,
                &self.match_targets,
                &self.norm_files,
                &self.norm_dirs,
            );
        }
        guard.last_snapshot = capture_target_snapshot(&self.norm_files, &self.norm_dirs);
    }
}

fn build_match_targets(norm_files: &[PathBuf], norm_dirs: &[PathBuf]) -> MatchTargets {
    let mut files = norm_files.to_vec();
    for file in norm_files {
        if let (Some(parent), Some(name)) = (file.parent(), file.file_name())
            && let Ok(canon_parent) = std::fs::canonicalize(parent)
        {
            let resolved = canon_parent.join(name);
            if !files.contains(&resolved) {
                files.push(resolved);
            }
        }
    }

    let mut dirs = norm_dirs.to_vec();
    for dir in norm_dirs {
        if let Ok(canon_dir) = std::fs::canonicalize(dir)
            && canon_dir.is_dir()
            && !dirs.contains(&canon_dir)
        {
            dirs.push(canon_dir);
        }
    }

    MatchTargets { files, dirs }
}

fn sync_non_recursive_watches(
    inner: &mut WatcherInner,
    match_targets: &RwLock<MatchTargets>,
    norm_files: &[PathBuf],
    norm_dirs: &[PathBuf],
) {
    let next_targets = build_match_targets(norm_files, norm_dirs);
    *match_targets
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = next_targets;

    let desired = desired_watch_dirs(norm_files, norm_dirs);

    let stale: Vec<PathBuf> = inner
        .active_watches
        .keys()
        .filter(|dir| !desired.contains_key(*dir))
        .cloned()
        .collect();
    for old_dir in stale {
        inner.active_watches.remove(&old_dir);
        let _ = inner.watcher.unwatch(&old_dir);
    }

    for (dir, current_id) in desired {
        match inner.active_watches.get(&dir).copied() {
            Some(prev_id) if prev_id == current_id => {}
            Some(_) => {
                let _ = inner.watcher.unwatch(&dir);
                match inner.watcher.watch(&dir, RecursiveMode::NonRecursive) {
                    Ok(()) => {
                        inner.active_watches.insert(dir, current_id);
                    }
                    Err(err) => {
                        inner.active_watches.remove(&dir);
                        tracing::debug!(
                            root = %dir.display(),
                            error = %err,
                            "skipping unwatchable config directory after identity change"
                        );
                    }
                }
            }
            None => match inner.watcher.watch(&dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    inner.active_watches.insert(dir, current_id);
                }
                Err(err) => {
                    tracing::debug!(
                        root = %dir.display(),
                        error = %err,
                        "skipping unwatchable config directory"
                    );
                }
            },
        }
    }
}

fn insert_watch_dir(desired: &mut BTreeMap<PathBuf, (u64, u64)>, target: &Path) {
    if let Some(dir) = nearest_existing_dir(target)
        && let Some(id) = dir_identity(&dir)
    {
        let canonical = std::fs::canonicalize(&dir).unwrap_or(dir);
        desired.insert(canonical, id);
    }
}

fn is_symlink_entry(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn desired_watch_dirs(
    norm_files: &[PathBuf],
    norm_dirs: &[PathBuf],
) -> BTreeMap<PathBuf, (u64, u64)> {
    let mut desired = BTreeMap::new();
    for file in norm_files {
        if let Some(parent) = file.parent() {
            insert_watch_dir(&mut desired, parent);
            if is_symlink_entry(parent)
                && let Some(grandparent) = parent.parent()
            {
                insert_watch_dir(&mut desired, grandparent);
            }
        }
    }
    for dir_target in norm_dirs {
        insert_watch_dir(&mut desired, dir_target);
        if is_symlink_entry(dir_target)
            && let Some(parent) = dir_target.parent()
        {
            insert_watch_dir(&mut desired, parent);
        }
    }
    desired
}

fn nearest_existing_dir(start: &Path) -> Option<PathBuf> {
    let mut current = Some(start);
    while let Some(candidate) = current {
        if candidate.is_dir() {
            return Some(candidate.to_path_buf());
        }
        current = candidate.parent();
    }
    None
}

/// Canonicalizes the deepest existing ancestor of `path` while preserving the leaf/missing tail
/// components so symlinked config files and non-existent nested XDG paths match `notify` event
/// paths consistently.
fn normalize_target_path(path: &Path) -> PathBuf {
    let mut missing_tail = Vec::new();
    let mut cursor = Some(path);
    // Preserve the leaf component without dereferencing a final file symlink so atomic symlink
    // replacements inside `~/.config/kylver` match the directory entry reported by `inotify`.
    if let Some(name) = path.file_name() {
        missing_tail.push(name.to_os_string());
        cursor = path.parent();
    }
    while let Some(p) = cursor {
        if let Ok(canon) = std::fs::canonicalize(p) {
            let mut out = canon;
            for comp in missing_tail.into_iter().rev() {
                out.push(comp);
            }
            return out;
        }
        if let Some(name) = p.file_name() {
            missing_tail.push(name.to_os_string());
            cursor = p.parent();
        } else {
            break;
        }
    }
    path.to_path_buf()
}

fn is_actionable_event_kind(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_)
            | EventKind::Modify(
                ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any | ModifyKind::Other
            )
            | EventKind::Remove(_)
            | EventKind::Any
    )
}

/// Returns `true` when `normalized` is a target directory itself or an ancestor directory along
/// the path to a watched file or `themes/` directory (including hidden XDG components such as
/// `.local` or `.config`). Unrelated siblings (such as `~/.local/share/containers`) return
/// `false`.
fn is_target_ancestor(normalized: &Path, theme_files: &[PathBuf], themes_dirs: &[PathBuf]) -> bool {
    if theme_files.iter().any(|file| {
        file.parent()
            .is_some_and(|parent| parent.starts_with(normalized))
    }) {
        return true;
    }
    themes_dirs.iter().any(|dir| dir.starts_with(normalized))
}

fn matches_theme_content(
    normalized: &Path,
    theme_files: &[PathBuf],
    themes_dirs: &[PathBuf],
) -> bool {
    let Some(file_name) = normalized.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    // Ignore hidden atomic-write temporary files such as `.theme.toml.tmp.1234`.
    if file_name.starts_with('.') {
        return false;
    }
    if theme_files.iter().any(|target| target == normalized) {
        return true;
    }
    if normalized.extension().and_then(|e| e.to_str()) != Some("toml") {
        return false;
    }
    themes_dirs
        .iter()
        .any(|dir| normalized.parent() == Some(dir.as_path()))
}

fn capture_target_snapshot(
    theme_files: &[PathBuf],
    themes_dirs: &[PathBuf],
) -> BTreeMap<PathBuf, FileFingerprint> {
    let mut snapshot = BTreeMap::new();
    for file in theme_files {
        if let Ok(meta) = std::fs::metadata(file)
            && meta.is_file()
        {
            snapshot.insert(file.clone(), file_fingerprint(&meta));
        }
    }
    for dir in themes_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.starts_with('.') {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(&path)
                && meta.is_file()
            {
                snapshot.insert(normalize_target_path(&path), file_fingerprint(&meta));
            }
        }
    }
    snapshot
}

fn file_fingerprint(meta: &std::fs::Metadata) -> FileFingerprint {
    FileFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ino: meta.ino(),
    }
}

#[cfg(unix)]
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(dir).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(dir: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(dir)
        .ok()
        .filter(|meta| meta.is_dir())
        .map(|_| (0, 0))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_for_change(watcher: &ThemeWatcher, context: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !watcher.poll_changed() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for change event: {context}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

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
        wait_for_change(&watcher, "theme.toml");

        // Writing a custom theme inside themes/ must also trigger a reload event.
        let custom = themes_dir.join("everforest.toml");
        std::fs::write(&custom, "name = \"everforest\"\n").expect("write custom theme");
        wait_for_change(&watcher, "themes/everforest.toml");
    }

    #[test]
    fn non_recursive_ancestor_fallback_ignores_deep_sibling_subtrees_and_promotes_dynamically() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let share_dir = tmp.path().join(".local").join("share");
        let containers_leaf = share_dir
            .join("containers")
            .join("storage")
            .join("overlay")
            .join("layer-abc")
            .join("merged");
        let steam_leaf = share_dir
            .join("Steam")
            .join("steamapps")
            .join("common")
            .join("game");
        std::fs::create_dir_all(&containers_leaf).expect("mkdir containers");
        std::fs::create_dir_all(&steam_leaf).expect("mkdir steam");

        // Neither `kylver/`, `kylver/themes/`, nor `kylver/input.toml` exist yet.
        let kylver_share = share_dir.join("kylver");
        let missing_themes = kylver_share.join("themes");
        let missing_input = kylver_share.join("input.toml");

        let watcher = ThemeWatcher::new(vec![missing_input.clone()], vec![missing_themes.clone()])
            .expect("create non-recursive watcher");

        // Only the single fallback ancestor (`~/.local/share`) may be watched — never sibling
        // subtrees (`containers/`, `Steam/`).
        let canon_share = std::fs::canonicalize(&share_dir).expect("canon share");
        assert_eq!(watcher.watched_roots(), vec![canon_share.clone()]);

        // Writing deep inside unrelated sibling subtrees or creating new unrelated siblings must
        // NEVER trigger a reload event or attach watches to siblings.
        std::fs::write(containers_leaf.join("blob.toml"), "noise = true\n")
            .expect("write containers blob");
        std::fs::write(steam_leaf.join("manifest.toml"), "noise = true\n")
            .expect("write steam manifest");
        let unrelated_sibling = share_dir.join("unrelated-app");
        std::fs::create_dir_all(&unrelated_sibling).expect("mkdir unrelated");
        std::fs::write(unrelated_sibling.join("theme.toml"), "noise = true\n")
            .expect("write unrelated theme");
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !watcher.poll_changed(),
            "activity in unrelated sibling subtrees must never trigger reload"
        );
        assert_eq!(watcher.watched_roots(), vec![canon_share]);

        // Step-by-step directory creation promotes non-recursive watches into `kylver/` and
        // `kylver/themes/` without false reloads until an actual target file is created.
        std::fs::create_dir(&kylver_share).expect("mkdir kylver");
        let canon_kylver = std::fs::canonicalize(&kylver_share).expect("canon kylver");
        let promo_deadline = Instant::now() + Duration::from_secs(2);
        while !watcher.watched_roots().contains(&canon_kylver) {
            assert!(!watcher.poll_changed(), "empty mkdir must not reload");
            assert!(
                Instant::now() < promo_deadline,
                "timed out promoting watch to kylver/"
            );
            std::thread::sleep(Duration::from_millis(15));
        }

        // Now create `themes/` + `custom.toml` in one burst (`mkdir -p` + write) and verify
        // zero missed events and watch promotion to `kylver/themes/`.
        std::fs::create_dir_all(&missing_themes).expect("mkdir themes");
        std::fs::write(missing_themes.join("custom.toml"), "name = \"custom\"\n")
            .expect("write custom.toml");
        wait_for_change(&watcher, "dynamically created themes/custom.toml");

        let canon_themes = std::fs::canonicalize(&missing_themes).expect("canon themes");
        let roots = watcher.watched_roots();
        assert!(
            roots.contains(&canon_kylver),
            "expected kylver/ in watched_roots, got {roots:?}"
        );
        assert!(
            roots.contains(&canon_themes),
            "expected kylver/themes/ in watched_roots, got {roots:?}"
        );

        // Creating `input.toml` in the promoted `kylver/` directory triggers hot-reload promptly.
        std::fs::write(&missing_input, "[keyboard]\nrepeat_rate = 30\n").expect("write input.toml");
        wait_for_change(&watcher, "dynamically created input.toml");
    }

    #[test]
    fn mkdir_p_and_file_write_in_single_burst_never_misses_event() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let share_dir = tmp.path().join(".local").join("share");
        std::fs::create_dir_all(&share_dir).expect("mkdir share");

        let target_file = share_dir.join("kylver").join("nested").join("theme.toml");
        let watcher = ThemeWatcher::new(vec![target_file.clone()], Vec::new())
            .expect("create watcher for missing nested file");

        std::fs::create_dir_all(target_file.parent().expect("parent")).expect("mkdir -p");
        std::fs::write(&target_file, "preset = \"nord\"\n").expect("write theme.toml");

        wait_for_change(&watcher, "mkdir -p + theme.toml burst");
        let canon_parent =
            std::fs::canonicalize(target_file.parent().expect("parent")).expect("canon parent");
        assert_eq!(watcher.watched_roots(), vec![canon_parent]);
    }

    #[test]
    fn single_file_config_watchers_ignore_sibling_config_subdirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_dir = tmp.path().join("kylver");
        let wallpapers_dir = cfg_dir.join("wallpapers");
        let extensions_dir = cfg_dir.join("extensions").join("clock");
        std::fs::create_dir_all(&wallpapers_dir).expect("mkdir wallpapers");
        std::fs::create_dir_all(&extensions_dir).expect("mkdir extensions");

        let keybinds = cfg_dir.join("keybinds.toml");
        let layouts = cfg_dir.join("layouts.toml");
        let shell = cfg_dir.join("shell.toml");
        std::fs::write(&keybinds, "").expect("seed keybinds");
        std::fs::write(&layouts, "").expect("seed layouts");
        std::fs::write(&shell, "").expect("seed shell");

        let watcher = ThemeWatcher::new(
            vec![keybinds.clone(), layouts.clone(), shell.clone()],
            Vec::new(),
        )
        .expect("create single-file config watcher");

        // Must only watch `~/.config/kylver` itself — never `wallpapers/` or `extensions/`.
        let canon_cfg = std::fs::canonicalize(&cfg_dir).expect("canon cfg");
        assert_eq!(watcher.watched_roots(), vec![canon_cfg]);

        // Edits inside sibling subdirs and unrelated files must not trigger reloads.
        std::fs::write(wallpapers_dir.join("foo.png"), b"png").expect("write wallpaper");
        std::fs::write(extensions_dir.join("manifest.toml"), "id = \"clock\"\n")
            .expect("write extension manifest");
        std::fs::write(cfg_dir.join("unrelated.toml"), "x = 1\n").expect("write unrelated");
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !watcher.poll_changed(),
            "edits in wallpapers/, extensions/, or unrelated.toml must not trigger reload"
        );

        // Editing each watched config file triggers reload promptly.
        std::fs::write(&keybinds, "[[bind]]\n").expect("edit keybinds");
        wait_for_change(&watcher, "keybinds.toml");
        std::fs::write(&layouts, "default = \"tiling\"\n").expect("edit layouts");
        wait_for_change(&watcher, "layouts.toml");
        std::fs::write(&shell, "[compositor]\n").expect("edit shell");
        wait_for_change(&watcher, "shell.toml");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_themes_dir_triggers_hot_reload_and_stays_non_recursive() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dotfiles = tmp.path().join("dotfiles");
        let real_themes = dotfiles.join("themes");
        let sibling_dotfiles = dotfiles.join("other-app").join("nested");
        let cfg_kylver = tmp.path().join(".config").join("kylver");
        std::fs::create_dir_all(&real_themes).expect("mkdir real themes");
        std::fs::create_dir_all(&sibling_dotfiles).expect("mkdir sibling dotfiles");
        std::fs::create_dir_all(&cfg_kylver).expect("mkdir cfg kylver");

        let themes_symlink = cfg_kylver.join("themes");
        std::os::unix::fs::symlink(&real_themes, &themes_symlink).expect("symlink themes/");

        let watcher = ThemeWatcher::new(Vec::new(), vec![themes_symlink.clone()])
            .expect("create watcher for symlinked themes/");

        let canon_real = std::fs::canonicalize(&real_themes).expect("canon real themes");
        let canon_cfg = std::fs::canonicalize(&cfg_kylver).expect("canon cfg kylver");
        let roots = watcher.watched_roots();
        assert!(
            roots.contains(&canon_real),
            "expected canonical symlink target in watched_roots, got {roots:?}"
        );
        assert!(
            roots.contains(&canon_cfg),
            "expected symlink parent dir in watched_roots, got {roots:?}"
        );
        assert_eq!(roots.len(), 2);

        // Unrelated sibling under dotfiles must never trigger a reload.
        std::fs::write(sibling_dotfiles.join("noise.toml"), "x = 1\n").expect("write noise");
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !watcher.poll_changed(),
            "unrelated sibling under dotfiles must not trigger reload"
        );

        // Writing a theme inside the canonical symlink target triggers hot-reload promptly!
        let custom_theme = real_themes.join("kanagawa.toml");
        std::fs::write(&custom_theme, "name = \"kanagawa\"\n").expect("write kanagawa.toml");
        wait_for_change(&watcher, "symlinked themes/kanagawa.toml create");

        // Editing through the symlink logical path also triggers hot-reload promptly!
        std::fs::write(
            themes_symlink.join("kanagawa.toml"),
            "name = \"kanagawa-wave\"\n",
        )
        .expect("edit via symlink");
        wait_for_change(&watcher, "symlinked themes/kanagawa.toml modify");
    }

    #[test]
    fn deleted_watched_directory_demotes_to_ancestor_and_repromotes_on_recreation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let share_dir = tmp.path().join(".local").join("share");
        let kylver_share = share_dir.join("kylver");
        let themes_dir = kylver_share.join("themes");
        std::fs::create_dir_all(&themes_dir).expect("mkdir themes");

        let watcher = ThemeWatcher::new(Vec::new(), vec![themes_dir.clone()])
            .expect("create watcher on existing themes dir");
        let canon_share = std::fs::canonicalize(&share_dir).expect("canon share");
        let canon_themes = std::fs::canonicalize(&themes_dir).expect("canon themes");
        assert_eq!(watcher.watched_roots(), vec![canon_themes.clone()]);

        // Remove the watched directory tree -> watcher must demote cleanly back to `~/.local/share`.
        std::fs::remove_dir_all(&kylver_share).expect("rm -rf kylver");
        let demote_deadline = Instant::now() + Duration::from_secs(2);
        while watcher.watched_roots() != vec![canon_share.clone()] {
            let _ = watcher.poll_changed();
            assert!(
                Instant::now() < demote_deadline,
                "timed out demoting watch to ancestor after directory deletion; roots={:?}",
                watcher.watched_roots()
            );
            std::thread::sleep(Duration::from_millis(15));
        }

        // Recreate `kylver/themes/` + write `reborn.toml` -> watcher must re-promote and reload!
        std::fs::create_dir_all(&themes_dir).expect("recreate themes");
        std::fs::write(themes_dir.join("reborn.toml"), "name = \"reborn\"\n")
            .expect("write reborn.toml");
        wait_for_change(&watcher, "recreated themes/reborn.toml");
        assert_eq!(watcher.watched_roots(), vec![canon_themes]);
    }
}
