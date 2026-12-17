// SPDX-License-Identifier: MIT

//! Read client keymaps and switch between virtual and physical seat keymaps.

use std::{
    fs::File,
    io::{self, Read},
    os::unix::{fs::FileExt, io::OwnedFd},
};

use kylver_protocol::ipc::KeyboardLockState;
use tracing::debug;

use super::{
    MAX_VIRTUAL_KEYMAP_BYTES, PhysicalKeymapCache, VirtualKeyboardId, apply_effective_modifiers,
};
use crate::{focus::FocusTarget, state::KylverState};

/// Safely reads up to `size` bytes from a Wayland keymap `OwnedFd` without `unsafe`, reading
/// from offset 0 via `pread` (`FileExt::read_at`) so un-rewound memfds work and the client's
/// shared file offset is untouched, and truncating at the first NUL byte so
/// `xkb::Keymap::new_from_string` cannot panic in `CString::new`.
pub(crate) fn read_keymap_from_fd(fd: OwnedFd, size: u32) -> Option<String> {
    let size_usize = usize::try_from(size).ok()?;
    if size_usize == 0 || size_usize > MAX_VIRTUAL_KEYMAP_BYTES {
        debug!(size, "ignoring virtual keyboard keymap with invalid size");
        return None;
    }

    let mut bytes = vec![0_u8; size_usize];
    read_keymap_bytes(File::from(fd), &mut bytes, size)?;
    if let Some(nul_pos) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul_pos);
    }
    if bytes.is_empty() {
        return None;
    }

    String::from_utf8(bytes).ok()
}

fn read_keymap_bytes(file: File, bytes: &mut Vec<u8>, size: u32) -> Option<()> {
    let mut filled = 0_usize;
    while filled < bytes.len() {
        let offset = u64::try_from(filled).ok()?;
        match file.read_at(&mut bytes[filled..], offset) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => {
                debug!(
                    ?err,
                    "pread on virtual keyboard keymap fd failed; trying sequential read"
                );
                if filled != 0 {
                    return None;
                }
                bytes.clear();
                file.take(u64::from(size)).read_to_end(bytes).ok()?;
                return Some(());
            }
        }
    }
    bytes.truncate(filled);
    Some(())
}

/// Ensures the cached physical keymap string is populated in [`super::VirtualKeyboardRegistry`].
fn ensure_physical_keymap_cached(state: &mut KylverState) {
    if state.virtual_keyboards.physical_keymap_cache.is_none()
        && let Some((text, keymap)) = state.xkb_runtime.compile_physical_keymap()
    {
        state.virtual_keyboards.physical_keymap_cache = Some(PhysicalKeymapCache { text, keymap });
    }
}

/// Restores the physical seat XKB keymap onto `state.keyboard` if a custom virtual keyboard keymap
/// is currently installed, re-applying physical locks (`CapsLock` / `NumLock`) and any live
/// virtual-keyboard modifiers while respecting lock-screen focus isolation.
pub(crate) fn restore_physical_keymap_if_virtual_active(state: &mut KylverState) -> bool {
    if !state.virtual_keyboards.has_active_virtual_keymap() {
        return false;
    }
    if state.core.is_locked() {
        let _ = state.poll_session_lock();
        state.sync_lock_keyboard_focus();
    }
    let allow_focus_delivery = !state.core.is_locked()
        || matches!(
            state.keyboard.current_focus(),
            Some(FocusTarget::LockSurface(_))
        );

    state.virtual_keyboards.clear_active_virtual_keymap();
    let xkb_runtime = std::mem::take(&mut state.xkb_runtime);
    let keyboard = state.keyboard.clone();
    let restored = xkb_runtime.restore_physical_keymap(state, &keyboard);
    state.xkb_runtime = xkb_runtime;
    if restored {
        state.modifiers = keyboard.modifier_state();
        state.keyboard_locks = KeyboardLockState {
            caps_lock: state.modifiers.caps_lock,
            num_lock: state.modifiers.num_lock,
        };
        let _ = state.sync_led_state_from_keyboard();
        apply_effective_modifiers(state, allow_focus_delivery);
    }
    restored
}

/// Ensures `state.keyboard` has the appropriate keymap installed for `vk_id` before dispatching a
/// virtual keyboard `key` or `modifiers` request.
///
/// When the virtual keyboard uploaded a keymap identical to the seat's physical keymap, the
/// physical keymap is kept in place (or restored if another virtual keyboard had installed a
/// custom keymap), avoiding redundant `wl_keyboard::keymap` broadcasts.
pub(super) fn ensure_virtual_keymap_active(state: &mut KylverState, vk_id: VirtualKeyboardId) {
    ensure_physical_keymap_cached(state);

    let Some((vk_text, vk_gen, ime_owned)) = state
        .virtual_keyboards
        .instances
        .get(&vk_id)
        .and_then(|inst| {
            let ime_owned = state.ime.input_method_client_id() == Some(&inst.client_id);
            inst.keymap_text
                .clone()
                .map(|text| (text, inst.keymap_generation, ime_owned))
        })
    else {
        return;
    };

    let matches_physical = state
        .virtual_keyboards
        .physical_keymap_cache
        .as_ref()
        .is_some_and(|cache| cache.text == vk_text);

    if matches_physical {
        if state.virtual_keyboards.has_active_virtual_keymap() {
            let _ = restore_physical_keymap_if_virtual_active(state);
        }
        return;
    }

    if state
        .virtual_keyboards
        .active_virtual_keymap
        .is_some_and(|(active_id, active_gen, _)| active_id == vk_id && active_gen == vk_gen)
    {
        return;
    }

    // Snapshot physical modifiers before swapping away from the physical keymap.
    if !state.virtual_keyboards.has_active_virtual_keymap()
        && !state.virtual_keyboards.has_active_vk_modifiers()
    {
        state
            .virtual_keyboards
            .set_physical_mods(state.keyboard.modifier_state());
    }

    let keyboard = state.keyboard.clone();
    if let Err(err) = keyboard.set_keymap_from_string(state, vk_text) {
        debug!(
            ?err,
            "failed to install virtual keyboard keymap on seat keyboard"
        );
        return;
    }
    state.virtual_keyboards.active_virtual_keymap = Some((vk_id, vk_gen, ime_owned));
    apply_effective_modifiers(state, true);
}
