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
use std::io::{BufRead, BufReader, Cursor, Read, Write};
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

/// Maximum number of pinned clipboard entries permitted at once so pinning cannot exhaust
/// [`DEFAULT_MAX_ENTRIES`].
pub const MAX_PINNED_ENTRIES: usize = 64;

/// Maximum image payload size captured from the clipboard (32 MiB).
const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum text payload size captured from the clipboard (4 MiB).
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum image width or height accepted when probing header dimensions.
const MAX_PROBED_IMAGE_DIMENSION: u32 = 65_536;

/// Maximum allocation budget for header-only image dimension probing (4 MiB).
const MAX_HEADER_PROBE_ALLOC_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum header prefix bytes read from disk when backfilling missing image metadata (256 KiB).
const MAX_DISK_HEADER_PROBE_BYTES: usize = 256 * 1024;

/// Bounded wait for one-shot `wl-paste` invocations so a stalled clipboard owner never hangs.
const WL_PASTE_TIMEOUT: Duration = Duration::from_secs(2);

/// Bounded wait for one-shot `wl-copy` invocations so a stalled clipboard process never leaks a
/// blocking worker thread.
const WL_COPY_TIMEOUT: Duration = Duration::from_secs(3);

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
    /// Whether this entry is pinned ahead of unpinned history and protected from FIFO eviction.
    #[serde(default)]
    pub pinned: bool,
    /// Image width in pixels when `entry_type == ClipboardEntryType::Image` and header probing
    /// succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Image height in pixels when `entry_type == ClipboardEntryType::Image` and header probing
    /// succeeded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Payload size in bytes when `entry_type == ClipboardEntryType::Image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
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

/// Returns `true` if `offered_mimes` contains `x-kde-passwordManagerHint` (matched
/// case-insensitively after trimming whitespace and stripping any optional MIME parameters).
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

fn parse_nonzero_u32(value: Option<&serde_json::Value>) -> Option<u32> {
    let raw = value.and_then(serde_json::Value::as_u64)?;
    let parsed = u32::try_from(raw).ok()?;
    (parsed > 0).then_some(parsed)
}

fn parse_nonzero_u64(value: Option<&serde_json::Value>) -> Option<u64> {
    let raw = value.and_then(serde_json::Value::as_u64)?;
    (raw > 0).then_some(raw)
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
            pinned: false,
            width: None,
            height: None,
            size_bytes: None,
        };
        entry.id = entry.compute_id();
        return Some(entry);
    }

    let obj = value.as_object()?;
    let kind = obj
        .get("type")
        .or_else(|| obj.get("kind"))
        .and_then(serde_json::Value::as_str)?;
    let pinned = obj
        .get("pinned")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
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
                pinned,
                width: None,
                height: None,
                size_bytes: None,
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
            let width = parse_nonzero_u32(obj.get("width"));
            let height = parse_nonzero_u32(obj.get("height"));
            let size_bytes = parse_nonzero_u64(obj.get("size_bytes"));
            let mut entry = ClipboardEntry {
                id: String::new(),
                entry_type: ClipboardEntryType::Image,
                text: None,
                path: Some(path.to_owned()),
                mime: Some(mime),
                captured_at,
                inode,
                generation,
                pinned,
                width,
                height,
                size_bytes,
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

fn image_format_for_mime(mime: &str) -> Option<image::ImageFormat> {
    let normalized = mime.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "image/png" => Some(image::ImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(image::ImageFormat::Jpeg),
        "image/webp" => Some(image::ImageFormat::WebP),
        "image/gif" => Some(image::ImageFormat::Gif),
        "image/bmp" => Some(image::ImageFormat::Bmp),
        _ => None,
    }
}

/// Extracts image dimensions from header bytes only (without full pixel decode) under strict
/// [`image::Limits`], returning `None` for unrecognized, truncated, corrupt, or zero-sized inputs.
fn extract_image_dimensions(bytes: &[u8], mime: Option<&str>) -> Option<(u32, u32)> {
    if bytes.is_empty() {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_PROBED_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_PROBED_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_HEADER_PROBE_ALLOC_BYTES);

    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if reader.format().is_none()
        && let Some(fmt) = mime.and_then(image_format_for_mime)
    {
        reader.set_format(fmt);
    }
    reader.format()?;
    reader.limits(limits);
    let (width, height) = reader.into_dimensions().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// Stably partitions entries so pinned items precede unpinned items while preserving relative
/// recency within each partition, capping pinned entries at `MAX_PINNED_ENTRIES.min(max_entries)`
/// and evicting oldest unpinned entries first to stay within `max_entries`.
fn partition_and_trim(entries: Vec<ClipboardEntry>, max_entries: usize) -> Vec<ClipboardEntry> {
    if max_entries == 0 {
        return Vec::new();
    }
    let pin_limit = MAX_PINNED_ENTRIES.min(max_entries);
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    for mut entry in entries {
        if entry.pinned && pinned.len() < pin_limit {
            pinned.push(entry);
        } else {
            entry.pinned = false;
            unpinned.push(entry);
        }
    }
    let unpinned_cap = max_entries.saturating_sub(pinned.len());
    unpinned.truncate(unpinned_cap);
    pinned.extend(unpinned);
    pinned
}

/// Backfills missing `size_bytes` and header-only `width`/`height` for existing regular image
/// blobs stored directly inside `image_dir`.
fn backfill_image_metadata(entries: &mut [ClipboardEntry], image_dir: &Path) {
    let canonical_dir = image_dir
        .canonicalize()
        .unwrap_or_else(|_| image_dir.to_path_buf());
    for entry in entries.iter_mut() {
        if entry.entry_type != ClipboardEntryType::Image {
            continue;
        }
        let needs_size = entry.size_bytes.is_none();
        let needs_dims = entry.width.is_none() || entry.height.is_none();
        if !needs_size && !needs_dims {
            continue;
        }
        let Some(path_str) = entry.path.as_deref() else {
            continue;
        };
        let path = Path::new(path_str);
        if !is_direct_regular_child(path, image_dir, &canonical_dir) {
            continue;
        }
        if needs_size
            && let Ok(meta) = fs::symlink_metadata(path)
            && meta.len() > 0
        {
            entry.size_bytes = Some(meta.len());
        }
        if needs_dims && let Ok(file) = fs::File::open(path) {
            let mut buf = Vec::new();
            if file
                .take(MAX_DISK_HEADER_PROBE_BYTES as u64)
                .read_to_end(&mut buf)
                .is_ok()
                && let Some((w, h)) = extract_image_dimensions(&buf, entry.mime.as_deref())
            {
                entry.width = Some(w);
                entry.height = Some(h);
            }
        }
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
        extra_candidate: Option<&ClipboardEntry>,
        sweep_dir: bool,
    ) {
        if !self.persist_to_disk {
            return;
        }
        let mut kept: HashSet<&str> = HashSet::new();
        let mut kept_canonical: HashSet<PathBuf> = HashSet::new();
        for entry in next
            .iter()
            .filter(|e| e.entry_type == ClipboardEntryType::Image)
        {
            if let Some(p) = entry.path.as_deref() {
                kept.insert(p);
                if let Ok(canon) = Path::new(p).canonicalize() {
                    kept_canonical.insert(canon);
                }
            }
        }

        let canonical_dir = self
            .paths
            .image_dir
            .canonicalize()
            .unwrap_or_else(|_| self.paths.image_dir.clone());

        let mut candidates: Vec<PathBuf> = previous
            .iter()
            .chain(extra_candidate)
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
            if path.to_str().is_some_and(|s| kept.contains(s)) {
                continue;
            }
            if path
                .canonicalize()
                .ok()
                .is_some_and(|canon| kept_canonical.contains(&canon))
            {
                continue;
            }
            let _ = fs::remove_file(&path);
        }
    }

    fn insert_entry_locked(
        &self,
        mut entry: ClipboardEntry,
    ) -> Result<(ClipboardEntry, Vec<ClipboardEntry>), ServiceError> {
        let key = entry.dedup_key();
        let previous = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        if previous
            .iter()
            .any(|existing| existing.dedup_key() == key && existing.pinned)
        {
            entry.pinned = true;
        }

        let mut combined = Vec::with_capacity(previous.len() + 1);
        combined.push(entry.clone());
        for existing in &previous {
            if existing.dedup_key() == key {
                continue;
            }
            combined.push(existing.clone());
        }
        let updated = partition_and_trim(combined, self.max_entries);

        self.persist_entries_locked(&updated)?;
        {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = updated.clone();
        }
        self.cleanup_orphaned_images(&previous, &updated, Some(&entry), false);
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

    fn mutate_pin(
        &self,
        id: &str,
        action: PinAction,
    ) -> Result<(bool, Option<Vec<ClipboardEntry>>), ServiceError> {
        let _tx = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let previous = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();

        let Some(pos) = previous.iter().position(|e| e.id == id) else {
            return Ok((false, None));
        };

        let was_pinned = previous[pos].pinned;
        let target_pinned = match action {
            PinAction::Set(p) => p,
            PinAction::Toggle => !was_pinned,
        };

        if target_pinned == was_pinned {
            return Ok((
                match action {
                    PinAction::Set(_) => false,
                    PinAction::Toggle => was_pinned,
                },
                None,
            ));
        }

        if target_pinned {
            let pin_limit = MAX_PINNED_ENTRIES.min(self.max_entries);
            let current_pinned = previous.iter().filter(|e| e.pinned).count();
            if current_pinned >= pin_limit {
                return Err(ServiceError::InvalidArgs(format!(
                    "cannot pin more than {pin_limit} clipboard entries"
                )));
            }
        }

        let mut next = previous;
        next[pos].pinned = target_pinned;
        let next = partition_and_trim(next, self.max_entries);

        self.persist_entries_locked(&next)?;
        {
            let mut guard = self
                .entries
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = next.clone();
        }

        let ret = match action {
            PinAction::Set(_) => true,
            PinAction::Toggle => target_pinned,
        };
        Ok((ret, Some(next)))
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
            pinned: false,
            width: None,
            height: None,
            size_bytes: None,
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
        let dimensions = extract_image_dimensions(bytes, Some(mime));
        let (width, height) = match dimensions {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        };
        let size_bytes = u64::try_from(bytes.len()).ok().filter(|&n| n > 0);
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
                pinned: false,
                width,
                height,
                size_bytes,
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

#[derive(Clone, Copy, Debug)]
enum PinAction {
    Set(bool),
    Toggle,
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

    /// Returns all currently stored clipboard history entries (pinned entries first, then unpinned
    /// entries, most recent first within each partition).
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

    /// Copies `text` to the Wayland clipboard via `wl-copy` with a bounded 3-second timeout and
    /// immediately records non-empty text into clipboard history.
    ///
    /// When this service runs in in-memory offline mode ([`Self::in_memory`]), the text is
    /// recorded in memory without spawning an external `wl-copy` process.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if recording history fails or if spawning, writing to, or waiting
    /// for `wl-copy` fails or times out.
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
            &self.inner.wl_copy_program,
            None,
            text.as_bytes(),
            wayland_display,
            timeout,
        )
    }

    /// Sets the pinned state for the entry matching `id`, re-sorts pinned entries ahead of
    /// unpinned entries, persists atomically (`0600`), and notifies subscribers.
    ///
    /// Returns `Ok(true)` if the entry's pinned state changed, or `Ok(false)` if `id` was not
    /// found or already matched `pinned`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if pinning would exceed [`MAX_PINNED_ENTRIES`], or
    /// another [`ServiceError`] if persisting history fails.
    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<bool, ServiceError> {
        let (changed, updated) = self.inner.mutate_pin(id, PinAction::Set(pinned))?;
        if let Some(entries) = updated {
            self.inner.notify_subscribers(&entries);
        }
        Ok(changed)
    }

    /// Toggles the pinned state for the entry matching `id`, persists atomically (`0600`), and
    /// notifies subscribers.
    ///
    /// Returns the entry's new pinned state (`Ok(true)` if now pinned, `Ok(false)` if now
    /// unpinned or if `id` was not found).
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if pinning would exceed [`MAX_PINNED_ENTRIES`], or
    /// another [`ServiceError`] if persisting history fails.
    pub fn toggle_pin(&self, id: &str) -> Result<bool, ServiceError> {
        let (now_pinned, updated) = self.inner.mutate_pin(id, PinAction::Toggle)?;
        if let Some(entries) = updated {
            self.inner.notify_subscribers(&entries);
        }
        Ok(now_pinned)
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
                    .cleanup_orphaned_images(&previous, &updated, None, false);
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

    /// Clears unpinned clipboard history entries while preserving pinned entries and their image
    /// blobs, persists the updated list, and deletes orphaned unpinned images.
    ///
    /// Equivalent to [`Self::clear_with_options`]`(false)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting the updated history fails.
    pub fn clear(&self) -> Result<(), ServiceError> {
        self.clear_with_options(false)
    }

    /// Clears clipboard history entries, persists the updated list, and deletes orphaned images.
    ///
    /// - When `include_pinned` is `false`, all pinned entries (and their on-disk image blobs) are
    ///   preserved while all unpinned entries and unreferenced image blobs are removed.
    /// - When `include_pinned` is `true`, all entries (both pinned and unpinned) and all image
    ///   blobs are removed.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting the updated history fails.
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
            self.inner.persist_entries_locked(&next)?;
            {
                let mut guard = self
                    .inner
                    .entries
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = next.clone();
            }
            self.inner
                .cleanup_orphaned_images(&previous, &next, None, true);
            next
        };
        self.inner.notify_subscribers(&updated);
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
    run_wl_copy_bounded(program, mime, bytes, None, WL_COPY_TIMEOUT)
}

fn run_wl_copy_bounded(
    program: &str,
    mime: Option<&str>,
    bytes: &[u8],
    wayland_display: Option<&str>,
    timeout: Duration,
) -> Result<(), ServiceError> {
    let mut cmd = Command::new(program);
    if let Some(m) = mime {
        cmd.args(["--type", m]);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET");
    if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    let mut child = cmd.spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_result = stdin.write_all(bytes).and_then(|()| stdin.flush());
        drop(stdin);
        if let Err(err) = write_result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.into());
        }
    }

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

    let Some(st) = status else {
        return Err(ServiceError::Watch("wl-copy timed out".to_owned()));
    };
    if !st.success() {
        return Err(ServiceError::Watch(format!("wl-copy failed ({st})")));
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
        assert!(offers_sensitive_mime(&[
            "text/plain",
            "X-KDE-PASSWORDMANAGERHINT"
        ]));
        assert!(offers_sensitive_mime(&[
            "x-kde-passwordManagerHint;charset=utf-8"
        ]));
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

    fn encode_test_image(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        let mut buf = Vec::new();
        let img = image::RgbImage::from_pixel(width, height, image::Rgb([42, 128, 210]));
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut buf), format)
            .expect("encode test image");
        buf
    }

    #[test]
    fn pin_unpin_toggle_pin_round_trip_perms_and_hub_revision() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

        let notifications = Arc::new(AtomicUsize::new(0));
        let svc_inner_read_check = Arc::clone(&svc.inner);
        svc.subscribe({
            let n = Arc::clone(&notifications);
            move |_| {
                // Reading entries inside subscriber verifies locks are released before notification.
                let _guard = svc_inner_read_check
                    .entries
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                n.fetch_add(1, Ordering::SeqCst);
            }
        });

        let e1 = svc
            .record_text("alpha", &["text/plain"])
            .expect("alpha")
            .expect("recorded");
        let png = encode_test_image(12, 8, image::ImageFormat::Png);
        let img = svc
            .record_image("image/png", &png, &["image/png"])
            .expect("png")
            .expect("recorded");
        let before_pin_notifs = notifications.load(Ordering::SeqCst);

        assert!(svc.set_pinned(&e1.id, true).expect("pin e1"));
        assert_eq!(notifications.load(Ordering::SeqCst), before_pin_notifs + 1);

        // Re-pinning an already pinned entry is a no-op.
        assert!(!svc.set_pinned(&e1.id, true).expect("pin e1 again"));
        assert_eq!(notifications.load(Ordering::SeqCst), before_pin_notifs + 1);

        // Unknown IDs return Ok(false) without notifying.
        assert!(!svc.set_pinned("nonexistent-id", true).expect("missing set"));
        assert!(!svc.toggle_pin("nonexistent-id").expect("missing toggle"));
        assert_eq!(notifications.load(Ordering::SeqCst), before_pin_notifs + 1);

        // toggle_pin flips image entry on, then off, then on again.
        assert!(svc.toggle_pin(&img.id).expect("toggle img on"));
        assert!(!svc.toggle_pin(&img.id).expect("toggle img off"));
        assert!(svc.toggle_pin(&img.id).expect("toggle img on again"));

        // Verify 0600 permissions preserved after atomic pin writes.
        let mode = fs::metadata(&paths.history_file)
            .expect("history stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        // Reload from disk and verify full round-trip including pinned & image metadata.
        let reloaded = ClipboardHistoryService::offline(paths, DEFAULT_MAX_ENTRIES);
        let list = reloaded.list();
        assert_eq!(list.len(), 2);
        assert!(list[0].pinned);
        assert!(list[1].pinned);
        let reloaded_img = list
            .iter()
            .find(|e| e.id == img.id)
            .expect("reloaded image");
        assert_eq!(reloaded_img.width, Some(12));
        assert_eq!(reloaded_img.height, Some(8));
        assert_eq!(reloaded_img.size_bytes, Some(png.len() as u64));

        // Verify ServiceHub bumps ServiceSlice::Clipboard revision on pin mutations.
        let hub = crate::ServiceHub::offline();
        let entry = hub
            .clipboard()
            .record_text("hub-pin-test", &["text/plain"])
            .expect("hub record")
            .expect("recorded");
        let rev_before = hub.snapshot().slices.get(crate::ServiceSlice::Clipboard);
        assert!(hub.clipboard().toggle_pin(&entry.id).expect("hub toggle"));
        let rev_after = hub.snapshot().slices.get(crate::ServiceSlice::Clipboard);
        assert!(rev_after > rev_before);
        assert!(hub.snapshot().clipboard[0].pinned);
    }

    #[test]
    fn enforces_max_pinned_entries_cap_without_mutating_state() {
        let svc = ClipboardHistoryService::in_memory(DEFAULT_MAX_ENTRIES);
        let mut ids = Vec::new();
        for i in 0..(MAX_PINNED_ENTRIES + 2) {
            let entry = svc
                .record_text(&format!("clip-{i}"), &["text/plain"])
                .expect("record")
                .expect("recorded");
            ids.push(entry.id);
        }

        let notifications = Arc::new(AtomicUsize::new(0));
        svc.subscribe({
            let n = Arc::clone(&notifications);
            move |_| {
                n.fetch_add(1, Ordering::SeqCst);
            }
        });

        for id in &ids[..MAX_PINNED_ENTRIES] {
            assert!(svc.set_pinned(id, true).expect("pin within limit"));
        }
        assert_eq!(
            svc.list().iter().filter(|e| e.pinned).count(),
            MAX_PINNED_ENTRIES
        );
        let notif_before_fail = notifications.load(Ordering::SeqCst);

        // 65th pin via set_pinned and toggle_pin must fail cleanly without mutating state.
        let overflow_id = &ids[MAX_PINNED_ENTRIES];
        let set_err = svc.set_pinned(overflow_id, true);
        assert!(matches!(set_err, Err(ServiceError::InvalidArgs(_))));
        let toggle_err = svc.toggle_pin(overflow_id);
        assert!(matches!(toggle_err, Err(ServiceError::InvalidArgs(_))));
        assert_eq!(notifications.load(Ordering::SeqCst), notif_before_fail);
        assert_eq!(
            svc.list().iter().filter(|e| e.pinned).count(),
            MAX_PINNED_ENTRIES
        );
        assert!(
            !svc.list()
                .iter()
                .find(|e| e.id == *overflow_id)
                .expect("overflow entry exists")
                .pinned
        );

        // Unpinning one frees a slot so the 65th can now be pinned.
        assert!(svc.set_pinned(&ids[0], false).expect("unpin one"));
        assert!(svc.toggle_pin(overflow_id).expect("pin after unpin"));
        assert_eq!(
            svc.list().iter().filter(|e| e.pinned).count(),
            MAX_PINNED_ENTRIES
        );
    }

    #[test]
    fn pinned_first_sorting_recency_and_recopy_preserves_pinned_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

        let a = svc
            .record_text("a", &["text/plain"])
            .expect("a")
            .expect("rec");
        let b = svc
            .record_text("b", &["text/plain"])
            .expect("b")
            .expect("rec");
        let _c = svc
            .record_text("c", &["text/plain"])
            .expect("c")
            .expect("rec");
        let _d = svc
            .record_text("d", &["text/plain"])
            .expect("d")
            .expect("rec");

        // Current order: [d, c, b, a]. Pin b, then pin a -> [b(p), a(p), d, c].
        assert!(svc.set_pinned(&b.id, true).expect("pin b"));
        assert!(svc.set_pinned(&a.id, true).expect("pin a"));
        let current = svc.list();
        let texts: Vec<&str> = current.iter().filter_map(|e| e.text.as_deref()).collect();
        assert_eq!(texts, vec!["b", "a", "d", "c"]);

        // Re-copying already-pinned "a" keeps pinned=true and bumps it to top of pinned partition.
        let a_recopied = svc
            .record_text("a", &["text/plain"])
            .expect("recopy a")
            .expect("rec");
        assert!(a_recopied.pinned);
        let list = svc.list();
        let texts: Vec<&str> = list.iter().filter_map(|e| e.text.as_deref()).collect();
        assert_eq!(texts, vec!["a", "b", "d", "c"]);
        assert!(list[0].pinned && list[1].pinned && !list[2].pinned && !list[3].pinned);

        // Re-copying a pinned image preserves pinned=true, dimensions, and blob on disk.
        let png = encode_test_image(10, 6, image::ImageFormat::Png);
        let img = svc
            .record_image("image/png", &png, &["image/png"])
            .expect("img")
            .expect("rec");
        assert!(svc.set_pinned(&img.id, true).expect("pin img"));
        let img_recopied = svc
            .record_image("image/png", &png, &["image/png"])
            .expect("recopy img")
            .expect("rec");
        assert!(img_recopied.pinned);
        assert_eq!(img_recopied.width, Some(10));
        assert_eq!(img_recopied.height, Some(6));
        assert_eq!(svc.list()[0].id, img.id);
        assert!(PathBuf::from(img.path.as_deref().expect("img path")).exists());

        // Disk load stably partitions unsorted JSON [unpinned1, pinned1, unpinned2, pinned2].
        let unsorted_dir = tempfile::tempdir().expect("unsorted tempdir");
        let unsorted_paths = ClipboardHistoryPaths::from_root(unsorted_dir.path().to_path_buf());
        fs::write(
            &unsorted_paths.history_file,
            r#"[
                {"type":"text","text":"u1","pinned":false},
                {"type":"text","text":"p1","pinned":true},
                {"type":"text","text":"u2"},
                {"type":"text","text":"p2","pinned":true}
            ]"#,
        )
        .expect("write unsorted json");
        let loaded = ClipboardHistoryService::offline(unsorted_paths, DEFAULT_MAX_ENTRIES);
        let loaded_list = loaded.list();
        let loaded_texts: Vec<&str> = loaded_list
            .iter()
            .filter_map(|e| e.text.as_deref())
            .collect();
        assert_eq!(loaded_texts, vec!["p1", "p2", "u1", "u2"]);
    }

    #[test]
    fn fifo_overflow_protects_pinned_entries_and_image_blobs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths, 4);

        let p_text = svc
            .record_text("keep-me", &["text/plain"])
            .expect("p_text")
            .expect("rec");
        let p_png = encode_test_image(14, 9, image::ImageFormat::Png);
        let p_img = svc
            .record_image("image/png", &p_png, &["image/png"])
            .expect("p_img")
            .expect("rec");
        let p_img_path = PathBuf::from(p_img.path.as_deref().expect("p_img path"));

        assert!(svc.set_pinned(&p_text.id, true).expect("pin text"));
        assert!(svc.set_pinned(&p_img.id, true).expect("pin img"));

        let u_png = encode_test_image(5, 5, image::ImageFormat::Png);
        let u_img = svc
            .record_image("image/png", &u_png, &["image/png"])
            .expect("u_img")
            .expect("rec");
        let u_img_path = PathBuf::from(u_img.path.as_deref().expect("u_img path"));
        assert!(u_img_path.exists());

        for i in 1..=5 {
            svc.record_text(&format!("unpinned-{i}"), &["text/plain"])
                .expect("unpinned")
                .expect("rec");
        }

        let list = svc.list();
        assert_eq!(list.len(), 4);
        assert!(list[0].pinned && list[1].pinned);
        assert!(list.iter().any(|e| e.id == p_text.id));
        assert!(list.iter().any(|e| e.id == p_img.id));
        assert!(p_img_path.exists(), "pinned image blob must survive FIFO");
        assert!(
            !u_img_path.exists(),
            "evicted unpinned image blob must be cleaned up"
        );
        assert_eq!(list[2].text.as_deref(), Some("unpinned-5"));
        assert_eq!(list[3].text.as_deref(), Some("unpinned-4"));
    }

    #[test]
    fn clear_preserves_pinned_while_clear_with_options_true_wipes_all() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

        let p_text = svc
            .record_text("pinned-text", &["text/plain"])
            .expect("p_text")
            .expect("rec");
        let p_png = encode_test_image(16, 12, image::ImageFormat::Png);
        let p_img = svc
            .record_image("image/png", &p_png, &["image/png"])
            .expect("p_img")
            .expect("rec");
        let p_img_path = PathBuf::from(p_img.path.as_deref().expect("p_img path"));

        let _u_text = svc
            .record_text("unpinned-text", &["text/plain"])
            .expect("u_text")
            .expect("rec");
        let u_jpg = encode_test_image(8, 8, image::ImageFormat::Jpeg);
        let u_img = svc
            .record_image("image/jpeg", &u_jpg, &["image/jpeg"])
            .expect("u_img")
            .expect("rec");
        let u_img_path = PathBuf::from(u_img.path.as_deref().expect("u_img path"));

        assert!(svc.set_pinned(&p_text.id, true).expect("pin text"));
        assert!(svc.set_pinned(&p_img.id, true).expect("pin img"));

        // Default clear() preserves pinned items and their image blobs.
        svc.clear().expect("clear unpinned");
        let remaining = svc.list();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|e| e.pinned));
        assert!(p_img_path.exists(), "pinned blob must be preserved");
        assert!(!u_img_path.exists(), "unpinned blob must be deleted");

        let reloaded = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);
        assert_eq!(reloaded.list().len(), 2);

        // clear_with_options(true) wipes pinned + unpinned and removes pinned blobs.
        svc.clear_with_options(true).expect("clear all");
        assert!(svc.list().is_empty());
        assert!(
            !p_img_path.exists(),
            "clear_with_options(true) removes blob"
        );

        let reloaded_empty = ClipboardHistoryService::offline(paths, DEFAULT_MAX_ENTRIES);
        assert!(reloaded_empty.list().is_empty());
    }

    #[test]
    fn extracts_image_metadata_handles_corrupt_inputs_and_backfills_legacy_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
        let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

        let cases = [
            ("image/png", image::ImageFormat::Png, 13, 7),
            ("image/jpeg", image::ImageFormat::Jpeg, 16, 8),
            ("image/gif", image::ImageFormat::Gif, 9, 5),
            ("image/bmp", image::ImageFormat::Bmp, 11, 4),
            ("image/webp", image::ImageFormat::WebP, 6, 10),
        ];
        for (mime, fmt, w, h) in cases {
            let bytes = encode_test_image(w, h, fmt);
            let entry = svc
                .record_image(mime, &bytes, &[mime])
                .expect("record image")
                .expect("recorded");
            assert_eq!(entry.width, Some(w), "width mismatch for {mime}");
            assert_eq!(entry.height, Some(h), "height mismatch for {mime}");
            assert_eq!(
                entry.size_bytes,
                Some(bytes.len() as u64),
                "size_bytes mismatch for {mime}"
            );
        }

        // Corrupt & truncated payloads record size_bytes safely without panicking or bogus dims.
        let truncated_png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
        let corrupt = svc
            .record_image("image/png", &truncated_png, &["image/png"])
            .expect("truncated png")
            .expect("recorded");
        assert_eq!(corrupt.width, None);
        assert_eq!(corrupt.height, None);
        assert_eq!(corrupt.size_bytes, Some(truncated_png.len() as u64));

        // Password-manager hint still strictly suppresses real image payloads.
        let secret_png = encode_test_image(4, 4, image::ImageFormat::Png);
        let redacted = svc
            .record_image(
                "image/png",
                &secret_png,
                &["image/png", PASSWORD_MANAGER_HINT_MIME],
            )
            .expect("redacted image");
        assert!(redacted.is_none());

        // normalize_json_entry rejects zero dimensions/size cleanly.
        let parsed = parse_history_json(
            r#"[
                {"type":"image","path":"/tmp/zero.png","mime":"image/png","width":0,"height":0,"size_bytes":0,"pinned":true},
                {"type":"image","path":"/tmp/valid.png","mime":"image/png","width":640,"height":480,"size_bytes":12345}
            ]"#,
        );
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].pinned);
        assert_eq!(parsed[0].width, None);
        assert_eq!(parsed[0].height, None);
        assert_eq!(parsed[0].size_bytes, None);
        assert!(!parsed[1].pinned);
        assert_eq!(parsed[1].width, Some(640));
        assert_eq!(parsed[1].height, Some(480));
        assert_eq!(parsed[1].size_bytes, Some(12345));

        // Backfilling legacy disk-backed image entry missing width/height/size_bytes on load.
        let legacy_dir = tempfile::tempdir().expect("legacy tempdir");
        let legacy_paths = ClipboardHistoryPaths::from_root(legacy_dir.path().to_path_buf());
        fs::create_dir_all(&legacy_paths.image_dir).expect("mkdir image_dir");
        let legacy_png = encode_test_image(21, 15, image::ImageFormat::Png);
        let legacy_img_path = legacy_paths.image_dir.join("legacy.png");
        fs::write(&legacy_img_path, &legacy_png).expect("write legacy png");
        let legacy_json = serde_json::json!([{
            "type": "image",
            "path": legacy_img_path.to_string_lossy(),
            "mime": "image/png"
        }]);
        fs::write(
            &legacy_paths.history_file,
            serde_json::to_string_pretty(&legacy_json).expect("serialize legacy"),
        )
        .expect("write legacy json");
        let loaded = ClipboardHistoryService::offline(legacy_paths, DEFAULT_MAX_ENTRIES);
        let list = loaded.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].width, Some(21));
        assert_eq!(list[0].height, Some(15));
        assert_eq!(list[0].size_bytes, Some(legacy_png.len() as u64));
    }

    #[test]
    fn copy_text_supports_in_memory_offline_live_env_and_bounded_timeout() {
        // 1. In-memory offline mode records non-empty text without spawning external `wl-copy`.
        let mem = ClipboardHistoryService::in_memory(DEFAULT_MAX_ENTRIES);
        mem.copy_text("   ", Some("wayland-99"))
            .expect("whitespace copy succeeds without recording");
        assert!(mem.list().is_empty());

        mem.copy_text("42", Some("wayland-99"))
            .expect("in-memory copy_text succeeds offline");
        let list = mem.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text.as_deref(), Some("42"));

        // 2. Live/disk-backed service records history and passes stdin + WAYLAND_DISPLAY cleanly
        //    while stripping WAYLAND_SOCKET.
        let dir = tempfile::tempdir().expect("tempdir");
        let capture_path = dir.path().join("captured.txt");
        let ok_script = dir.path().join("mock-wl-copy.sh");
        fs::write(
            &ok_script,
            format!(
                "#!/bin/sh\nprintf '%s|%s|' \"$WAYLAND_DISPLAY\" \"${{WAYLAND_SOCKET:-unset}}\" > '{}'\ncat >> '{}'\n",
                capture_path.display(),
                capture_path.display()
            ),
        )
        .expect("write mock wl-copy");
        fs::set_permissions(&ok_script, Permissions::from_mode(0o700)).expect("chmod mock");

        let svc = ClipboardHistoryService::offline_with_programs(
            ClipboardHistoryPaths::from_root(dir.path().join("state")),
            DEFAULT_MAX_ENTRIES,
            ok_script.to_string_lossy().into_owned(),
            "wl-paste",
        );
        svc.copy_text("3.14159", Some("wayland-test-7"))
            .expect("mock wl-copy succeeds");
        assert_eq!(
            fs::read_to_string(&capture_path).expect("read captured output"),
            "wayland-test-7|unset|3.14159"
        );
        let persisted_list = svc.list();
        assert_eq!(persisted_list.len(), 1);
        assert_eq!(persisted_list[0].text.as_deref(), Some("3.14159"));

        // 3. Hanging `wl-copy` stub is killed and reaped when the bounded timeout expires.
        let hang_script = dir.path().join("hang-wl-copy.sh");
        fs::write(&hang_script, "#!/bin/sh\nexec sleep 30\n").expect("write hanging stub");
        fs::set_permissions(&hang_script, Permissions::from_mode(0o700)).expect("chmod hang");

        let hang_svc = ClipboardHistoryService::offline_with_programs(
            ClipboardHistoryPaths::from_root(dir.path().join("state-hang")),
            DEFAULT_MAX_ENTRIES,
            hang_script.to_string_lossy().into_owned(),
            "wl-paste",
        );
        let started = Instant::now();
        let err = hang_svc
            .copy_text_with_timeout("99", Some("wayland-hang"), Duration::from_millis(120))
            .expect_err("hanging wl-copy must fail with bounded timeout");
        let elapsed = started.elapsed();
        assert!(
            matches!(err, ServiceError::Watch(ref msg) if msg.contains("timed out")),
            "expected timeout Watch error, got: {err}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "bounded timeout must return promptly, elapsed={elapsed:?}"
        );
        // History entry was still recorded immediately before external wl-copy timed out.
        assert_eq!(hang_svc.list().len(), 1);
        assert_eq!(hang_svc.list()[0].text.as_deref(), Some("99"));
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
