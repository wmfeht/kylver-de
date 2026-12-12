//! Data-control Wayland protocols (`ext-data-control-v1` and `zwlr_data_control_v1`),
//! bounded compositor-side clipboard persistence with strict `x-kde-passwordManagerHint`
//! zero-secret-leakage enforcement, and direct compositor clipboard publication.
//!
//! ## Architecture
//! - Registers both Smithay `0.7.0` data-control globals (`ext_data_control_manager_v1` and
//!   `zwlr_data_control_manager_v1`) with primary-selection support and the fail-closed sandbox
//!   visibility filter `!client_is_sandboxed(client)`.
//! - Maintains a bounded in-memory [`ClipboardPersistenceStore`] (`<= 16 MiB` total, `<= 8 MiB`
//!   per MIME, `<= 8` prioritized MIMEs, `250 ms` snapshot deadline) that eagerly snapshots
//!   non-sensitive client selections on a single bounded background worker thread using
//!   non-blocking `FD_CLOEXEC` pipes.
//! - Whenever a selection advertises [`PASSWORD_MANAGER_HINT_MIME`] (`x-kde-passwordManagerHint`,
//!   matched case-insensitively), the store immediately bumps its generation, cancels any
//!   in-flight snapshot, zeroes and clears all cached bytes, never reads from the source, and
//!   never persists or re-publishes the selection on client disconnect.
//! - Distinguishes **client disconnect** (seamlessly promotes the cached snapshot via
//!   `set_data_device_selection(..., SelectionOrigin::CompositorPersisted(gen))` and bridges to
//!   `X11Wm` if active) from **explicit `set_selection(None)`** by a live client (never
//!   resurrects an explicitly cleared clipboard).
//! - Serves `SelectionHandler::send_selection` for [`SelectionOrigin::CompositorPersisted`] via a
//!   bounded non-blocking writer pool with timeout so a stalled paste consumer can never block the
//!   compositor render loop.
//! - Enforces lock-screen isolation: while `core.is_locked()` is `true`, selections are suspended,
//!   locked-time `set_selection` attempts are immediately cleared, `send_selection` transmits zero
//!   bytes, and non-sensitive pre-lock snapshots are restored only after unlock.

use std::{
    collections::{HashMap, HashSet},
    os::fd::OwnedFd,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, compiler_fence},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use smithay::{
    delegate_data_control, delegate_ext_data_control,
    reexports::rustix::{
        event::{PollFd, PollFlags, Timespec, poll as rustix_poll},
        fs::{OFlags, fcntl_getfl, fcntl_setfl},
        io::{Errno, read as rustix_read, write as rustix_write},
        pipe::{PipeFlags, pipe_with},
    },
    wayland::selection::{
        SelectionSource, SelectionTarget,
        data_device::{
            SelectionRequestError, clear_data_device_selection,
            current_data_device_selection_userdata, request_data_device_client_selection,
            set_data_device_selection,
        },
        ext_data_control::{
            DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
        },
        primary_selection::clear_primary_selection,
        wlr_data_control::{
            DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
        },
    },
};
use tracing::{debug, warn};

use crate::state::{KylverState, SelectionOrigin};

/// Freedesktop / KDE password-manager hint MIME type that strictly suppresses compositor
/// clipboard snapshotting, caching, and disconnect persistence.
pub const PASSWORD_MANAGER_HINT_MIME: &str = "x-kde-passwordManagerHint";

/// Maximum total byte budget across all MIME variants retained in [`ClipboardPersistenceStore`]
/// (`16 MiB`).
pub const MAX_PERSISTED_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024;

/// Maximum byte budget for any single snapshotted MIME variant (`8 MiB`).
pub const MAX_PERSISTED_MIME_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of MIME variants snapshotted or published per clipboard selection (`8`).
pub const MAX_PERSISTED_MIMES: usize = 8;

/// Maximum duration allowed for an eager clipboard snapshot job before timing out stalled
/// clipboard owners (`250 ms`).
pub const CLIPBOARD_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(250);

/// Maximum duration allowed for a non-blocking paste writer thread to drain into a consumer pipe
/// before timing out (`1000 ms`).
pub const CLIPBOARD_WRITE_TIMEOUT: Duration = Duration::from_millis(1000);

/// Maximum number of concurrent background paste-writer threads serving
/// [`SelectionOrigin::CompositorPersisted`] transfers.
const MAX_CONCURRENT_PASTE_WRITERS: usize = 8;

/// Poll slice used inside the single snapshot worker thread so generation cancellation and
/// compositor shutdown wake promptly.
const SNAPSHOT_POLL_SLICE: Duration = Duration::from_millis(10);

/// Maximum bytes drained when disposing of a live-client liveness-probe pipe.
const PROBE_DRAIN_MAX_BYTES: usize = 64 * 1024;

/// Timeout for draining a live-client liveness-probe pipe.
const PROBE_DRAIN_TIMEOUT: Duration = Duration::from_millis(100);

/// Sentinel MIME type that can never match a real Wayland MIME offer; used to probe whether
/// Smithay's `SeatData` clipboard selection is `None` with zero client wire traffic.
const SENTINEL_PROBE_MIME: &str = "\0__kylver_selection_probe__";

/// Prioritized text and image MIME types aligned with `kylver-services::clipboard_history` and
/// RuneShell.
const PRIORITIZED_MIMES: &[&str] = &[
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "text/html",
    "text/uri-list",
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
    "image/tiff",
];

/// X11/internal meta-targets that carry no pasteable payload and should not consume MIME budget.
const IGNORED_META_MIMES: &[&str] = &[
    "TARGETS",
    "MULTIPLE",
    "TIMESTAMP",
    "SAVE_TARGETS",
    "DELETE",
    "ATOM",
    "INSERT_SELECTION",
    "INSERT_PROPERTY",
];

/// Monotonic counter incremented whenever any Wayland client disconnects
/// (`ClientState::disconnected`), waking clipboard persistence liveness checks without locks.
static DISCONNECTED_CLIENT_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Records that a Wayland client disconnected so [`KylverState::poll_clipboard_persistence`]
/// checks whether the active client clipboard selection owner died.
pub(crate) fn note_wayland_client_disconnected() {
    DISCONNECTED_CLIENT_EPOCH.fetch_add(1, Ordering::Release);
}

/// Returns the current global Wayland client disconnect epoch.
#[must_use]
pub(crate) fn current_disconnect_epoch() -> u64 {
    DISCONNECTED_CLIENT_EPOCH.load(Ordering::Acquire)
}

/// Returns `true` when any offered MIME type matches [`PASSWORD_MANAGER_HINT_MIME`]
/// (`x-kde-passwordManagerHint`), matched case-insensitively after trimming whitespace and
/// stripping any optional MIME parameters (e.g. `;charset=...`).
#[must_use]
pub fn offers_sensitive_mime<S: AsRef<str>>(mime_types: &[S]) -> bool {
    mime_types.iter().any(|mime| {
        let trimmed = mime.as_ref().trim();
        let base = trimmed.split(';').next().map_or(trimmed, str::trim);
        trimmed.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
            || base.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
    })
}

/// Selects and orders up to [`MAX_PERSISTED_MIMES`] non-internal MIME types from `offered`,
/// preferring text and image MIME types aligned with `kylver-services::clipboard_history`.
#[must_use]
pub fn prioritize_clipboard_mimes<S: AsRef<str>>(offered: &[S]) -> Vec<String> {
    if offers_sensitive_mime(offered) {
        return Vec::new();
    }

    let mut chosen = Vec::with_capacity(MAX_PERSISTED_MIMES);
    let mut seen: HashSet<&str> = HashSet::new();

    for &preferred in PRIORITIZED_MIMES {
        if chosen.len() >= MAX_PERSISTED_MIMES {
            return chosen;
        }
        if let Some(found) = offered.iter().map(AsRef::as_ref).find(|m| *m == preferred)
            && seen.insert(found)
        {
            chosen.push(found.to_owned());
        }
    }

    for mime in offered.iter().map(AsRef::as_ref) {
        if chosen.len() >= MAX_PERSISTED_MIMES {
            break;
        }
        let trimmed = mime.trim();
        if trimmed.is_empty() || IGNORED_META_MIMES.contains(&trimmed) || !seen.insert(mime) {
            continue;
        }
        chosen.push(mime.to_owned());
    }

    chosen
}

/// Overwrites `buf` with zeroes and issues a compiler memory fence so dead-store elimination cannot
/// elide secret scrubbing.
pub(crate) fn zero_bytes(buf: &mut [u8]) {
    buf.fill(0);
    compiler_fence(Ordering::SeqCst);
}

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(duration.subsec_nanos()),
    }
}

/// Outcome of a bounded non-blocking write to a clipboard consumer pipe fd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardWriteOutcome {
    /// All payload bytes were written and the write end was closed cleanly.
    Completed {
        /// Total bytes written to the consumer pipe.
        bytes_written: usize,
    },
    /// Consumer closed the read end (`EPIPE` / `POLLERR` / `POLLHUP`) before completion.
    BrokenPipe,
    /// Consumer failed to drain the pipe before the write deadline expired.
    TimedOut,
    /// Another OS I/O error occurred while writing to the consumer pipe.
    IoError,
}

/// Writes `data` to `fd` using non-blocking I/O (`O_NONBLOCK`) and `poll(2)` up to `timeout`,
/// guaranteeing a stalled or broken paste consumer never blocks indefinitely.
#[must_use]
pub fn write_fd_nonblocking_bounded(
    data: &[u8],
    fd: OwnedFd,
    timeout: Duration,
) -> ClipboardWriteOutcome {
    if let Ok(flags) = fcntl_getfl(&fd) {
        let _ = fcntl_setfl(&fd, flags | OFlags::NONBLOCK);
    }

    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    let mut offset = 0usize;

    while offset < data.len() {
        match rustix_write(&fd, &data[offset..]) {
            Ok(0) => return ClipboardWriteOutcome::BrokenPipe,
            Ok(written) => offset = offset.saturating_add(written),
            Err(Errno::INTR) => continue,
            Err(Errno::PIPE) => return ClipboardWriteOutcome::BrokenPipe,
            Err(Errno::AGAIN) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return ClipboardWriteOutcome::TimedOut;
                }
                let ts = duration_to_timespec(remaining);
                let mut poll_fds = [PollFd::new(&fd, PollFlags::OUT)];
                match rustix_poll(&mut poll_fds, Some(&ts)) {
                    Ok(0) => return ClipboardWriteOutcome::TimedOut,
                    Ok(_) => {
                        let revents = poll_fds[0].revents();
                        if revents.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
                            && !revents.contains(PollFlags::OUT)
                        {
                            return ClipboardWriteOutcome::BrokenPipe;
                        }
                    }
                    Err(Errno::INTR) => continue,
                    Err(_) => return ClipboardWriteOutcome::IoError,
                }
            }
            Err(_) => return ClipboardWriteOutcome::IoError,
        }
    }

    ClipboardWriteOutcome::Completed {
        bytes_written: offset,
    }
}

/// Bounded RAII guard decrementing an active-writer counter when a paste-writer thread finishes.
struct WriterSlotGuard {
    active_writers: Arc<AtomicUsize>,
}

impl Drop for WriterSlotGuard {
    fn drop(&mut self) {
        self.active_writers.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Work item dispatched to the single background snapshot worker thread.
enum SnapshotWorkerJob {
    /// Stream up to [`MAX_PERSISTED_MIMES`] client clipboard pipes concurrently until EOF or
    /// [`CLIPBOARD_SNAPSHOT_TIMEOUT`].
    Capture {
        generation: u64,
        pipes: Vec<(String, OwnedFd)>,
        timeout: Duration,
        max_mime_bytes: usize,
        max_total_bytes: usize,
    },
    /// Best-effort bounded drain of a live-client liveness-probe pipe so the owning client's
    /// `write(2)` finishes cleanly without `EPIPE`.
    DrainProbe(OwnedFd),
}

/// Completed eager snapshot delivered from the background worker back to [`ClipboardPersistenceStore`].
struct CompletedSnapshot {
    generation: u64,
    payloads: Vec<(String, Vec<u8>)>,
}

/// Active ownership state tracked by [`ClipboardPersistenceStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveClipboardOwner {
    /// Clipboard is empty or was explicitly cleared by a live client (`set_selection(None)`).
    None,
    /// Clipboard is currently owned by a live Wayland client (non-sensitive).
    ClientLive {
        generation: u64,
        offered_mimes: Vec<String>,
        snapshot_in_flight: bool,
    },
    /// Clipboard is currently owned by a Wayland client advertising `x-kde-passwordManagerHint`.
    ClientSensitive { generation: u64 },
    /// Clipboard is currently served directly by [`ClipboardPersistenceStore`] via
    /// [`SelectionOrigin::CompositorPersisted`].
    CompositorPersisted { generation: u64 },
    /// Clipboard was taken over by an external bridge (e.g. XWayland).
    External,
}

/// Pending snapshot request queued during `SelectionHandler::new_selection` and started in
/// `KylverState::poll_clipboard_persistence` once Smithay has installed the new selection into
/// `SeatData`.
#[derive(Debug, Clone)]
struct PendingSnapshotRequest {
    generation: u64,
    mimes: Vec<String>,
}

/// Bounded, race-free, secret-safe compositor-side clipboard persistence store.
///
/// Preserves copied clipboard payloads in memory after the owning Wayland client disconnects
/// (capped at [`MAX_PERSISTED_CLIPBOARD_BYTES`] total / [`MAX_PERSISTED_MIME_BYTES`] per MIME /
/// [`MAX_PERSISTED_MIMES`] variants), while strictly never reading, caching, or re-publishing any
/// selection advertising [`PASSWORD_MANAGER_HINT_MIME`].
pub struct ClipboardPersistenceStore {
    generation: u64,
    active_generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    active_owner: ActiveClipboardOwner,
    active_source_sensitive: bool,
    cached_generation: Option<u64>,
    cached_mimes: Vec<String>,
    cached_payloads: HashMap<String, Vec<u8>>,
    cached_total_bytes: usize,
    pending_snapshot: Option<PendingSnapshotRequest>,
    pending_promotion_generation: Option<u64>,
    pending_locked_clipboard_clear: bool,
    pending_locked_primary_clear: bool,
    restore_on_unlock: bool,
    last_disconnect_epoch: u64,
    worker_tx: Option<mpsc::Sender<SnapshotWorkerJob>>,
    completed_rx: mpsc::Receiver<CompletedSnapshot>,
    completed_tx_template: mpsc::Sender<CompletedSnapshot>,
    worker_thread: Option<JoinHandle<()>>,
    active_paste_writers: Arc<AtomicUsize>,
    #[cfg(test)]
    zeroed_bytes_total: usize,
}

impl Default for ClipboardPersistenceStore {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ClipboardPersistenceStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardPersistenceStore")
            .field("generation", &self.generation)
            .field("active_owner", &self.active_owner)
            .field("active_source_sensitive", &self.active_source_sensitive)
            .field("cached_generation", &self.cached_generation)
            .field("cached_mimes", &self.cached_mimes)
            .field("cached_total_bytes", &self.cached_total_bytes)
            .field("restore_on_unlock", &self.restore_on_unlock)
            .finish()
    }
}

impl ClipboardPersistenceStore {
    /// Creates an empty [`ClipboardPersistenceStore`] with lazy single-worker initialization.
    #[must_use]
    pub fn new() -> Self {
        let (completed_tx_template, completed_rx) = mpsc::channel();
        Self {
            generation: 0,
            active_generation: Arc::new(AtomicU64::new(0)),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_owner: ActiveClipboardOwner::None,
            active_source_sensitive: false,
            cached_generation: None,
            cached_mimes: Vec::new(),
            cached_payloads: HashMap::new(),
            cached_total_bytes: 0,
            pending_snapshot: None,
            pending_promotion_generation: None,
            pending_locked_clipboard_clear: false,
            pending_locked_primary_clear: false,
            restore_on_unlock: false,
            last_disconnect_epoch: current_disconnect_epoch(),
            worker_tx: None,
            completed_rx,
            completed_tx_template,
            worker_thread: None,
            active_paste_writers: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            zeroed_bytes_total: 0,
        }
    }

    /// Returns the current monotonic selection generation counter.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns `true` when the active clipboard source advertised [`PASSWORD_MANAGER_HINT_MIME`].
    #[must_use]
    pub const fn is_active_source_sensitive(&self) -> bool {
        self.active_source_sensitive
    }

    /// Returns the total number of bytes currently held in the persistence cache.
    #[must_use]
    pub const fn cached_bytes(&self) -> usize {
        self.cached_total_bytes
    }

    /// Returns the ordered list of MIME types currently cached in memory.
    #[must_use]
    pub fn cached_mimes(&self) -> &[String] {
        &self.cached_mimes
    }

    /// Returns the generation counter associated with the currently cached payloads, if any.
    #[must_use]
    pub const fn cached_generation(&self) -> Option<u64> {
        self.cached_generation
    }

    /// Looks up cached payload bytes for `(generation, mime_type)`.
    #[must_use]
    pub fn payload_for(&self, generation: u64, mime_type: &str) -> Option<Arc<[u8]>> {
        if self.active_source_sensitive || self.cached_generation != Some(generation) {
            return None;
        }
        self.cached_payloads
            .get(mime_type)
            .map(|buf| Arc::<[u8]>::from(buf.as_slice()))
    }

    /// Bumps the monotonic generation and synchronizes the shared worker cancellation atomic.
    fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.active_generation
            .store(self.generation, Ordering::Release);
        self.generation
    }

    /// Zeroes every cached byte buffer in place and clears all cached MIME entries.
    pub fn clear_and_zero(&mut self) {
        for (_, mut buf) in self.cached_payloads.drain() {
            #[cfg(test)]
            {
                self.zeroed_bytes_total = self.zeroed_bytes_total.saturating_add(buf.len());
            }
            zero_bytes(&mut buf);
            buf.clear();
        }
        self.cached_mimes.clear();
        self.cached_generation = None;
        self.cached_total_bytes = 0;
    }

    /// Handles a new client-owned Wayland clipboard selection (`Some(mimes)`) or an explicit
    /// client clear (`None`) while unlocked.
    pub fn on_client_clipboard_selection(&mut self, offered_mimes: Option<&[String]>) {
        self.pending_snapshot = None;
        self.pending_promotion_generation = None;
        self.restore_on_unlock = false;

        let Some(mimes) = offered_mimes else {
            // Explicit `set_selection(None)` from a live client: never resurrect.
            let _ = self.bump_generation();
            self.clear_and_zero();
            self.active_source_sensitive = false;
            self.active_owner = ActiveClipboardOwner::None;
            return;
        };

        if offers_sensitive_mime(mimes) {
            // Strict zero-secret-persistence invariant: immediately cancel in-flight jobs,
            // zero and clear all cached bytes, never read from source, never persist.
            let generation = self.bump_generation();
            self.clear_and_zero();
            self.active_source_sensitive = true;
            self.active_owner = ActiveClipboardOwner::ClientSensitive { generation };
            debug!(
                generation,
                "clipboard selection carries x-kde-passwordManagerHint; wiped cache and disabled persistence"
            );
            return;
        }

        let generation = self.bump_generation();
        self.clear_and_zero();
        self.active_source_sensitive = false;
        let prioritized = prioritize_clipboard_mimes(mimes);
        let has_prioritized = !prioritized.is_empty();
        if has_prioritized {
            self.pending_snapshot = Some(PendingSnapshotRequest {
                generation,
                mimes: prioritized.clone(),
            });
        }
        self.active_owner = ActiveClipboardOwner::ClientLive {
            generation,
            offered_mimes: prioritized,
            snapshot_in_flight: has_prioritized,
        };
    }

    /// Notifies the store that an external selection bridge (such as XWayland) took over the
    /// clipboard selection.
    pub fn on_external_selection_taken_over(&mut self, sensitive: bool) {
        let _ = self.bump_generation();
        self.pending_snapshot = None;
        self.pending_promotion_generation = None;
        self.restore_on_unlock = false;
        self.clear_and_zero();
        self.active_source_sensitive = sensitive;
        self.active_owner = ActiveClipboardOwner::External;
    }

    /// Stores validated compositor-published payloads under a fresh generation.
    ///
    /// Returns `Some((generation, mimes))` on success, or `None` if `payloads` is empty, contains
    /// [`PASSWORD_MANAGER_HINT_MIME`], exceeds [`MAX_PERSISTED_MIMES`] or
    /// [`MAX_PERSISTED_CLIPBOARD_BYTES`], or contains an empty MIME name / zero total bytes.
    pub fn store_compositor_payloads(
        &mut self,
        mut payloads: Vec<(String, Vec<u8>)>,
    ) -> Option<(u64, Vec<String>)> {
        if payloads.is_empty() || payloads.len() > MAX_PERSISTED_MIMES {
            zero_payload_vec(&mut payloads);
            return None;
        }

        let offered_names: Vec<&str> = payloads.iter().map(|(m, _)| m.as_str()).collect();
        if offers_sensitive_mime(&offered_names) {
            zero_payload_vec(&mut payloads);
            return None;
        }

        let mut total_bytes = 0usize;
        let mut seen = HashSet::with_capacity(payloads.len());
        for (mime, bytes) in &payloads {
            if mime.trim().is_empty() || !seen.insert(mime.as_str()) {
                zero_payload_vec(&mut payloads);
                return None;
            }
            total_bytes = match total_bytes.checked_add(bytes.len()) {
                Some(sum) if sum <= MAX_PERSISTED_CLIPBOARD_BYTES => sum,
                _ => {
                    zero_payload_vec(&mut payloads);
                    return None;
                }
            };
        }
        if total_bytes == 0 {
            zero_payload_vec(&mut payloads);
            return None;
        }

        let generation = self.bump_generation();
        self.pending_snapshot = None;
        self.pending_promotion_generation = None;
        self.restore_on_unlock = false;
        self.clear_and_zero();
        self.active_source_sensitive = false;

        let mut mimes = Vec::with_capacity(payloads.len());
        for (mime, bytes) in payloads {
            mimes.push(mime.clone());
            self.cached_payloads.insert(mime, bytes);
        }
        self.cached_mimes.clone_from(&mimes);
        self.cached_generation = Some(generation);
        self.cached_total_bytes = total_bytes;
        self.active_owner = ActiveClipboardOwner::CompositorPersisted { generation };
        Some((generation, mimes))
    }

    /// Applies bounded size and count limits (`<= MAX_PERSISTED_MIMES`, `<= MAX_PERSISTED_MIME_BYTES`,
    /// `<= MAX_PERSISTED_CLIPBOARD_BYTES`) and ingests a completed snapshot for `generation`.
    ///
    /// Returns `true` when the snapshot matched the active generation and was stored.
    pub fn ingest_bounded_snapshot(
        &mut self,
        generation: u64,
        mut payloads: Vec<(String, Vec<u8>)>,
    ) -> bool {
        if generation != self.generation || self.active_source_sensitive {
            zero_payload_vec(&mut payloads);
            return false;
        }

        let offered_names: Vec<&str> = payloads.iter().map(|(m, _)| m.as_str()).collect();
        if offers_sensitive_mime(&offered_names) {
            zero_payload_vec(&mut payloads);
            let _ = self.bump_generation();
            self.clear_and_zero();
            self.active_source_sensitive = true;
            self.active_owner = ActiveClipboardOwner::ClientSensitive {
                generation: self.generation,
            };
            return false;
        }

        if let ActiveClipboardOwner::ClientLive {
            generation: active_gen,
            snapshot_in_flight,
            ..
        } = &mut self.active_owner
            && *active_gen == generation
        {
            *snapshot_in_flight = false;
        }

        let bounded = enforce_snapshot_bounds(
            payloads,
            MAX_PERSISTED_MIMES,
            MAX_PERSISTED_MIME_BYTES,
            MAX_PERSISTED_CLIPBOARD_BYTES,
        );

        self.clear_and_zero();
        if bounded.is_empty() {
            return false;
        }

        let mut total_bytes = 0usize;
        for (mime, bytes) in bounded {
            total_bytes = total_bytes.saturating_add(bytes.len());
            self.cached_mimes.push(mime.clone());
            self.cached_payloads.insert(mime, bytes);
        }
        self.cached_generation = Some(generation);
        self.cached_total_bytes = total_bytes;
        true
    }

    /// Suspends clipboard persistence state on entering a locked session: cancels any in-flight
    /// snapshot, wipes any sensitive state, and retains any non-sensitive cached snapshot solely
    /// in memory for post-unlock restoration.
    pub fn on_session_locked(&mut self) {
        self.pending_snapshot = None;
        self.pending_promotion_generation = None;
        self.pending_locked_clipboard_clear = false;
        self.pending_locked_primary_clear = false;

        if self.active_source_sensitive {
            let _ = self.bump_generation();
            self.clear_and_zero();
            self.active_source_sensitive = false;
            self.active_owner = ActiveClipboardOwner::None;
            self.restore_on_unlock = false;
            return;
        }

        if self.cached_generation.is_some() && !self.cached_mimes.is_empty() {
            // Bump the worker cancellation generation so no in-flight snapshot can land while
            // locked, but re-tag our already-cached non-sensitive snapshot under the new
            // generation so it can be cleanly restored after unlock.
            let generation = self.bump_generation();
            self.cached_generation = Some(generation);
            self.active_owner = ActiveClipboardOwner::None;
            self.restore_on_unlock = true;
        } else {
            let _ = self.bump_generation();
            self.clear_and_zero();
            self.active_owner = ActiveClipboardOwner::None;
            self.restore_on_unlock = false;
        }
    }

    /// Marks that a selection was attempted while the session was locked and must be cleared from
    /// Smithay's `SeatData` before flushing clients.
    pub fn note_locked_selection_attempt(&mut self, target: SelectionTarget, sensitive: bool) {
        if sensitive {
            let _ = self.bump_generation();
            self.clear_and_zero();
            self.active_source_sensitive = true;
            self.restore_on_unlock = false;
        }
        match target {
            SelectionTarget::Clipboard => self.pending_locked_clipboard_clear = true,
            SelectionTarget::Primary => self.pending_locked_primary_clear = true,
        }
    }

    /// Ensures the single background snapshot worker thread is spawned and returns its job sender.
    fn ensure_worker(&mut self) -> Option<&mpsc::Sender<SnapshotWorkerJob>> {
        if self.worker_tx.is_none() {
            let (job_tx, job_rx) = mpsc::channel::<SnapshotWorkerJob>();
            let completed_tx = self.completed_tx_template.clone();
            let active_gen = Arc::clone(&self.active_generation);
            let shutdown = Arc::clone(&self.shutdown);
            match thread::Builder::new()
                .name("kylver-clip-snap".to_owned())
                .spawn(move || snapshot_worker_main(job_rx, completed_tx, active_gen, shutdown))
            {
                Ok(handle) => {
                    self.worker_thread = Some(handle);
                    self.worker_tx = Some(job_tx);
                }
                Err(err) => {
                    warn!(error = %err, "failed to spawn clipboard snapshot worker thread");
                    return None;
                }
            }
        }
        self.worker_tx.as_ref()
    }

    /// Dispatches a non-blocking bounded paste writer for `(generation, mime_type)` into `fd`.
    ///
    /// Returns `true` if a matching cached payload was handed off to a background writer thread.
    pub fn spawn_paste_writer(&self, generation: u64, mime_type: &str, fd: OwnedFd) -> bool {
        let Some(bytes) = self.payload_for(generation, mime_type) else {
            return false;
        };
        let acquired = self
            .active_paste_writers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < MAX_CONCURRENT_PASTE_WRITERS).then_some(count + 1)
            })
            .is_ok();
        if !acquired {
            warn!(
                max_writers = MAX_CONCURRENT_PASTE_WRITERS,
                "dropping clipboard paste write: concurrent writer limit reached"
            );
            return false;
        }

        let active_writers = Arc::clone(&self.active_paste_writers);
        let mime_owned = mime_type.to_owned();
        if let Err(err) = thread::Builder::new()
            .name("kylver-clip-write".to_owned())
            .spawn(move || {
                let _guard = WriterSlotGuard { active_writers };
                let outcome = write_fd_nonblocking_bounded(&bytes, fd, CLIPBOARD_WRITE_TIMEOUT);
                match outcome {
                    ClipboardWriteOutcome::Completed { bytes_written } => {
                        debug!(
                            mime = %mime_owned,
                            bytes_written,
                            "served persisted clipboard paste"
                        );
                    }
                    ClipboardWriteOutcome::BrokenPipe => {
                        debug!(mime = %mime_owned, "clipboard paste consumer closed pipe early");
                    }
                    ClipboardWriteOutcome::TimedOut => {
                        warn!(
                            mime = %mime_owned,
                            timeout_ms = CLIPBOARD_WRITE_TIMEOUT.as_millis(),
                            "timed out writing persisted clipboard payload to stalled consumer"
                        );
                    }
                    ClipboardWriteOutcome::IoError => {
                        debug!(mime = %mime_owned, "I/O error writing persisted clipboard payload");
                    }
                }
            })
        {
            self.active_paste_writers.fetch_sub(1, Ordering::AcqRel);
            warn!(error = %err, "failed to spawn clipboard paste writer thread");
            return false;
        }
        true
    }
}

impl Drop for ClipboardPersistenceStore {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = self.bump_generation();
        self.clear_and_zero();
        drop(self.worker_tx.take());
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
    }
}

fn zero_payload_vec(payloads: &mut Vec<(String, Vec<u8>)>) {
    for (_, buf) in payloads.iter_mut() {
        zero_bytes(buf);
        buf.clear();
    }
    payloads.clear();
}

/// Filters and enforces per-MIME, MIME-count, and total-byte caps on a snapshot payload list,
/// zeroing every dropped buffer.
fn enforce_snapshot_bounds(
    payloads: Vec<(String, Vec<u8>)>,
    max_mimes: usize,
    max_mime_bytes: usize,
    max_total_bytes: usize,
) -> Vec<(String, Vec<u8>)> {
    let mut kept = Vec::with_capacity(payloads.len().min(max_mimes));
    let mut seen = HashSet::with_capacity(max_mimes);
    let mut total_bytes = 0usize;

    for (mime, mut bytes) in payloads {
        let can_keep = kept.len() < max_mimes
            && !mime.trim().is_empty()
            && !bytes.is_empty()
            && bytes.len() <= max_mime_bytes
            && total_bytes
                .checked_add(bytes.len())
                .is_some_and(|sum| sum <= max_total_bytes)
            && seen.insert(mime.clone());

        if can_keep {
            total_bytes = total_bytes.saturating_add(bytes.len());
            kept.push((mime, bytes));
        } else {
            zero_bytes(&mut bytes);
            bytes.clear();
        }
    }

    kept
}

/// Background worker loop streaming clipboard snapshot pipes with bounded concurrency (1 thread),
/// generation cancellation, and strict per-MIME / total byte caps.
fn snapshot_worker_main(
    job_rx: mpsc::Receiver<SnapshotWorkerJob>,
    completed_tx: mpsc::Sender<CompletedSnapshot>,
    active_generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
) {
    while let Ok(mut job) = job_rx.recv() {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        // Coalesce rapid clipboard spam: keep the latest capture job, dropping superseded pipes.
        while let Ok(newer) = job_rx.try_recv() {
            if matches!(newer, SnapshotWorkerJob::Capture { .. })
                || matches!(job, SnapshotWorkerJob::DrainProbe(_))
            {
                job = newer;
            }
        }

        match job {
            SnapshotWorkerJob::DrainProbe(read_fd) => {
                drain_probe_pipe(read_fd, &shutdown);
            }
            SnapshotWorkerJob::Capture {
                generation,
                pipes,
                timeout,
                max_mime_bytes,
                max_total_bytes,
            } => {
                if shutdown.load(Ordering::Acquire)
                    || active_generation.load(Ordering::Acquire) != generation
                {
                    continue;
                }
                let payloads = read_snapshot_pipes_bounded(
                    pipes,
                    generation,
                    &active_generation,
                    &shutdown,
                    timeout,
                    max_mime_bytes,
                    max_total_bytes,
                );
                if shutdown.load(Ordering::Acquire)
                    || active_generation.load(Ordering::Acquire) != generation
                {
                    let mut discarded = payloads;
                    zero_payload_vec(&mut discarded);
                    continue;
                }
                if completed_tx
                    .send(CompletedSnapshot {
                        generation,
                        payloads,
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

struct ActiveSnapshotPipe {
    mime: String,
    fd: Option<OwnedFd>,
    buf: Vec<u8>,
    done: bool,
    failed: bool,
}

fn read_snapshot_pipes_bounded(
    pipes: Vec<(String, OwnedFd)>,
    generation: u64,
    active_generation: &AtomicU64,
    shutdown: &AtomicBool,
    timeout: Duration,
    max_mime_bytes: usize,
    max_total_bytes: usize,
) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<ActiveSnapshotPipe> = pipes
        .into_iter()
        .map(|(mime, fd)| ActiveSnapshotPipe {
            mime,
            fd: Some(fd),
            buf: Vec::new(),
            done: false,
            failed: false,
        })
        .collect();

    let deadline = Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(Instant::now);
    let mut scratch = [0u8; 16 * 1024];

    loop {
        if shutdown.load(Ordering::Acquire)
            || active_generation.load(Ordering::Acquire) != generation
        {
            for entry in &mut entries {
                zero_bytes(&mut entry.buf);
                entry.buf.clear();
                entry.fd = None;
            }
            return Vec::new();
        }

        let active_indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| e.fd.as_ref().map(|_| idx))
            .collect();
        if active_indices.is_empty() {
            break;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }

        let slice = remaining.min(SNAPSHOT_POLL_SLICE);
        let ts = duration_to_timespec(slice);
        let ready_flags: Vec<PollFlags> = {
            let mut poll_fds: Vec<PollFd<'_>> = active_indices
                .iter()
                .filter_map(|&idx| {
                    entries[idx]
                        .fd
                        .as_ref()
                        .map(|fd| PollFd::new(fd, PollFlags::IN))
                })
                .collect();
            match rustix_poll(&mut poll_fds, Some(&ts)) {
                Ok(0) => continue,
                Ok(_) => poll_fds.iter().map(PollFd::revents).collect(),
                Err(Errno::INTR) => continue,
                Err(_) => break,
            }
        };

        for (pos, &idx) in active_indices.iter().enumerate() {
            let revents = ready_flags.get(pos).copied().unwrap_or(PollFlags::empty());
            if revents.is_empty() {
                continue;
            }
            let entry = &mut entries[idx];
            let Some(ref fd) = entry.fd else {
                continue;
            };
            loop {
                match rustix_read(fd, &mut scratch) {
                    Ok(0) => {
                        entry.done = true;
                        entry.fd = None;
                        break;
                    }
                    Ok(n) => {
                        if entry.buf.len().saturating_add(n) > max_mime_bytes {
                            zero_bytes(&mut entry.buf);
                            entry.buf.clear();
                            entry.failed = true;
                            entry.fd = None;
                            break;
                        }
                        entry.buf.extend_from_slice(&scratch[..n]);
                    }
                    Err(Errno::INTR) => continue,
                    Err(Errno::AGAIN) => {
                        if revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
                            zero_bytes(&mut entry.buf);
                            entry.buf.clear();
                            entry.failed = true;
                            entry.fd = None;
                        }
                        break;
                    }
                    Err(_) => {
                        zero_bytes(&mut entry.buf);
                        entry.buf.clear();
                        entry.failed = true;
                        entry.fd = None;
                        break;
                    }
                }
            }
        }
    }

    zero_bytes(&mut scratch);

    let mut completed = Vec::with_capacity(entries.len());
    for mut entry in entries {
        entry.fd = None;
        if entry.done && !entry.failed && !entry.buf.is_empty() {
            completed.push((entry.mime, entry.buf));
        } else {
            zero_bytes(&mut entry.buf);
            entry.buf.clear();
        }
    }

    enforce_snapshot_bounds(
        completed,
        MAX_PERSISTED_MIMES,
        max_mime_bytes,
        max_total_bytes,
    )
}

fn drain_probe_pipe(read_fd: OwnedFd, shutdown: &AtomicBool) {
    let deadline = Instant::now()
        .checked_add(PROBE_DRAIN_TIMEOUT)
        .unwrap_or_else(Instant::now);
    let mut scratch = [0u8; 4096];
    let mut drained = 0usize;

    while !shutdown.load(Ordering::Acquire) && drained < PROBE_DRAIN_MAX_BYTES {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let ts = duration_to_timespec(remaining.min(SNAPSHOT_POLL_SLICE));
        let mut poll_fds = [PollFd::new(&read_fd, PollFlags::IN)];
        match rustix_poll(&mut poll_fds, Some(&ts)) {
            Ok(0) => continue,
            Ok(_) => match rustix_read(&read_fd, &mut scratch) {
                Ok(0) => break,
                Ok(n) => drained = drained.saturating_add(n),
                Err(Errno::INTR | Errno::AGAIN) => continue,
                Err(_) => break,
            },
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }
    }
    zero_bytes(&mut scratch);
}

/// Checks via a zero-side-effect sentinel MIME probe whether Smithay's `SeatData` currently holds
/// `None` for the clipboard selection.
fn seat_clipboard_selection_is_none(state: &KylverState) -> bool {
    let Ok((_read_fd, write_fd)) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) else {
        return false;
    };
    matches!(
        request_data_device_client_selection(&state.seat, SENTINEL_PROBE_MIME.to_owned(), write_fd),
        Err(SelectionRequestError::NoSelection)
    )
}

/// Result of probing whether the current client-owned clipboard selection source is dead.
enum SourceLivenessProbe {
    /// Confirmed dead (either `SeatData` returned `NoSelection` or `wayland-backend` dropped the
    /// write fd synchronously without duping it into a live client's outbound queue).
    Dead,
    /// Confirmed still alive; contains the read end of the probe pipe to drain cleanly in the
    /// background worker.
    Alive(OwnedFd),
    /// Could not determine (e.g. compositor already owns the selection or pipe creation failed).
    Indeterminate,
}

/// Probes whether the active client-owned clipboard selection source in Smithay's `SeatData` is
/// dead (owning client disconnected or destroyed its data source).
///
/// MUST NEVER be called on a sensitive (`x-kde-passwordManagerHint`) selection.
fn probe_client_selection_liveness(state: &KylverState, probe_mime: &str) -> SourceLivenessProbe {
    if current_data_device_selection_userdata(&state.seat).is_some() {
        return SourceLivenessProbe::Indeterminate;
    }
    let Ok((read_fd, write_fd)) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK) else {
        return SourceLivenessProbe::Indeterminate;
    };
    match request_data_device_client_selection(&state.seat, probe_mime.to_owned(), write_fd) {
        Err(SelectionRequestError::NoSelection) => SourceLivenessProbe::Dead,
        Err(
            SelectionRequestError::InvalidMimetype | SelectionRequestError::ServerSideSelection,
        ) => SourceLivenessProbe::Indeterminate,
        Ok(()) => {
            // `wayland-backend` synchronously dups the fd into the client's outbound buffer when
            // the client and source object are still alive, and skips duping (dropping `write_fd`
            // immediately) when the client is killed or the source object was destroyed.
            let zero_ts = Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            let mut poll_fds = [PollFd::new(&read_fd, PollFlags::IN)];
            match rustix_poll(&mut poll_fds, Some(&zero_ts)) {
                Ok(_)
                    if poll_fds[0].revents().contains(PollFlags::HUP)
                        && !poll_fds[0].revents().contains(PollFlags::IN) =>
                {
                    SourceLivenessProbe::Dead
                }
                _ => SourceLivenessProbe::Alive(read_fd),
            }
        }
    }
}

impl ExtDataControlHandler for KylverState {
    fn data_control_state(&self) -> &ExtDataControlState {
        &self.ext_data_control_state
    }
}

impl WlrDataControlHandler for KylverState {
    fn data_control_state(&self) -> &WlrDataControlState {
        &self.wlr_data_control_state
    }
}

delegate_ext_data_control!(KylverState);
delegate_data_control!(KylverState);

impl KylverState {
    /// Handles a Wayland `SelectionHandler::new_selection` callback with lock-screen isolation,
    /// `x-kde-passwordManagerHint` protection, eager snapshot scheduling, and XWayland bridging.
    pub(crate) fn on_selection_changed(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
    ) {
        let offered_mimes = source.as_ref().map(SelectionSource::mime_types);
        let is_sensitive = offered_mimes.as_deref().is_some_and(offers_sensitive_mime);

        if self.core.is_locked() {
            if source.is_some() {
                self.clipboard_persistence
                    .note_locked_selection_attempt(ty, is_sensitive);
                debug!(
                    ?ty,
                    "suppressed selection change while session is locked; scheduling immediate clear"
                );
            }
            return;
        }

        if ty == SelectionTarget::Clipboard {
            self.clipboard_persistence
                .on_client_clipboard_selection(offered_mimes.as_deref());
        }

        if let Some(xwm) = self.xwm.as_mut() {
            if let Some(mimes) = offered_mimes {
                if let Err(err) = xwm.new_selection(ty, Some(mimes)) {
                    debug!(?ty, error = %err, "failed to advertise Wayland selection to X11");
                }
            } else if let Err(err) = xwm.new_selection(ty, None) {
                debug!(?ty, error = %err, "failed to clear X11 selection");
            }
        }
    }

    /// Serves a paste request for [`SelectionOrigin::CompositorPersisted`] on a bounded
    /// non-blocking background writer thread (blocked unconditionally while locked).
    pub(crate) fn on_send_persisted_selection(
        &self,
        generation: u64,
        mime_type: &str,
        fd: OwnedFd,
    ) {
        if self.core.is_locked() {
            debug!(
                generation,
                mime_type, "blocked persisted clipboard read while session is locked"
            );
            return;
        }
        let _ = self
            .clipboard_persistence
            .spawn_paste_writer(generation, mime_type, fd);
    }

    /// Suspends active clipboard and primary selections on lock entry so neither existing nor
    /// newly attached `ext-data-control-v1` / `zwlr_data_control_v1` clients can read clipboard
    /// contents while the session is locked.
    pub(crate) fn suspend_selections_for_session_lock(&mut self) {
        self.clipboard_persistence.on_session_locked();
        clear_data_device_selection(&self.display_handle, &self.seat);
        clear_primary_selection(&self.display_handle, &self.seat);
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.new_selection(SelectionTarget::Clipboard, None);
            let _ = xwm.new_selection(SelectionTarget::Primary, None);
        }
    }

    /// Publishes compositor-owned clipboard payloads directly (e.g. native screenshot `image/png`)
    /// without spawning an external `wl-copy` subprocess.
    ///
    /// Returns `true` when the payloads were validated, stored in [`ClipboardPersistenceStore`],
    /// advertised to `wl_data_device` / `ext-data-control-v1` / `zwlr_data_control_v1`, and
    /// bridged to `X11Wm` (when active). Returns `false` while the session is locked or if
    /// `payloads` is empty, oversized (`> 16 MiB`), exceeds [`MAX_PERSISTED_MIMES`], or advertises
    /// [`PASSWORD_MANAGER_HINT_MIME`].
    pub fn publish_compositor_clipboard(&mut self, mut payloads: Vec<(String, Vec<u8>)>) -> bool {
        if self.core.is_locked() {
            zero_payload_vec(&mut payloads);
            debug!("rejected publish_compositor_clipboard while session is locked");
            return false;
        }

        let Some((generation, mimes)) = self
            .clipboard_persistence
            .store_compositor_payloads(payloads)
        else {
            return false;
        };

        self.promote_persisted_selection(generation, mimes);
        true
    }

    /// Drives eager clipboard snapshotting, snapshot completion ingestion, lock-screen selection
    /// enforcement, post-unlock restoration, and client-disconnect clipboard promotion.
    ///
    /// Called on every compositor event-loop iteration (`drm`, `nested`, `headless`) right after
    /// `display.dispatch_clients(&mut state)`.
    ///
    /// Returns `true` if the active clipboard selection changed (promoted, restored, or cleared).
    pub fn poll_clipboard_persistence(&mut self) -> bool {
        // 1. Enforce lock-screen isolation: never snapshot or promote while locked, and clear any
        //    unauthorized selection set by a data-control client while locked.
        if self.core.is_locked() {
            let mut cleared = false;
            if self.clipboard_persistence.pending_locked_clipboard_clear {
                self.clipboard_persistence.pending_locked_clipboard_clear = false;
                clear_data_device_selection(&self.display_handle, &self.seat);
                cleared = true;
            }
            if self.clipboard_persistence.pending_locked_primary_clear {
                self.clipboard_persistence.pending_locked_primary_clear = false;
                clear_primary_selection(&self.display_handle, &self.seat);
                cleared = true;
            }
            return cleared;
        }

        let mut changed = false;

        // 2. Restore a non-sensitive pre-lock snapshot once the session unlocks.
        if self.clipboard_persistence.restore_on_unlock {
            self.clipboard_persistence.restore_on_unlock = false;
            if let Some(generation) = self.clipboard_persistence.cached_generation
                && !self.clipboard_persistence.active_source_sensitive
                && !self.clipboard_persistence.cached_mimes.is_empty()
            {
                let mimes = self.clipboard_persistence.cached_mimes.clone();
                self.clipboard_persistence.active_owner =
                    ActiveClipboardOwner::CompositorPersisted { generation };
                self.promote_persisted_selection(generation, mimes);
                changed = true;
            }
        }

        // 3. Ingest any completed eager snapshots from the single background worker thread.
        let mut completed_batch = Vec::new();
        while let Ok(snapshot) = self.clipboard_persistence.completed_rx.try_recv() {
            completed_batch.push(snapshot);
        }
        for snapshot in completed_batch {
            let generation = snapshot.generation;
            let stored = self
                .clipboard_persistence
                .ingest_bounded_snapshot(generation, snapshot.payloads);
            if self.clipboard_persistence.pending_promotion_generation == Some(generation) {
                self.clipboard_persistence.pending_promotion_generation = None;
                if stored && !self.clipboard_persistence.cached_mimes.is_empty() {
                    let mimes = self.clipboard_persistence.cached_mimes.clone();
                    self.clipboard_persistence.active_owner =
                        ActiveClipboardOwner::CompositorPersisted { generation };
                    self.promote_persisted_selection(generation, mimes);
                    changed = true;
                } else {
                    self.clipboard_persistence.active_owner = ActiveClipboardOwner::None;
                }
            }
        }

        // 4. Kick off any newly queued eager snapshot request now that Smithay has installed the
        //    new client selection into `SeatData`.
        if let Some(pending) = self.clipboard_persistence.pending_snapshot.take() {
            self.start_eager_snapshot(pending);
        }

        // 5. Detect client disconnect / dead source for non-sensitive client selections and
        //    seamlessly promote our cached snapshot.
        let disconnect_epoch = current_disconnect_epoch();
        let client_disconnected =
            disconnect_epoch != self.clipboard_persistence.last_disconnect_epoch;
        self.clipboard_persistence.last_disconnect_epoch = disconnect_epoch;

        let active_client = match &self.clipboard_persistence.active_owner {
            ActiveClipboardOwner::ClientLive {
                generation,
                offered_mimes,
                snapshot_in_flight,
            } if !self.clipboard_persistence.active_source_sensitive => Some((
                *generation,
                offered_mimes.first().cloned(),
                *snapshot_in_flight,
            )),
            _ => None,
        };

        if let Some((generation, probe_mime, snapshot_in_flight)) = active_client {
            let mut owner_dead = seat_clipboard_selection_is_none(self);
            if !owner_dead
                && client_disconnected
                && let Some(mime) = probe_mime.as_deref()
            {
                match probe_client_selection_liveness(self, mime) {
                    SourceLivenessProbe::Dead => owner_dead = true,
                    SourceLivenessProbe::Alive(read_fd) => {
                        let _ = self.display_handle.flush_clients();
                        if let Some(tx) = self.clipboard_persistence.ensure_worker() {
                            let _ = tx.send(SnapshotWorkerJob::DrainProbe(read_fd));
                        }
                    }
                    SourceLivenessProbe::Indeterminate => {}
                }
            }

            if owner_dead {
                let has_ready_cache = self.clipboard_persistence.cached_generation
                    == Some(generation)
                    && !self.clipboard_persistence.cached_mimes.is_empty();
                if has_ready_cache {
                    let mimes = self.clipboard_persistence.cached_mimes.clone();
                    self.clipboard_persistence.pending_promotion_generation = None;
                    self.clipboard_persistence.active_owner =
                        ActiveClipboardOwner::CompositorPersisted { generation };
                    self.promote_persisted_selection(generation, mimes);
                    changed = true;
                } else if snapshot_in_flight {
                    self.clipboard_persistence.pending_promotion_generation = Some(generation);
                } else {
                    self.clipboard_persistence.active_owner = ActiveClipboardOwner::None;
                }
            }
        }

        changed
    }

    fn start_eager_snapshot(&mut self, pending: PendingSnapshotRequest) {
        if self.clipboard_persistence.active_source_sensitive
            || pending.generation != self.clipboard_persistence.generation
            || current_data_device_selection_userdata(&self.seat).is_some()
        {
            return;
        }

        let mut pipes = Vec::with_capacity(pending.mimes.len());
        for mime in pending.mimes {
            let Ok((read_fd, write_fd)) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)
            else {
                warn!("failed to create non-blocking pipe for clipboard snapshot");
                break;
            };
            match request_data_device_client_selection(&self.seat, mime.clone(), write_fd) {
                Ok(()) => pipes.push((mime, read_fd)),
                Err(SelectionRequestError::NoSelection) => {
                    // Selection already disappeared before snapshot could start.
                    break;
                }
                Err(
                    SelectionRequestError::InvalidMimetype
                    | SelectionRequestError::ServerSideSelection,
                ) => {}
            }
        }

        if pipes.is_empty() {
            if let ActiveClipboardOwner::ClientLive {
                generation,
                snapshot_in_flight,
                ..
            } = &mut self.clipboard_persistence.active_owner
                && *generation == pending.generation
            {
                *snapshot_in_flight = false;
            }
            return;
        }

        // Flush queued `send(mime, fd)` events immediately so the owning client begins writing.
        let _ = self.display_handle.flush_clients();

        if let Some(tx) = self.clipboard_persistence.ensure_worker()
            && tx
                .send(SnapshotWorkerJob::Capture {
                    generation: pending.generation,
                    pipes,
                    timeout: CLIPBOARD_SNAPSHOT_TIMEOUT,
                    max_mime_bytes: MAX_PERSISTED_MIME_BYTES,
                    max_total_bytes: MAX_PERSISTED_CLIPBOARD_BYTES,
                })
                .is_err()
        {
            warn!("clipboard snapshot worker channel closed unexpectedly");
        }
    }

    fn promote_persisted_selection(&mut self, generation: u64, mimes: Vec<String>) {
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            mimes.clone(),
            SelectionOrigin::CompositorPersisted(generation),
        );
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(err) = xwm.new_selection(SelectionTarget::Clipboard, Some(mimes))
        {
            debug!(
                generation,
                error = %err,
                "failed to bridge persisted clipboard selection to X11"
            );
        }
        debug!(
            generation,
            "promoted compositor-persisted clipboard selection"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        os::{
            fd::{AsFd, AsRawFd},
            unix::net::UnixStream,
        },
        sync::{Arc, Mutex},
    };

    use kylver_core::{Action, Size};
    use kylver_tokens::{SemanticTokens, ThemeStore};
    use smithay::{
        reexports::{
            rustix::pipe::{PipeFlags, pipe_with},
            wayland_protocols_wlr::data_control::v1::server::{
                zwlr_data_control_device_v1::ZwlrDataControlDeviceV1 as ServerWlrDevice,
                zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as ServerWlrManager,
            },
            wayland_server::{Display, Resource, backend::ClientId},
        },
        wayland::security_context::SecurityContext,
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, Proxy, QueueHandle,
        backend::{
            Backend, ObjectData, ObjectId as ClientObjectId,
            protocol::{Argument, Message},
        },
        protocol::{
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
        },
    };
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::ExtDataControlManagerV1,
        ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
        ext_data_control_source_v1::{self, ExtDataControlSourceV1},
    };

    use super::*;
    use crate::state::ClientState;

    #[test]
    fn offers_sensitive_mime_is_case_insensitive_and_handles_params() {
        assert!(offers_sensitive_mime(&[PASSWORD_MANAGER_HINT_MIME]));
        assert!(offers_sensitive_mime(&[
            "text/plain",
            "X-KDE-PASSWORDMANAGERHINT"
        ]));
        assert!(offers_sensitive_mime(&["  x-kde-passwordmanagerhint  "]));
        assert!(offers_sensitive_mime(&[
            "x-kde-passwordManagerHint;charset=utf-8"
        ]));
        assert!(!offers_sensitive_mime(&[
            "text/plain;charset=utf-8",
            "image/png",
            "UTF8_STRING"
        ]));
        assert!(!offers_sensitive_mime(&[] as &[&str]));
    }

    #[test]
    fn prioritize_clipboard_mimes_orders_text_and_images_and_caps_at_max() {
        let offered = vec![
            "TARGETS".to_owned(),
            "application/x-custom-1".to_owned(),
            "image/png".to_owned(),
            "text/plain".to_owned(),
            "text/plain;charset=utf-8".to_owned(),
            "application/x-custom-2".to_owned(),
            "application/x-custom-3".to_owned(),
            "application/x-custom-4".to_owned(),
            "application/x-custom-5".to_owned(),
            "application/x-custom-6".to_owned(),
            "application/x-custom-7".to_owned(),
            "application/x-custom-8".to_owned(),
            "application/x-custom-9".to_owned(),
        ];

        let prioritized = prioritize_clipboard_mimes(&offered);
        assert_eq!(prioritized.len(), MAX_PERSISTED_MIMES);
        assert_eq!(prioritized[0], "text/plain;charset=utf-8");
        assert_eq!(prioritized[1], "text/plain");
        assert_eq!(prioritized[2], "image/png");
        assert!(!prioritized.iter().any(|m| m == "TARGETS"));

        // Sensitive MIME must yield empty priority list.
        let sensitive = vec![
            "text/plain".to_owned(),
            PASSWORD_MANAGER_HINT_MIME.to_owned(),
        ];
        assert!(prioritize_clipboard_mimes(&sensitive).is_empty());
    }

    #[test]
    fn bounded_snapshot_eviction_enforces_per_mime_total_and_count_limits() {
        let mut store = ClipboardPersistenceStore::new();
        let mimes = vec![
            "text/plain".to_owned(),
            "application/octet-stream".to_owned(),
            "image/png".to_owned(),
            "image/jpeg".to_owned(),
            "image/webp".to_owned(),
        ];
        store.on_client_clipboard_selection(Some(&mimes));
        let generation = store.generation();

        // Construct:
        // - 1 oversized single MIME (> 8 MiB): MUST be rejected
        // - 3 x 6 MiB MIMEs (<= 8 MiB each, 18 MiB total): first 2 fit (12 MiB <= 16 MiB), 3rd evicted
        // - 1 small MIME (100 bytes): fits in remaining budget (12 MiB + 100 B <= 16 MiB)
        let oversized = vec![0xAAu8; MAX_PERSISTED_MIME_BYTES + 1];
        let six_mib_a = vec![0x11u8; 6 * 1024 * 1024];
        let six_mib_b = vec![0x22u8; 6 * 1024 * 1024];
        let six_mib_c = vec![0x33u8; 6 * 1024 * 1024];
        let small = vec![0x44u8; 100];

        let stored = store.ingest_bounded_snapshot(
            generation,
            vec![
                ("application/octet-stream".to_owned(), oversized),
                ("image/png".to_owned(), six_mib_a),
                ("image/jpeg".to_owned(), six_mib_b),
                ("image/webp".to_owned(), six_mib_c),
                ("text/plain".to_owned(), small),
            ],
        );
        assert!(stored);
        assert!(store.cached_bytes() <= MAX_PERSISTED_CLIPBOARD_BYTES);
        assert_eq!(store.cached_bytes(), 12 * 1024 * 1024 + 100);
        assert!(
            store
                .payload_for(generation, "application/octet-stream")
                .is_none()
        );
        assert!(store.payload_for(generation, "image/png").is_some());
        assert!(store.payload_for(generation, "image/jpeg").is_some());
        assert!(store.payload_for(generation, "image/webp").is_none());
        assert_eq!(
            store.payload_for(generation, "text/plain").as_deref(),
            Some([0x44u8; 100].as_slice())
        );

        // Verify MIME count cap (> MAX_PERSISTED_MIMES).
        let many_mimes: Vec<String> = (0..12).map(|i| format!("text/x-slot-{i}")).collect();
        store.on_client_clipboard_selection(Some(&many_mimes));
        let gen2 = store.generation();
        let many_payloads: Vec<(String, Vec<u8>)> = (0..12)
            .map(|i| (format!("text/x-slot-{i}"), vec![b'x'; 16]))
            .collect();
        assert!(store.ingest_bounded_snapshot(gen2, many_payloads));
        assert_eq!(store.cached_mimes().len(), MAX_PERSISTED_MIMES);
        assert_eq!(store.cached_bytes(), MAX_PERSISTED_MIMES * 16);
    }

    #[test]
    fn sensitive_selection_zeroes_and_clears_previous_cached_bytes() {
        let mut raw = b"super-secret-value".to_vec();
        zero_bytes(&mut raw);
        assert!(raw.iter().all(|&b| b == 0));

        let mut store = ClipboardPersistenceStore::new();
        let initial = store
            .store_compositor_payloads(vec![("text/plain".to_owned(), b"cached-secret".to_vec())]);
        assert!(initial.is_some());
        let (gen1, _) = initial.expect("stored initial payload");
        assert_eq!(store.cached_bytes(), b"cached-secret".len());
        assert!(!store.is_active_source_sensitive());

        // Arrival of a password-manager selection MUST bump generation, zero every cached byte,
        // clear the cache, and mark active_source_sensitive = true.
        let before_zeroed = store.zeroed_bytes_total;
        store.on_client_clipboard_selection(Some(&[
            "text/plain".to_owned(),
            "X-KDE-PasswordManagerHint".to_owned(),
        ]));
        assert!(store.generation() > gen1);
        assert!(store.is_active_source_sensitive());
        assert_eq!(store.cached_bytes(), 0);
        assert!(store.cached_mimes().is_empty());
        assert!(store.payload_for(gen1, "text/plain").is_none());
        assert_eq!(
            store.zeroed_bytes_total - before_zeroed,
            b"cached-secret".len()
        );

        // Late snapshot delivery for either gen1 or the sensitive generation MUST be ignored.
        let gen2 = store.generation();
        assert!(
            !store
                .ingest_bounded_snapshot(gen1, vec![("text/plain".to_owned(), b"stale".to_vec())])
        );
        assert!(
            !store
                .ingest_bounded_snapshot(gen2, vec![("text/plain".to_owned(), b"leaked".to_vec())])
        );
        assert_eq!(store.cached_bytes(), 0);
    }

    #[test]
    fn nonblocking_writer_handles_complete_broken_pipe_and_stalled_consumer() {
        // 1. Successful write across a non-blocking pipe.
        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        let payload = vec![0x5Au8; 128 * 1024];
        let expected = payload.clone();
        let reader = thread::spawn(move || {
            let mut file = std::fs::File::from(read_fd);
            let mut out = Vec::new();
            file.read_to_end(&mut out).expect("read all");
            out
        });
        let outcome = write_fd_nonblocking_bounded(&payload, write_fd, Duration::from_millis(500));
        assert_eq!(
            outcome,
            ClipboardWriteOutcome::Completed {
                bytes_written: payload.len()
            }
        );
        assert_eq!(reader.join().expect("reader join"), expected);

        // 2. Broken pipe when consumer closes read end immediately.
        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        drop(read_fd);
        let outcome = write_fd_nonblocking_bounded(b"hello", write_fd, Duration::from_millis(200));
        assert_eq!(outcome, ClipboardWriteOutcome::BrokenPipe);

        // 3. Stalled consumer (never reads a 2 MiB payload exceeding kernel pipe capacity):
        //    must time out cleanly instead of blocking forever.
        let (_stalled_read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        let big = vec![0xCCu8; 2 * 1024 * 1024];
        let start = Instant::now();
        let outcome = write_fd_nonblocking_bounded(&big, write_fd, Duration::from_millis(60));
        assert_eq!(outcome, ClipboardWriteOutcome::TimedOut);
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "bounded writer must not stall compositor or worker indefinitely"
        );
    }

    fn new_test_compositor() -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("create Display");
        let state = KylverState::new_with_theme_store(
            display.handle(),
            "wayland-test-data-control".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
            ThemeStore::new(SemanticTokens::default()),
        )
        .expect("create KylverState");
        (display, state)
    }

    #[test]
    fn publish_compositor_clipboard_validates_bounds_and_updates_state() {
        let (_display, mut state) = new_test_compositor();

        // Empty payloads rejected.
        assert!(!state.publish_compositor_clipboard(Vec::new()));
        // Sensitive MIME rejected.
        assert!(!state.publish_compositor_clipboard(vec![
            ("text/plain".to_owned(), b"secret".to_vec()),
            (PASSWORD_MANAGER_HINT_MIME.to_owned(), b"secret".to_vec()),
        ]));
        // Oversized (> 16 MiB) rejected.
        assert!(!state.publish_compositor_clipboard(vec![(
            "image/png".to_owned(),
            vec![0u8; MAX_PERSISTED_CLIPBOARD_BYTES + 1]
        )]));

        // Valid PNG publication succeeds.
        let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert!(
            state.publish_compositor_clipboard(vec![("image/png".to_owned(), png_bytes.clone())])
        );
        let generation = state.clipboard_persistence.generation();
        assert_eq!(
            current_data_device_selection_userdata(&state.seat).as_deref(),
            Some(&SelectionOrigin::CompositorPersisted(generation))
        );
        assert_eq!(
            state
                .clipboard_persistence
                .payload_for(generation, "image/png")
                .as_deref(),
            Some(png_bytes.as_slice())
        );

        // Locked session rejects publication.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        assert!(
            !state
                .publish_compositor_clipboard(vec![("text/plain".to_owned(), b"locked".to_vec())])
        );
    }

    // -------------------------------------------------------------------------
    // Wayland Wire Tests (`ext_data_control_manager_v1` & `zwlr_data_control_manager_v1`)
    // -------------------------------------------------------------------------

    #[derive(Default)]
    struct ExtClientState {
        globals: Vec<String>,
        seat: Option<WlSeat>,
        manager: Option<ExtDataControlManagerV1>,
        device: Option<ExtDataControlDeviceV1>,
        offers: Vec<(ExtDataControlOfferV1, Vec<String>)>,
        current_selection: Option<ExtDataControlOfferV1>,
        selection_events: usize,
        cleared_events: usize,
        source_payloads: HashMap<String, Vec<u8>>,
        cancelled_sources: usize,
    }

    impl Dispatch<WlRegistry, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                state.globals.push(interface.clone());
                match interface.as_str() {
                    "wl_seat" => {
                        state.seat =
                            Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                    }
                    "ext_data_control_manager_v1" => {
                        state.manager = Some(registry.bind::<ExtDataControlManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    wayland_client::delegate_noop!(ExtClientState: ignore WlSeat);
    wayland_client::delegate_noop!(ExtClientState: ignore ExtDataControlManagerV1);

    impl Dispatch<ExtDataControlDeviceV1, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            _: &ExtDataControlDeviceV1,
            event: ext_data_control_device_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_data_control_device_v1::Event::DataOffer { id } => {
                    state.offers.push((id, Vec::new()));
                }
                ext_data_control_device_v1::Event::Selection { id } => {
                    state.selection_events += 1;
                    if id.is_none() {
                        state.cleared_events += 1;
                    }
                    state.current_selection = id;
                }
                _ => {}
            }
        }

        wayland_client::event_created_child!(ExtClientState, ExtDataControlDeviceV1, [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
        ]);
    }

    impl Dispatch<ExtDataControlOfferV1, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            offer: &ExtDataControlOfferV1,
            event: ext_data_control_offer_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_data_control_offer_v1::Event::Offer { mime_type } = event
                && let Some((_, mimes)) = state.offers.iter_mut().find(|(o, _)| o == offer)
            {
                mimes.push(mime_type);
            }
        }
    }

    impl Dispatch<ExtDataControlSourceV1, ()> for ExtClientState {
        fn event(
            state: &mut Self,
            _: &ExtDataControlSourceV1,
            event: ext_data_control_source_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                    if let Some(payload) = state.source_payloads.get(&mime_type) {
                        let mut file = std::fs::File::from(fd);
                        let _ = file.write_all(payload);
                    }
                }
                ext_data_control_source_v1::Event::Cancelled => {
                    state.cancelled_sources += 1;
                }
                _ => {}
            }
        }
    }

    struct ExtHarness {
        server_client_id: ClientId,
        conn: Connection,
        queue: EventQueue<ExtClientState>,
        qh: QueueHandle<ExtClientState>,
        state: ExtClientState,
    }

    impl ExtHarness {
        fn connect(display: &mut Display<KylverState>, client_state: ClientState) -> Self {
            let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
            let server_client = display
                .handle()
                .insert_client(server_sock, Arc::new(client_state))
                .expect("insert client");
            let conn = Connection::from_socket(client_sock).expect("client connection");
            let queue = conn.new_event_queue::<ExtClientState>();
            let qh = queue.handle();
            let _registry = conn.display().get_registry(&qh, ());
            Self {
                server_client_id: server_client.id(),
                conn,
                queue,
                qh,
                state: ExtClientState::default(),
            }
        }

        fn flush_and_read(&mut self) {
            let _ = self.conn.flush();
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }

    fn pump_server(display: &mut Display<KylverState>, state: &mut KylverState) {
        display.dispatch_clients(state).expect("dispatch_clients");
        let _ = state.poll_clipboard_persistence();
        display.flush_clients().expect("flush_clients");
    }

    fn pump_pair(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        clients: &mut [&mut ExtHarness],
        rounds: usize,
    ) {
        for _ in 0..rounds {
            for c in clients.iter_mut() {
                c.flush_and_read();
            }
            pump_server(display, state);
            for c in clients.iter_mut() {
                c.flush_and_read();
            }
        }
    }

    fn receive_ext_offer(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client: &mut ExtHarness,
        mime: &str,
    ) -> Vec<u8> {
        let offer = client
            .state
            .current_selection
            .clone()
            .expect("client has active selection offer");
        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        offer.receive(mime.to_owned(), write_fd.as_fd());
        drop(write_fd);
        client.flush_and_read();
        pump_server(display, state);

        let mut file = std::fs::File::from(read_fd);
        let mut out = Vec::new();
        file.read_to_end(&mut out).expect("read pasted bytes");
        out
    }

    #[test]
    fn sandboxed_clients_cannot_see_data_control_globals() {
        let (mut display, mut state) = new_test_compositor();

        let mut regular = ExtHarness::connect(&mut display, ClientState::default());
        let mut sandboxed = ExtHarness::connect(
            &mut display,
            ClientState::sandboxed(SecurityContext {
                sandbox_engine: Some("flatpak".to_owned()),
                app_id: Some("org.example.Untrusted".to_owned()),
                instance_id: Some("inst-1".to_owned()),
                creator_client_id: regular.server_client_id.clone(),
            }),
        );

        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut regular, &mut sandboxed],
            4,
        );

        assert!(
            regular
                .state
                .globals
                .iter()
                .any(|g| g == "ext_data_control_manager_v1"),
            "unsandboxed client must see ext_data_control_manager_v1"
        );
        assert!(
            regular
                .state
                .globals
                .iter()
                .any(|g| g == "zwlr_data_control_manager_v1"),
            "unsandboxed client must see zwlr_data_control_manager_v1"
        );
        assert!(
            !sandboxed
                .state
                .globals
                .iter()
                .any(|g| g == "ext_data_control_manager_v1"),
            "sandboxed client must NOT see ext_data_control_manager_v1"
        );
        assert!(
            !sandboxed
                .state
                .globals
                .iter()
                .any(|g| g == "zwlr_data_control_manager_v1"),
            "sandboxed client must NOT see zwlr_data_control_manager_v1"
        );
    }

    #[test]
    fn ext_data_control_persists_clipboard_across_owner_disconnect_and_respects_clear_and_secrets()
    {
        let (mut display, mut state) = new_test_compositor();

        let mut owner = ExtHarness::connect(&mut display, ClientState::default());
        let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
        pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

        owner.state.device = Some(
            owner
                .state
                .manager
                .as_ref()
                .expect("owner manager")
                .get_data_device(
                    owner.state.seat.as_ref().expect("owner seat"),
                    &owner.qh,
                    (),
                ),
        );
        watcher.state.device = Some(
            watcher
                .state
                .manager
                .as_ref()
                .expect("watcher manager")
                .get_data_device(
                    watcher.state.seat.as_ref().expect("watcher seat"),
                    &watcher.qh,
                    (),
                ),
        );
        pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 4);

        // 1. Owner copies "persisted-across-exit" via ext-data-control-v1.
        owner.state.source_payloads.insert(
            "text/plain;charset=utf-8".to_owned(),
            b"persisted-across-exit".to_vec(),
        );
        let src = owner
            .state
            .manager
            .as_ref()
            .expect("owner manager")
            .create_data_source(&owner.qh, ());
        src.offer("text/plain;charset=utf-8".to_owned());
        owner
            .state
            .device
            .as_ref()
            .expect("owner device")
            .set_selection(Some(&src));

        // Pump so compositor initiates eager snapshot, owner serves bytes, and worker ingests them.
        for _ in 0..20 {
            pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 1);
            if state.clipboard_persistence.cached_bytes() == b"persisted-across-exit".len() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            state.clipboard_persistence.cached_bytes(),
            b"persisted-across-exit".len(),
            "eager snapshot must cache non-sensitive payload while owner is alive"
        );

        // 2. Owner disconnects abruptly!
        drop(owner);
        for _ in 0..10 {
            pump_pair(&mut display, &mut state, &mut [&mut watcher], 1);
            if current_data_device_selection_userdata(&state.seat).is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            matches!(
                current_data_device_selection_userdata(&state.seat).as_deref(),
                Some(SelectionOrigin::CompositorPersisted(_))
            ),
            "compositor must promote cached snapshot upon owner disconnect"
        );

        // Watcher pastes persisted bytes even though owner is gone.
        let pasted = receive_ext_offer(
            &mut display,
            &mut state,
            &mut watcher,
            "text/plain;charset=utf-8",
        );
        assert_eq!(pasted, b"persisted-across-exit");

        // 3. Explicit `set_selection(None)` by a live client MUST clear without resurrection.
        let mut live_clearer = ExtHarness::connect(&mut display, ClientState::default());
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut live_clearer, &mut watcher],
            4,
        );
        live_clearer.state.device = Some(
            live_clearer
                .state
                .manager
                .as_ref()
                .expect("clearer manager")
                .get_data_device(
                    live_clearer.state.seat.as_ref().expect("clearer seat"),
                    &live_clearer.qh,
                    (),
                ),
        );
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut live_clearer, &mut watcher],
            3,
        );
        live_clearer
            .state
            .device
            .as_ref()
            .expect("clearer device")
            .set_selection(None);
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut live_clearer, &mut watcher],
            4,
        );
        assert!(watcher.state.current_selection.is_none());
        assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
        // Dropping live_clearer MUST NOT resurrect the explicitly cleared clipboard.
        drop(live_clearer);
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);
        assert!(watcher.state.current_selection.is_none());
        assert!(current_data_device_selection_userdata(&state.seat).is_none());

        // 4. Sensitive (`x-kde-passwordManagerHint`) selection MUST NEVER be snapshotted or
        //    persisted on disconnect.
        let mut pw_mgr = ExtHarness::connect(&mut display, ClientState::default());
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            4,
        );
        pw_mgr.state.device = Some(
            pw_mgr
                .state
                .manager
                .as_ref()
                .expect("pw manager")
                .get_data_device(pw_mgr.state.seat.as_ref().expect("pw seat"), &pw_mgr.qh, ()),
        );
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            3,
        );
        pw_mgr
            .state
            .source_payloads
            .insert("text/plain".to_owned(), b"hunter2-secret".to_vec());
        let pw_src = pw_mgr
            .state
            .manager
            .as_ref()
            .expect("pw manager")
            .create_data_source(&pw_mgr.qh, ());
        pw_src.offer("text/plain".to_owned());
        pw_src.offer(PASSWORD_MANAGER_HINT_MIME.to_owned());
        pw_mgr
            .state
            .device
            .as_ref()
            .expect("pw device")
            .set_selection(Some(&pw_src));

        for _ in 0..8 {
            pump_pair(
                &mut display,
                &mut state,
                &mut [&mut pw_mgr, &mut watcher],
                1,
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(state.clipboard_persistence.is_active_source_sensitive());
        assert_eq!(state.clipboard_persistence.cached_bytes(), 0);

        drop(pw_mgr);
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 5);
        assert!(
            current_data_device_selection_userdata(&state.seat).is_none(),
            "sensitive selection must NEVER be promoted on disconnect"
        );
        assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
    }

    #[test]
    fn locked_session_suspends_data_control_and_blocks_locked_set_selection() {
        let (mut display, mut state) = new_test_compositor();
        let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);
        watcher.state.device = Some(
            watcher
                .state
                .manager
                .as_ref()
                .expect("watcher manager")
                .get_data_device(
                    watcher.state.seat.as_ref().expect("watcher seat"),
                    &watcher.qh,
                    (),
                ),
        );
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 3);

        // Publish non-sensitive PNG before locking.
        let png = b"\x89PNG\r\n\x1a\nclip".to_vec();
        assert!(state.publish_compositor_clipboard(vec![("image/png".to_owned(), png.clone())]));
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 3);
        assert!(watcher.state.current_selection.is_some());

        // Lock session: watcher MUST immediately receive `selection(None)`.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 3);
        assert!(
            watcher.state.current_selection.is_none(),
            "locking session must clear active data-control selection offers"
        );

        // Attempting `set_selection` via data-control while locked MUST be immediately cleared.
        let locked_src = watcher
            .state
            .manager
            .as_ref()
            .expect("watcher manager")
            .create_data_source(&watcher.qh, ());
        locked_src.offer("text/plain".to_owned());
        watcher
            .state
            .device
            .as_ref()
            .expect("watcher device")
            .set_selection(Some(&locked_src));
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);
        assert!(
            watcher.state.current_selection.is_none(),
            "data-control set_selection while locked must be cleared before flush"
        );

        // Unlocking restores the pre-lock non-sensitive PNG selection.
        state.dispatch(Action::SessionUnlocked);
        assert!(!state.core.is_locked());
        pump_pair(&mut display, &mut state, &mut [&mut watcher], 4);
        assert!(watcher.state.current_selection.is_some());
        let pasted = receive_ext_offer(&mut display, &mut state, &mut watcher, "image/png");
        assert_eq!(pasted, png);
    }

    // Raw `wayland-client` object data for testing `zwlr_data_control_manager_v1` wire protocol
    // without adding a `wayland-protocols-wlr` client dev-dependency.
    #[derive(Default)]
    struct WlrOfferLog {
        offers: Vec<(ClientObjectId, Vec<String>)>,
        current_selection: Option<ClientObjectId>,
    }

    struct RawWlrOfferData {
        log: Arc<Mutex<WlrOfferLog>>,
    }

    impl ObjectData for RawWlrOfferData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            // zwlr_data_control_offer_v1::offer is opcode 0 with 1 string arg.
            if msg.opcode == 0
                && let Some(Argument::Str(Some(cstr))) = msg.args.first()
                && let Ok(mime) = cstr.to_str()
            {
                let mut guard = self
                    .log
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some((_, mimes)) =
                    guard.offers.iter_mut().find(|(id, _)| *id == msg.sender_id)
                {
                    mimes.push(mime.to_owned());
                }
            }
            None
        }

        fn destroyed(&self, _object_id: ClientObjectId) {}
    }

    struct RawWlrDeviceData {
        log: Arc<Mutex<WlrOfferLog>>,
    }

    impl ObjectData for RawWlrDeviceData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            match msg.opcode {
                // data_offer(new_id) = opcode 0
                0 => {
                    if let Some(Argument::NewId(offer_id)) = msg.args.first() {
                        let mut guard = self
                            .log
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.offers.push((offer_id.clone(), Vec::new()));
                        return Some(Arc::new(RawWlrOfferData {
                            log: Arc::clone(&self.log),
                        }));
                    }
                    None
                }
                // selection(object?) = opcode 1
                1 => {
                    if let Some(Argument::Object(obj_id)) = msg.args.first() {
                        let mut guard = self
                            .log
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.current_selection = (!obj_id.is_null()).then(|| obj_id.clone());
                    }
                    None
                }
                _ => None,
            }
        }

        fn destroyed(&self, _object_id: ClientObjectId) {}
    }

    struct RawNoopObjectData;

    impl ObjectData for RawNoopObjectData {
        fn event(
            self: Arc<Self>,
            _backend: &Backend,
            _msg: Message<ClientObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData>> {
            None
        }

        fn destroyed(&self, _object_id: ClientObjectId) {}
    }

    #[derive(Default)]
    struct WlrWireClient {
        seat: Option<WlSeat>,
        wlr_mgr_global: Option<(u32, u32)>,
    }

    impl Dispatch<WlRegistry, ()> for WlrWireClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_seat" => {
                        state.seat =
                            Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                    }
                    "zwlr_data_control_manager_v1" => {
                        state.wlr_mgr_global = Some((name, version.min(2)));
                    }
                    _ => {}
                }
            }
        }
    }

    wayland_client::delegate_noop!(WlrWireClient: ignore WlSeat);

    #[test]
    fn zwlr_data_control_v1_receives_published_png_and_pastes_bytes() {
        let (mut display, mut state) = new_test_compositor();

        let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
        display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert wlr client");
        let conn = Connection::from_socket(client_sock).expect("wlr client conn");
        let mut queue = conn.new_event_queue::<WlrWireClient>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut cstate = WlrWireClient::default();

        for _ in 0..4 {
            let _ = conn.flush();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut cstate);
            pump_server(&mut display, &mut state);
        }

        let (wlr_name, wlr_ver) = cstate
            .wlr_mgr_global
            .expect("zwlr_data_control_manager_v1 advertised");
        let seat = cstate.seat.as_ref().expect("wl_seat bound");

        // Bind zwlr_data_control_manager_v1 via raw registry.bind (opcode 0).
        let wlr_mgr_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(wlr_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_data_control_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(wlr_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(RawNoopObjectData)),
                Some((ServerWlrManager::interface(), wlr_ver)),
            )
            .expect("bind zwlr_data_control_manager_v1");

        // Call get_data_device(id, seat) (opcode 1).
        let wlr_log = Arc::new(Mutex::new(WlrOfferLog::default()));
        let _wlr_dev_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: wlr_mgr_id,
                    opcode: 1,
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(seat.id()),
                    ]
                    .into(),
                },
                Some(Arc::new(RawWlrDeviceData {
                    log: Arc::clone(&wlr_log),
                })),
                Some((ServerWlrDevice::interface(), wlr_ver)),
            )
            .expect("get_data_device");

        // Publish native PNG directly from compositor.
        let png = b"\x89PNG\r\n\x1a\nwlr-test-image".to_vec();
        assert!(state.publish_compositor_clipboard(vec![("image/png".to_owned(), png.clone())]));

        for _ in 0..5 {
            let _ = conn.flush();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut cstate);
            pump_server(&mut display, &mut state);
        }

        let offer_id = {
            let guard = wlr_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sel = guard
                .current_selection
                .clone()
                .expect("wlr device must receive selection offer");
            let mimes = guard
                .offers
                .iter()
                .find(|(id, _)| *id == sel)
                .map(|(_, m)| m.clone())
                .unwrap_or_default();
            assert!(
                mimes.iter().any(|m| m == "image/png"),
                "zwlr_data_control_offer_v1 must advertise image/png, got {mimes:?}"
            );
            sel
        };

        // Request image/png via zwlr_data_control_offer_v1::receive(mime_type, fd) (opcode 0).
        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        conn.backend()
            .send_request(
                Message {
                    sender_id: offer_id,
                    opcode: 0,
                    args: vec![
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("image/png").expect("cstr"),
                        ))),
                        Argument::Fd(write_fd.as_raw_fd()),
                    ]
                    .into(),
                },
                None,
                None,
            )
            .expect("zwlr_data_control_offer_v1.receive");
        drop(write_fd);
        let _ = conn.flush();
        pump_server(&mut display, &mut state);

        let mut file = std::fs::File::from(read_fd);
        let mut received = Vec::new();
        file.read_to_end(&mut received)
            .expect("read PNG from zwlr_data_control_offer_v1");
        assert_eq!(received, png);
    }

    #[test]
    fn unrelated_client_disconnect_keeps_live_clipboard_owner_active() {
        let (mut display, mut state) = new_test_compositor();

        let mut owner = ExtHarness::connect(&mut display, ClientState::default());
        let mut bystander = ExtHarness::connect(&mut display, ClientState::default());
        let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut owner, &mut bystander, &mut watcher],
            4,
        );

        owner.state.device = Some(
            owner
                .state
                .manager
                .as_ref()
                .expect("owner manager")
                .get_data_device(
                    owner.state.seat.as_ref().expect("owner seat"),
                    &owner.qh,
                    (),
                ),
        );
        watcher.state.device = Some(
            watcher
                .state
                .manager
                .as_ref()
                .expect("watcher manager")
                .get_data_device(
                    watcher.state.seat.as_ref().expect("watcher seat"),
                    &watcher.qh,
                    (),
                ),
        );
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut owner, &mut bystander, &mut watcher],
            4,
        );

        owner
            .state
            .source_payloads
            .insert("text/plain".to_owned(), b"still-alive-owner".to_vec());
        let src = owner
            .state
            .manager
            .as_ref()
            .expect("owner manager")
            .create_data_source(&owner.qh, ());
        src.offer("text/plain".to_owned());
        owner
            .state
            .device
            .as_ref()
            .expect("owner device")
            .set_selection(Some(&src));

        for _ in 0..20 {
            pump_pair(
                &mut display,
                &mut state,
                &mut [&mut owner, &mut bystander, &mut watcher],
                1,
            );
            if state.clipboard_persistence.cached_bytes() == b"still-alive-owner".len() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            state.clipboard_persistence.cached_bytes(),
            b"still-alive-owner".len()
        );

        // Disconnect an UNRELATED bystander client: the live owner MUST remain active and MUST
        // NOT be prematurely replaced by CompositorPersisted.
        drop(bystander);
        pump_pair(&mut display, &mut state, &mut [&mut owner, &mut watcher], 5);

        assert!(
            current_data_device_selection_userdata(&state.seat).is_none(),
            "disconnecting an unrelated client must not replace a live clipboard owner"
        );
        assert_eq!(
            owner.state.cancelled_sources, 0,
            "live clipboard owner source must not be cancelled when another client disconnects"
        );
    }

    #[test]
    fn locked_session_wipes_sensitive_selection_without_post_unlock_restore() {
        let (mut display, mut state) = new_test_compositor();
        let mut pw_mgr = ExtHarness::connect(&mut display, ClientState::default());
        let mut watcher = ExtHarness::connect(&mut display, ClientState::default());
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            4,
        );

        pw_mgr.state.device = Some(
            pw_mgr
                .state
                .manager
                .as_ref()
                .expect("pw manager")
                .get_data_device(pw_mgr.state.seat.as_ref().expect("pw seat"), &pw_mgr.qh, ()),
        );
        watcher.state.device = Some(
            watcher
                .state
                .manager
                .as_ref()
                .expect("watcher manager")
                .get_data_device(
                    watcher.state.seat.as_ref().expect("watcher seat"),
                    &watcher.qh,
                    (),
                ),
        );
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            3,
        );

        pw_mgr
            .state
            .source_payloads
            .insert("text/plain".to_owned(), b"top-secret-pass".to_vec());
        let src = pw_mgr
            .state
            .manager
            .as_ref()
            .expect("pw manager")
            .create_data_source(&pw_mgr.qh, ());
        src.offer("text/plain".to_owned());
        src.offer(PASSWORD_MANAGER_HINT_MIME.to_owned());
        pw_mgr
            .state
            .device
            .as_ref()
            .expect("pw device")
            .set_selection(Some(&src));
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            4,
        );
        assert!(state.clipboard_persistence.is_active_source_sensitive());

        // Lock then unlock: sensitive selection MUST be cleared on lock and MUST NOT restore.
        state.dispatch(Action::LockSession);
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            3,
        );
        assert!(watcher.state.current_selection.is_none());

        state.dispatch(Action::SessionUnlocked);
        pump_pair(
            &mut display,
            &mut state,
            &mut [&mut pw_mgr, &mut watcher],
            3,
        );
        assert!(
            watcher.state.current_selection.is_none(),
            "sensitive pre-lock selection must never be restored after unlock"
        );
        assert_eq!(state.clipboard_persistence.cached_bytes(), 0);
    }
}
