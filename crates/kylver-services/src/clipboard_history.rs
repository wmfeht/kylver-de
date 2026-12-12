//! Native clipboard history store and Wayland `wl-paste` watcher daemon for `kylver-shell`.
//!
//! Storage layout (configurable root for isolated tests):
//! - `<state_dir>/clipboard-history.json` (mode `0600`, atomic temp-file + rename)
//! - `<state_dir>/clipboard-images/<sha256>.<ext>` (dir `0700`, files `0600`)
//!
//! Strict security invariant: whenever a clipboard selection advertises
//! `x-kde-passwordManagerHint`, it is **never** recorded or written to disk.

use std::collections::HashSet;
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic_private};

/// Freedesktop / KDE password-manager hint MIME type that MUST suppress history recording.
pub const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";

/// Default maximum number of clipboard history entries retained on disk.
pub const DEFAULT_MAX_ENTRIES: usize = 200;

/// Maximum image payload size captured from the clipboard (32 MiB).
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum text payload size captured from the clipboard (4 MiB).
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Bounded wait for one-shot `wl-paste` invocations so a stalled clipboard owner never hangs.
const WL_PASTE_TIMEOUT: Duration = Duration::from_secs(2);

/// Backoff before restarting an exited `wl-paste --watch` supervisor child.
const WATCHER_RESTART_BACKOFF: Duration = Duration::from_secs(1);

const SUPPORTED_IMAGE_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
    "image/tiff",
];

/// Storage paths for clipboard history JSON and captured image files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardHistoryPaths {
    /// Root state directory containing `clipboard-history.json` and `clipboard-images/`.
    pub state_dir: PathBuf,
    /// Path to `clipboard-history.json`.
    pub history_file: PathBuf,
    /// Directory storing captured clipboard image blobs.
    pub image_dir: PathBuf,
}

impl ClipboardHistoryPaths {
    /// Resolves Kylver's default state directory (`$XDG_STATE_HOME/kylver` or
    /// `~/.local/state/kylver`).
    #[must_use]
    pub fn default_live() -> Self {
        let root = kylver_state_dir()
            .unwrap_or_else(|| std::env::temp_dir().join(format!("kylver-{}", std::process::id())));
        Self::from_root(root)
    }

    /// Creates paths anchored under an explicit root directory (ideal for isolated tests).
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

/// Discriminator for a [`ClipboardEntry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardEntryType {
    /// Plain UTF-8 text clipboard entry.
    Text,
    /// Captured image blob stored on disk under `clipboard-images/`.
    Image,
}

/// A single entry in `clipboard-history.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    /// Stable deterministic identifier derived from entry kind and payload/path.
    #[serde(default)]
    pub id: String,
    /// Entry payload discriminator (`text` or `image`).
    #[serde(rename = "type")]
    pub entry_type: ClipboardEntryType,
    /// Captured UTF-8 text payload when `entry_type == ClipboardEntryType::Text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// On-disk image blob path when `entry_type == ClipboardEntryType::Image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// MIME type of the captured image (e.g. `"image/png"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Human-readable local capture timestamp.
    #[serde(
        default,
        rename = "capturedAt",
        skip_serializing_if = "Option::is_none"
    )]
    pub captured_at: Option<String>,
    /// Optional POSIX inode identifier for image cache invalidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inode: Option<String>,
    /// Monotonic generation counter for captured images.
    #[serde(default, rename = "gen", skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
}

impl ClipboardEntry {
    /// Canonical deduplication key derived from entry type and payload/path.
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

    /// Computes a stable SHA-256 hex identifier for this entry.
    #[must_use]
    pub fn compute_id(&self) -> String {
        sha256_hex(self.dedup_key().as_bytes())
    }
}

/// Returns `true` if `offered_mimes` contains `x-kde-passwordManagerHint`.
#[must_use]
pub fn offers_sensitive_mime<S: AsRef<str>>(offered_mimes: &[S]) -> bool {
    offered_mimes.iter().any(|mime| {
        let trimmed = mime.as_ref().trim();
        trimmed == PASSWORD_MANAGER_HINT_MIME
            || trimmed.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
    })
}

/// Returns `true` if raw newline-separated `wl-paste --list-types` output advertises
/// `x-kde-passwordManagerHint`.
#[must_use]
pub fn should_redact_clipboard_types(raw_list_types: &str) -> bool {
    let lines: Vec<&str> = raw_list_types.lines().collect();
    offers_sensitive_mime(&lines)
}

/// Parses `clipboard-history.json` (tolerating legacy bare strings and missing `id` fields).
#[must_use]
pub fn parse_history_json(raw: &str) -> Vec<ClipboardEntry> {
    let Ok(values) = serde_json::from_str::<Vec<serde_json::Value>>(raw) else {
        return Vec::new();
    };
    let mut entries = Vec::with_capacity(values.len());
    for value in values {
        if let Some(entry) = normalize_json_entry(value) {
            entries.push(entry);
        }
    }
    entries
}

fn normalize_json_entry(value: serde_json::Value) -> Option<ClipboardEntry> {
    if let Some(s) = value.as_str() {
        if s.trim().is_empty() {
            return None;
        }
        let mut entry = ClipboardEntry {
            id: String::new(),
            entry_type: ClipboardEntryType::Text,
            text: Some(s.to_owned()),
            path: None,
            mime: None,
            captured_at: None,
            inode: None,
            generation: None,
        };
        entry.id = entry.compute_id();
        return Some(entry);
    }

    let obj = value.as_object()?;
    let kind = obj
        .get("type")
        .or_else(|| obj.get("kind"))
        .and_then(serde_json::Value::as_str)?;
    match kind {
        "text" => {
            let text = obj.get("text").and_then(serde_json::Value::as_str)?;
            if text.trim().is_empty() {
                return None;
            }
            let captured_at = obj
                .get("capturedAt")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let mut entry = ClipboardEntry {
                id: String::new(),
                entry_type: ClipboardEntryType::Text,
                text: Some(text.to_owned()),
                path: None,
                mime: None,
                captured_at,
                inode: None,
                generation: None,
            };
            entry.id = entry.compute_id();
            Some(entry)
        }
        "image" => {
            let path = obj.get("path").and_then(serde_json::Value::as_str)?;
            if path.trim().is_empty() {
                return None;
            }
            let mime = obj
                .get("mime")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("image/png")
                .to_owned();
            let captured_at = obj
                .get("capturedAt")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let inode = obj
                .get("inode")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let generation = obj.get("gen").and_then(serde_json::Value::as_u64);
            let mut entry = ClipboardEntry {
                id: String::new(),
                entry_type: ClipboardEntryType::Image,
                text: None,
                path: Some(path.to_owned()),
                mime: Some(mime),
                captured_at,
                inode,
                generation,
            };
            entry.id = entry.compute_id();
            Some(entry)
        }
        _ => None,
    }
}

fn image_extension_for_mime(mime: &str) -> Option<&'static str> {
    let normalized = mime.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        _ => None,
    }
}

/// Decodes raw clipboard text bytes (supporting UTF-16 BOM as well as UTF-8).
#[must_use]
pub fn decode_clipboard_text(raw: &[u8]) -> String {
    if raw.len() >= 2 && raw.len().is_multiple_of(2) {
        if raw[0] == 0xFF && raw[1] == 0xFE {
            let units: Vec<u16> = raw[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect();
            if let Ok(decoded) = String::from_utf16(&units) {
                return decoded;
            }
        } else if raw[0] == 0xFE && raw[1] == 0xFF {
            let units: Vec<u16> = raw[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_be_bytes(pair))
                .collect();
            if let Ok(decoded) = String::from_utf16(&units) {
                return decoded;
            }
        }
    }
    String::from_utf8_lossy(raw).into_owned()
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

impl ClipboardHistoryInner {
    fn ensure_dirs(&self) -> Result<(), ServiceError> {
        fs::create_dir_all(&self.paths.state_dir)?;
        fs::create_dir_all(&self.paths.image_dir)?;
        let _ = fs::set_permissions(&self.paths.image_dir, Permissions::from_mode(0o700));
        Ok(())
    }

    fn persist_entries_locked(&self, entries: &[ClipboardEntry]) -> Result<(), ServiceError> {
        if !self.persist_to_disk {
            return Ok(());
        }
        self.ensure_dirs()?;
        let mut payload = serde_json::to_string_pretty(entries)?;
        payload.push('\n');
        write_file_atomic_private(&self.paths.history_file, payload.as_bytes())?;
        Ok(())
    }

    fn notify_subscribers(&self, entries: &[ClipboardEntry]) {
        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(entries);
        }
    }

    fn cleanup_orphaned_images(
        &self,
        previous: &[ClipboardEntry],
        next: &[ClipboardEntry],
        sweep_dir: bool,
    ) {
        if !self.persist_to_disk {
            return;
        }
        let kept: HashSet<&str> = next
            .iter()
            .filter(|e| e.entry_type == ClipboardEntryType::Image)
            .filter_map(|e| e.path.as_deref())
            .collect();

        let canonical_dir = self
            .paths
            .image_dir
            .canonicalize()
            .unwrap_or_else(|_| self.paths.image_dir.clone());

        let mut candidates: Vec<PathBuf> = previous
            .iter()
            .filter(|e| e.entry_type == ClipboardEntryType::Image)
            .filter_map(|e| e.path.as_deref())
            .filter(|p| !kept.contains(p))
            .map(PathBuf::from)
            .collect();

        if sweep_dir && let Ok(rd) = fs::read_dir(&self.paths.image_dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && name.starts_with('.')
                {
                    continue;
                }
                if !path.to_str().is_some_and(|s| kept.contains(s)) {
                    candidates.push(path);
                }
            }
        }

        let mut seen = HashSet::new();
        for path in candidates {
            if !seen.insert(path.clone()) {
                continue;
            }
            if !is_direct_regular_child(&path, &self.paths.image_dir, &canonical_dir) {
                continue;
            }
            let _ = fs::remove_file(&path);
        }
    }

    fn insert_entry_locked(
        &self,
        entry: ClipboardEntry,
    ) -> Result<(ClipboardEntry, Vec<ClipboardEntry>), ServiceError> {
        let key = entry.dedup_key();
        let (previous, updated) = {
            let guard = self
                .entries
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let previous = guard.clone();
            let mut next = Vec::with_capacity((guard.len() + 1).min(self.max_entries));
            if self.max_entries > 0 {
                next.push(entry.clone());
            }
            for existing in guard.iter() {
                if next.len() >= self.max_entries {
                    break;
                }
                if existing.dedup_key() == key {
                    continue;
                }
                next.push(existing.clone());
            }
            (previous, next)
        };

        self.persist_entries_locked(&updated)?;
        {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = updated.clone();
        }
        self.cleanup_orphaned_images(&previous, &updated, false);
        Ok((entry, updated))
    }

    fn insert_entry(&self, entry: ClipboardEntry) -> Result<ClipboardEntry, ServiceError> {
        let (entry, updated) = {
            let _tx = self
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.insert_entry_locked(entry)?
        };
        self.notify_subscribers(&updated);
        Ok(entry)
    }

    fn record_text<S: AsRef<str>>(
        &self,
        text: &str,
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        if offers_sensitive_mime(offered_mimes) {
            return Ok(None);
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
        let mut entry = ClipboardEntry {
            id: String::new(),
            entry_type: ClipboardEntryType::Text,
            text: Some(text.to_owned()),
            path: None,
            mime: None,
            captured_at: Some(Local::now().format("%A %H:%M").to_string()),
            inode: None,
            generation: None,
        };
        entry.id = entry.compute_id();
        Ok(Some(self.insert_entry(entry)?))
    }

    fn record_image<S: AsRef<str>>(
        &self,
        mime: &str,
        bytes: &[u8],
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        if offers_sensitive_mime(offered_mimes) {
            return Ok(None);
        }
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Ok(None);
        }
        let Some(ext) = image_extension_for_mime(mime) else {
            return Ok(None);
        };

        let hash = sha256_hex(bytes);
        let file_path = self.paths.image_dir.join(format!("{hash}.{ext}"));
        let path_str = file_path.to_string_lossy().into_owned();

        let (entry, updated) = {
            let _tx = self
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_referenced = self
                .entries
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|e| {
                    e.entry_type == ClipboardEntryType::Image
                        && e.path.as_deref() == Some(path_str.as_str())
                });
            if self.persist_to_disk {
                self.ensure_dirs()?;
                write_file_atomic_private(&file_path, bytes)?;
            }

            let inode = if self.persist_to_disk {
                fs::metadata(&file_path).ok().map(|m| m.ino().to_string())
            } else {
                None
            };
            let next_generation = self
                .generation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .saturating_add(1);

            let mut entry = ClipboardEntry {
                id: String::new(),
                entry_type: ClipboardEntryType::Image,
                text: None,
                path: Some(path_str.clone()),
                mime: Some(mime.trim().to_owned()),
                captured_at: Some(Local::now().format("%A %H:%M").to_string()),
                inode,
                generation: Some(next_generation),
            };
            entry.id = entry.compute_id();
            match self.insert_entry_locked(entry) {
                Ok((entry, updated)) => {
                    *self
                        .generation
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = next_generation;
                    if self.persist_to_disk
                        && !was_referenced
                        && !updated.iter().any(|e| {
                            e.entry_type == ClipboardEntryType::Image
                                && e.path.as_deref() == Some(path_str.as_str())
                        })
                    {
                        let _ = fs::remove_file(&file_path);
                    }
                    (entry, updated)
                }
                Err(err) => {
                    if self.persist_to_disk && !was_referenced {
                        let _ = fs::remove_file(&file_path);
                    }
                    return Err(err);
                }
            }
        };
        self.notify_subscribers(&updated);
        Ok(Some(entry))
    }
}

fn is_direct_regular_child(path: &Path, image_dir: &Path, canonical_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    if parent == image_dir {
        return true;
    }
    parent
        .canonicalize()
        .is_ok_and(|canon_parent| canon_parent == canonical_dir)
}

/// Native clipboard history store & optional Wayland `wl-paste` watcher supervisor.
pub struct ClipboardHistoryService {
    inner: Arc<ClipboardHistoryInner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl ClipboardHistoryService {
    /// Creates an in-memory offline [`ClipboardHistoryService`] that never reads or writes the
    /// host filesystem (ideal for `ServiceHub::offline()`).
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

    /// Creates an offline [`ClipboardHistoryService`] pinned to `paths` without spawning
    /// `wl-paste` watcher processes. Loads existing history from disk if present.
    #[must_use]
    pub fn offline(paths: ClipboardHistoryPaths, max_entries: usize) -> Self {
        Self::offline_with_programs(paths, max_entries, "wl-copy", "wl-paste")
    }

    /// Creates an offline service with custom `wl-copy` / `wl-paste` binary paths (for isolated
    /// mock-script tests).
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
        let mut capped = loaded;
        capped.truncate(max_entries);
        let max_gen = capped
            .iter()
            .filter_map(|e| e.generation)
            .max()
            .unwrap_or(0);

        Self {
            inner: Arc::new(ClipboardHistoryInner {
                paths,
                max_entries,
                persist_to_disk: true,
                entries: RwLock::new(capped),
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

    /// Creates a service using Kylver's default paths and [`DEFAULT_MAX_ENTRIES`] (offline until
    /// [`Self::start_watchers`] is invoked).
    #[must_use]
    pub fn default_offline() -> Self {
        Self::offline(ClipboardHistoryPaths::default_live(), DEFAULT_MAX_ENTRIES)
    }

    /// Returns the configured storage paths.
    #[must_use]
    pub fn paths(&self) -> &ClipboardHistoryPaths {
        &self.inner.paths
    }

    /// Returns all currently stored clipboard history entries (most recent first).
    #[must_use]
    pub fn list(&self) -> Vec<ClipboardEntry> {
        self.inner
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Registers a callback notified whenever history changes.
    pub fn subscribe(&self, callback: impl Fn(&[ClipboardEntry]) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    /// Records a text clipboard entry unless `offered_mimes` contains `x-kde-passwordManagerHint`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if writing the history file fails.
    pub fn record_text<S: AsRef<str>>(
        &self,
        text: &str,
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        self.inner.record_text(text, offered_mimes)
    }

    /// Records an image clipboard entry unless `offered_mimes` contains
    /// `x-kde-passwordManagerHint`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if writing the image blob or history file fails.
    pub fn record_image<S: AsRef<str>>(
        &self,
        mime: &str,
        bytes: &[u8],
        offered_mimes: &[S],
    ) -> Result<Option<ClipboardEntry>, ServiceError> {
        self.inner.record_image(mime, bytes, offered_mimes)
    }

    /// Copies the entry with `id` back to the Wayland clipboard via `wl-copy`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the entry does not exist or `wl-copy` fails.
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

    /// Deletes the entry with `id`, persists history, and removes its image file if orphaned.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting the updated history fails.
    pub fn delete_entry(&self, id: &str) -> Result<bool, ServiceError> {
        let updated_if_removed = {
            let _tx = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let change = {
                let guard = self
                    .inner
                    .entries
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.iter().any(|e| e.id == id) {
                    let previous = guard.clone();
                    let next: Vec<ClipboardEntry> =
                        guard.iter().filter(|e| e.id != id).cloned().collect();
                    Some((previous, next))
                } else {
                    None
                }
            };

            if let Some((previous, updated)) = change {
                self.inner.persist_entries_locked(&updated)?;
                {
                    let mut guard = self
                        .inner
                        .entries
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *guard = updated.clone();
                }
                self.inner
                    .cleanup_orphaned_images(&previous, &updated, false);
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

    /// Clears all clipboard history entries, persists an empty list, and deletes orphaned images.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting the empty history fails.
    pub fn clear(&self) -> Result<(), ServiceError> {
        {
            let _tx = self
                .inner
                .write_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.inner.persist_entries_locked(&[])?;
            let previous = {
                let mut guard = self
                    .inner
                    .entries
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                std::mem::take(&mut *guard)
            };
            self.inner.cleanup_orphaned_images(&previous, &[], true);
        }
        self.inner.notify_subscribers(&[]);
        Ok(())
    }

    /// Spawns and supervises the two `wl-paste` watcher processes (text + image). Calling this
    /// when watchers are already running is a no-op.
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

    /// Stops all `wl-paste` watchers cleanly, terminating child processes and joining threads.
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

#[derive(Clone, Copy, Debug)]
enum WatcherKind {
    Text,
    Image,
}

fn run_watcher_loop(
    inner: Arc<ClipboardHistoryInner>,
    kind: WatcherKind,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
    let mime_arg = match kind {
        WatcherKind::Text => "text",
        WatcherKind::Image => "image/png",
    };

    while inner.running.load(Ordering::Acquire) {
        let spawn_res = Command::new(&inner.wl_paste_program)
            .args(["--type", mime_arg, "--watch", "echo", "changed"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("WAYLAND_SOCKET")
            .spawn();

        let mut child = match spawn_res {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!(
                    watcher = mime_arg,
                    error = %err,
                    "wl-paste watcher spawn failed; backing off"
                );
                if inner.stop_signal.wait_timeout(WATCHER_RESTART_BACKOFF) {
                    break;
                }
                continue;
            }
        };

        let stdout = child.stdout.take();
        *child_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child);

        if let Some(out) = stdout {
            let mut reader = BufReader::new(out);
            let mut line = String::new();
            while inner.running.load(Ordering::Acquire) {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if inner.running.load(Ordering::Acquire) {
                            capture_current_selection(&inner, kind);
                        }
                    }
                    Err(_) => break,
                }
            }
        }

        if let Some(mut c) = child_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = c.kill();
            let _ = c.wait();
        }

        if !inner.running.load(Ordering::Acquire) {
            break;
        }
        if inner.stop_signal.wait_timeout(WATCHER_RESTART_BACKOFF) {
            break;
        }
    }
}

fn query_offered_types(wl_paste_program: &str) -> Option<Vec<String>> {
    let types_bytes = run_wl_paste_bounded(
        wl_paste_program,
        &["--list-types"],
        WL_PASTE_TIMEOUT,
        64 * 1024,
    )
    .ok()?;
    let types_str = String::from_utf8_lossy(&types_bytes);
    if should_redact_clipboard_types(&types_str) {
        return None;
    }
    Some(
        types_str
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

fn capture_current_selection(inner: &ClipboardHistoryInner, kind: WatcherKind) {
    let Some(offered) = query_offered_types(&inner.wl_paste_program) else {
        return;
    };

    match kind {
        WatcherKind::Text => {
            let has_text = offered
                .iter()
                .any(|m| m.starts_with("text/") || m == "UTF8_STRING" || m == "STRING");
            if !has_text {
                return;
            }
            if let Ok(raw) = run_wl_paste_bounded(
                &inner.wl_paste_program,
                &["--type", "text", "--no-newline"],
                WL_PASTE_TIMEOUT,
                MAX_TEXT_BYTES,
            ) {
                let Some(post_offered) = query_offered_types(&inner.wl_paste_program) else {
                    return;
                };
                let text = decode_clipboard_text(&raw);
                let _ = inner.record_text(&text, &post_offered);
            }
        }
        WatcherKind::Image => {
            let Some(&mime) = SUPPORTED_IMAGE_MIMES
                .iter()
                .find(|&&m| offered.iter().any(|o| o == m))
            else {
                return;
            };
            if let Ok(raw) = run_wl_paste_bounded(
                &inner.wl_paste_program,
                &["--type", mime],
                WL_PASTE_TIMEOUT,
                MAX_IMAGE_BYTES,
            ) {
                let Some(post_offered) = query_offered_types(&inner.wl_paste_program) else {
                    return;
                };
                let _ = inner.record_image(mime, &raw, &post_offered);
            }
        }
    }
}

fn run_wl_paste_bounded(
    program: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, ServiceError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .spawn()?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| ServiceError::Watch("wl-paste missing stdout pipe".to_owned()))?;

    let reader_handle = thread::spawn(move || -> std::io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((max_bytes as u64).saturating_add(1));
        limited.read_to_end(&mut buf)?;
        Ok(buf)
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };

    let bytes = reader_handle
        .join()
        .map_err(|_| ServiceError::Watch("wl-paste reader thread panicked".to_owned()))??;

    let Some(st) = status else {
        return Err(ServiceError::Watch("wl-paste timed out".to_owned()));
    };
    if !st.success() || bytes.len() > max_bytes {
        return Err(ServiceError::Watch(format!(
            "wl-paste exited unsuccessfully ({st})"
        )));
    }
    Ok(bytes)
}

fn run_wl_copy(program: &str, mime: Option<&str>, bytes: &[u8]) -> Result<(), ServiceError> {
    let mut cmd = Command::new(program);
    if let Some(m) = mime {
        cmd.args(["--type", m]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET")
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_result = stdin.write_all(bytes).and_then(|()| stdin.flush());
        drop(stdin);
        if let Err(err) = write_result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.into());
        }
    }

    let status = child.wait()?;
    if !status.success() {
        return Err(ServiceError::Watch(format!("wl-copy failed ({status})")));
    }
    Ok(())
}

/// Pure-Rust FIPS 180-4 SHA-256 returning lowercase 64-character hex.
#[must_use]
pub fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn sha256_matches_standard_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn redacts_password_manager_hint_strictly_for_text_and_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = ClipboardHistoryService::offline(
            ClipboardHistoryPaths::from_root(dir.path().to_path_buf()),
            DEFAULT_MAX_ENTRIES,
        );

        let sensitive_mimes = ["text/plain", PASSWORD_MANAGER_HINT_MIME];
        assert!(offers_sensitive_mime(&sensitive_mimes));
        assert!(should_redact_clipboard_types(
            "text/plain;charset=utf-8\nx-kde-passwordManagerHint\n"
        ));
        assert!(!should_redact_clipboard_types("text/plain\nUTF8_STRING\n"));

        let res = svc
            .record_text("super-secret-password", &sensitive_mimes)
            .expect("record text");
        assert!(res.is_none());
        assert!(svc.list().is_empty());
        assert!(!svc.paths().history_file.exists());

        let img_res = svc
            .record_image("image/png", &[0x89, b'P', b'N', b'G'], &sensitive_mimes)
            .expect("record image");
        assert!(img_res.is_none());
        assert!(svc.list().is_empty());
        assert!(!svc.paths().image_dir.exists());
    }

    #[test]
    fn persists_deduplicates_caps_enforces_perms_and_cleans_up_orphans() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), 3);

        let notifications = Arc::new(AtomicUsize::new(0));
        svc.subscribe({
            let n = Arc::clone(&notifications);
            move |_| {
                n.fetch_add(1, Ordering::SeqCst);
            }
        });

        let e1 = svc
            .record_text("first", &["text/plain"])
            .expect("first")
            .expect("recorded");
        let img1 = svc
            .record_image("image/png", b"fake-png-1", &["image/png"])
            .expect("img1")
            .expect("recorded");
        let img1_path = PathBuf::from(img1.path.as_deref().expect("img1 path"));
        assert!(img1_path.exists());

        let history_mode = fs::metadata(&paths.history_file)
            .expect("history stat")
            .permissions()
            .mode()
            & 0o777;
        let dir_mode = fs::metadata(&paths.image_dir)
            .expect("dir stat")
            .permissions()
            .mode()
            & 0o777;
        let img_mode = fs::metadata(&img1_path)
            .expect("img stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(history_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
        assert_eq!(img_mode, 0o600);

        let e2 = svc
            .record_text("second", &["text/plain"])
            .expect("second")
            .expect("recorded");
        assert_eq!(svc.list().len(), 3);

        // Deduplication moves "first" back to the top without duplicating.
        let e1_again = svc
            .record_text("first", &["text/plain"])
            .expect("dedup")
            .expect("recorded");
        assert_eq!(e1_again.id, e1.id);
        let list = svc.list();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].text.as_deref(), Some("first"));
        assert_eq!(list[1].id, e2.id);
        assert_eq!(list[2].id, img1.id);

        // Adding a 4th distinct entry evicts img1 (cap = 3) and removes its orphaned image file.
        let _e3 = svc
            .record_text("third", &["text/plain"])
            .expect("third")
            .expect("recorded");
        assert_eq!(svc.list().len(), 3);
        assert!(!img1_path.exists(), "evicted image blob must be deleted");

        // Reloading from disk restores the exact persisted list.
        let reloaded = ClipboardHistoryService::offline(paths.clone(), 3);
        assert_eq!(reloaded.list().len(), 3);
        assert_eq!(reloaded.list()[0].text.as_deref(), Some("third"));

        // Deleting an image entry removes its blob, and clear() empties everything.
        let img2 = svc
            .record_image("image/jpeg", b"fake-jpg-2", &["image/jpeg"])
            .expect("img2")
            .expect("recorded");
        let img2_path = PathBuf::from(img2.path.as_deref().expect("img2 path"));
        assert!(img2_path.exists());
        assert!(svc.delete_entry(&img2.id).expect("delete img2"));
        assert!(!img2_path.exists());

        svc.clear().expect("clear");
        assert!(svc.list().is_empty());
        assert!(notifications.load(Ordering::SeqCst) >= 6);
    }

    #[test]
    fn parses_legacy_bare_strings_and_decodes_utf16_bom() {
        let parsed = parse_history_json(r#"["legacy string", {"type":"text","text":"modern"}]"#);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].text.as_deref(), Some("legacy string"));
        assert_eq!(parsed[1].text.as_deref(), Some("modern"));

        // UTF-16LE BOM + "Hi"
        let utf16le = [0xFF, 0xFE, b'H', 0x00, b'i', 0x00];
        assert_eq!(decode_clipboard_text(&utf16le), "Hi");
    }

    #[test]
    fn concurrent_list_never_observes_unpersisted_entries() {
        use std::sync::Barrier;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let max_entries = 128;
        let total_writes = 64;
        let svc = Arc::new(ClipboardHistoryService::offline(paths.clone(), max_entries));
        let done = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(3));

        let mut readers = Vec::new();
        for _ in 0..2 {
            let svc = Arc::clone(&svc);
            let paths = paths.clone();
            let done = Arc::clone(&done);
            let start = Arc::clone(&start);
            readers.push(thread::spawn(move || {
                start.wait();
                while !done.load(Ordering::Acquire) {
                    let in_memory = svc.list();
                    let on_disk =
                        ClipboardHistoryService::offline(paths.clone(), max_entries).list();
                    let disk_ids: HashSet<&str> =
                        on_disk.iter().map(|entry| entry.id.as_str()).collect();
                    for entry in &in_memory {
                        assert!(
                            disk_ids.contains(entry.id.as_str()),
                            "in-memory entry {:?} was visible before being persisted to disk",
                            entry.text
                        );
                    }
                }
            }));
        }

        start.wait();
        for i in 0..total_writes {
            svc.record_text(&format!("entry-{i}"), &["text/plain"])
                .expect("record text");
        }
        done.store(true, Ordering::Release);

        for reader in readers {
            reader.join().expect("reader thread");
        }

        let final_mem = svc.list();
        let final_disk = ClipboardHistoryService::offline(paths, max_entries).list();
        assert_eq!(final_mem.len(), total_writes);
        assert_eq!(final_mem, final_disk);
    }

    #[test]
    fn persist_failure_preserves_in_memory_state_and_image_blobs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), 2);

        let notifications = Arc::new(AtomicUsize::new(0));
        svc.subscribe({
            let n = Arc::clone(&notifications);
            move |_| {
                n.fetch_add(1, Ordering::SeqCst);
            }
        });

        let img1_bytes = b"existing-image-payload";
        let img1 = svc
            .record_image("image/png", img1_bytes, &["image/png"])
            .expect("img1")
            .expect("recorded");
        let img1_path = PathBuf::from(img1.path.as_deref().expect("img1 path"));
        assert!(img1_path.exists());

        let _text1 = svc
            .record_text("initial-text", &["text/plain"])
            .expect("text1")
            .expect("recorded");

        let expected = svc.list();
        assert_eq!(expected.len(), 2);
        let notifications_before_failures = notifications.load(Ordering::SeqCst);

        // Replace clipboard-history.json with a directory so atomic rename fails deterministically.
        fs::remove_file(&paths.history_file).expect("remove history file");
        fs::create_dir(&paths.history_file).expect("create blocking directory");

        // 1. Inserting text that would evict img1 fails without touching memory or img1's blob.
        assert!(svc.record_text("evicting-text", &["text/plain"]).is_err());
        assert_eq!(svc.list(), expected);
        assert!(
            img1_path.exists(),
            "existing image blob must remain intact on failed text insert"
        );

        // 2. Inserting a new image fails without touching memory, existing blobs, or leaking the new blob.
        let new_img_bytes = b"unpersisted-new-image";
        let new_img_path = paths
            .image_dir
            .join(format!("{}.png", sha256_hex(new_img_bytes)));
        assert!(
            svc.record_image("image/png", new_img_bytes, &["image/png"])
                .is_err()
        );
        assert_eq!(svc.list(), expected);
        assert!(
            img1_path.exists(),
            "existing image blob must remain intact on failed image insert"
        );
        assert!(
            !new_img_path.exists(),
            "newly written unreferenced image blob must be cleaned up when persist fails"
        );

        // 3. Re-recording an already-referenced image fails without deleting its existing blob.
        assert!(
            svc.record_image("image/png", img1_bytes, &["image/png"])
                .is_err()
        );
        assert_eq!(svc.list(), expected);
        assert!(
            img1_path.exists(),
            "already-referenced image blob must not be deleted when re-record persist fails"
        );

        // 4. Deleting img1 fails without mutating memory or removing img1's blob.
        assert!(svc.delete_entry(&img1.id).is_err());
        assert_eq!(svc.list(), expected);
        assert!(
            img1_path.exists(),
            "image blob must remain intact when delete_entry persist fails"
        );

        // 5. Clearing history fails without mutating memory or removing img1's blob.
        assert!(svc.clear().is_err());
        assert_eq!(svc.list(), expected);
        assert!(
            img1_path.exists(),
            "image blob must remain intact when clear persist fails"
        );

        assert_eq!(
            notifications.load(Ordering::SeqCst),
            notifications_before_failures,
            "subscribers must not be notified when persistence fails"
        );
    }
}
