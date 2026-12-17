// SPDX-License-Identifier: MIT

//! Selection generations, ownership, and in-memory clipboard cache.
use super::*;
use transfers::CompletedSnapshot;
mod polling;
pub(super) mod transfers;

/// Active ownership state tracked by [`ClipboardPersistenceStore`].
#[derive(Debug, Clone)]
enum ActiveClipboardOwner {
    /// Clipboard is empty or was explicitly cleared by a live client (`set_selection(None)`).
    None,
    /// Clipboard is currently owned by a live Wayland client (non-sensitive).
    ClientLive {
        generation: u64,
        owner: ClipboardOwnerLiveness,
        snapshot_in_flight: bool,
    },
    /// Clipboard is currently owned by a Wayland client advertising `x-kde-passwordManagerHint`.
    ClientSensitive { owner: ClipboardOwnerLiveness },
    /// Clipboard is currently served directly by [`ClipboardPersistenceStore`] via
    /// [`SelectionOrigin::CompositorPersisted`].
    CompositorPersisted,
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
    cached_payloads: HashMap<String, Arc<ZeroingBytes>>,
    cached_total_bytes: usize,
    pending_selection_owner: Option<ClipboardOwnerLiveness>,
    active_primary_owner: Option<ClipboardOwnerLiveness>,
    pending_primary_owner: Option<ClipboardOwnerLiveness>,
    pending_snapshot: Option<PendingSnapshotRequest>,
    pending_promotion_generation: Option<u64>,
    pending_locked_clipboard_clear: bool,
    pending_locked_primary_clear: bool,
    restore_on_unlock: bool,
    worker_tx: Option<mpsc::Sender<SnapshotWorkerJob>>,
    completed_rx: mpsc::Receiver<CompletedSnapshot>,
    completed_tx_template: mpsc::Sender<CompletedSnapshot>,
    worker_thread: Option<JoinHandle<()>>,
    active_paste_writers: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(super) zeroed_bytes_total: Arc<AtomicUsize>,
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
            .field("active_primary_owner", &self.active_primary_owner)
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
            pending_selection_owner: None,
            active_primary_owner: None,
            pending_primary_owner: None,
            pending_snapshot: None,
            pending_promotion_generation: None,
            pending_locked_clipboard_clear: false,
            pending_locked_primary_clear: false,
            restore_on_unlock: false,
            worker_tx: None,
            completed_rx,
            completed_tx_template,
            worker_thread: None,
            active_paste_writers: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            zeroed_bytes_total: Arc::new(AtomicUsize::new(0)),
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

    /// Looks up cached payload bytes for `(generation, mime_type)` with O(1) `Arc` clone (zero
    /// payload copy on the compositor thread).
    #[must_use]
    pub fn payload_for(&self, generation: u64, mime_type: &str) -> Option<Arc<ZeroingBytes>> {
        if self.active_source_sensitive || self.cached_generation != Some(generation) {
            return None;
        }
        self.cached_payloads.get(mime_type).map(Arc::clone)
    }

    fn wrap_bytes(&self, bytes: Vec<u8>) -> Arc<ZeroingBytes> {
        Arc::new(ZeroingBytes::new(
            bytes,
            #[cfg(test)]
            Some(Arc::clone(&self.zeroed_bytes_total)),
        ))
    }

    /// Bumps the monotonic generation and synchronizes the shared worker cancellation atomic.
    fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.active_generation
            .store(self.generation, Ordering::Release);
        self.generation
    }

    /// Drops all cached [`ZeroingBytes`] handles (zeroing every unshared buffer immediately in
    /// place via [`ZeroingBytes::drop`], and any in-flight writer handle as soon as its write
    /// finishes) and clears all cached MIME entries.
    pub fn clear_and_zero(&mut self) {
        self.cached_payloads.clear();
        self.cached_mimes.clear();
        self.cached_generation = None;
        self.cached_total_bytes = 0;
    }

    pub(crate) fn set_pending_selection_owner(&mut self, owner: Option<ClipboardOwnerLiveness>) {
        self.pending_selection_owner = owner;
    }

    pub(crate) fn take_pending_selection_owner(&mut self) -> Option<ClipboardOwnerLiveness> {
        self.pending_selection_owner.take()
    }

    pub(crate) fn set_pending_primary_owner(&mut self, owner: Option<ClipboardOwnerLiveness>) {
        self.pending_primary_owner = owner;
    }

    pub(crate) fn take_pending_primary_owner(&mut self) -> Option<ClipboardOwnerLiveness> {
        self.pending_primary_owner.take()
    }

    pub(crate) fn on_client_primary_selection(&mut self, owner: Option<ClipboardOwnerLiveness>) {
        self.active_primary_owner = owner;
    }

    /// Returns `true` when an async snapshot, pending dead-owner promotion/clear, or post-unlock
    /// clipboard action is in flight and event-loop backends should poll promptly.
    #[must_use]
    pub fn has_pending_async_work(&self) -> bool {
        self.pending_snapshot.is_some()
            || self.pending_promotion_generation.is_some()
            || self.restore_on_unlock
            || self.pending_locked_clipboard_clear
            || self.pending_locked_primary_clear
            || matches!(
                self.active_owner,
                ActiveClipboardOwner::ClientLive {
                    snapshot_in_flight: true,
                    ..
                }
            )
    }

    pub(crate) fn is_active_clipboard_owner_dead(&self) -> bool {
        match &self.active_owner {
            ActiveClipboardOwner::ClientLive { owner, .. }
            | ActiveClipboardOwner::ClientSensitive { owner } => owner.is_dead(),
            ActiveClipboardOwner::None
            | ActiveClipboardOwner::CompositorPersisted
            | ActiveClipboardOwner::External => false,
        }
    }

    /// Handles a new client-owned Wayland clipboard selection (`Some(mimes)`) or an explicit
    /// client clear (`None`) while unlocked.
    pub fn on_client_clipboard_selection(&mut self, offered_mimes: Option<&[String]>) {
        self.on_client_clipboard_selection_with_owner(
            offered_mimes,
            ClipboardOwnerLiveness::default(),
        );
    }

    pub(crate) fn on_client_clipboard_selection_with_owner(
        &mut self,
        offered_mimes: Option<&[String]>,
        owner: ClipboardOwnerLiveness,
    ) {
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
            self.active_owner = ActiveClipboardOwner::ClientSensitive { owner };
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
            owner,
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

    /// Notifies the store that an external selection bridge (such as XWayland) cleared its own
    /// clipboard selection or disconnected while owning it.
    pub fn on_external_selection_cleared(&mut self) {
        if matches!(self.active_owner, ActiveClipboardOwner::External) {
            self.active_source_sensitive = false;
            self.active_owner = ActiveClipboardOwner::None;
        }
    }

    /// Notifies the store that an external selection bridge (such as XWayland) took over the
    /// primary selection so a previously owning Wayland client disconnecting cannot clear it.
    pub fn on_external_primary_selection_taken_over(&mut self) {
        self.active_primary_owner = None;
    }

    /// Stores validated compositor-published payloads under a fresh generation.
    ///
    /// Returns `Some((generation, mimes))` on success, or `None` (zeroing rejected buffers) if
    /// `payloads` is empty, contains [`PASSWORD_MANAGER_HINT_MIME`], exceeds
    /// [`MAX_PERSISTED_MIMES`], contains any empty or duplicate MIME name, contains any empty
    /// payload entry, contains any single MIME exceeding [`MAX_PERSISTED_MIME_BYTES`] (`8 MiB`),
    /// or exceeds [`MAX_PERSISTED_CLIPBOARD_BYTES`] (`16 MiB`) total.
    pub fn store_compositor_payloads(
        &mut self,
        mut payloads: Vec<(String, Vec<u8>)>,
    ) -> Option<(u64, Vec<String>)> {
        let Some(total_bytes) = publication_size(&payloads) else {
            zero_payload_vec(&mut payloads);
            return None;
        };

        let generation = self.bump_generation();
        self.pending_snapshot = None;
        self.pending_promotion_generation = None;
        self.restore_on_unlock = false;
        self.clear_and_zero();
        self.active_source_sensitive = false;

        let mut mimes = Vec::with_capacity(payloads.len());
        for (mime, bytes) in payloads {
            mimes.push(mime.clone());
            let wrapped = self.wrap_bytes(bytes);
            self.cached_payloads.insert(mime, wrapped);
        }
        self.cached_mimes.clone_from(&mimes);
        self.cached_generation = Some(generation);
        self.cached_total_bytes = total_bytes;
        self.active_owner = ActiveClipboardOwner::CompositorPersisted;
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
            let existing_owner = match &self.active_owner {
                ActiveClipboardOwner::ClientLive { owner, .. }
                | ActiveClipboardOwner::ClientSensitive { owner } => owner.clone(),
                _ => ClipboardOwnerLiveness::default(),
            };
            self.active_source_sensitive = true;
            self.active_owner = ActiveClipboardOwner::ClientSensitive {
                owner: existing_owner,
            };
            return false;
        }

        self.clear_snapshot_in_flight(generation);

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
            let wrapped = self.wrap_bytes(bytes);
            self.cached_payloads.insert(mime, wrapped);
        }
        self.cached_generation = Some(generation);
        self.cached_total_bytes = total_bytes;
        true
    }

    /// Suspends clipboard persistence state on entering a locked session: cancels any in-flight
    /// snapshot, preserves `active_source_sensitive = true` across lock/unlock when tainted
    /// (wiping cache and disabling restore), and retains any non-sensitive cached snapshot solely
    /// in memory for post-unlock restoration.
    pub fn on_session_locked(&mut self) {
        self.pending_snapshot = None;
        self.pending_promotion_generation = None;
        self.pending_locked_clipboard_clear = false;
        self.pending_locked_primary_clear = false;
        self.active_primary_owner = None;
        self.pending_primary_owner = None;

        if self.active_source_sensitive {
            let _ = self.bump_generation();
            self.clear_and_zero();
            // Preserve `active_source_sensitive = true` across lock/unlock until a subsequent
            // unlocked non-sensitive selection explicitly replaces it.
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

    /// Marks that a selection was attempted via a non-data-control path (e.g. `wl_data_device`)
    /// while the session was locked and must be cleared from Smithay's `SeatData` before flushing
    /// clients.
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

    fn clear_snapshot_in_flight(&mut self, generation: u64) {
        if let ActiveClipboardOwner::ClientLive {
            generation: active_gen,
            snapshot_in_flight,
            ..
        } = &mut self.active_owner
            && *active_gen == generation
        {
            *snapshot_in_flight = false;
        }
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
