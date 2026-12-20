// SPDX-License-Identifier: MIT

//! Track clipboard and primary owners across Smithay selection callbacks and XWayland.

use super::*;

/// Lightweight handle to a Wayland selection source so liveness can be checked in O(1) via
/// Smithay's `IsAlive` atomic tracker without syscalls or probes.
#[derive(Debug, Clone)]
pub(super) enum TrackedSelectionSource {
    DataDevice(WlDataSource),
    Primary(ZwpPrimarySelectionSourceV1),
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

impl TrackedSelectionSource {
    fn is_alive(&self) -> bool {
        match self {
            Self::DataDevice(src) => src.alive(),
            Self::Primary(src) => src.alive(),
            Self::Ext(src) => src.alive(),
            Self::Wlr(src) => src.alive(),
        }
    }
}

/// Per-selection owner liveness handle recorded when a Wayland client sets a clipboard or
/// primary selection.
#[derive(Debug, Clone, Default)]
pub(crate) struct ClipboardOwnerLiveness {
    disconnected: Option<Arc<AtomicBool>>,
    tracked_source: Option<TrackedSelectionSource>,
}

impl ClipboardOwnerLiveness {
    pub(super) fn client_disconnected(&self) -> bool {
        self.disconnected
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    pub(super) fn source_destroyed(&self) -> bool {
        self.tracked_source
            .as_ref()
            .is_some_and(|src| !src.is_alive())
    }

    pub(super) fn is_dead(&self) -> bool {
        self.client_disconnected() || self.source_destroyed()
    }
}

/// Context shared by protocol requests before delegating to Smithay.
pub(super) struct SelectionDispatch<'a> {
    pub state: &'a mut KylverState,
    pub client: &'a Client,
    pub dh: &'a DisplayHandle,
}

impl SelectionDispatch<'_> {
    pub(super) fn record<S: Resource>(
        &mut self,
        target: SelectionTarget,
        source: Option<&S>,
        track: fn(S) -> TrackedSelectionSource,
    ) {
        let Self { state, client, dh } = self;
        let owner = ClipboardOwnerLiveness {
            disconnected: client
                .get_data::<ClientState>()
                .map(ClientState::disconnect_flag),
            tracked_source: source.cloned().map(track),
        };
        state.set_pending_owner(target, Some(owner));
        state.pending_selection_owner_client = source.map(|src| {
            let cid = dh
                .get_client(src.id())
                .ok()
                .map_or_else(|| client.id(), |c| c.id());
            (cid, src.id())
        });
    }
}

impl KylverState {
    fn set_pending_owner(
        &mut self,
        target: SelectionTarget,
        owner: Option<ClipboardOwnerLiveness>,
    ) {
        match target {
            SelectionTarget::Clipboard => self
                .clipboard_persistence
                .set_pending_selection_owner(owner),
            SelectionTarget::Primary => self.clipboard_persistence.set_pending_primary_owner(owner),
        }
    }

    pub(super) fn clear_pending_owner(&mut self, target: SelectionTarget) {
        self.set_pending_owner(target, None);
        self.pending_selection_owner_client = None;
    }

    pub(super) fn clear_selection_owner_for_source(&mut self, source_id: &ObjectId) {
        self.clear_matching_owners(|_, source| source == Some(source_id));
    }

    pub(super) fn clear_selection_owners_for_disconnected_client(&mut self, client_id: &ClientId) {
        self.clear_matching_owners(|client, _| client == Some(client_id));
    }

    fn clear_matching_owners(
        &mut self,
        matches: impl Fn(Option<&ClientId>, Option<&ObjectId>) -> bool,
    ) {
        let mut changed = false;
        if matches(
            self.clipboard_owner_client.as_ref(),
            self.clipboard_owner_source.as_ref(),
        ) {
            self.clipboard_owner_client = None;
            self.clipboard_owner_source = None;
            changed = true;
        }
        if matches(
            self.primary_selection_owner_client.as_ref(),
            self.primary_selection_owner_source.as_ref(),
        ) {
            self.primary_selection_owner_client = None;
            self.primary_selection_owner_source = None;
            changed = true;
        }
        if changed {
            self.reevaluate_stashed_windows();
        }
    }

    fn focused_keyboard_client_id(&self) -> Option<ClientId> {
        self.keyboard
            .current_focus()
            .and_then(|focus| focus.wl_surface().map(std::borrow::Cow::into_owned))
            .and_then(|surface| self.display_handle.get_client(surface.id()).ok())
            .map(|client| client.id())
    }

    fn focused_keyboard_clipboard_owner(&self) -> ClipboardOwnerLiveness {
        let disconnected = self
            .keyboard
            .current_focus()
            .and_then(|focus| focus.wl_surface().map(std::borrow::Cow::into_owned))
            .and_then(|surface| self.display_handle.get_client(surface.id()).ok())
            .and_then(|client| {
                client
                    .get_data::<ClientState>()
                    .map(ClientState::disconnect_flag)
            });
        ClipboardOwnerLiveness {
            disconnected,
            tracked_source: None,
        }
    }

    /// Handles a Wayland `SelectionHandler::new_selection` callback with lock-screen isolation,
    /// `x-kde-passwordManagerHint` protection, eager snapshot scheduling, primary owner tracking,
    /// and XWayland bridging.
    pub(crate) fn on_selection_changed(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
    ) {
        let offered_mimes = source.as_ref().map(SelectionSource::mime_types);
        let is_sensitive = offered_mimes.as_deref().is_some_and(offers_sensitive_mime);
        let pending_owner = match ty {
            SelectionTarget::Clipboard => self.clipboard_persistence.take_pending_selection_owner(),
            SelectionTarget::Primary => self.clipboard_persistence.take_pending_primary_owner(),
        };
        let pending_client = self.pending_selection_owner_client.take();

        if self.core.is_locked() {
            self.suppress_locked_selection(ty, source.is_some(), is_sensitive);
            return;
        }

        let (owner_client, owner_source) = if source.is_some() {
            pending_client.map_or_else(
                || (self.focused_keyboard_client_id(), None),
                |(cid, oid)| (Some(cid), Some(oid)),
            )
        } else {
            (None, None)
        };
        match ty {
            SelectionTarget::Clipboard => {
                self.clipboard_owner_client = owner_client;
                self.clipboard_owner_source = owner_source;
                let owner =
                    pending_owner.unwrap_or_else(|| self.focused_keyboard_clipboard_owner());
                self.clipboard_persistence
                    .on_client_clipboard_selection_with_owner(offered_mimes.as_deref(), owner);
            }
            SelectionTarget::Primary => {
                self.primary_selection_owner_client = owner_client;
                self.primary_selection_owner_source = owner_source;
                if source.is_some() {
                    let owner =
                        pending_owner.unwrap_or_else(|| self.focused_keyboard_clipboard_owner());
                    self.clipboard_persistence
                        .on_client_primary_selection(Some(owner));
                } else {
                    self.clipboard_persistence.on_client_primary_selection(None);
                }
            }
        }
        self.reevaluate_stashed_windows();

        self.bridge_wayland_selection(ty, offered_mimes);
    }

    fn suppress_locked_selection(
        &mut self,
        ty: SelectionTarget,
        has_source: bool,
        sensitive: bool,
    ) {
        if has_source {
            self.clipboard_persistence
                .note_locked_selection_attempt(ty, sensitive);
            debug!(
                ?ty,
                "suppressed selection change while session is locked; scheduling immediate clear"
            );
        }
    }

    fn bridge_wayland_selection(
        &mut self,
        ty: SelectionTarget,
        offered_mimes: Option<Vec<String>>,
    ) {
        let xwayland_focused = self.is_keyboard_focused_on_xwayland();
        match offered_mimes {
            Some(mimes) => {
                let mut advertised_while_focused = false;
                if let Some(xwm) = self.xwm.as_mut() {
                    match xwm.new_selection(ty, Some(mimes.clone())) {
                        Ok(()) => {
                            advertised_while_focused = xwayland_focused;
                        }
                        Err(err) => {
                            debug!(?ty, error = %err, "failed to advertise Wayland selection to X11");
                        }
                    }
                }
                self.xwayland_selection_bridge.record_wayland_selection(
                    ty,
                    Some(mimes),
                    advertised_while_focused,
                );
            }
            None => {
                self.xwayland_selection_bridge.clear_selection(ty);
                if let Some(xwm) = self.xwm.as_mut()
                    && let Err(err) = xwm.new_selection(ty, None)
                {
                    debug!(?ty, error = %err, "failed to clear X11 selection");
                }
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
        self.clipboard_owner_client = None;
        self.clipboard_owner_source = None;
        self.primary_selection_owner_client = None;
        self.primary_selection_owner_source = None;
        self.clipboard_persistence.on_session_locked();
        self.xwayland_selection_bridge.clear_all();
        clear_data_device_selection(&self.display_handle, &self.seat);
        clear_primary_selection(&self.display_handle, &self.seat);
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.new_selection(SelectionTarget::Clipboard, None);
            let _ = xwm.new_selection(SelectionTarget::Primary, None);
        }
        self.reevaluate_stashed_windows();
    }
}
