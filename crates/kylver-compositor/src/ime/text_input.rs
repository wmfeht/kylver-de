// SPDX-License-Identifier: MIT

//! Mirror Smithay text-input serials and acknowledge focused client commits.
use super::{ImeState, KylverState, clear_ime_popups};
use crate::focus::FocusTarget;
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_v2;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::{
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
            Request, ZwpTextInputV3,
        },
        wayland_server::{Resource, backend::ObjectId},
    },
    utils::Rectangle,
    wayland::text_input::TextInputSeat,
};
use tracing::debug;

/// Per-`zwp_text_input_v3` client instance commit-serial and enable-state tracking so Kylver can
/// emit protocol-mandated `zwp_text_input_v3.done(serial)` replies after client `commit` requests
/// without diverging from Smithay 0.7's internal serial counter.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct TextInputInstanceState {
    /// Total `zwp_text_input_v3.commit` requests received on this object (mirrors Smithay's
    /// internal `Instance::serial`, wrapping on overflow).
    serial: u32,
    /// Staged `enable` (`Some(true)`) or `disable` (`Some(false)`) awaiting `commit`.
    pending_enable: Option<bool>,
    /// Whether this `zwp_text_input_v3` instance is currently enabled.
    enabled: bool,
}

/// Active preedit string last committed by `zwp_input_method_v2`, preserved across client-side
/// `zwp_text_input_v3.commit` acknowledgements so sending `done(serial)` never wipes live CJK
/// composition text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActivePreedit {
    text: String,
    cursor_begin: i32,
    cursor_end: i32,
}

/// Synchronizes `zwp_text_input_v3` focus and IME lock-screen isolation with the current seat
/// keyboard focus target.
///
/// This function is safe to invoke directly from [`smithay::input::SeatHandler::focus_changed`]
/// while Smithay's `KeyboardHandle` internal mutex is held: it NEVER locks `state.keyboard`.
/// Callers outside `SeatHandler::focus_changed` that also want to tear down any active
/// [`smithay::wayland::input_method::InputMethodKeyboardGrab`] (such as session-lock entry) should call
/// [`super::clear_ime_for_session_lock`].
///
/// - When [`kylver_core::CompositorState::is_locked`] is `true`, or when focusing
///   [`FocusTarget::LockSurface`], [`FocusTarget::X11`], or `None`, clears `zwp_text_input_v3`
///   focus, resets cached cursor rectangles, and removes tracked IME popups.
/// - When unlocked and focusing [`FocusTarget::Wayland`] or [`FocusTarget::ShellPanel`], ensures
///   `seat.text_input()` targets that `wl_surface` without emitting duplicate `enter` events when
///   Smithay's `WlSurface` keyboard target already updated it.
pub fn sync_text_input_focus(state: &mut KylverState, focused: Option<&FocusTarget>) {
    let Some(surface) = text_input_target(state.core.is_locked(), focused) else {
        clear_focus(state);
        clear_ime_popups(state);
        return;
    };
    let text_input = state.seat.text_input().clone();
    let previous = text_input.focus();
    let has_im = state.ime.has_input_method();
    // Smithay may already have updated seat focus before this callback.
    let id = surface.id();
    state.ime.observe_focused_surface(id);
    if previous.as_ref() == Some(&surface) {
        return;
    }
    state.ime.reset_active_text_input_state();
    if previous.is_some() && has_im {
        text_input.leave();
    }
    text_input.set_focus(Some(surface));
    if has_im {
        text_input.enter();
    }
}

fn text_input_target(locked: bool, focused: Option<&FocusTarget>) -> Option<WlSurface> {
    if locked {
        None
    } else {
        match focused {
            Some(FocusTarget::Wayland(surface) | FocusTarget::ShellPanel(surface)) => {
                Some(surface.clone())
            }
            Some(FocusTarget::X11(_) | FocusTarget::LockSurface(_)) | None => None,
        }
    }
}

pub(super) fn valid_wire_enums(request: &Request) -> bool {
    // Guard against sandboxed/untrusted client DoS panics: Smithay 0.7.0 calls
    // `.into_result().unwrap()` on `cause`, `hint`, and `purpose` inside
    // `TextInputManagerState::request`. Drop invalid wire enums before delegation.
    if matches!(
        request,
        Request::SetTextChangeCause { cause } if cause.into_result().is_err()
    ) {
        debug!("ignoring zwp_text_input_v3 set_text_change_cause with unknown wire enum");
        return false;
    }
    if matches!(
        request,
        Request::SetContentType { hint, purpose }
            if hint.into_result().is_err() || purpose.into_result().is_err()
    ) {
        debug!("ignoring zwp_text_input_v3 set_content_type with unknown wire enum");
        return false;
    }

    true
}

fn prepare_focus(state: &mut KylverState, resource_id: &ObjectId) -> bool {
    if state.core.is_locked() {
        // Ensure text-input focus is cleared so Smithay still increments commit serials
        // (preventing protocol desync on unlock) while discarding all IME activation and
        // surrounding-text traffic while locked.
        clear_focus(state);
        return false;
    }
    state
        .seat
        .text_input()
        .focus()
        .is_some_and(|focus| focus.id().same_client_as(resource_id))
}

pub(super) struct TextInputCommit {
    focused: bool,
    id: ObjectId,
    serial: u32,
    pending_enable: Option<bool>,
}

impl ImeState {
    fn observe_focused_surface(&mut self, id: ObjectId) {
        if self.last_focused_surface.as_ref() != Some(&id) {
            self.reset_surface_focus(Some(id));
        }
    }

    fn reset_surface_focus(&mut self, surface: Option<ObjectId>) {
        self.last_focused_surface = surface;
        self.last_cursor_rectangle = None;
        self.pending_cursor_rectangle = None;
        self.reset_active_text_input_state();
    }

    /// Resets active text-input enablement and live preedit tracking (e.g. on focus change,
    /// session lock, or IME attach/detach) while preserving each `zwp_text_input_v3` object's
    /// lifetime commit serial counter.
    pub(super) fn reset_active_text_input_state(&mut self) {
        self.active_text_input_id = None;
        self.pending_im_preedit = None;
        self.active_im_preedit = None;
        self.im_has_pending_events = false;
        for inst in self.text_input_instances.values_mut() {
            inst.pending_enable = None;
            inst.enabled = false;
        }
    }

    /// Removes per-instance tracking for a destroyed `zwp_text_input_v3` object and clears active
    /// text-input/preedit state if it was the active instance.
    pub(super) fn remove_text_input_instance(&mut self, resource_id: &ObjectId) {
        self.text_input_instances.remove(resource_id);
        if self.active_text_input_id.as_ref() == Some(resource_id) {
            self.active_text_input_id = None;
            self.pending_im_preedit = None;
            self.active_im_preedit = None;
            self.im_has_pending_events = false;
        }
    }

    fn next_commit_serial(&mut self, id: &ObjectId) -> u32 {
        let inst = self.text_input_instances.entry(id.clone()).or_default();
        inst.serial = inst.serial.wrapping_add(1);
        inst.serial
    }

    fn stage_request(&mut self, resource_id: &ObjectId, request: &Request) -> Option<bool> {
        match request {
            Request::Enable | Request::Disable => {
                let enabled = matches!(request, Request::Enable);
                self.text_input_instances
                    .entry(resource_id.clone())
                    .or_default()
                    .pending_enable = Some(enabled);
                if !enabled {
                    self.pending_cursor_rectangle = None;
                }
            }
            Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                self.pending_cursor_rectangle = Some(Rectangle::new(
                    (*x, *y).into(),
                    ((*width).max(0), (*height).max(0)).into(),
                ));
            }
            Request::Commit => {
                if let Some(rect) = self.pending_cursor_rectangle.take() {
                    self.last_cursor_rectangle = Some(rect);
                }
                return self
                    .text_input_instances
                    .get_mut(resource_id)
                    .and_then(|inst| inst.pending_enable.take());
            }
            _ => {}
        }
        None
    }

    fn acknowledge_commit(&mut self, resource: &ZwpTextInputV3, commit: TextInputCommit) {
        if !self.apply_commit(&commit.id, commit.pending_enable) {
            return;
        }
        if let Some(preedit) = self.active_im_preedit.as_ref() {
            resource.preedit_string(
                Some(preedit.text.clone()),
                preedit.cursor_begin,
                preedit.cursor_end,
            );
        }
        resource.done(commit.serial);
    }

    fn apply_commit(&mut self, id: &ObjectId, pending_enable: Option<bool>) -> bool {
        if self
            .active_text_input_id
            .as_ref()
            .is_some_and(|active| active != id)
        {
            return false;
        }
        let Some(enabled) = pending_enable else {
            return self.active_text_input_id.as_ref() == Some(id)
                && self
                    .text_input_instances
                    .get(id)
                    .is_some_and(|inst| inst.enabled)
                && !self.im_has_pending_events;
        };
        self.active_text_input_id = enabled.then(|| id.clone());
        if let Some(inst) = self.text_input_instances.get_mut(id) {
            inst.enabled = enabled;
        }
        self.active_im_preedit = None;
        self.pending_im_preedit = None;
        self.im_has_pending_events = false;
        true
    }
}

fn clear_focus(state: &mut KylverState) {
    let text_input = state.seat.text_input().clone();
    if text_input.focus().is_some() {
        if state.ime.has_input_method() {
            text_input.leave();
        }
        text_input.set_focus(None);
    }
    state.ime.reset_surface_focus(None);
}

pub(super) fn prepare_request(
    state: &mut KylverState,
    resource: &ZwpTextInputV3,
    request: &Request,
) -> Option<TextInputCommit> {
    let resource_id = resource.id();
    let commit_serial =
        matches!(request, Request::Commit).then(|| state.ime.next_commit_serial(&resource_id));
    let focused = prepare_focus(state, &resource_id);
    let pending_enable = if focused {
        state.ime.stage_request(&resource_id, request)
    } else {
        None
    };
    let is_destroy = matches!(request, Request::Destroy);
    if is_destroy {
        state.ime.remove_text_input_instance(&resource_id);
    }

    commit_serial.map(|serial| TextInputCommit {
        id: resource_id,
        serial,
        pending_enable,
        focused,
    })
}
impl TextInputCommit {
    pub(super) fn finish(self, state: &mut KylverState, resource: &ZwpTextInputV3) {
        // Smithay 0.7 only emits `zwp_text_input_v3.done` when the IME daemon issues
        // `zwp_input_method_v2.commit`, never in response to client-side `zwp_text_input_v3.commit`.
        // Emit `done(serial)` here so clients waiting for their commit serial to advance (e.g.
        // JetBrains IDEs) do not stall when no IME is running or when the IME does not reply.
        if !state.core.is_locked() && self.focused {
            state.ime.acknowledge_commit(resource, self);
        }
    }
}
impl ImeState {
    pub(super) fn track_input_method_request(&mut self, request: &zwp_input_method_v2::Request) {
        match request {
            zwp_input_method_v2::Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                if self.active_text_input_id.is_some() {
                    self.im_has_pending_events = true;
                    self.pending_im_preedit = if text.is_empty() {
                        None
                    } else {
                        Some(ActivePreedit {
                            text: text.clone(),
                            cursor_begin: *cursor_begin,
                            cursor_end: *cursor_end,
                        })
                    };
                }
            }
            zwp_input_method_v2::Request::CommitString { .. }
            | zwp_input_method_v2::Request::DeleteSurroundingText { .. } => {
                if self.active_text_input_id.is_some() {
                    self.im_has_pending_events = true;
                }
            }
            zwp_input_method_v2::Request::Commit { .. } => {
                self.im_has_pending_events = false;
                self.active_im_preedit = self.pending_im_preedit.take();
            }
            _ => {}
        }
    }
}
