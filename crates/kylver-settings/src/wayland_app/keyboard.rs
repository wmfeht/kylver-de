// SPDX-License-Identifier: MIT

//! Convert Wayland keymaps and modifier masks into Rune key events.

use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use kylver_shell_core::wayland::translate_xkb_key;
use rune::{KeyEvent, KeyModifierState, Mods};
use xkbcommon::xkb;

/// Maximum XKB keymap payload accepted from the compositor FD (16 MiB).
const MAX_KEYMAP_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct ModifierMask {
    pub(super) depressed: u32,
    pub(super) latched: u32,
    pub(super) locked: u32,
    pub(super) group: u32,
}

pub(super) struct XkbState {
    context: xkb::Context,
    keymap: Option<xkb::Keymap>,
    state: Option<xkb::State>,
    pub(super) mods: Mods,
    pub(super) mod_state: KeyModifierState,
}

impl XkbState {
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
            tracing::warn!(error = %err, "failed to read XKB keymap fd");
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
        }
    }

    pub(super) fn update_modifiers(&mut self, mask: ModifierMask) {
        let Some(state) = &mut self.state else {
            return;
        };
        state.update_mask(mask.depressed, mask.latched, mask.locked, 0, 0, mask.group);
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

    pub(super) fn translate_key(&self, raw_keycode: u32) -> Option<(KeyEvent, bool)> {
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
