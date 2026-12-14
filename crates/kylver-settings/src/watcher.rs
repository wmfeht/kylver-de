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
                run_debounce_loop(
                    config_dir,
                    watcher,
                    sync_dir_watched,
                    raw_rx,
                    stop_rx,
                    out_tx,
                );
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

fn run_debounce_loop(
    config_dir: PathBuf,
    mut watcher: RecommendedWatcher,
    mut sync_dir_watched: bool,
    raw_rx: mpsc::Receiver<notify::Result<Event>>,
    stop_rx: mpsc::Receiver<()>,
    out_tx: channel::Sender<ConfigChange>,
) {
    let sync_dir = config_dir.join("sync");
    let mut pending: HashSet<ConfigChange> = HashSet::new();
    let mut flush_at: Option<Instant> = None;

    loop {
        if stop_rx.try_recv().is_ok() {
            break;
        }

        let timeout = match flush_at {
            Some(deadline) => deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50)),
            None => Duration::from_millis(100),
        };

        match raw_rx.recv_timeout(timeout) {
            Ok(Ok(event)) => {
                if !is_relevant_event_kind(event.kind) {
                    continue;
                }
                if !sync_dir_watched && sync_dir.is_dir() {
                    if watcher.watch(&sync_dir, RecursiveMode::Recursive).is_ok() {
                        sync_dir_watched = true;
                        pending.insert(ConfigChange::Sync);
                        flush_at = Some(Instant::now() + WATCH_DEBOUNCE);
                    }
                } else if sync_dir_watched && !sync_dir.is_dir() {
                    let _ = watcher.unwatch(&sync_dir);
                    sync_dir_watched = false;
                }
                for path in &event.paths {
                    if let Some(change) = classify_path(&config_dir, path) {
                        pending.insert(change);
                        flush_at = Some(Instant::now() + WATCH_DEBOUNCE);
                    }
                }
            }
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "config watcher notify error");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if let Some(deadline) = flush_at
            && Instant::now() >= deadline
        {
            flush_at = None;
            for change in pending.drain() {
                if out_tx.send(change).is_err() {
                    return;
                }
            }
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
    if file_name.starts_with('.') || file_name.ends_with(".tmp") || file_name.ends_with('~') {
        return None;
    }

    if path.parent() == Some(config_dir) {
        return match file_name {
            "theme.toml" | "wallpapers.toml" => Some(ConfigChange::Theme),
            "shell.toml" => Some(ConfigChange::ShellConfig),
            "keybinds.toml" => Some(ConfigChange::Keybinds),
            "pins.toml" => Some(ConfigChange::Pins),
            "input.toml" => Some(ConfigChange::Input),
            "monitors.toml" | "night_light.toml" => Some(ConfigChange::Monitors),
            "sync.toml" => Some(ConfigChange::SyncConfig),
            "sync" => Some(ConfigChange::Sync),
            _ => None,
        };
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

    let is_desktop = path.extension().and_then(|ext| ext.to_str()) == Some("desktop");
    if is_desktop {
        let nested_autostart = config_dir.join("autostart");
        if path.parent() == Some(nested_autostart.as_path())
            || autostart_dir_for(config_dir)
                .as_deref()
                .is_some_and(|dir| path.parent() == Some(dir))
        {
            return Some(ConfigChange::Autostart);
        }
    }

    None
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
        assert_eq!(classify_path(root, &root.join(".theme.toml.tmp.123")), None);
        assert_eq!(classify_path(root, &root.join("unrelated.txt")), None);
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
