// SPDX-License-Identifier: MIT

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{kylver_state_dir, write_file_atomic_private};

pub const LAUNCHER_HISTORY_VERSION: u32 = 1;
pub const LAUNCHER_HISTORY_MAX_ENTRIES: usize = 1_000;
pub const LAUNCHER_HISTORY_MAX_TOTAL_RANK: f64 = 10_000.0;
const AGING_TARGET_RATIO: f64 = 0.9;
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

#[must_use]
pub fn default_launcher_history_path() -> Option<PathBuf> {
    kylver_state_dir().map(|dir| dir.join("launcher-history.json"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LauncherHistoryEntry {
    pub desktop_id: String,
    pub rank: f64,
    pub last_accessed: u64,
}

impl PartialEq for LauncherHistoryEntry {
    fn eq(&self, other: &Self) -> bool {
        self.desktop_id == other.desktop_id
            && self.rank.to_bits() == other.rank.to_bits()
            && self.last_accessed == other.last_accessed
    }
}

impl Eq for LauncherHistoryEntry {}

#[derive(Serialize, Deserialize)]
struct StoredHistory {
    version: u32,
    entries: Vec<LauncherHistoryEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LauncherHistoryData {
    entries: Vec<LauncherHistoryEntry>,
}

#[must_use]
pub fn frecency_boost(rank: f64, last_accessed: u64, now: u64) -> f64 {
    if !rank.is_finite() || rank <= 0.0 {
        return 0.0;
    }
    let hours = now.saturating_sub(last_accessed) as f64 / 3600.0;
    let freq = (1.6 * (1.0 + rank).log2()).min(9.0);
    let short = 10.0 * 2.0_f64.powf(-hours / 2.0);
    let long = 3.0 * 2.0_f64.powf(-hours / 72.0);
    freq + short + long
}

fn valid_desktop_id(raw: &str) -> bool {
    !raw.is_empty() && !raw.chars().any(char::is_control)
}

fn normalize_desktop_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    valid_desktop_id(trimmed).then(|| trimmed.to_owned())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn age_entries(entries: &mut Vec<LauncherHistoryEntry>) {
    let total_rank: f64 = entries.iter().map(|entry| entry.rank).sum();
    if !total_rank.is_finite() || total_rank <= LAUNCHER_HISTORY_MAX_TOTAL_RANK {
        return;
    }
    let factor = AGING_TARGET_RATIO * LAUNCHER_HISTORY_MAX_TOTAL_RANK / total_rank;
    for entry in entries.iter_mut() {
        entry.rank *= factor;
    }
    entries.retain(|entry| entry.rank >= 1.0 && entry.rank.is_finite());
}

fn prune_entries(entries: &mut Vec<LauncherHistoryEntry>, now: u64) {
    if entries.len() <= LAUNCHER_HISTORY_MAX_ENTRIES {
        return;
    }
    entries.sort_unstable_by(|left, right| {
        let right_score = frecency_boost(right.rank, right.last_accessed, now);
        let left_score = frecency_boost(left.rank, left.last_accessed, now);
        right_score
            .total_cmp(&left_score)
            .then_with(|| right.last_accessed.cmp(&left.last_accessed))
            .then_with(|| left.desktop_id.cmp(&right.desktop_id))
    });
    entries.truncate(LAUNCHER_HISTORY_MAX_ENTRIES);
}

impl LauncherHistoryData {
    #[must_use]
    pub fn from_json_bytes(contents: &[u8], now: u64) -> Self {
        let Ok(stored) = serde_json::from_slice::<StoredHistory>(contents) else {
            return Self::default();
        };
        if stored.version != LAUNCHER_HISTORY_VERSION {
            return Self::default();
        }
        let mut by_id: HashMap<String, usize> = HashMap::new();
        let mut entries: Vec<LauncherHistoryEntry> = Vec::new();
        for raw in stored.entries {
            if !raw.rank.is_finite() || raw.rank <= 0.0 {
                continue;
            }
            let Some(id) = normalize_desktop_id(&raw.desktop_id) else {
                continue;
            };
            if let Some(&idx) = by_id.get(&id) {
                let existing = &mut entries[idx];
                existing.rank += raw.rank;
                existing.last_accessed = existing.last_accessed.max(raw.last_accessed);
            } else {
                by_id.insert(id.clone(), entries.len());
                entries.push(LauncherHistoryEntry {
                    desktop_id: id,
                    rank: raw.rank,
                    last_accessed: raw.last_accessed,
                });
            }
        }
        age_entries(&mut entries);
        prune_entries(&mut entries, now);
        Self { entries }
    }

    /// Serializes history state into the versioned JSON payload.
    ///
    /// # Errors
    /// Returns [`io::Error`] if JSON serialization fails.
    pub fn to_json_bytes(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec(&StoredHistory {
            version: LAUNCHER_HISTORY_VERSION,
            entries: self.entries.clone(),
        })
        .map_err(io::Error::other)
    }

    #[must_use]
    pub fn entries(&self) -> &[LauncherHistoryEntry] {
        &self.entries
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn entry(&self, desktop_id: &str) -> Option<&LauncherHistoryEntry> {
        self.entries
            .iter()
            .find(|entry| entry.desktop_id == desktop_id)
    }

    #[must_use]
    pub fn last_accessed(&self, desktop_id: &str) -> Option<u64> {
        self.entry(desktop_id).map(|entry| entry.last_accessed)
    }

    #[must_use]
    pub fn boost_for(&self, desktop_id: &str, now: u64) -> f64 {
        self.entry(desktop_id).map_or(0.0, |entry| {
            frecency_boost(entry.rank, entry.last_accessed, now)
        })
    }

    pub fn record_at(&mut self, desktop_id: &str, now: u64) -> bool {
        let Some(id) = normalize_desktop_id(desktop_id) else {
            return false;
        };
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.desktop_id == id) {
            existing.rank += 1.0;
            existing.last_accessed = now;
        } else {
            self.entries.push(LauncherHistoryEntry {
                desktop_id: id,
                rank: 1.0,
                last_accessed: now,
            });
        }
        age_entries(&mut self.entries);
        prune_entries(&mut self.entries, now);
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

type ProduceFn = Box<dyn FnOnce() -> io::Result<Vec<u8>> + Send>;

struct PendingSave {
    path: PathBuf,
    generation: u64,
    produce: ProduceFn,
}

enum WriterTask {
    Save(PendingSave),
    #[cfg(test)]
    Barrier(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>),
}

#[derive(Default)]
struct WriterQueue {
    tasks: VecDeque<WriterTask>,
    running: bool,
    generations: HashMap<PathBuf, u64>,
}

impl WriterQueue {
    fn current_generation(&self, path: &Path) -> u64 {
        self.generations.get(path).copied().unwrap_or(0)
    }

    fn bump_generation(&mut self, path: &Path) -> u64 {
        let entry = self.generations.entry(path.to_path_buf()).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }

    fn drop_pending_for(&mut self, path: &Path) {
        self.tasks.retain(|task| match task {
            WriterTask::Save(save) => save.path != path,
            #[cfg(test)]
            WriterTask::Barrier(..) => true,
        });
    }

    fn replace_pending(&mut self, next: PendingSave) {
        for task in self.tasks.iter_mut().rev() {
            match task {
                WriterTask::Save(existing) if existing.path == next.path => {
                    *existing = next;
                    return;
                }
                WriterTask::Save(_) => {}
                #[cfg(test)]
                WriterTask::Barrier(..) => break,
            }
        }
        self.tasks.push_back(WriterTask::Save(next));
    }
}

struct HistoryWriter {
    queue: Mutex<WriterQueue>,
    wake: Condvar,
    idle: Condvar,
    write_guards: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

impl HistoryWriter {
    fn start() -> &'static Self {
        let writer: &'static Self = Box::leak(Box::new(Self {
            queue: Mutex::default(),
            wake: Condvar::new(),
            idle: Condvar::new(),
            write_guards: Mutex::default(),
        }));
        std::thread::Builder::new()
            .name("launcher-history-writer".to_owned())
            .spawn(move || writer.run())
            .expect("spawn launcher history writer");
        writer
    }

    fn lock_queue(&self) -> MutexGuard<'_, WriterQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn path_guard(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut map = self
            .write_guards
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(path.to_path_buf())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn run(&self) {
        let mut queue = self.lock_queue();
        loop {
            let Some(task) = queue.tasks.pop_front() else {
                self.idle.notify_all();
                queue = self
                    .wake
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            queue.running = true;
            drop(queue);
            match task {
                WriterTask::Save(save) => self.execute_save(save),
                #[cfg(test)]
                WriterTask::Barrier(started, release) => {
                    let _ = started.send(());
                    let _ = release.recv();
                }
            }
            queue = self.lock_queue();
            queue.running = false;
        }
    }

    fn execute_save(&self, save: PendingSave) {
        let guard = self.path_guard(&save.path);
        let _path_lock = guard.lock().unwrap_or_else(PoisonError::into_inner);
        let current_gen = self.lock_queue().current_generation(&save.path);
        if save.generation != current_gen {
            return;
        }
        let bytes = match (save.produce)() {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    path = %save.path.display(),
                    "failed to serialize launcher history"
                );
                return;
            }
        };
        if self.lock_queue().current_generation(&save.path) != save.generation {
            return;
        }
        if let Err(err) = write_file_atomic_private(&save.path, &bytes) {
            tracing::warn!(
                error = %err,
                path = %save.path.display(),
                "failed to persist launcher history"
            );
        }
    }

    fn enqueue(&self, path: PathBuf, produce: ProduceFn) {
        let mut queue = self.lock_queue();
        let generation = queue.current_generation(&path);
        queue.replace_pending(PendingSave {
            path,
            generation,
            produce,
        });
        drop(queue);
        self.wake.notify_one();
    }

    fn enqueue_clear(&self, path: PathBuf, empty_bytes: Vec<u8>) {
        let mut queue = self.lock_queue();
        let generation = queue.bump_generation(&path);
        queue.drop_pending_for(&path);
        queue.tasks.push_back(WriterTask::Save(PendingSave {
            path,
            generation,
            produce: Box::new(move || Ok(empty_bytes)),
        }));
        drop(queue);
        self.wake.notify_one();
    }

    fn flush(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut queue = self.lock_queue();
        while queue.running || !queue.tasks.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            queue = self
                .idle
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    #[cfg(test)]
    fn hold(&self) -> HeldWriter {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let mut queue = self.lock_queue();
        queue
            .tasks
            .push_back(WriterTask::Barrier(started_tx, release_rx));
        drop(queue);
        self.wake.notify_one();
        let _ = started_rx.recv();
        HeldWriter(release_tx)
    }
}

#[cfg(test)]
struct HeldWriter(
    #[expect(dead_code, reason = "dropping releases the writer")] std::sync::mpsc::Sender<()>,
);

fn shared_writer() -> &'static HistoryWriter {
    static WRITER: OnceLock<&'static HistoryWriter> = OnceLock::new();
    WRITER.get_or_init(HistoryWriter::start)
}

#[derive(Clone, Debug)]
pub struct LauncherHistoryStore {
    path: Option<PathBuf>,
    data: Arc<RwLock<LauncherHistoryData>>,
}

impl Default for LauncherHistoryStore {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PartialEq for LauncherHistoryStore {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.snapshot() == other.snapshot()
    }
}

impl Eq for LauncherHistoryStore {}

impl LauncherHistoryStore {
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: Arc::new(RwLock::new(LauncherHistoryData::default())),
        }
    }

    #[must_use]
    pub fn open(path: PathBuf) -> Self {
        Self::open_at(path, unix_now())
    }

    #[must_use]
    pub fn open_at(path: PathBuf, now: u64) -> Self {
        let data = match fs::read(&path) {
            Ok(bytes) => LauncherHistoryData::from_json_bytes(&bytes, now),
            Err(err) if err.kind() == io::ErrorKind::NotFound => LauncherHistoryData::default(),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    path = %path.display(),
                    "launcher history could not be read; starting empty"
                );
                LauncherHistoryData::default()
            }
        };
        Self {
            path: Some(path),
            data: Arc::new(RwLock::new(data)),
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn snapshot(&self) -> LauncherHistoryData {
        self.data
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn boost_for(&self, desktop_id: &str, now: u64) -> f64 {
        self.data
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .boost_for(desktop_id, now)
    }

    #[must_use]
    pub fn last_accessed(&self, desktop_id: &str) -> Option<u64> {
        self.data
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .last_accessed(desktop_id)
    }

    pub fn record(&self, desktop_id: &str) -> bool {
        self.record_at(desktop_id, unix_now())
    }

    pub fn record_at(&self, desktop_id: &str, now: u64) -> bool {
        let snapshot = {
            let mut guard = self.data.write().unwrap_or_else(PoisonError::into_inner);
            if !guard.record_at(desktop_id, now) {
                return false;
            }
            guard.clone()
        };
        if let Some(path) = self.path.clone() {
            shared_writer().enqueue(path, Box::new(move || snapshot.to_json_bytes()));
        }
        true
    }

    pub fn clear(&self) {
        self.data
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        if let Some(path) = self.path.clone() {
            let empty_bytes = LauncherHistoryData::default()
                .to_json_bytes()
                .unwrap_or_else(|_| b"{\"version\":1,\"entries\":[]}".to_vec());
            shared_writer().enqueue_clear(path, empty_bytes);
        }
    }

    #[must_use]
    pub fn flush(&self, timeout: Duration) -> bool {
        shared_writer().flush(timeout)
    }

    #[must_use]
    pub fn flush_default(&self) -> bool {
        self.flush(FLUSH_TIMEOUT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_versioned_json_and_recovers_from_invalid_state() {
        let now = 1_798_243_200;
        let mut data = LauncherHistoryData::default();
        assert!(data.record_at("foot", now));
        assert!(data.record_at("foot", now + 60));
        assert!(data.record_at("foot", now + 120));
        let bytes = data.to_json_bytes().expect("serialize");
        let parsed = LauncherHistoryData::from_json_bytes(&bytes, now + 120);
        assert_eq!(parsed.entries().len(), 1);
        assert_eq!(parsed.entries()[0].desktop_id, "foot");
        assert!((parsed.entries()[0].rank - 3.0).abs() < f64::EPSILON);
        assert_eq!(parsed.entries()[0].last_accessed, now + 120);

        assert!(LauncherHistoryData::from_json_bytes(b"not json", now).is_empty());
        assert!(
            LauncherHistoryData::from_json_bytes(br#"{"version":2,"entries":[]}"#, now).is_empty()
        );
    }

    #[test]
    fn merges_duplicates_skips_invalid_entries_and_clamps_future_timestamps() {
        let now = 1_000_000;
        let payload = br#"{
            "version": 1,
            "entries": [
                {"desktop_id": "foot", "rank": 2.0, "last_accessed": 900000},
                {"desktop_id": "foot", "rank": 3.5, "last_accessed": 950000},
                {"desktop_id": "", "rank": 5.0, "last_accessed": 950000},
                {"desktop_id": "bad\nctrl", "rank": 5.0, "last_accessed": 950000},
                {"desktop_id": "zero", "rank": 0.0, "last_accessed": 950000},
                {"desktop_id": "neg", "rank": -1.0, "last_accessed": 950000}
            ]
        }"#;
        let parsed = LauncherHistoryData::from_json_bytes(payload, now);
        assert_eq!(parsed.entries().len(), 1);
        assert_eq!(parsed.entries()[0].desktop_id, "foot");
        assert!((parsed.entries()[0].rank - 5.5).abs() < f64::EPSILON);
        assert_eq!(parsed.entries()[0].last_accessed, 950_000);

        let future = frecency_boost(1.0, now + 99_999, now);
        let current = frecency_boost(1.0, now, now);
        assert!((future - current).abs() < 1e-12);
    }

    #[test]
    fn ages_above_10000_and_prunes_at_1001_entries() {
        let now = 2_000_000;
        let big = serde_json::json!({
            "version": 1,
            "entries": [
                {"desktop_id": "heavy", "rank": 9_999.0, "last_accessed": now},
                {"desktop_id": "tiny", "rank": 1.0, "last_accessed": now},
                {"desktop_id": "push", "rank": 1.0, "last_accessed": now},
            ]
        });
        let data = LauncherHistoryData::from_json_bytes(
            serde_json::to_string(&big).expect("json").as_bytes(),
            now,
        );
        assert!(data.entry("tiny").is_none());
        assert!(data.entry("push").is_none());
        let heavy_rank = data.entry("heavy").expect("heavy retained").rank;
        assert!((heavy_rank - 8_998.2).abs() < 0.5);

        let mut many = LauncherHistoryData::default();
        for i in 0..1_001 {
            many.record_at(&format!("app-{i:04}"), now + i as u64);
        }
        assert_eq!(many.len(), LAUNCHER_HISTORY_MAX_ENTRIES);
        assert!(many.entry("app-0000").is_none());
        assert!(many.entry("app-1000").is_some());
    }

    #[test]
    fn rapid_activations_flush_and_clear_invalidates_pending_save() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("launcher-history.json");
        let store = LauncherHistoryStore::open(path.clone());

        let held = shared_writer().hold();
        for i in 0..10 {
            assert!(store.record_at("foot", 1_000 + i));
        }
        store.clear();
        drop(held);
        assert!(store.flush(Duration::from_secs(5)));

        let reloaded = LauncherHistoryStore::open(path.clone());
        assert!(reloaded.snapshot().is_empty());

        for i in 0..5 {
            assert!(store.record_at("ghostty", 2_000 + i));
        }
        assert!(store.flush(Duration::from_secs(5)));

        let after_restart = LauncherHistoryStore::open(path);
        let entry = after_restart
            .snapshot()
            .entry("ghostty")
            .cloned()
            .expect("ghostty persisted");
        assert!((entry.rank - 5.0).abs() < f64::EPSILON);
        assert_eq!(entry.last_accessed, 2_004);
    }

    #[test]
    fn frecency_decay_moves_recent_above_stale_then_decays_back() {
        let t0 = 10_000_000;
        let stale_ts = t0 - 30 * 24 * 3600;
        let stale_now = frecency_boost(10.0, stale_ts, t0);
        let fresh_now = frecency_boost(1.0, t0, t0);
        assert!(fresh_now > stale_now);

        let t1 = t0 + 24 * 3600;
        let stale_later = frecency_boost(10.0, stale_ts, t1);
        let fresh_later = frecency_boost(1.0, t0, t1);
        assert!(stale_later > fresh_later);
    }
}
