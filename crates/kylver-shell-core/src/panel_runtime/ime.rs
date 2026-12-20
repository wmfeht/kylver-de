// SPDX-License-Identifier: MIT

//! Wayland text input events and Rune caret state.

use rune::Ime;

use super::{CpuPanelRuntime, PanelImeState};

impl<S: 'static> CpuPanelRuntime<S> {
    /// Notifies Rune that Wayland `zwp_text_input_v3` IME focus entered (`true`) or left (`false`).
    ///
    /// Leaving IME focus cleanly commits/closes any active composition via
    /// [`rune::Runtime::finish_composition`] before notifying [`Ime::Disabled`].
    pub fn ime_focus(&mut self, entered: bool) {
        if entered {
            self.runtime.ime(Ime::Enabled);
        } else {
            self.runtime.finish_composition();
            self.runtime.ime(Ime::Disabled);
        }
        self.dirty = true;
    }

    /// Forwards a committed `zwp_text_input_v3` preedit string and byte cursor range into Rune.
    ///
    /// Negative `cursor_begin` or `cursor_end` hides the preedit cursor (`None`); non-negative
    /// offsets are clamped onto valid UTF-8 character boundaries before calling [`rune::Runtime::ime`].
    pub fn ime_preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        let preedit = text.unwrap_or_default();
        let cursor = if cursor_begin < 0 || cursor_end < 0 {
            None
        } else {
            let a = clamp_utf8_boundary(&preedit, cursor_begin as usize);
            let b = clamp_utf8_boundary(&preedit, cursor_end as usize);
            Some((a.min(b), a.max(b)))
        };
        self.runtime.ime(Ime::Preedit(preedit, cursor, Vec::new()));
        self.dirty = true;
    }

    /// Forwards committed `zwp_text_input_v3` text into Rune's focused text input.
    pub fn ime_commit(&mut self, text: String) {
        self.runtime.ime(Ime::Commit(text));
        self.dirty = true;
    }

    /// Handles a `zwp_text_input_v3` `delete_surrounding_text` request.
    ///
    /// Because `kylver-shell` and `kylver-settings` do not advertise `set_surrounding_text`,
    /// byte-based surrounding-text deletion is unsupported; this method safely clears any active
    /// preedit per `text-input-unstable-v3` `done` step 1 when an editable non-secure input holds
    /// focus, and is a strict no-op when `before_length == 0 && after_length == 0`, when a secure
    /// password field holds focus, or when no editable text input is focused.
    pub fn ime_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        if before_length == 0 && after_length == 0 {
            return;
        }
        if self.runtime.has_secure_focus() || self.runtime.ime_area.is_none() {
            return;
        }
        tracing::debug!(
            panel_id = %self.panel_id,
            before_length,
            after_length,
            "ignoring delete_surrounding_text because set_surrounding_text is not advertised"
        );
        self.runtime
            .ime(Ime::Preedit(String::new(), None, Vec::new()));
        self.dirty = true;
    }

    /// Computes this panel's active [`PanelImeState`] from Rune's live focus, secure-input flag,
    /// and painted caret rectangle (`runtime.ime_area`).
    #[must_use]
    pub fn ime_state(&self) -> PanelImeState {
        let secure = self.runtime.has_secure_focus();
        let cursor_rect = self.runtime.ime_area.map(ime_area_to_i32_rect);
        let enabled = cursor_rect.is_some() || secure;
        PanelImeState {
            enabled,
            secure,
            cursor_rect,
        }
    }
}

fn clamp_utf8_boundary(text: &str, idx: usize) -> usize {
    let mut pos = idx.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn ime_area_to_i32_rect([x, y, w, h]: [f32; 4]) -> [i32; 4] {
    let rx = if x.is_finite() { x.round() as i32 } else { 0 };
    let ry = if y.is_finite() { y.round() as i32 } else { 0 };
    let rw = if w.is_finite() && w > 0.0 {
        w.ceil() as i32
    } else {
        0
    };
    let rh = if h.is_finite() && h > 0.0 {
        h.ceil() as i32
    } else {
        0
    };
    [rx, ry, rw, rh]
}
