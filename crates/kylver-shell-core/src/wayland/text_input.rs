// SPDX-License-Identifier: MIT

use wayland_client::backend::ObjectId;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose, ZwpTextInputV3,
};

use super::WaylandShellState;
use crate::surface::PanelImeState;
use wayland_client::QueueHandle;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextInputEvent {
    Focus {
        surface_id: ObjectId,
        entered: bool,
    },
    DeleteSurrounding {
        surface_id: ObjectId,
        before_length: u32,
        after_length: u32,
    },
    Commit {
        surface_id: ObjectId,
        text: String,
    },
    Preedit {
        surface_id: ObjectId,
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputRequest {
    Enable,
    Disable,
    SetContentType {
        secure: bool,
    },
    SetCursorRectangle {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Commit {
        serial: u32,
    },
}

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
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn focused_surface(&self) -> Option<&ObjectId> {
        self.focused_surface.as_ref()
    }

    #[must_use]
    pub const fn commit_serial(&self) -> u32 {
        self.commit_serial
    }

    #[must_use]
    pub const fn last_done_serial(&self) -> Option<u32> {
        self.last_done_serial
    }

    pub fn on_enter(&mut self, surface_id: ObjectId) -> TextInputEvent {
        self.update_focus(surface_id, true)
    }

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

    pub fn on_global_removed(&mut self) -> Option<TextInputEvent> {
        self.reset_composition();
        self.focused_surface
            .take()
            .map(|surface_id| TextInputEvent::Focus {
                surface_id,
                entered: false,
            })
    }

    pub fn on_preedit_string(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        self.pending_preedit = Some(PendingPreedit {
            text,
            cursor_begin,
            cursor_end,
        });
    }

    pub fn on_commit_string(&mut self, text: Option<String>) {
        self.pending_commit = Some(text);
    }

    pub fn on_delete_surrounding_text(&mut self, before_length: u32, after_length: u32) {
        self.pending_delete = Some((before_length, after_length));
    }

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
    #[must_use]
    pub const fn has_text_input(&self) -> bool {
        self.text_input.is_some()
    }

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
