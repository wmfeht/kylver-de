// SPDX-License-Identifier: MIT

//! Bidirectional clipboard and primary selection ownership, forwarding and focus changes.

use std::os::fd::OwnedFd;

use smithay::{
    reexports::wayland_server::Resource,
    wayland::{
        seat::WaylandFocus,
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata,
                request_primary_client_selection, set_primary_selection,
            },
        },
    },
    xwayland::xwm::XwmId,
};
use tracing::debug;

use crate::{
    focus::FocusTarget,
    state::{KylverState, SelectionOrigin},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TrackedWaylandSelection {
    mimes: Option<Vec<String>>,
    advertised_while_xwayland_focused: bool,
}

/// Tracks the latest Wayland-side (live Wayland client or compositor-persisted) clipboard and
/// primary selection MIME types so that when keyboard focus transitions to an XWayland surface,
/// selections originally copied while a non-XWayland surface was focused can be re-advertised to
/// `X11Wm::new_selection` while `allow_selection_access` permits reading.
///
/// Guards against X11 ping-pong loops by clearing tracked MIME types whenever XWayland itself owns
/// a selection and deduplicating re-advertisements once already sent while XWayland holds focus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XWaylandSelectionBridge {
    clipboard: TrackedWaylandSelection,
    primary: TrackedWaylandSelection,
}

impl XWaylandSelectionBridge {
    /// Creates an empty [`XWaylandSelectionBridge`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    const fn slot(&self, target: SelectionTarget) -> &TrackedWaylandSelection {
        match target {
            SelectionTarget::Clipboard => &self.clipboard,
            SelectionTarget::Primary => &self.primary,
        }
    }

    const fn slot_mut(&mut self, target: SelectionTarget) -> &mut TrackedWaylandSelection {
        match target {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        }
    }

    /// Records a Wayland-owned or compositor-persisted selection update for `target`.
    ///
    /// Empty or `None` MIME lists clear the slot so cleared selections are never re-advertised.
    /// `advertised_while_xwayland_focused` should be `true` only if `X11Wm::new_selection` already
    /// succeeded while keyboard focus belonged to the XWayland client.
    pub fn record_wayland_selection(
        &mut self,
        target: SelectionTarget,
        mimes: Option<Vec<String>>,
        advertised_while_xwayland_focused: bool,
    ) {
        let slot = self.slot_mut(target);
        match mimes {
            Some(list) if !list.is_empty() => {
                slot.mimes = Some(list);
                slot.advertised_while_xwayland_focused = advertised_while_xwayland_focused;
            }
            _ => {
                slot.mimes = None;
                slot.advertised_while_xwayland_focused = false;
            }
        }
    }

    /// Clears tracked Wayland MIME types for `target` because an X11 client now owns `target`,
    /// preventing any re-advertisement ping-pong loop back into XWayland.
    pub fn record_x11_selection(&mut self, target: SelectionTarget) {
        self.clear_selection(target);
    }

    /// Clears tracked Wayland MIME types for `target`.
    pub fn clear_selection(&mut self, target: SelectionTarget) {
        let slot = self.slot_mut(target);
        slot.mimes = None;
        slot.advertised_while_xwayland_focused = false;
    }

    /// Clears both clipboard and primary tracked selections (e.g. on session lock).
    pub fn clear_all(&mut self) {
        self.clear_selection(SelectionTarget::Clipboard);
        self.clear_selection(SelectionTarget::Primary);
    }

    /// Resets the `advertised_while_xwayland_focused` flags when `Xwayland` disconnects while
    /// preserving any surviving Wayland-side MIME lists so a respawned `Xwayland` receives them on
    /// focus.
    pub fn on_xwayland_disconnected(&mut self) {
        self.clipboard.advertised_while_xwayland_focused = false;
        self.primary.advertised_while_xwayland_focused = false;
    }

    /// Returns the currently tracked non-empty Wayland MIME list for `target`, if any.
    #[must_use]
    pub fn tracked_mimes(&self, target: SelectionTarget) -> Option<&[String]> {
        self.slot(target).mimes.as_deref()
    }

    /// Returns `true` if `target`'s current tracked Wayland selection has already been advertised
    /// while keyboard focus belonged to XWayland.
    #[must_use]
    pub const fn is_advertised_while_xwayland_focused(&self, target: SelectionTarget) -> bool {
        self.slot(target).advertised_while_xwayland_focused
    }

    /// Returns all `(SelectionTarget, Vec<String>)` pairs that must be re-advertised to XWayland
    /// when keyboard focus enters an XWayland surface.
    #[must_use]
    pub fn pending_readvertisements(
        &self,
        x11_owns_clipboard: bool,
        x11_owns_primary: bool,
    ) -> Vec<(SelectionTarget, Vec<String>)> {
        let mut out = Vec::new();
        for (target, x11_owns) in [
            (SelectionTarget::Clipboard, x11_owns_clipboard),
            (SelectionTarget::Primary, x11_owns_primary),
        ] {
            if x11_owns {
                continue;
            }
            let slot = self.slot(target);
            if slot.advertised_while_xwayland_focused {
                continue;
            }
            if let Some(ref mimes) = slot.mimes
                && !mimes.is_empty()
            {
                out.push((target, mimes.clone()));
            }
        }
        out
    }

    /// Marks `target` as having been successfully advertised to XWayland while XWayland holds
    /// keyboard focus.
    pub fn mark_advertised_while_xwayland_focused(&mut self, target: SelectionTarget) {
        let slot = self.slot_mut(target);
        if slot.mimes.is_some() {
            slot.advertised_while_xwayland_focused = true;
        }
    }
}

impl KylverState {
    pub(super) fn send_x11_selection(
        &mut self,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        if self.core.is_locked() {
            debug!(target: super::LOG_TARGET,
                ?selection,
                "blocked X11 selection read while session is locked"
            );
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                self.forward_wayland_clipboard_to_x11(mime_type, fd);
            }
            SelectionTarget::Primary => {
                if let Some(owner) = self.primary_selection_owner_client.clone() {
                    self.thaw_frozen_windows_for_client(&owner);
                }
                if let Err(err) = request_primary_client_selection(&self.seat, mime_type, fd) {
                    debug!(target: super::LOG_TARGET, ?selection, error = %err, "failed to forward Wayland primary selection to X11");
                }
            }
        }
    }

    pub(super) fn accept_x11_selection(
        &mut self,
        xwm: XwmId,
        selection: SelectionTarget,
        mime_types: Vec<String>,
    ) {
        if self.core.is_locked() {
            debug!(target: super::LOG_TARGET,
                ?selection,
                "ignored X11 selection update while session is locked"
            );
            return;
        }
        self.xwayland_selection_bridge
            .record_x11_selection(selection);
        match selection {
            SelectionTarget::Clipboard => {
                self.clipboard_owner_client = None;
                self.clipboard_owner_source = None;
                self.clipboard_persistence.on_external_selection_taken_over(
                    crate::data_control::offers_sensitive_mime(&mime_types),
                );
                set_data_device_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    SelectionOrigin::XWayland(xwm),
                );
            }
            SelectionTarget::Primary => {
                self.primary_selection_owner_client = None;
                self.primary_selection_owner_source = None;
                self.clipboard_persistence
                    .on_external_primary_selection_taken_over();
                set_primary_selection(
                    &self.display_handle,
                    &self.seat,
                    mime_types,
                    SelectionOrigin::XWayland(xwm),
                );
            }
        }
        self.reevaluate_stashed_windows();
    }

    pub(super) fn clear_x11_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        if !self.xwm_owns_selection(xwm, selection) {
            return;
        }
        match selection {
            SelectionTarget::Clipboard => {
                self.clipboard_owner_client = None;
                self.clipboard_owner_source = None;
            }
            SelectionTarget::Primary => {
                self.primary_selection_owner_client = None;
                self.primary_selection_owner_source = None;
            }
        }
        self.release_x11_selection(selection);
        self.reevaluate_stashed_windows();
    }

    fn xwm_owns_selection(&self, xwm: XwmId, selection: SelectionTarget) -> bool {
        let owner = match selection {
            SelectionTarget::Clipboard => current_data_device_selection_userdata(&self.seat),
            SelectionTarget::Primary => current_primary_selection_userdata(&self.seat),
        };
        owner.is_some_and(|ud| *ud == SelectionOrigin::XWayland(xwm))
    }

    fn release_x11_selection(&mut self, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                clear_data_device_selection(&self.display_handle, &self.seat);
                self.clipboard_persistence.on_external_selection_cleared();
            }
            SelectionTarget::Primary => clear_primary_selection(&self.display_handle, &self.seat),
        }
        self.xwayland_selection_bridge.clear_selection(selection);
    }

    pub(super) fn disconnect_x11_selections(&mut self, xwm: XwmId) {
        for target in [SelectionTarget::Clipboard, SelectionTarget::Primary] {
            if self.xwm_owns_selection(xwm, target) {
                self.release_x11_selection(target);
            }
        }
        self.xwayland_selection_bridge.on_xwayland_disconnected();
    }

    /// Forwards the active Wayland clipboard selection into an XWayland `send_selection` pipe,
    /// serving [`SelectionOrigin::CompositorPersisted`] payloads directly from
    /// [`Self::clipboard_persistence`] and falling back to [`request_data_device_client_selection`]
    /// for live Wayland client selections. Blocked unconditionally while the session is locked.
    pub(crate) fn forward_wayland_clipboard_to_x11(&mut self, mime_type: String, fd: OwnedFd) {
        if self.core.is_locked() {
            debug!(target: super::LOG_TARGET, %mime_type, "blocked X11 clipboard read while session is locked");
            return;
        }
        let persisted_gen =
            current_data_device_selection_userdata(&self.seat).and_then(|ud| match *ud {
                SelectionOrigin::CompositorPersisted(generation) => Some(generation),
                SelectionOrigin::XWayland(_) => None,
            });
        if let Some(generation) = persisted_gen {
            self.on_send_persisted_selection(generation, &mime_type, fd);
        } else {
            if let Some(owner) = self.clipboard_owner_client.clone() {
                self.thaw_frozen_windows_for_client(&owner);
            }
            if let Err(err) = request_data_device_client_selection(&self.seat, mime_type, fd) {
                debug!(target: super::LOG_TARGET,
                    selection = ?SelectionTarget::Clipboard,
                    error = %err,
                    "failed to forward Wayland clipboard to X11"
                );
            }
        }
    }

    /// Returns `true` when `focused` resolves to a `wl_surface` owned by the live `Xwayland`
    /// client (covering both managed X11 windows and X11 override-redirect surfaces).
    #[must_use]
    pub(crate) fn focus_belongs_to_xwayland(&self, focused: Option<&FocusTarget>) -> bool {
        let Some(ref xwayland_client) = self.xwayland_client else {
            return false;
        };
        let Some(focused) = focused else {
            return false;
        };
        let Some(wl) = focused.wl_surface() else {
            return false;
        };
        self.display_handle
            .get_client(wl.id())
            .ok()
            .is_some_and(|client| client == *xwayland_client)
    }

    /// Returns `true` when the primary seat's current keyboard focus belongs to the live
    /// `Xwayland` client.
    #[must_use]
    pub(crate) fn is_keyboard_focused_on_xwayland(&self) -> bool {
        let focused = self.keyboard.current_focus();
        self.focus_belongs_to_xwayland(focused.as_ref())
    }

    /// Computes any Wayland/compositor-persisted clipboard or primary selections that must be
    /// re-advertised to XWayland when keyboard focus transitions to `focused`.
    #[must_use]
    pub(crate) fn collect_xwayland_selection_readvertisements(
        &mut self,
        focused: Option<&FocusTarget>,
    ) -> Vec<(SelectionTarget, Vec<String>)> {
        if self.core.is_locked() || !self.focus_belongs_to_xwayland(focused) {
            return Vec::new();
        }
        let x11_owns_clipboard = current_data_device_selection_userdata(&self.seat)
            .is_some_and(|ud| matches!(*ud, SelectionOrigin::XWayland(_)));
        if x11_owns_clipboard {
            self.xwayland_selection_bridge
                .record_x11_selection(SelectionTarget::Clipboard);
        }
        let x11_owns_primary = current_primary_selection_userdata(&self.seat)
            .is_some_and(|ud| matches!(*ud, SelectionOrigin::XWayland(_)));
        if x11_owns_primary {
            self.xwayland_selection_bridge
                .record_x11_selection(SelectionTarget::Primary);
        }
        self.xwayland_selection_bridge
            .pending_readvertisements(x11_owns_clipboard, x11_owns_primary)
    }

    /// Re-advertises pending non-X11 clipboard and primary selections to `X11Wm::new_selection`
    /// when keyboard focus enters an XWayland surface so X11 clients that eagerly import on
    /// `XFixesSelectionNotify` (such as Wine/Proton and WPS Office) can read while
    /// `allow_selection_access` permits access.
    pub(crate) fn sync_xwayland_selections_on_focus_change(
        &mut self,
        focused: Option<&FocusTarget>,
    ) {
        let pending = self.collect_xwayland_selection_readvertisements(focused);
        if pending.is_empty() {
            return;
        }
        for (target, mimes) in pending {
            if let Some(xwm) = self.xwm.as_mut() {
                match xwm.new_selection(target, Some(mimes)) {
                    Ok(()) => {
                        self.xwayland_selection_bridge
                            .mark_advertised_while_xwayland_focused(target);
                    }
                    Err(err) => {
                        debug!(target: super::LOG_TARGET,
                            ?target,
                            error = %err,
                            "failed to re-advertise Wayland selection to X11 on focus change"
                        );
                    }
                }
            } else {
                #[cfg(test)]
                if self.test_record_xwm_readvertisements {
                    self.test_xwm_selection_readvertisements
                        .push((target, mimes));
                    self.xwayland_selection_bridge
                        .mark_advertised_while_xwayland_focused(target);
                }
            }
        }
    }
}
