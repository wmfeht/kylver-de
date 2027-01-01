// SPDX-License-Identifier: MIT

use std::{
    fs::OpenOptions,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use kylver_tokens::{
    AppShortcutsConfig, TokenError, app_shortcuts::read_app_shortcuts_bytes_bounded,
    user_app_shortcuts_path,
};
use tracing::warn;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    content: Vec<u8>,
}

impl FileFingerprint {
    fn read(path: &Path) -> Option<Self> {
        let modified = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .ok()
            .and_then(|f| f.metadata().ok())
            .and_then(|m| m.modified().ok());
        let content = read_app_shortcuts_bytes_bounded(path).ok()??;
        Some(Self {
            len: content.len() as u64,
            modified,
            content,
        })
    }
}

enum StoreBacking {
    Disk { path: PathBuf, rmw_lock: Mutex<()> },
    Memory(Mutex<AppShortcutsConfig>),
}

#[derive(Clone)]
pub struct AppShortcutsStore {
    backing: Arc<StoreBacking>,
    last_fingerprint: Arc<Mutex<Option<FileFingerprint>>>,
}

impl AppShortcutsStore {
    #[must_use]
    pub fn default_disk() -> Self {
        match user_app_shortcuts_path() {
            Some(path) => Self::at_path(path),
            None => Self::in_memory(AppShortcutsConfig::default()),
        }
    }

    #[must_use]
    pub fn at_path(path: PathBuf) -> Self {
        let fp = FileFingerprint::read(&path);
        Self {
            backing: Arc::new(StoreBacking::Disk {
                path,
                rmw_lock: Mutex::new(()),
            }),
            last_fingerprint: Arc::new(Mutex::new(fp)),
        }
    }

    #[must_use]
    pub fn in_memory(initial: AppShortcutsConfig) -> Self {
        Self {
            backing: Arc::new(StoreBacking::Memory(Mutex::new(initial))),
            last_fingerprint: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self.backing.as_ref() {
            StoreBacking::Disk { path, .. } => Some(path.as_path()),
            StoreBacking::Memory(_) => None,
        }
    }

    pub fn load(&self) -> AppShortcutsConfig {
        match self.backing.as_ref() {
            StoreBacking::Disk { path, .. } => {
                let fp = FileFingerprint::read(path);
                *self
                    .last_fingerprint
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = fp;
                match AppShortcutsConfig::load_from_path(path) {
                    Ok(cfg) => cfg,
                    Err(err) => {
                        warn!(path = %path.display(), error = %err, "failed to load app-shortcuts.toml");
                        AppShortcutsConfig::default()
                    }
                }
            }
            StoreBacking::Memory(cfg) => cfg
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }

    pub fn update(
        &self,
        mutate: impl FnOnce(&mut AppShortcutsConfig),
    ) -> Result<AppShortcutsConfig, TokenError> {
        match self.backing.as_ref() {
            StoreBacking::Disk { path, rmw_lock } => {
                let _rmw = rmw_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let cfg = AppShortcutsConfig::update_file_locked(path, mutate)?;
                let fp = FileFingerprint::read(path);
                *self
                    .last_fingerprint
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = fp;
                Ok(cfg)
            }
            StoreBacking::Memory(guard) => {
                let mut cfg = guard
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                mutate(&mut cfg);
                Ok(cfg.clone())
            }
        }
    }

    #[must_use]
    pub fn reload_if_changed(&self) -> Option<AppShortcutsConfig> {
        let StoreBacking::Disk { path, .. } = self.backing.as_ref() else {
            return None;
        };
        let next_fp = FileFingerprint::read(path);
        let mut last = self
            .last_fingerprint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *last == next_fp {
            return None;
        }
        *last = next_fp;
        drop(last);
        match AppShortcutsConfig::load_from_path(path) {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                warn!(path = %path.display(), error = %err, "ignoring invalid app-shortcuts.toml reload");
                None
            }
        }
    }
}
