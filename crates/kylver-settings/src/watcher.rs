// SPDX-License-Identifier: MIT

//! Live debounced filesystem watcher on `~/.config/kylver/` so external edits to
//! `theme.toml`, `themes/*.toml`, `shell.toml`, `keybinds.toml`, `pins.toml`, or
//! `wallpapers.toml` immediately rebuild [`kylver_kit::KylverLook`] and refresh UI controls.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use calloop::channel;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// Debounce window coalescing rapid atomic saves / editor temp-file bursts.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(120);

/// Categorized configuration reload signal emitted by [`ConfigWatcher`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConfigChange {
    /// `theme.toml`, `themes/*.toml`, or `wallpapers.toml` changed.
    Theme,
    /// `shell.toml` changed.
    ShellConfig,
    /// `keybinds.toml` changed.
    Keybinds,
    /// `pins.toml` changed.
    Pins,
    /// `input.toml` changed.
    Input,
    /// `monitors.toml` or `night_light.toml` changed.
    Monitors,
    /// `hdr.toml` changed.
    Hdr,
    /// `$XDG_CONFIG_HOME/autostart/*.desktop` changed.
    Autostart,
    /// `sync.toml` changed (config/status refresh only; no plugin recompilation needed).
    SyncConfig,
    /// `~/.config/kylver/sync/` or files under it changed (requires plugin re-discovery).
    Sync,
}

/// Active `notify` watcher guarding live reload of Kylver configuration files.
pub struct ConfigWatcher {
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `config_dir` (e.g. `~/.config/kylver`), its `themes/` and `sync/`
    /// subdirectories (dynamically attaching a recursive watch if `sync/` is created after
    /// startup), and the sibling XDG `autostart/` directory (`$XDG_CONFIG_HOME/autostart`),
    /// forwarding debounced [`ConfigChange`] signals to a `calloop` channel.
    ///
    /// # Errors
    /// Returns a [`notify::Error`] if initializing the OS file watcher fails.
    pub fn spawn(config_dir: PathBuf) -> notify::Result<(Self, channel::Channel<ConfigChange>)> {
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        })?;

        let mut sync_dir_watched = false;
        if config_dir.is_dir() {
            let _ = watcher.watch(&config_dir, RecursiveMode::NonRecursive);
            let themes_dir = config_dir.join("themes");
            if themes_dir.is_dir() {
                let _ = watcher.watch(&themes_dir, RecursiveMode::NonRecursive);
            }
            let sync_dir = config_dir.join("sync");
            if sync_dir.is_dir() {
                sync_dir_watched = watcher.watch(&sync_dir, RecursiveMode::Recursive).is_ok();
            }
            let nested_autostart = config_dir.join("autostart");
            if nested_autostart.is_dir() {
                let _ = watcher.watch(&nested_autostart, RecursiveMode::NonRecursive);
            }
        }
        if let Some(autostart_dir) = autostart_dir_for(&config_dir)
            && autostart_dir.is_dir()
        {
            let _ = watcher.watch(&autostart_dir, RecursiveMode::NonRecursive);
        }

        let (out_tx, out_rx) = channel::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let thread = thread::Builder::new()
            .name("kylver-settings-watcher".to_owned())
            .spawn(move || {
                let watches = ConfigWatches {
                    sync_dir: config_dir.join("sync"),
                    config_dir,
                    watcher,
                    sync_dir_watched,
                };
                run_debounce_loop(watches, raw_rx, stop_rx, out_tx);
            })
            .map_err(notify::Error::io)?;

        Ok((
            Self {
                stop_tx: Some(stop_tx),
                thread: Some(thread),
            },
            out_rx,
        ))
    }

    /// Classifies a filesystem path relative to `config_dir` (and its sibling `autostart/`
    /// directory) into a [`ConfigChange`] category, ignoring unrelated and temporary files.
    #[must_use]
    pub fn classify_path(config_dir: &Path, path: &Path) -> Option<ConfigChange> {
        classify_path(config_dir, path)
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn autostart_dir_for(config_dir: &Path) -> Option<PathBuf> {
    config_dir.parent().map(|parent| parent.join("autostart"))
}

struct ConfigWatches {
    sync_dir: PathBuf,
    config_dir: PathBuf,
    watcher: RecommendedWatcher,
    sync_dir_watched: bool,
}

impl ConfigWatches {
    fn collect(&mut self, event: &Event, pending: &mut PendingChanges) {
        self.refresh_sync_watch(pending);
        for path in &event.paths {
            if let Some(change) = classify_path(&self.config_dir, path) {
                pending.record(change);
            }
        }
    }

    fn refresh_sync_watch(&mut self, pending: &mut PendingChanges) {
        match (self.sync_dir_watched, self.sync_dir.is_dir()) {
            (false, true) => {
                self.sync_dir_watched = self
                    .watcher
                    .watch(&self.sync_dir, RecursiveMode::Recursive)
                    .is_ok();
                if self.sync_dir_watched {
                    pending.record(ConfigChange::Sync);
                }
            }
            (true, false) => {
                let _ = self.watcher.unwatch(&self.sync_dir);
                self.sync_dir_watched = false;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct PendingChanges {
    changes: HashSet<ConfigChange>,
    flush_at: Option<Instant>,
}

impl PendingChanges {
    fn record(&mut self, change: ConfigChange) {
        self.changes.insert(change);
        self.flush_at = Some(Instant::now() + WATCH_DEBOUNCE);
    }

    fn timeout(&self) -> Duration {
        match self.flush_at {
            Some(deadline) => deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
            None => Duration::from_millis(100),
        }
    }

    fn flush_due(&mut self, tx: &channel::Sender<ConfigChange>) -> bool {
        if self
            .flush_at
            .is_none_or(|deadline| Instant::now() < deadline)
        {
            return true;
        }
        self.flush_at = None;
        self.changes.drain().all(|change| tx.send(change).is_ok())
    }
}

fn run_debounce_loop(
    mut watches: ConfigWatches,
    raw_rx: mpsc::Receiver<notify::Result<Event>>,
    stop_rx: mpsc::Receiver<()>,
    out_tx: channel::Sender<ConfigChange>,
) {
    let mut pending = PendingChanges::default();
    while stop_rx.try_recv().is_err() {
        match raw_rx.recv_timeout(pending.timeout()) {
            Ok(Ok(event)) if !is_relevant_event_kind(event.kind) => continue,
            Ok(Ok(event)) => watches.collect(&event, &mut pending),
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "config watcher notify error");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if !pending.flush_due(&out_tx) {
            return;
        }
    }
}

const fn is_relevant_event_kind(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    )
}

/// Classifies a filesystem path under `config_dir` (or `$XDG_CONFIG_HOME/autostart`) into a
/// [`ConfigChange`] category, ignoring unrelated files and atomic temp files.
#[must_use]
pub fn classify_path(config_dir: &Path, path: &Path) -> Option<ConfigChange> {
    let file_name = path.file_name().and_then(|n| n.to_str())?;
    if is_temporary(file_name) {
        return None;
    }

    if path.parent() == Some(config_dir) {
        return classify_root_file(file_name);
    }

    let themes_dir = config_dir.join("themes");
    if path.parent() == Some(themes_dir.as_path())
        && path.extension().and_then(|ext| ext.to_str()) == Some("toml")
    {
        return Some(ConfigChange::Theme);
    }

    let sync_dir = config_dir.join("sync");
    if path.starts_with(&sync_dir) {
        return Some(ConfigChange::Sync);
    }

    is_autostart_entry(config_dir, path).then_some(ConfigChange::Autostart)
}

fn is_temporary(name: &str) -> bool {
    name.starts_with('.') || name.ends_with(".tmp") || name.ends_with('~')
}

fn classify_root_file(name: &str) -> Option<ConfigChange> {
    match name {
        "theme.toml" | "wallpapers.toml" => Some(ConfigChange::Theme),
        "shell.toml" => Some(ConfigChange::ShellConfig),
        "keybinds.toml" => Some(ConfigChange::Keybinds),
        "pins.toml" => Some(ConfigChange::Pins),
        "input.toml" => Some(ConfigChange::Input),
        "monitors.toml" | "night_light.toml" => Some(ConfigChange::Monitors),
        "hdr.toml" => Some(ConfigChange::Hdr),
        "sync.toml" => Some(ConfigChange::SyncConfig),
        "sync" => Some(ConfigChange::Sync),
        _ => None,
    }
}

fn is_autostart_entry(config_dir: &Path, path: &Path) -> bool {
    if path.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
        return false;
    }
    path.parent() == Some(config_dir.join("autostart").as_path())
        || autostart_dir_for(config_dir)
            .as_deref()
            .is_some_and(|dir| path.parent() == Some(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_kylver_config_paths_and_ignores_temp_files() {
        let root = Path::new("/tmp/test-config/kylver");
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("theme.toml")),
            Some(ConfigChange::Theme)
        );
        assert_eq!(
            classify_path(root, &root.join("wallpapers.toml")),
            Some(ConfigChange::Theme)
        );
        assert_eq!(
            classify_path(root, &root.join("themes/everforest.toml")),
            Some(ConfigChange::Theme)
        );
        assert_eq!(
            classify_path(root, &root.join("shell.toml")),
            Some(ConfigChange::ShellConfig)
        );
        assert_eq!(
            classify_path(root, &root.join("keybinds.toml")),
            Some(ConfigChange::Keybinds)
        );
        assert_eq!(
            classify_path(root, &root.join("pins.toml")),
            Some(ConfigChange::Pins)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("input.toml")),
            Some(ConfigChange::Input)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("monitors.toml")),
            Some(ConfigChange::Monitors)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("night_light.toml")),
            Some(ConfigChange::Monitors)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("hdr.toml")),
            Some(ConfigChange::Hdr)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("sync.toml")),
            Some(ConfigChange::SyncConfig)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("sync")),
            Some(ConfigChange::Sync)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("sync/kylver.kitty/sync.luau")),
            Some(ConfigChange::Sync)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("sync/kylver.kitty/.sync.luau.tmp")),
            None
        );
        assert_eq!(classify_path(root, &root.join(".theme.toml.tmp.123")), None);
        assert_eq!(classify_path(root, &root.join("unrelated.txt")), None);
    }

    #[test]
    fn classifies_nested_and_sibling_autostart_entries() {
        let root = Path::new("/tmp/test-config/kylver");
        assert_eq!(
            ConfigWatcher::classify_path(
                root,
                Path::new("/tmp/test-config/autostart/syncthing.desktop")
            ),
            Some(ConfigChange::Autostart)
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, &root.join("autostart/custom.desktop")),
            Some(ConfigChange::Autostart)
        );
        assert_eq!(
            ConfigWatcher::classify_path(
                root,
                Path::new("/tmp/test-config/autostart/.syncthing.desktop.tmp")
            ),
            None
        );
        assert_eq!(
            ConfigWatcher::classify_path(root, Path::new("/tmp/test-config/autostart/notes.txt")),
            None
        );
    }

    #[test]
    fn dynamically_watches_sync_dir_created_after_startup() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let config_dir = tmp.path().join("kylver");
        std::fs::create_dir_all(&config_dir).expect("create config_dir");

        // Spawn watcher BEFORE `sync/` exists.
        let (_watcher, rx) = ConfigWatcher::spawn(config_dir.clone()).expect("spawn watcher");

        // Create `sync/` after startup, wait for the dynamic watch to attach, then write a reducer.
        let plugin_dir = config_dir.join("sync/kylver.kitty");
        std::fs::create_dir_all(&plugin_dir).expect("create sync/kylver.kitty");

        let mut received = Vec::new();
        let mut loop_ev = calloop::EventLoop::<Vec<ConfigChange>>::try_new().expect("event loop");
        loop_ev
            .handle()
            .insert_source(rx, |ev, _, changes| {
                if let calloop::channel::Event::Msg(change) = ev {
                    changes.push(change);
                }
            })
            .expect("insert channel");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !received.contains(&ConfigChange::Sync) {
            let _ = loop_ev.dispatch(Some(Duration::from_millis(50)), &mut received);
        }
        assert!(
            received.contains(&ConfigChange::Sync),
            "creating sync/ after startup must emit ConfigChange::Sync, got {received:?}"
        );

        // Now modify a file inside the newly watched `sync/kylver.kitty/` directory and verify
        // a second `ConfigChange::Sync` event fires via the dynamically attached recursive watch!
        received.clear();
        std::fs::write(plugin_dir.join("sync.luau"), "-- updated reducer\n")
            .expect("write sync.luau");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !received.contains(&ConfigChange::Sync) {
            let _ = loop_ev.dispatch(Some(Duration::from_millis(50)), &mut received);
        }
        assert!(
            received.contains(&ConfigChange::Sync),
            "editing sync/kylver.kitty/sync.luau after dynamic watch attach must emit ConfigChange::Sync"
        );
    }
}
