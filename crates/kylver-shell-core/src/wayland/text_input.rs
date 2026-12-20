// SPDX-License-Identifier: MIT

//! Double-buffered text input and compositor request planning.

use wayland_client::backend::ObjectId;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose, ZwpTextInputV3,
};

use super::WaylandShellState;
use crate::surface::PanelImeState;
use wayland_client::QueueHandle;

/// Committed event produced by [`TextInputV3State`] after `enter`, `leave`, or double-buffered
/// `done` application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    /// `zwp_text_input_v3.enter` (`entered = true`) or `leave` (`entered = false`).
    Focus {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// `true` on `enter`, `false` on `leave`.
        entered: bool,
    },
    /// Committed `delete_surrounding_text` applied first on `done`.
    DeleteSurrounding {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// Number of bytes to delete before the caret.
        before_length: u32,
        /// Number of bytes to delete after the caret.
        after_length: u32,
    },
    /// Committed `commit_string` applied second on `done`.
    Commit {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// Committed UTF-8 text.
        text: String,
    },
    /// Committed `preedit_string` applied third on `done`.
    Preedit {
        /// Target `wl_surface` object ID.
        surface_id: ObjectId,
        /// Active preedit UTF-8 string (`None` or empty clears composition).
        text: Option<String>,
        /// Byte offset of preedit cursor start (negative hides the cursor).
        cursor_begin: i32,
        /// Byte offset of preedit cursor end (negative hides the cursor).
        cursor_end: i32,
    },
}

/// Outgoing `zwp_text_input_v3` protocol request planned by [`TextInputV3State::plan_sync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputRequest {
    /// `zwp_text_input_v3.enable`.
    Enable,
    /// `zwp_text_input_v3.disable`.
    Disable,
    /// `zwp_text_input_v3.set_content_type(hint, purpose)`.
    SetContentType {
        /// When `true`, sends `(ContentHint::SensitiveData, ContentPurpose::Password)`; otherwise
        /// sends `(ContentHint::None, ContentPurpose::Normal)`.
        secure: bool,
    },
    /// `zwp_text_input_v3.set_cursor_rectangle(x, y, width, height)` with non-negative dimensions.
    SetCursorRectangle {
        /// Surface-local logical X coordinate.
        x: i32,
        /// Surface-local logical Y coordinate.
        y: i32,
        /// Non-negative logical width.
        width: i32,
        /// Non-negative logical height.
        height: i32,
    },
    /// `zwp_text_input_v3.commit` carrying the incremented client commit serial.
    Commit {
        /// Client commit counter corresponding to future `done(serial)` events.
        serial: u32,
    },
}

/// Executes a planned batch of [`TextInputRequest`]s against a live `zwp_text_input_v3` proxy.
pub fn apply_text_input_requests(proxy: &ZwpTextInputV3, requests: &[TextInputRequest]) {
    for &req in requests {
        match req {
            TextInputRequest::Enable => proxy.enable(),
            TextInputRequest::Disable => proxy.disable(),
            TextInputRequest::SetContentType { secure } => {
                let (hint, purpose) = if secure {
                    (ContentHint::SensitiveData, ContentPurpose::Password)
                } else {
                    (ContentHint::None, ContentPurpose::Normal)
                };
                proxy.set_content_type(hint, purpose);
            }
            TextInputRequest::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                proxy.set_cursor_rectangle(x, y, width.max(0), height.max(0));
            }
            TextInputRequest::Commit { .. } => proxy.commit(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingPreedit {
    text: Option<String>,
    cursor_begin: i32,
    cursor_end: i32,
}

/// Pure `zwp_text_input_v3` client double-buffered state machine shared by `kylver-shell-core`
/// and `kylver-settings`.
///
/// Incoming `preedit_string`, `commit_string`, and `delete_surrounding_text` events are buffered
/// without side effects until `done(serial)` arrives, then applied in exact protocol order
/// (`delete_surrounding_text` -> `commit_string` -> `preedit_string`) and cleared.
#[derive(Clone, Debug, Default)]
pub struct TextInputV3State {
    focused_surface: Option<ObjectId>,
    pending_preedit: Option<PendingPreedit>,
    pending_commit: Option<Option<String>>,
    pending_delete: Option<(u32, u32)>,
    active_preedit: bool,
    last_sent: Option<PanelImeState>,
    commit_serial: u32,
    last_done_serial: Option<u32>,
}

impl TextInputV3State {
    /// Creates an empty, unfocused [`TextInputV3State`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the `wl_surface` [`ObjectId`] that currently holds `zwp_text_input_v3` focus.
    #[must_use]
    pub const fn focused_surface(&self) -> Option<&ObjectId> {
        self.focused_surface.as_ref()
    }

    /// Returns the number of `zwp_text_input_v3.commit` requests issued by this client so far.
    #[must_use]
    pub const fn commit_serial(&self) -> u32 {
        self.commit_serial
    }

    /// Returns the most recent `serial` observed in a `zwp_text_input_v3.done` event, if any.
    #[must_use]
    pub const fn last_done_serial(&self) -> Option<u32> {
        self.last_done_serial
    }

    /// Handles `zwp_text_input_v3.enter(surface)`, clearing stale buffers and last-sent state so
    /// the next [`Self::plan_sync`] cleanly establishes the focused surface's input state.
    pub fn on_enter(&mut self, surface_id: ObjectId) -> TextInputEvent {
        self.update_focus(surface_id, true)
    }

    /// Handles `zwp_text_input_v3.leave(surface)`, clearing pending state and resetting last-sent
    /// sync tracking when `surface_id` matches the currently focused surface so subsequent
    /// re-entry re-enables cleanly while stale leaves cannot clobber a newly entered surface.
    pub fn on_leave(&mut self, surface_id: ObjectId) -> TextInputEvent {
        self.update_focus(surface_id, false)
    }

    fn update_focus(&mut self, surface_id: ObjectId, entered: bool) -> TextInputEvent {
        if entered || self.focused_surface() == Some(&surface_id) {
            self.focused_surface = entered.then(|| surface_id.clone());
            self.reset_composition();
        }
        TextInputEvent::Focus {
            surface_id,
            entered,
        }
    }

    /// Clears state when `zwp_text_input_manager_v3` is removed from the registry, returning a
    /// synthetic leave [`TextInputEvent::Focus`] if a surface was entered.
    pub fn on_global_removed(&mut self) -> Option<TextInputEvent> {
        self.reset_composition();
        self.focused_surface
            .take()
            .map(|surface_id| TextInputEvent::Focus {
                surface_id,
                entered: false,
            })
    }

    /// Buffers a double-buffered `zwp_text_input_v3.preedit_string` event without emitting yet.
    pub fn on_preedit_string(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        self.pending_preedit = Some(PendingPreedit {
            text,
            cursor_begin,
            cursor_end,
        });
    }

    /// Buffers a double-buffered `zwp_text_input_v3.commit_string` event without emitting yet.
    pub fn on_commit_string(&mut self, text: Option<String>) {
        self.pending_commit = Some(text);
    }

    /// Buffers a double-buffered `zwp_text_input_v3.delete_surrounding_text` event without
    /// emitting yet.
    pub fn on_delete_surrounding_text(&mut self, before_length: u32, after_length: u32) {
        self.pending_delete = Some((before_length, after_length));
    }

    /// Applies buffered `delete_surrounding_text` -> `commit_string` -> `preedit_string` events in
    /// exact `text-input-unstable-v3` order on `done(serial)` and clears all pending buffers.
    ///
    /// Per the `text-input-unstable-v3` specification, a `done` event whose `serial` differs from
    /// [`Self::commit_serial`] still evaluates and applies its pending edits normally so committed
    /// text is never lost.
    pub fn on_done(&mut self, serial: u32) -> Vec<TextInputEvent> {
        let delete = self.pending_delete.take();
        let commit = self.pending_commit.take();
        let preedit = self.pending_preedit.take();
        self.last_done_serial = Some(serial);

        if serial != self.commit_serial {
            tracing::debug!(
                serial,
                commit_serial = self.commit_serial,
                "zwp_text_input_v3.done serial differs from client commit count; applying edits per spec"
            );
        }

        let Some(surface_id) = self.focused_surface.clone() else {
            return Vec::new();
        };

        let mut emitted = Vec::new();

        // 1. Delete requested surrounding text.
        if let Some((before_length, after_length)) =
            delete.filter(|&(before, after)| before > 0 || after > 0)
        {
            emitted.push(TextInputEvent::DeleteSurrounding {
                surface_id: surface_id.clone(),
                before_length,
                after_length,
            });
        }

        // 2. Insert commit string at the caret.
        let commit = commit.flatten().filter(|text| !text.is_empty());
        let committed_nonempty = commit.is_some();
        if let Some(text) = commit {
            emitted.push(TextInputEvent::Commit {
                surface_id: surface_id.clone(),
                text,
            });
        }

        // 3. Apply new preedit string (or clear an active preedit if omitted without a commit).
        if let Some(event) = self.finish_preedit(surface_id, preedit, committed_nonempty) {
            emitted.push(event);
        }

        emitted
    }

    fn finish_preedit(
        &mut self,
        surface_id: ObjectId,
        preedit: Option<PendingPreedit>,
        committed_nonempty: bool,
    ) -> Option<TextInputEvent> {
        let was_active = self.active_preedit;
        self.active_preedit = false;
        let preedit = match preedit {
            Some(p) => {
                self.active_preedit = p.text.as_deref().is_some_and(|s| !s.is_empty());
                p
            }
            None if was_active && !committed_nonempty => PendingPreedit {
                text: None,
                cursor_begin: 0,
                cursor_end: 0,
            },
            None => return None,
        };
        Some(TextInputEvent::Preedit {
            surface_id,
            text: preedit.text,
            cursor_begin: preedit.cursor_begin,
            cursor_end: preedit.cursor_end,
        })
    }

    /// Computes the minimal change-detected batch of [`TextInputRequest`]s required to bring the
    /// compositor's `zwp_text_input_v3` state in sync with `state`.
    ///
    /// Returns an empty `Vec` when no surface is focused or when state is unchanged. Moving the
    /// cursor rectangle within an already-enabled field with unchanged `secure` flag emits only
    /// `SetCursorRectangle` + `Commit` (without re-sending `Enable`, which would reset active CJK
    /// preedit composition).
    pub fn plan_sync(&mut self, state: PanelImeState) -> Vec<TextInputRequest> {
        if self.focused_surface.is_none() {
            return Vec::new();
        }

        let normalized = normalize_ime_state(state);
        if self.last_sent == Some(normalized) {
            return Vec::new();
        }

        // After `enter`, the compositor starts disabled. Only commit actual wire changes.
        let prev = self.last_sent.unwrap_or_default();
        let mut requests = Vec::new();
        if normalized.enabled {
            self.plan_enabled_field(prev, normalized, &mut requests);
        } else if prev.enabled {
            self.active_preedit = false;
            requests.push(TextInputRequest::Disable);
        }
        if !requests.is_empty() {
            self.commit_serial = self.commit_serial.wrapping_add(1);
            requests.push(TextInputRequest::Commit {
                serial: self.commit_serial,
            });
        }

        self.last_sent = Some(normalized);
        requests
    }

    fn plan_enabled_field(
        &mut self,
        prev: PanelImeState,
        field: PanelImeState,
        requests: &mut Vec<TextInputRequest>,
    ) {
        if !prev.enabled || prev.secure != field.secure {
            self.active_preedit = false;
            requests.push(TextInputRequest::Enable);
            requests.push(TextInputRequest::SetContentType {
                secure: field.secure,
            });
        }
        if let Some([x, y, width, height]) = field.cursor_rect {
            requests.push(TextInputRequest::SetCursorRectangle {
                x,
                y,
                width,
                height,
            });
        }
    }

    fn reset_composition(&mut self) {
        self.pending_preedit = None;
        self.pending_commit = None;
        self.pending_delete = None;
        self.active_preedit = false;
        self.last_sent = None;
    }
}

fn normalize_ime_state(state: PanelImeState) -> PanelImeState {
    if !state.enabled {
        return PanelImeState::default();
    }
    PanelImeState {
        cursor_rect: state
            .cursor_rect
            .map(|[x, y, w, h]| [x, y, w.max(0), h.max(0)]),
        ..state
    }
}

impl WaylandShellState {
    /// Returns `true` when `zwp_text_input_v3` has been created for the active `wl_seat`.
    #[must_use]
    pub const fn has_text_input(&self) -> bool {
        self.text_input.is_some()
    }

    /// Synchronizes `zwp_text_input_v3` enabled status, password/sensitive content hints, and
    /// surface-local caret rectangle for the currently entered surface.
    ///
    /// Returns `true` when protocol requests (ending in `commit`) were sent, or `false` when
    /// `zwp_text_input_v3` is unbound, no surface holds IME focus, or state is unchanged since
    /// the last commit.
    pub fn sync_text_input(
        &mut self,
        enabled: bool,
        secure: bool,
        cursor_rect: Option<[i32; 4]>,
    ) -> bool {
        let Some(proxy) = self.text_input.as_ref() else {
            return false;
        };
        let requests = self.text_input_state.plan_sync(PanelImeState {
            enabled,
            secure,
            cursor_rect,
        });
        if requests.is_empty() {
            return false;
        }
        apply_text_input_requests(proxy, &requests);
        true
    }

    pub(super) fn ensure_text_input(&mut self, qh: &QueueHandle<Self>) {
        if self.text_input.is_none()
            && let (Some(manager), Some(seat)) = (&self.text_input_manager, &self.seat)
        {
            self.text_input = Some(manager.get_text_input(seat, qh, ()));
        }
    }

    pub(super) fn destroy_text_input(&mut self) {
        if let Some(text_input) = self.text_input.take() {
            text_input.destroy();
        }
        if let Some(text_input_manager) = self.text_input_manager.take() {
            text_input_manager.destroy();
        }
    }
}
