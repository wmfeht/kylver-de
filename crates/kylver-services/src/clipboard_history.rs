// SPDX-License-Identifier: MIT

use std::fs;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

mod digest;
mod history_json;
mod images;
mod store;
mod wayland;

use crate::ServiceError;
use crate::config::kylver_state_dir;
pub use digest::sha256_hex;
pub use history_json::parse_history_json;
use images::backfill_image_metadata;
use store::{PinAction, partition_and_trim};
use wayland::{WatcherKind, copy_command, run_watcher_loop, run_wl_copy, run_wl_copy_bounded};

pub const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";

pub const DEFAULT_MAX_ENTRIES: usize = 200;

pub const MAX_PINNED_ENTRIES: usize = 64;

const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

const WL_PASTE_TIMEOUT: Duration = Duration::from_secs(2);

const WL_COPY_TIMEOUT: Duration = Duration::from_secs(3);

const WATCHER_RESTART_BACKOFF: Duration = Duration::from_secs(1);

const SUPPORTED_IMAGE_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
    "image/tiff",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardHistoryPaths {
    pub state_dir: PathBuf,
    pub history_file: PathBuf,
    pub image_dir: PathBuf,
}

impl ClipboardHistoryPaths {
    #[must_use]
    pub fn default_live() -> Self {
        let root = kylver_state_dir()
            .unwrap_or_else(|| std::env::temp_dir().join(format!("kylver-{}", std::process::id())));
        Self::from_root(root)
    }

    #[must_use]
    pub fn from_root(state_dir: PathBuf) -> Self {
        let history_file = state_dir.join("clipboard-history.json");
        let image_dir = state_dir.join("clipboard-images");
        Self {
            state_dir,
            history_file,
            image_dir,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardEntryType {
    Text,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type")]
    pub entry_type: ClipboardEntryType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(
        default,
        rename = "capturedAt",
        skip_serializing_if = "Option::is_none"
    )]
    pub captured_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inode: Option<String>,
    #[serde(default, rename = "gen", skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

impl ClipboardEntry {
    #[must_use]
    pub fn dedup_key(&self) -> String {
        match self.entry_type {
            ClipboardEntryType::Text => {
                format!("text:{}", self.text.as_deref().unwrap_or_default())
            }
            ClipboardEntryType::Image => {
                format!("image:{}", self.path.as_deref().unwrap_or_default())
            }
        }
    }

    #[must_use]
    pub fn compute_id(&self) -> String {
        sha256_hex(self.dedup_key().as_bytes())
    }
}

#[must_use]
pub fn offers_sensitive_mime<S: AsRef<str>>(offered_mimes: &[S]) -> bool {
    offered_mimes.iter().any(|mime| {
        let trimmed = mime.as_ref().trim();
        let base = trimmed.split(';').next().map_or(trimmed, str::trim);
        trimmed == PASSWORD_MANAGER_HINT_MIME
            || trimmed.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
            || base.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
    })
}

#[must_use]
pub fn should_redact_clipboard_types(raw_list_types: &str) -> bool {
    let lines: Vec<&str> = raw_list_types.lines().collect();
    offers_sensitive_mime(&lines)
}

#[must_use]
pub fn decode_clipboard_text(raw: &[u8]) -> String {
    decode_utf16(raw).unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
}

fn decode_utf16(raw: &[u8]) -> Option<String> {
    if !raw.len().is_multiple_of(2) {
        return None;
    }
    let decode: fn([u8; 2]) -> u16 = match raw {
        [0xFF, 0xFE, ..] => u16::from_le_bytes,
        [0xFE, 0xFF, ..] => u16::from_be_bytes,
        _ => return None,
    };
    let units: Vec<_> = raw[2..]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(decode)
        .collect();
    String::from_utf16(&units).ok()
}

type Subscriber = Arc<dyn Fn(&[ClipboardEntry]) + Send + Sync>;

struct StopSignal {
    stopped: Mutex<bool>,
    condvar: Condvar,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn trigger(&self) {
        let mut guard = self
            .stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = true;
        self.condvar.notify_all();
    }

    fn reset(&self) {
        let mut guard = self
            .stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = false;
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        let guard = self
            .stopped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *guard {
            return true;
        }
        let (guard, _) = self
            .condvar
            .wait_timeout_while(guard, timeout, |stopped| !*stopped)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

struct ClipboardHistoryInner {
    paths: ClipboardHistoryPaths,
    max_entries: usize,
    persist_to_disk: bool,
    entries: RwLock<Vec<ClipboardEntry>>,
    generation: Mutex<u64>,
    subscribers: Mutex<Vec<Subscriber>>,
    write_lock: Mutex<()>,
    wl_copy_program: String,
    wl_paste_program: String,
    running: AtomicBool,
    stop_signal: StopSignal,
    watcher_children: Mutex<Vec<Arc<Mutex<Option<Child>>>>>,
}

pub struct ClipboardHistoryService {
    inner: Arc<ClipboardHistoryInner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl ClipboardHistoryService {
    #[must_use]
    pub fn in_memory(max_entries: usize) -> Self {
        Self {
            inner: Arc::new(ClipboardHistoryInner {
                paths: ClipboardHistoryPaths::from_root(PathBuf::new()),
                max_entries,
                persist_to_disk: false,
                entries: RwLock::new(Vec::new()),
                generation: Mutex::new(0),
                subscribers: Mutex::new(Vec::new()),
                write_lock: Mutex::new(()),
                wl_copy_program: "wl-copy".to_owned(),
                wl_paste_program: "wl-paste".to_owned(),
                running: AtomicBool::new(false),
                stop_signal: StopSignal::new(),
                watcher_children: Mutex::new(Vec::new()),
            }),
            threads: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn offline(paths: ClipboardHistoryPaths, max_entries: usize) -> Self {
        Self::offline_with_programs(paths, max_entries, "wl-copy", "wl-paste")
    }

    #[must_use]
    pub fn offline_with_programs(
        paths: ClipboardHistoryPaths,
        max_entries: usize,
        wl_copy_program: impl Into<String>,
        wl_paste_program: impl Into<String>,
    ) -> Self {
        let loaded = fs::read_to_string(&paths.history_file)
            .map(|raw| parse_history_json(&raw))
            .unwrap_or_default();
        let mut normalized = partition_and_trim(loaded, max_entries);
        backfill_image_metadata(&mut normalized, &paths.image_dir);
        let max_gen = normalized
            .iter()
            .filter_map(|e| e.generation)
            .max()
            .unwrap_or(0);

        Self {
            inner: Arc::new(ClipboardHistoryInner {
                paths,
                max_entries,
                persist_to_disk: true,
                entries: RwLock::new(normalized),
                generation: Mutex::new(max_gen),
                subscribers: Mutex::new(Vec::new()),
                write_lock: Mutex::new(()),
                wl_copy_program: wl_copy_program.into(),
                wl_paste_program: wl_paste_program.into(),
                running: AtomicBool::new(false),
                stop_signal: StopSignal::new(),
                watcher_children: Mutex::new(Vec::new()),
            }),
            threads: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn default_offline() -> Self {
        Self::offline(ClipboardHistoryPaths::default_live(), DEFAULT_MAX_ENTRIES)
    }

    #[must_use]
    pub fn paths(&self) -> &ClipboardHistoryPaths {
        &self.inner.paths
    }

    #[must_use]
    pub fn list(&self) -> Vec<ClipboardEntry> {
        self.inner
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn subscribe(&self, callback: impl Fn(&[ClipboardEntry]) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    pub fn record_text<S: AsRef<str>>(
        &self,
        text: &str,
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        self.inner.record_text(text, offered_mimes)
    }

    pub fn record_image<S: AsRef<str>>(
        &self,
        mime: &str,
        bytes: &[u8],
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        self.inner.record_image(mime, bytes, offered_mimes)
    }

    pub fn copy_entry(&self, id: &str) -> Result<(), ServiceError> {
        let entry = self
            .inner
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|e| e.id == id)
            .cloned()
            .ok_or_else(|| ServiceError::InvalidArgs(format!("clipboard entry not found: {id}")))?;

        if !self.inner.persist_to_disk {
            return Ok(());
        }

        match entry.entry_type {
            ClipboardEntryType::Text => {
                let text = entry.text.unwrap_or_default();
                run_wl_copy(&self.inner.wl_copy_program, None, text.as_bytes())
            }
            ClipboardEntryType::Image => {
                let path = entry
                    .path
                    .ok_or_else(|| ServiceError::Config("image entry missing path".to_owned()))?;
                let bytes = fs::read(&path)?;
                let mime = entry.mime.as_deref().unwrap_or("image/png");
                run_wl_copy(&self.inner.wl_copy_program, Some(mime), &bytes)
            }
        }
    }

    pub fn copy_text(&self, text: &str, wayland_display: Option<&str>) -> Result<(), ServiceError> {
        self.copy_text_with_timeout(text, wayland_display, WL_COPY_TIMEOUT)
    }

    fn copy_text_with_timeout(
        &self,
        text: &str,
        wayland_display: Option<&str>,
        timeout: Duration,
    ) -> Result<(), ServiceError> {
        if !text.trim().is_empty() {
            let _ = self.record_text(text, &["text/plain"])?;
        }
        if !self.inner.persist_to_disk {
            return Ok(());
        }
        run_wl_copy_bounded(
            copy_command(&self.inner.wl_copy_program, None, wayland_display),
            text.as_bytes(),
            timeout,
        )
    }

    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<bool, ServiceError> {
        let (changed, updated) = self.inner.mutate_pin(id, PinAction::Set(pinned))?;
        if let Some(entries) = updated {
            self.inner.notify_subscribers(&entries);
        }
        Ok(changed)
    }

    pub fn toggle_pin(&self, id: &str) -> Result<bool, ServiceError> {
        let (now_pinned, updated) = self.inner.mutate_pin(id, PinAction::Toggle)?;
        if let Some(entries) = updated {
            self.inner.notify_subscribers(&entries);
        }
        Ok(now_pinned)
    }

    pub fn delete_entry(&self, id: &str) -> Result<bool, ServiceError> {
        let updated_if_removed = {
            let _tx = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let previous = self
                .inner
                .entries
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let mut updated = previous.clone();
            let before = updated.len();
            updated.retain(|e| e.id != id);
            let removed = updated.len() != before;

            if removed {
                self.inner.commit_entries_locked(&updated)?;
                self.inner
                    .cleanup_orphaned_images(previous.iter(), &updated, false);
                Some(updated)
            } else {
                None
            }
        };

        if let Some(updated) = updated_if_removed {
            self.inner.notify_subscribers(&updated);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn clear(&self) -> Result<(), ServiceError> {
        self.clear_with_options(false)
    }

    pub fn clear_with_options(&self, include_pinned: bool) -> Result<(), ServiceError> {
        let updated = {
            let _tx = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let previous = self
                .inner
                .entries
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let next: Vec<ClipboardEntry> = if include_pinned {
                Vec::new()
            } else {
                previous.iter().filter(|e| e.pinned).cloned().collect()
            };
            self.inner.commit_entries_locked(&next)?;
            self.inner
                .cleanup_orphaned_images(previous.iter(), &next, true);
            next
        };
        self.inner.notify_subscribers(&updated);
        Ok(())
    }

    pub fn start_watchers(&self) {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return;
        }
        self.inner.stop_signal.reset();
        let mut threads = self
            .threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut children = self
            .inner
            .watcher_children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        for kind in [WatcherKind::Text, WatcherKind::Image] {
            let slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
            children.push(Arc::clone(&slot));
            let inner = Arc::clone(&self.inner);
            let thread_name = match kind {
                WatcherKind::Text => "kylver-clip-text",
                WatcherKind::Image => "kylver-clip-img",
            };
            if let Ok(handle) = thread::Builder::new()
                .name(thread_name.to_owned())
                .spawn(move || run_watcher_loop(inner, kind, slot))
            {
                threads.push(handle);
            }
        }
    }

    pub fn stop_watchers(&self) {
        self.inner.running.store(false, Ordering::Release);
        self.inner.stop_signal.trigger();

        {
            let children = self
                .inner
                .watcher_children
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slot in children.iter() {
                if let Some(child) = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_mut()
                {
                    let _ = child.kill();
                }
            }
        }

        let handles: Vec<JoinHandle<()>> = self
            .threads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        for handle in handles {
            let _ = handle.join();
        }

        self.inner
            .watcher_children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

impl Drop for ClipboardHistoryService {
    fn drop(&mut self) {
        self.stop_watchers();
    }
}

#[cfg(test)]
mod tests;
