// SPDX-License-Identifier: MIT

//! Server-side `zwp_virtual_keyboard_manager_v1` / `zwp_virtual_keyboard_v1` handler that routes
//! virtual-keyboard keystrokes through [`KylverState::handle_key_event`] (compositor keybinds,
//! lock-screen isolation, idle tracking) while preserving custom XKB keymaps (e.g. `wtype`),
//! avoiding IME grab recursion, and cleanly releasing held keys and restoring physical keyboard
//! modifiers and keymap when a virtual keyboard is destroyed or disconnects.

mod keymap;
mod keys;
mod modifiers;

use std::{collections::HashMap, fmt, os::unix::io::OwnedFd};

use smithay::{
    backend::input::Keycode,
    input::{
        Seat,
        keyboard::{ModifiersState, xkb},
    },
    reexports::{
        wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
            zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
            zwp_virtual_keyboard_v1::{self, Error as VirtualKeyboardError, ZwpVirtualKeyboardV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientId, GlobalId},
            protocol::wl_keyboard::KeymapFormat,
        },
    },
};
use tracing::debug;

use self::{
    keymap::ensure_virtual_keymap_active,
    keys::PressedVirtualKey,
    modifiers::{apply_effective_modifiers, dispatch_modifiers, has_any_modifier_flag},
};
pub(crate) use self::{
    keymap::{read_keymap_from_fd, restore_physical_keymap_if_virtual_active},
    modifiers::reconcile_modifiers_for_physical_layout,
};
use crate::{focus::FocusTarget, state::KylverState};

const MANAGER_VERSION: u32 = 1;

/// Upper bound on keymap file size accepted over `zwp_virtual_keyboard_v1::keymap` (4 MiB).
pub const MAX_VIRTUAL_KEYMAP_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of simultaneously tracked pressed keys per `zwp_virtual_keyboard_v1` instance.
pub const MAX_TRACKED_VK_PRESSED_KEYS: usize = 64;

/// Server-side `zwp_virtual_keyboard_manager_v1` global handle.
#[derive(Debug)]
pub struct VirtualKeyboardManagerState {
    global: GlobalId,
}

/// Global user data storing the client visibility filter for `zwp_virtual_keyboard_manager_v1`.
pub struct VirtualKeyboardManagerGlobalData {
    filter: Box<dyn for<'c> Fn(&'c Client) -> bool + Send + Sync>,
}

impl fmt::Debug for VirtualKeyboardManagerGlobalData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualKeyboardManagerGlobalData")
            .finish_non_exhaustive()
    }
}

impl VirtualKeyboardManagerState {
    /// Registers the `zwp_virtual_keyboard_manager_v1` global with client filter `filter`.
    #[must_use]
    pub fn new<D, F>(display: &DisplayHandle, filter: F) -> Self
    where
        D: GlobalDispatch<ZwpVirtualKeyboardManagerV1, VirtualKeyboardManagerGlobalData>
            + Dispatch<ZwpVirtualKeyboardManagerV1, ()>
            + Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData>
            + 'static,
        F: for<'c> Fn(&'c Client) -> bool + Send + Sync + 'static,
    {
        let data = VirtualKeyboardManagerGlobalData {
            filter: Box::new(filter),
        };
        let global =
            display.create_global::<D, ZwpVirtualKeyboardManagerV1, _>(MANAGER_VERSION, data);
        Self { global }
    }

    /// Returns the registered `GlobalId` for `zwp_virtual_keyboard_manager_v1`.
    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

/// Monotonic compositor-internal identifier for a live `zwp_virtual_keyboard_v1` resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VirtualKeyboardId(u64);

/// Wayland resource user data attached to each `zwp_virtual_keyboard_v1` object.
#[derive(Debug, Clone, Copy)]
pub struct VirtualKeyboardUserData {
    id: VirtualKeyboardId,
}

/// Modifier state contributed by a single `zwp_virtual_keyboard_v1` instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct VirtualModifiers {
    mods: ModifiersState,
    /// Optional explicit non-zero (or custom-keymap) layout group selected by this virtual
    /// keyboard via `zwp_virtual_keyboard_v1::modifiers`.
    group: Option<u32>,
}

struct VirtualKeyboardInstance {
    client_id: ClientId,
    valid_seat: bool,
    keymap_text: Option<String>,
    keymap_generation: u64,
    xkb_state: Option<xkb::State>,
    layout_count: u32,
    pressed_keys: Vec<PressedVirtualKey>,
    modifiers: VirtualModifiers,
}

impl fmt::Debug for VirtualKeyboardInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VirtualKeyboardInstance")
            .field("valid_seat", &self.valid_seat)
            .field("has_keymap", &self.keymap_text.is_some())
            .field("keymap_generation", &self.keymap_generation)
            .field("layout_count", &self.layout_count)
            .field("pressed_keys", &self.pressed_keys)
            .field("modifiers", &self.modifiers)
            .finish()
    }
}

struct PhysicalKeymapCache {
    text: String,
    keymap: xkb::Keymap,
}

impl fmt::Debug for PhysicalKeymapCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhysicalKeymapCache")
            .field("text_len", &self.text.len())
            .finish()
    }
}

/// Compositor-side runtime registry tracking active `zwp_virtual_keyboard_v1` instances, their
/// custom keymaps, held keys, and modifier contributions alongside the seat's physical state.
#[derive(Debug, Default)]
pub struct VirtualKeyboardRegistry {
    next_id: u64,
    instances: HashMap<VirtualKeyboardId, VirtualKeyboardInstance>,
    /// Currently installed custom virtual keyboard `(id, keymap_generation, owned_by_ime_client)`
    /// on `state.keyboard`, or `None` when the physical seat keymap is active.
    active_virtual_keymap: Option<(VirtualKeyboardId, u64, bool)>,
    /// Cached canonical physical XKB keymap string + compiled `xkb::Keymap` (invalidated whenever
    /// `XkbRuntimeState::apply_keyboard_config` installs a new physical config).
    physical_keymap_cache: Option<PhysicalKeymapCache>,
    /// Last known modifier state of the physical seat keyboard so destroying a virtual keyboard
    /// restores physical held modifiers and locks (`CapsLock` / `NumLock`) cleanly.
    physical_mods: ModifiersState,
}

impl VirtualKeyboardRegistry {
    /// Creates an empty [`VirtualKeyboardRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when a custom `zwp_virtual_keyboard_v1` keymap is currently installed on
    /// `state.keyboard` instead of the seat's physical keymap.
    #[must_use]
    pub const fn has_active_virtual_keymap(&self) -> bool {
        self.active_virtual_keymap.is_some()
    }

    /// Returns `true` when a custom virtual keymap owned by the active IME client is installed
    /// while an IME keyboard grab is active (avoiding per-keystroke keymap ping-pong).
    #[must_use]
    pub fn is_active_keymap_held_by_ime_grab(&self, state: &KylverState) -> bool {
        self.active_virtual_keymap
            .is_some_and(|(_, _, ime_owned)| ime_owned)
            && crate::ime::has_ime_keyboard_grab(state)
    }

    /// Returns the number of currently live `zwp_virtual_keyboard_v1` instances.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.instances.len()
    }

    /// Returns `true` if any live `zwp_virtual_keyboard_v1` instance currently holds `keycode`.
    #[must_use]
    pub fn any_holds_key(&self, keycode: Keycode) -> bool {
        self.instances.values().any(|inst| inst.holds_key(keycode))
    }

    /// Returns `true` if any live `zwp_virtual_keyboard_v1` instance currently contributes any
    /// active modifier bit or layout group override.
    #[must_use]
    pub fn has_active_vk_modifiers(&self) -> bool {
        self.instances.values().any(|inst| {
            has_any_modifier_flag(&inst.modifiers.mods) || inst.modifiers.group.is_some()
        })
    }

    /// Allocates and registers a new virtual keyboard instance, returning its [`VirtualKeyboardId`].
    fn allocate_instance(&mut self, client_id: ClientId, valid_seat: bool) -> VirtualKeyboardId {
        self.next_id = self.next_id.wrapping_add(1);
        let id = VirtualKeyboardId(self.next_id);
        self.instances.insert(
            id,
            VirtualKeyboardInstance {
                client_id,
                valid_seat,
                keymap_text: None,
                keymap_generation: 0,
                xkb_state: None,
                layout_count: 0,
                pressed_keys: Vec::new(),
                modifiers: VirtualModifiers::default(),
            },
        );
        id
    }

    /// Records the physical keyboard's current modifier state snapshot.
    pub fn set_physical_mods(&mut self, mods: ModifiersState) {
        self.physical_mods = mods;
    }

    /// Updates only the active physical layout group without clobbering
    /// physical modifier or lock flags (`CapsLock`, `NumLock`).
    pub fn set_physical_layout_group(&mut self, group: u32) {
        self.physical_mods.serialized.layout_effective = group;
    }

    /// Clears the cached physical keymap and active virtual keymap marker after
    /// `XkbRuntimeState::apply_keyboard_config` installs a new physical keymap onto `state.keyboard`.
    pub fn on_physical_keymap_reconfigured(&mut self, physical_mods: ModifiersState) {
        self.physical_keymap_cache = None;
        self.active_virtual_keymap = None;
        self.physical_mods = physical_mods;
    }

    /// Marks the active virtual keymap as cleared (for example after restoring the physical keymap).
    pub fn clear_active_virtual_keymap(&mut self) {
        self.active_virtual_keymap = None;
    }

    /// Updates the cached physical modifiers after a physical key event completes.
    ///
    /// When no virtual keyboard currently contributes modifiers, this copies `live_keyboard_mods`
    /// in O(1). When a virtual keyboard *does* have active modifiers, it recomputes the exact
    /// physical modifier state from `physical_pressed_keys` plus preserved physical locks so
    /// virtual modifiers never bleed into the cached physical state.
    pub fn sync_physical_mods_after_physical_key(
        &mut self,
        live_keyboard_mods: ModifiersState,
        physical_pressed_keys: &[Keycode],
        compile_physical: impl FnOnce() -> Option<(String, xkb::Keymap)>,
    ) {
        if !self.has_active_vk_modifiers() {
            self.physical_mods = live_keyboard_mods;
            return;
        }

        if self.physical_keymap_cache.is_none()
            && let Some((text, keymap)) = compile_physical()
        {
            self.physical_keymap_cache = Some(PhysicalKeymapCache { text, keymap });
        }

        let any_vk_caps = self
            .instances
            .values()
            .any(|inst| inst.modifiers.mods.caps_lock);
        let any_vk_num = self
            .instances
            .values()
            .any(|inst| inst.modifiers.mods.num_lock);

        if let Some(cache) = self.physical_keymap_cache.as_ref() {
            let mut xkb_state = xkb::State::new(&cache.keymap);
            let locked_snapshot = ModifiersState {
                caps_lock: if any_vk_caps {
                    self.physical_mods.caps_lock
                } else {
                    live_keyboard_mods.caps_lock
                },
                num_lock: if any_vk_num {
                    self.physical_mods.num_lock
                } else {
                    live_keyboard_mods.num_lock
                },
                ..ModifiersState::default()
            };
            let serialized = locked_snapshot.serialize_back(&xkb_state);
            let _ = xkb_state.update_mask(0, 0, serialized.locked, 0, 0, 0);
            for &code in physical_pressed_keys {
                let _ = xkb_state.update_key(code, xkb::KeyDirection::Down);
            }
            let mut next = ModifiersState::default();
            next.update_with(&xkb_state);
            next.serialized.layout_effective = self.physical_mods.serialized.layout_effective;
            self.physical_mods = next;
        }
    }

    /// Computes the union of [`Self::physical_mods`] and all currently live virtual keyboards'
    /// active modifier flags.
    fn effective_modifiers(&self) -> ModifiersState {
        let mut combined = self.physical_mods;
        for inst in self.instances.values() {
            combined = or_modifier_flags(combined, inst.modifiers.mods);
        }
        combined
    }

    /// Resolves the effective layout group to apply on `state.keyboard`.
    fn effective_layout_group(&self, physical_active_layout: u32) -> u32 {
        if let Some((active_id, _, _)) = self.active_virtual_keymap
            && let Some(inst) = self.instances.get(&active_id)
        {
            return inst.modifiers.group.unwrap_or(0);
        }

        for inst in self.instances.values() {
            if let Some(group) = inst.modifiers.group {
                return group;
            }
        }

        physical_active_layout
    }
}

/// Combines two [`ModifiersState`] flag sets with logical OR.
const fn or_modifier_flags(a: ModifiersState, b: ModifiersState) -> ModifiersState {
    ModifiersState {
        ctrl: a.ctrl || b.ctrl,
        alt: a.alt || b.alt,
        shift: a.shift || b.shift,
        caps_lock: a.caps_lock || b.caps_lock,
        logo: a.logo || b.logo,
        num_lock: a.num_lock || b.num_lock,
        ..merge_level_shifts(a, b)
    }
}

const fn merge_level_shifts(mut a: ModifiersState, b: ModifiersState) -> ModifiersState {
    a.iso_level3_shift = a.iso_level3_shift || b.iso_level3_shift;
    a.iso_level5_shift = a.iso_level5_shift || b.iso_level5_shift;
    a
}

/// Cleans up IME-echoed virtual key tracking and restores the physical keymap if an IME-owned
/// virtual keymap was installed when an active `zwp_input_method_keyboard_grab_v2` ends.
pub(crate) fn on_ime_keyboard_grab_ended(state: &mut KylverState) {
    for inst in state.virtual_keyboards.instances.values_mut() {
        inst.forget_ime_echoes();
    }
    if state
        .virtual_keyboards
        .active_virtual_keymap
        .is_some_and(|(_, _, ime_owned)| ime_owned)
    {
        let _ = restore_physical_keymap_if_virtual_active(state);
    }
}

/// Idempotently releases every key held by `vk_id`, restores the physical keymap if `vk_id`'s
/// custom keymap was active, and resets seat modifiers back to the physical keyboard state (plus
/// any remaining live virtual keyboards).
fn cleanup_virtual_keyboard(state: &mut KylverState, vk_id: VirtualKeyboardId) {
    let Some(removed) = state.virtual_keyboards.instances.remove(&vk_id) else {
        return;
    };
    if !removed.valid_seat {
        return;
    }

    let _dispatch_guard = state.ime.enter_virtual_keyboard_dispatch();
    if state.core.is_locked() {
        state.sync_lock_keyboard_focus();
    }
    let allow_focus_delivery = !state.core.is_locked()
        || matches!(
            state.keyboard.current_focus(),
            Some(FocusTarget::LockSurface(_))
        );

    for entry in removed.pressed_keys {
        entry.release_on_disconnect(state);
    }

    if state
        .virtual_keyboards
        .active_virtual_keymap
        .is_some_and(|(active_id, _, _)| active_id == vk_id)
    {
        let _ = restore_physical_keymap_if_virtual_active(state);
    }

    apply_effective_modifiers(state, allow_focus_delivery);
}

impl GlobalDispatch<ZwpVirtualKeyboardManagerV1, VirtualKeyboardManagerGlobalData> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpVirtualKeyboardManagerV1>,
        _global_data: &VirtualKeyboardManagerGlobalData,
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, global_data: &VirtualKeyboardManagerGlobalData) -> bool {
        (global_data.filter)(&client)
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { seat, id } => {
                let valid_seat = Seat::<Self>::from_resource(&seat)
                    .is_some_and(|resolved| resolved == state.seat);
                let vk_id = state
                    .virtual_keyboards
                    .allocate_instance(client.id(), valid_seat);
                data_init.init(id, VirtualKeyboardUserData { id: vk_id });
            }
            _ => {
                debug!("ignoring unknown zwp_virtual_keyboard_manager_v1 request");
            }
        }
    }
}

impl VirtualKeyboardUserData {
    fn begin_dispatch(
        &self,
        state: &mut KylverState,
        resource: &ZwpVirtualKeyboardV1,
        request: &str,
    ) -> Option<crate::ime::VirtualKeyboardDispatchGuard> {
        let inst = state.virtual_keyboards.instances.get(&self.id)?;
        if !inst.valid_seat {
            return None;
        }
        if inst.keymap_text.is_none() {
            resource.post_error(
                VirtualKeyboardError::NoKeymap,
                format!("`{request}` sent before keymap."),
            );
            return None;
        }
        let guard = state.ime.enter_virtual_keyboard_dispatch();
        ensure_virtual_keymap_active(state, self.id);
        Some(guard)
    }
}

struct ModifierMask {
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
}

impl VirtualKeyboardInstance {
    fn upload_keymap(&mut self, format: u32, fd: OwnedFd, size: u32) {
        if format != KeymapFormat::XkbV1 as u32 {
            debug!(format, "unsupported zwp_virtual_keyboard_v1 keymap format");
            return;
        }
        let Some(raw_keymap) = read_keymap_from_fd(fd, size) else {
            debug!("failed to read zwp_virtual_keyboard_v1 keymap from fd");
            return;
        };
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let Some(compiled) = xkb::Keymap::new_from_string(
            &context,
            raw_keymap,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) else {
            debug!("invalid libxkbcommon keymap on zwp_virtual_keyboard_v1");
            return;
        };
        self.keymap_text = Some(compiled.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1));
        self.keymap_generation = self.keymap_generation.wrapping_add(1);
        self.xkb_state = Some(xkb::State::new(&compiled));
        self.layout_count = compiled.num_layouts();
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if state.core.is_locked() && !matches!(request, zwp_virtual_keyboard_v1::Request::Destroy) {
            debug!("dropping zwp_virtual_keyboard_v1 request while session is locked");
            return;
        }

        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } => {
                if let Some(inst) = state.virtual_keyboards.instances.get_mut(&data.id) {
                    inst.upload_keymap(format, fd, size);
                }
            }
            zwp_virtual_keyboard_v1::Request::Key {
                time,
                key,
                state: raw_state,
            } => {
                let Some(_guard) = data.begin_dispatch(state, resource, "key") else {
                    return;
                };
                let keycode = Keycode::new(key.saturating_add(8));
                if raw_state == 1 {
                    keys::press(state, data.id, keycode, time);
                } else {
                    keys::release(state, data.id, keycode, time);
                }
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                let Some(_guard) = data.begin_dispatch(state, resource, "modifiers") else {
                    return;
                };
                let mask = ModifierMask {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                };
                dispatch_modifiers(state, data.id, mask);
            }
            zwp_virtual_keyboard_v1::Request::Destroy => {
                cleanup_virtual_keyboard(state, data.id);
            }
            _ => {
                debug!("ignoring unknown zwp_virtual_keyboard_v1 request");
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpVirtualKeyboardV1,
        data: &VirtualKeyboardUserData,
    ) {
        cleanup_virtual_keyboard(state, data.id);
    }
}

#[cfg(test)]
mod tests {
    use std::{fs::File, io::Write};

    use rustix::fs::{MemfdFlags, memfd_create};

    use super::{MAX_VIRTUAL_KEYMAP_BYTES, ModifiersState, or_modifier_flags, read_keymap_from_fd};

    #[test]
    fn read_keymap_from_fd_handles_unrewound_nul_terminated_memfd() {
        let fd = memfd_create(c"vk-test-keymap", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = File::from(fd);
        let payload = b"xkb_keymap { }\0";
        file.write_all(payload).expect("write");
        // Intentionally do NOT seek back to 0 — `read_keymap_from_fd` uses `pread`.
        let owned_fd = std::os::unix::io::OwnedFd::from(file);
        let size = u32::try_from(payload.len()).expect("len fits u32");
        let read = read_keymap_from_fd(owned_fd, size).expect("keymap string");
        assert_eq!(read, "xkb_keymap { }");
        assert!(!read.contains('\0'));
    }

    #[test]
    fn read_keymap_from_fd_rejects_empty_oversized_and_invalid_utf8() {
        let fd_empty = memfd_create(c"vk-test-empty", MemfdFlags::CLOEXEC).expect("memfd");
        assert!(read_keymap_from_fd(fd_empty, 0).is_none());

        let fd_big = memfd_create(c"vk-test-big", MemfdFlags::CLOEXEC).expect("memfd");
        let too_big = u32::try_from(MAX_VIRTUAL_KEYMAP_BYTES + 1).expect("fits u32");
        assert!(read_keymap_from_fd(fd_big, too_big).is_none());

        let fd_bad_utf8 = memfd_create(c"vk-test-utf8", MemfdFlags::CLOEXEC).expect("memfd");
        let mut f = File::from(fd_bad_utf8);
        f.write_all(&[0xff, 0xfe, 0x00]).expect("write");
        assert!(read_keymap_from_fd(f.into(), 3).is_none());
    }

    #[test]
    fn or_modifier_flags_combines_physical_and_virtual_sets() {
        let phys = ModifiersState {
            shift: true,
            caps_lock: true,
            ..ModifiersState::default()
        };
        let virt = ModifiersState {
            ctrl: true,
            logo: true,
            ..ModifiersState::default()
        };
        let combined = or_modifier_flags(phys, virt);
        assert!(combined.shift);
        assert!(combined.caps_lock);
        assert!(combined.ctrl);
        assert!(combined.logo);
        assert!(!combined.alt);
        assert!(!combined.num_lock);
    }
}
