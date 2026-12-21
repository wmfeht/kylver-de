// SPDX-License-Identifier: MIT

//! XKB keymaps, modifier state, and keyboard dispatch.

use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use rune::{Key, KeyEvent, KeyModifierState, Mods};
use wayland_client::protocol::wl_keyboard;
use xkbcommon::xkb;

use super::{WaylandEvent, WaylandShellState};

/// Active key-repeat scheduling parameters received from `wl_keyboard.repeat_info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRepeatInfo {
    /// Repeat rate in characters per second (`0` disables key repeat).
    pub rate_hz: i32,
    /// Initial delay before repeating begins, in milliseconds.
    pub delay_ms: i32,
}

impl Default for KeyRepeatInfo {
    fn default() -> Self {
        Self {
            rate_hz: 25,
            delay_ms: 400,
        }
    }
}

/// Maximum XKB keymap payload size read safely from a compositor-provided keymap FD (16 MiB).
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct XkbState {
    context: xkb::Context,
    pub(super) keymap: Option<xkb::Keymap>,
    pub(super) state: Option<xkb::State>,
    mods: Mods,
    mod_state: KeyModifierState,
}

impl XkbState {
    pub(super) const fn mods(&self) -> Mods {
        self.mods
    }

    pub(super) fn new() -> Self {
        Self {
            context: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            keymap: None,
            state: None,
            mods: Mods::default(),
            mod_state: KeyModifierState::default(),
        }
    }

    pub(super) fn load_keymap_fd(&mut self, fd: OwnedFd, size: u32) {
        let size_usize = size as usize;
        if size_usize == 0 || size_usize > MAX_KEYMAP_BYTES {
            tracing::warn!(size, "ignoring out-of-range XKB keymap payload");
            return;
        }
        let file = File::from(fd);
        let mut buf = vec![0_u8; size_usize];
        if let Err(err) = file.read_exact_at(&mut buf, 0) {
            tracing::warn!(error = %err, "failed to read XKB keymap from compositor fd");
            return;
        }
        if let Some(nul) = buf.iter().position(|&b| b == 0) {
            buf.truncate(nul);
        }
        let Ok(keymap_str) = String::from_utf8(buf) else {
            tracing::warn!("compositor XKB keymap is not valid UTF-8");
            return;
        };
        if let Some(keymap) = xkb::Keymap::new_from_string(
            &self.context,
            keymap_str,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            let state = xkb::State::new(&keymap);
            self.keymap = Some(keymap);
            self.state = Some(state);
        } else {
            tracing::warn!("failed to compile compositor XKB keymap");
        }
    }

    fn update_modifiers(&mut self, [depressed, latched, locked]: [u32; 3], group: u32) {
        let Some(state) = &mut self.state else {
            return;
        };
        state.update_mask(depressed, latched, locked, 0, 0, group);
        let eff = xkb::STATE_MODS_EFFECTIVE;
        let shift = state.mod_name_is_active(xkb::MOD_NAME_SHIFT, eff);
        let ctrl = state.mod_name_is_active(xkb::MOD_NAME_CTRL, eff);
        let alt = state.mod_name_is_active(xkb::MOD_NAME_ALT, eff);
        let logo = state.mod_name_is_active(xkb::MOD_NAME_LOGO, eff);
        let caps_lock = state.mod_name_is_active(xkb::MOD_NAME_CAPS, eff);
        let num_lock = state.mod_name_is_active(xkb::MOD_NAME_NUM, eff);
        let alt_graph = state.mod_name_is_active(xkb::MOD_NAME_ISO_LEVEL3_SHIFT, eff);
        let scroll_lock = state.led_name_is_active(xkb::LED_NAME_SCROLL);

        self.mods = Mods {
            shift,
            // On Linux, Ctrl is the platform primary shortcut modifier (`cmd`).
            cmd: ctrl,
            alt,
            ctrl,
            logo,
        };
        self.mod_state = KeyModifierState::default()
            .with_caps_lock(caps_lock)
            .with_num_lock(num_lock)
            .with_scroll_lock(scroll_lock)
            .with_alt_graph(alt_graph);
    }

    fn translate_key(&self, raw_keycode: u32) -> Option<(KeyEvent, bool)> {
        let state = self.state.as_ref()?;
        let xkb_code = xkb::Keycode::new(raw_keycode.saturating_add(8));
        let keysym = state.key_get_one_sym(xkb_code);
        let utf8 = state.key_get_utf8(xkb_code);
        let repeats = self
            .keymap
            .as_ref()
            .is_some_and(|km| km.key_repeats(xkb_code));
        let event = translate_xkb_key(keysym.raw(), &utf8, self.mods)?;
        Some((event, repeats))
    }
}

impl WaylandShellState {
    /// Returns the compositor's latest [`KeyRepeatInfo`].
    #[must_use]
    pub const fn repeat_info(&self) -> KeyRepeatInfo {
        self.repeat_info
    }

    pub(super) fn keyboard_modifiers(&mut self, masks: [u32; 3], group: u32) {
        self.xkb.update_modifiers(masks, group);
        self.events.push_back(WaylandEvent::KeyboardModifiers {
            surface_id: self.keyboard_focus.clone(),
            mods: self.xkb.mods,
            mod_state: self.xkb.mod_state,
        });
    }

    pub(super) fn keyboard_key(&mut self, key: u32, key_state: wl_keyboard::KeyState) {
        let Some(surface_id) = self.keyboard_focus.clone() else {
            return;
        };
        let pressed = key_state == wl_keyboard::KeyState::Pressed;
        if let Some((ev, repeats)) = self.xkb.translate_key(key) {
            self.events.push_back(WaylandEvent::KeyboardKey {
                surface_id,
                raw_keycode: key,
                event: ev,
                pressed,
                repeats,
            });
        }
    }
}

/// Translates an XKB `(keysym, utf8, mods)` triple into a Rune [`KeyEvent`].
#[must_use]
pub fn translate_xkb_key(keysym: u32, utf8: &str, mods: Mods) -> Option<KeyEvent> {
    let key = special_key(keysym)
        .or_else(|| shortcut_key(keysym, mods))
        .or_else(|| printable_key(keysym, utf8))?;
    Some(KeyEvent { key, mods })
}

fn special_key(keysym: u32) -> Option<Key> {
    use xkb::keysyms;

    match keysym {
        keysyms::KEY_Escape => Some(Key::Escape),
        keysyms::KEY_Return | keysyms::KEY_KP_Enter => Some(Key::Enter),
        keysyms::KEY_BackSpace => Some(Key::Backspace),
        keysyms::KEY_Delete | keysyms::KEY_KP_Delete => Some(Key::Delete),
        keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab | keysyms::KEY_KP_Tab => Some(Key::Tab),
        keysyms::KEY_Left | keysyms::KEY_KP_Left => Some(Key::Left),
        keysyms::KEY_Right | keysyms::KEY_KP_Right => Some(Key::Right),
        keysyms::KEY_Up | keysyms::KEY_KP_Up => Some(Key::Up),
        keysyms::KEY_Down | keysyms::KEY_KP_Down => Some(Key::Down),
        keysyms::KEY_Home | keysyms::KEY_KP_Home => Some(Key::Home),
        keysyms::KEY_End | keysyms::KEY_KP_End => Some(Key::End),
        keysyms::KEY_Page_Up | keysyms::KEY_KP_Page_Up => Some(Key::PageUp),
        keysyms::KEY_Page_Down | keysyms::KEY_KP_Page_Down => Some(Key::PageDown),
        keysyms::KEY_Insert | keysyms::KEY_KP_Insert => Some(Key::Insert),
        keysyms::KEY_Print => Some(Key::PrintScreen),
        keysyms::KEY_Pause => Some(Key::Pause),
        keysyms::KEY_Caps_Lock => Some(Key::CapsLock),
        keysyms::KEY_Num_Lock => Some(Key::NumLock),
        keysyms::KEY_Scroll_Lock => Some(Key::ScrollLock),
        keysyms::KEY_Menu => Some(Key::ContextMenu),
        keysyms::KEY_XF86Back => Some(Key::BrowserBack),
        keysyms::KEY_XF86Forward => Some(Key::BrowserForward),
        keysyms::KEY_F1..=keysyms::KEY_F24 => {
            let n = (keysym - keysyms::KEY_F1 + 1) as u8;
            Some(Key::Function(n))
        }
        _ => None,
    }
}

fn printable_keysym(keysym: u32) -> Option<char> {
    let codepoint = xkb::keysym_to_utf32(xkb::Keysym::new(keysym));
    char::from_u32(codepoint).filter(|ch| !ch.is_control())
}

// Handle Linux primary shortcut chords (Ctrl+<char>) cleanly as `Key::Command(ch)` when
// Alt is not held (Ctrl+Alt may represent AltGr on international layouts).
fn shortcut_key(keysym: u32, mods: Mods) -> Option<Key> {
    if !mods.ctrl || mods.alt {
        return None;
    }
    let lower = printable_keysym(keysym)?.to_ascii_lowercase();
    Some(if lower == ' ' {
        Key::Text(" ".to_owned())
    } else {
        Key::Command(lower)
    })
}

fn printable_key(keysym: u32, utf8: &str) -> Option<Key> {
    // Printable UTF-8 text from XKB state (filtering out raw ASCII control characters).
    let filtered: String = utf8.chars().filter(|&c| !c.is_control()).collect();
    if !filtered.is_empty() {
        return Some(Key::Text(filtered));
    }
    // Modified chords like Alt+1 may have a printable keysym but no UTF-8 text.
    printable_keysym(keysym).map(|ch| Key::Text(ch.to_string()))
}
