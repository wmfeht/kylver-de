// SPDX-License-Identifier: MIT

//! Drive snapshot completion, restoration, and owner loss in event-loop order.
use super::*;

enum DeadOwnerAction {
    PromoteOrWait {
        generation: u64,
        snapshot_in_flight: bool,
    },
    ClearExplicitlyDestroyed,
    ClearSensitive,
}

impl ClipboardPersistenceStore {
    fn dead_owner_action(&self) -> Option<DeadOwnerAction> {
        match &self.active_owner {
            ActiveClipboardOwner::ClientLive {
                generation,
                owner,
                snapshot_in_flight,
            } if !self.active_source_sensitive => {
                if owner.client_disconnected() {
                    Some(DeadOwnerAction::PromoteOrWait {
                        generation: *generation,
                        snapshot_in_flight: *snapshot_in_flight,
                    })
                } else if owner.source_destroyed() {
                    Some(DeadOwnerAction::ClearExplicitlyDestroyed)
                } else {
                    None
                }
            }
            ActiveClipboardOwner::ClientSensitive { owner } if owner.is_dead() => {
                Some(DeadOwnerAction::ClearSensitive)
            }
            _ => None,
        }
    }
}

impl KylverState {
    /// Publishes compositor-owned clipboard payloads directly (e.g. native screenshot `image/png`)
    /// without spawning an external `wl-copy` subprocess.
    ///
    /// Returns `true` when the payloads were validated, stored in [`ClipboardPersistenceStore`],
    /// advertised to `wl_data_device` / `ext-data-control-v1` / `zwlr_data_control_v1`, and
    /// bridged to `X11Wm` (when active). Returns `false` while the session is locked or if
    /// `payloads` is empty, contains any empty MIME name or empty payload buffer, contains any
    /// duplicate MIME, contains any single MIME exceeding [`MAX_PERSISTED_MIME_BYTES`] (`8 MiB`),
    /// exceeds [`MAX_PERSISTED_CLIPBOARD_BYTES`] (`16 MiB`) total, exceeds [`MAX_PERSISTED_MIMES`],
    /// or advertises [`PASSWORD_MANAGER_HINT_MIME`].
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
    /// enforcement, post-unlock restoration, and owning-client-disconnect clipboard promotion.
    ///
    /// Performs zero syscalls in the idle/steady state (owning-client liveness is a single
    /// `AtomicBool` acquire load). Called on every compositor event-loop iteration (`drm`,
    /// `nested`, `headless`) right after `display.dispatch_clients(&mut state)`.
    ///
    /// Returns `true` if the active clipboard selection changed (promoted, restored, or cleared).
    pub fn poll_clipboard_persistence(&mut self) -> bool {
        // Enforce lock-screen isolation: never snapshot or promote while locked, and clear any
        // unauthorized selection set via a non-data-control path while locked.
        if self.core.is_locked() {
            return self.clear_locked_selections();
        }
        let mut changed = self.restore_clipboard_on_unlock();
        changed |= self.ingest_completed_snapshots();
        // Kick off any newly queued eager snapshot request now that Smithay has installed the
        // new client selection into `SeatData`.
        if let Some(pending) = self.clipboard_persistence.pending_snapshot.take() {
            self.start_eager_snapshot(pending);
        }
        changed |= self.handle_dead_clipboard_owner();
        // Check primary-selection owning client and source liveness. Primary selection is never
        // persisted across exit, so any owner disconnect or explicit source destruction clears
        // it immediately across `zwp_primary_selection_v1`, data-control watchers, and XWayland.
        if self
            .clipboard_persistence
            .active_primary_owner
            .as_ref()
            .is_some_and(ClipboardOwnerLiveness::is_dead)
        {
            self.clipboard_persistence.active_primary_owner = None;
            self.clear_dead_client_primary_selection();
            changed = true;
        }

        changed
    }

    fn clear_locked_selections(&mut self) -> bool {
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
        cleared
    }

    fn restore_clipboard_on_unlock(&mut self) -> bool {
        if !self.clipboard_persistence.restore_on_unlock {
            return false;
        }
        self.clipboard_persistence.restore_on_unlock = false;
        let Some(generation) = self.clipboard_persistence.cached_generation else {
            return false;
        };
        if self.clipboard_persistence.active_source_sensitive
            || self.clipboard_persistence.cached_mimes.is_empty()
        {
            return false;
        }
        let mimes = self.clipboard_persistence.cached_mimes.clone();
        self.clipboard_persistence.active_owner = ActiveClipboardOwner::CompositorPersisted;
        self.promote_persisted_selection(generation, mimes);
        true
    }

    fn ingest_completed_snapshots(&mut self) -> bool {
        let mut changed = false;
        // Ingest any completed eager snapshots from the single background worker thread.
        let mut completed_batch = Vec::new();
        while let Ok(snapshot) = self.clipboard_persistence.completed_rx.try_recv() {
            completed_batch.push(snapshot);
        }
        for snapshot in completed_batch {
            changed |= self.ingest_completed_snapshot(snapshot);
        }
        changed
    }

    fn ingest_completed_snapshot(&mut self, snapshot: CompletedSnapshot) -> bool {
        let generation = snapshot.generation;
        let stored = self
            .clipboard_persistence
            .ingest_bounded_snapshot(generation, snapshot.payloads);
        if self.clipboard_persistence.pending_promotion_generation != Some(generation) {
            return false;
        }
        self.clipboard_persistence.pending_promotion_generation = None;
        if stored && !self.clipboard_persistence.cached_mimes.is_empty() {
            let mimes = self.clipboard_persistence.cached_mimes.clone();
            self.clipboard_persistence.active_owner = ActiveClipboardOwner::CompositorPersisted;
            self.promote_persisted_selection(generation, mimes);
        } else {
            self.clipboard_persistence.active_owner = ActiveClipboardOwner::None;
            self.clipboard_persistence.active_source_sensitive = false;
            self.clear_dead_client_clipboard();
        }
        true
    }

    fn handle_dead_clipboard_owner(&mut self) -> bool {
        // Check exact owning-client and data-source liveness via O(1) atomic loads (zero
        // syscalls, zero bystander probes).
        // - When a non-sensitive owner disconnects, promote our cached snapshot (or clear
        //   immediately if no cache is available / snapshot failed).
        // - When a still-connected owner explicitly destroys its selection source, treat it as
        //   an explicit withdrawal (`set_selection(None)`) and clear immediately without
        //   resurrecting any cached snapshot.
        // - When a sensitive owner disconnects or destroys its source, clear immediately.
        match self.clipboard_persistence.dead_owner_action() {
            Some(DeadOwnerAction::PromoteOrWait {
                generation,
                snapshot_in_flight,
            }) => self.promote_or_wait(generation, snapshot_in_flight),
            Some(DeadOwnerAction::ClearExplicitlyDestroyed | DeadOwnerAction::ClearSensitive) => {
                let _ = self.clipboard_persistence.bump_generation();
                self.clipboard_persistence.pending_snapshot = None;
                self.clipboard_persistence.pending_promotion_generation = None;
                self.clipboard_persistence.clear_and_zero();
                self.clipboard_persistence.active_source_sensitive = false;
                self.clipboard_persistence.active_owner = ActiveClipboardOwner::None;
                self.clear_dead_client_clipboard();
                true
            }
            None => false,
        }
    }

    fn promote_or_wait(&mut self, generation: u64, snapshot_in_flight: bool) -> bool {
        let has_ready_cache = self.clipboard_persistence.cached_generation == Some(generation)
            && !self.clipboard_persistence.cached_mimes.is_empty();
        if has_ready_cache {
            let mimes = self.clipboard_persistence.cached_mimes.clone();
            self.clipboard_persistence.pending_promotion_generation = None;
            self.clipboard_persistence.active_owner = ActiveClipboardOwner::CompositorPersisted;
            self.promote_persisted_selection(generation, mimes);
            true
        } else if snapshot_in_flight {
            self.clipboard_persistence.pending_promotion_generation = Some(generation);
            false
        } else {
            let _ = self.clipboard_persistence.bump_generation();
            self.clipboard_persistence.pending_promotion_generation = None;
            self.clipboard_persistence.clear_and_zero();
            self.clipboard_persistence.active_owner = ActiveClipboardOwner::None;
            self.clear_dead_client_clipboard();
            true
        }
    }

    fn clear_dead_client_clipboard(&mut self) {
        if current_data_device_selection_userdata(&self.seat).is_some() {
            return;
        }
        self.clipboard_owner_client = None;
        self.clipboard_owner_source = None;
        clear_data_device_selection(&self.display_handle, &self.seat);
        self.clear_dead_selection_bridge(SelectionTarget::Clipboard);
    }

    fn clear_dead_client_primary_selection(&mut self) {
        if current_primary_selection_userdata(&self.seat).is_some() {
            return;
        }
        self.primary_selection_owner_client = None;
        self.primary_selection_owner_source = None;
        clear_primary_selection(&self.display_handle, &self.seat);
        self.clear_dead_selection_bridge(SelectionTarget::Primary);
    }

    fn clear_dead_selection_bridge(&mut self, target: SelectionTarget) {
        self.xwayland_selection_bridge.clear_selection(target);
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(err) = xwm.new_selection(target, None)
        {
            match target {
                SelectionTarget::Clipboard => {
                    debug!(error = %err, "failed to clear X11 clipboard after owning Wayland client disconnected")
                }
                SelectionTarget::Primary => {
                    debug!(error = %err, "failed to clear X11 primary selection after owning Wayland source died")
                }
            }
        }
        self.reevaluate_stashed_windows();
    }

    fn can_snapshot(&self, generation: u64) -> bool {
        let store = &self.clipboard_persistence;
        if store.active_source_sensitive || generation != store.generation {
            return false;
        }
        current_data_device_selection_userdata(&self.seat).is_none()
            && !store.is_active_clipboard_owner_dead()
    }

    fn request_snapshot_pipes(&self, mimes: Vec<String>) -> Vec<(String, OwnedFd)> {
        let mut pipes = Vec::with_capacity(mimes.len());
        for mime in mimes {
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
        pipes
    }

    fn start_eager_snapshot(&mut self, pending: PendingSnapshotRequest) {
        if let Some(owner_client) = self.clipboard_owner_client.clone() {
            self.thaw_frozen_windows_for_client(&owner_client);
        }
        if !self.can_snapshot(pending.generation) {
            self.clipboard_persistence
                .clear_snapshot_in_flight(pending.generation);
            return;
        }

        let pipes = self.request_snapshot_pipes(pending.mimes);

        if pipes.is_empty() {
            self.clipboard_persistence
                .clear_snapshot_in_flight(pending.generation);
            return;
        }

        // Flush queued `send(mime, fd)` events immediately so the owning client begins writing.
        let _ = self.display_handle.flush_clients();

        let dispatched = self
            .clipboard_persistence
            .ensure_worker()
            .is_some_and(|tx| {
                tx.send(SnapshotWorkerJob {
                    generation: pending.generation,
                    pipes,
                    timeout: CLIPBOARD_SNAPSHOT_TIMEOUT,
                    max_mime_bytes: MAX_PERSISTED_MIME_BYTES,
                    max_total_bytes: MAX_PERSISTED_CLIPBOARD_BYTES,
                })
                .is_ok()
            });
        if !dispatched {
            warn!("clipboard snapshot worker unavailable; clearing in-flight flag");
            self.clipboard_persistence
                .clear_snapshot_in_flight(pending.generation);
        }
    }

    fn promote_persisted_selection(&mut self, generation: u64, mimes: Vec<String>) {
        self.clipboard_owner_client = None;
        self.clipboard_owner_source = None;
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            mimes.clone(),
            SelectionOrigin::CompositorPersisted(generation),
        );
        let xwayland_focused = self.is_keyboard_focused_on_xwayland();
        let mut advertised_while_focused = false;
        if let Some(xwm) = self.xwm.as_mut() {
            match xwm.new_selection(SelectionTarget::Clipboard, Some(mimes.clone())) {
                Ok(()) => {
                    advertised_while_focused = xwayland_focused;
                }
                Err(err) => {
                    debug!(
                        generation,
                        error = %err,
                        "failed to bridge persisted clipboard selection to X11"
                    );
                }
            }
        }
        self.xwayland_selection_bridge.record_wayland_selection(
            SelectionTarget::Clipboard,
            Some(mimes),
            advertised_while_focused,
        );
        self.reevaluate_stashed_windows();
        debug!(
            generation,
            "promoted compositor-persisted clipboard selection"
        );
    }
}
