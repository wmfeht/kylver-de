// SPDX-License-Identifier: MIT

//! Decode wl_keyboard events against the keymap the client actually received.
use std::{fs::File, io::Read, os::fd::OwnedFd};

use smithay::{backend::input::Keycode, input::keyboard::xkb};
use wayland_client::{
    WEnum,
    protocol::wl_keyboard::{self, WlKeyboard},
};

use super::FullInputClient;

// Linux evdev keycodes (before +8 XKB offset).
pub(crate) const EVDEV_KEY_Y: u32 = 21;
pub(crate) const EVDEV_KEY_LEFTCTRL: u32 = 29;
pub(crate) const EVDEV_KEY_A: u32 = 30;
pub(crate) const EVDEV_KEY_LEFTSHIFT: u32 = 42;
pub(crate) const EVDEV_KEY_N: u32 = 49;
pub(crate) const EVDEV_KEY_LEFTALT: u32 = 56;
pub(crate) const EVDEV_KEY_SPACE: u32 = 57;
pub(crate) const EVDEV_KEY_CAPSLOCK: u32 = 58;
pub(crate) const EVDEV_KEY_F2: u32 = 60;
pub(crate) const EVDEV_KEY_LEFTMETA: u32 = 125;

pub(crate) fn xkb_keycode(evdev: u32) -> Keycode {
    Keycode::new(evdev.saturating_add(8))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyDelivery {
    pub(crate) key: u32,
    pub(crate) pressed: bool,
    pub(crate) keysym_raw: Option<u32>,
    pub(crate) mods_depressed: u32,
    pub(crate) group: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModifierDelivery {
    pub(crate) depressed: u32,
    pub(crate) latched: u32,
    pub(crate) locked: u32,
    pub(crate) group: u32,
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ModifierDeliveryState {
    pub(crate) depressed: u32,
    pub(crate) group: u32,
}

dispatch!(FullInputClient, WlKeyboard, keyboard_event);

impl FullInputClient {
    fn keyboard_event(&mut self, event: wl_keyboard::Event) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } if size > 0 => {
                if let Some(state) = read_keymap(fd, size) {
                    self.xkb_state = Some(state);
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                self.record_modifiers(ModifierDelivery {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                });
            }
            wl_keyboard::Event::Key { key, state, .. } => {
                self.record_key(
                    key,
                    matches!(state, WEnum::Value(wl_keyboard::KeyState::Pressed)),
                );
            }
            _ => {}
        }
    }

    fn record_modifiers(&mut self, mods: ModifierDelivery) {
        self.last_mods = ModifierDeliveryState {
            depressed: mods.depressed,
            group: mods.group,
        };
        if let Some(state) = self.xkb_state.as_mut() {
            state.update_mask(mods.depressed, mods.latched, mods.locked, 0, 0, mods.group);
        }
        self.modifiers_log.push(mods);
    }

    fn record_key(&mut self, key: u32, pressed: bool) {
        let keysym_raw = self
            .xkb_state
            .as_ref()
            .map(|xkb_st| xkb_st.key_get_one_sym(xkb_keycode(key)).raw());
        self.keys.push(KeyDelivery {
            key,
            pressed,
            keysym_raw,
            mods_depressed: self.last_mods.depressed,
            group: self.last_mods.group,
        });
    }
}

fn read_keymap(fd: OwnedFd, size: u32) -> Option<xkb::State> {
    let mut file = File::from(fd);
    let mut buf = vec![0_u8; size as usize];
    file.read_exact(&mut buf).ok()?;
    while buf.last() == Some(&0) {
        buf.pop();
    }
    let keymap_str = String::from_utf8(buf).ok()?;
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &ctx,
        keymap_str,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    Some(xkb::State::new(&keymap))
}

pub(crate) fn compile_keymap(ctx: &xkb::Context, layout: &str, diagnostic: &str) -> xkb::Keymap {
    xkb::Keymap::new_from_names(ctx, "", "", layout, "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
        .expect(diagnostic)
}
