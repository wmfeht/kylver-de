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
}

/// Active `notify` watcher guarding live reload of Kylver configuration files.
pub struct ConfigWatcher {
    _watcher: RecommendedWatcher,
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `config_dir` (e.g. `~/.config/kylver`), its `themes/` subdirectory, and
    /// the sibling XDG `autostart/` directory (`$XDG_CONFIG_HOME/autostart`), forwarding
    /// debounced [`ConfigChange`] signals to a `calloop` channel.
    ///
    /// # Errors
    /// Returns a [`notify::Error`] if initializing the OS file watcher fails.
    pub fn spawn(config_dir: PathBuf) -> notify::Result<(Self, channel::Channel<ConfigChange>)> {
        let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        })?;

        if config_dir.is_dir() {
            let _ = watcher.watch(&config_dir, RecursiveMode::NonRecursive);
            let themes_dir = config_dir.join("themes");
            if themes_dir.is_dir() {
                let _ = watcher.watch(&themes_dir, RecursiveMode::NonRecursive);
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
            .spawn(move || run_debounce_loop(config_dir, raw_rx, stop_rx, out_tx))
            .map_err(notify::Error::io)?;

        Ok((
            Self {
                _watcher: watcher,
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
    raw_rx: mpsc::Receiver<notify::Result<Event>>,
    stop_rx: mpsc::Receiver<()>,
    out_tx: channel::Sender<ConfigChange>,
) {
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
            _ => None,
        };
    }

    let themes_dir = config_dir.join("themes");
    if path.parent() == Some(themes_dir.as_path())
        && path.extension().and_then(|ext| ext.to_str()) == Some("toml")
    {
        return Some(ConfigChange::Theme);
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
}
