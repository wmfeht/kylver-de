//! Server-side `zwp_virtual_keyboard_manager_v1` / `zwp_virtual_keyboard_v1` handler that routes
//! virtual-keyboard keystrokes through [`KylverState::handle_key_event`] (compositor keybinds,
//! lock-screen isolation, idle tracking) while preserving custom XKB keymaps (e.g. `wtype`),
//! avoiding IME grab recursion, and cleanly releasing held keys and restoring physical keyboard
//! modifiers and keymap when a virtual keyboard is destroyed or disconnects.

use std::{
    collections::HashMap,
    fmt,
    fs::File,
    io::{self, Read},
    os::unix::{fs::FileExt, io::OwnedFd},
    sync::PoisonError,
};

use kylver_protocol::ipc::KeyboardLockState;
use smithay::{
    backend::input::{KeyState, Keycode},
    input::{
        Seat,
        keyboard::{FilterResult, KeyboardTarget, Layout, ModifiersState, xkb},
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
    utils::SERIAL_COUNTER,
};
use tracing::debug;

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

/// Tracked key currently held by a `zwp_virtual_keyboard_v1` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PressedVirtualKey {
    keycode: Keycode,
    /// `true` when this virtual key press echoed a physically held key forwarded through an
    /// active `zwp_input_method_keyboard_grab_v2` (so `state.keyboard`'s XKB state already
    /// reflects the physical transition).
    echoed_from_physical: bool,
    /// `true` when the original physical press mutated seat XKB modifiers (e.g. `Shift`,
    /// `Ctrl`, `Alt`, `CapsLock`), ensuring focused-client modifier sync on release even if an
    /// IME omits explicit `zwp_virtual_keyboard_v1::modifiers` updates.
    mods_changed_on_press: bool,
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
        self.instances
            .values()
            .any(|inst| inst.pressed_keys.iter().any(|k| k.keycode == keycode))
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

    /// Updates only the active physical layout group on [`Self::physical_mods`] without clobbering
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

    /// Updates [`Self::physical_mods`] after a physical key event completes.
    ///
    /// When no virtual keyboard currently contributes modifiers, this copies `live_keyboard_mods`
    /// in O(1). When a virtual keyboard *does* have active modifiers, it recomputes the exact
    /// physical modifier state from `physical_pressed_keys` plus preserved physical locks so
    /// virtual modifiers never bleed into [`Self::physical_mods`].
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

    /// Returns whether `keycode` is held by another live virtual keyboard instance besides `exclude`.
    fn other_vk_holds_key(&self, exclude: VirtualKeyboardId, keycode: Keycode) -> bool {
        self.instances.iter().any(|(&id, inst)| {
            id != exclude && inst.pressed_keys.iter().any(|k| k.keycode == keycode)
        })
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

    let file = File::from(fd);
    let mut bytes = vec![0_u8; size_usize];
    let mut filled = 0_usize;
    while filled < size_usize {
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
                if filled == 0 {
                    bytes.clear();
                    let mut reader = file.take(u64::from(size));
                    if reader.read_to_end(&mut bytes).is_err() {
                        return None;
                    }
                    filled = bytes.len();
                    break;
                }
                return None;
            }
        }
    }
    bytes.truncate(filled);

    if let Some(nul_pos) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul_pos);
    }
    if bytes.is_empty() {
        return None;
    }

    String::from_utf8(bytes).ok()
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
        iso_level3_shift: a.iso_level3_shift || b.iso_level3_shift,
        iso_level5_shift: a.iso_level5_shift || b.iso_level5_shift,
        serialized: a.serialized,
    }
}

/// Returns `true` if any boolean modifier flag in `mods` is set.
const fn has_any_modifier_flag(mods: &ModifiersState) -> bool {
    mods.ctrl
        || mods.alt
        || mods.shift
        || mods.caps_lock
        || mods.logo
        || mods.num_lock
        || mods.iso_level3_shift
        || mods.iso_level5_shift
}

/// Returns `true` if any boolean modifier flag differs between `a` and `b`.
const fn modifier_flags_differ(a: &ModifiersState, b: &ModifiersState) -> bool {
    a.ctrl != b.ctrl
        || a.alt != b.alt
        || a.shift != b.shift
        || a.caps_lock != b.caps_lock
        || a.logo != b.logo
        || a.num_lock != b.num_lock
        || a.iso_level3_shift != b.iso_level3_shift
        || a.iso_level5_shift != b.iso_level5_shift
}

/// Ensures the cached physical keymap string is populated in [`VirtualKeyboardRegistry`].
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

/// Cleans up IME-echoed virtual key tracking and restores the physical keymap if an IME-owned
/// virtual keymap was installed when an active `zwp_input_method_keyboard_grab_v2` ends.
pub(crate) fn on_ime_keyboard_grab_ended(state: &mut KylverState) {
    for inst in state.virtual_keyboards.instances.values_mut() {
        inst.pressed_keys
            .retain(|entry| !entry.echoed_from_physical);
    }
    if state
        .virtual_keyboards
        .active_virtual_keymap
        .is_some_and(|(_, _, ime_owned)| ime_owned)
    {
        let _ = restore_physical_keymap_if_virtual_active(state);
    }
}

/// Ensures `state.keyboard` has the appropriate keymap installed for `vk_id` before dispatching a
/// virtual keyboard `key` or `modifiers` request.
///
/// When the virtual keyboard uploaded a keymap identical to the seat's physical keymap, the
/// physical keymap is kept in place (or restored if another virtual keyboard had installed a
/// custom keymap), avoiding redundant `wl_keyboard::keymap` broadcasts.
fn ensure_virtual_keymap_active(state: &mut KylverState, vk_id: VirtualKeyboardId) {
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

/// Reconciles `state.keyboard`'s live modifier mask and layout group with the union of physical
/// modifiers and all currently live virtual keyboards, broadcasting `wl_keyboard::modifiers`
/// once to the focused surface when delivery is permitted and the serialized state changed.
fn apply_effective_modifiers(state: &mut KylverState, allow_focus_delivery: bool) {
    let physical_layout = state.xkb_runtime.active_layout_index();
    reconcile_modifiers_for_physical_layout(state, physical_layout, allow_focus_delivery);
}

/// Same as [`apply_effective_modifiers`], accepting an explicit `physical_layout` index for
/// callers (such as [`crate::xkb_state::XkbRuntimeState::cycle_layout`] and
/// [`crate::xkb_state::XkbRuntimeState::set_layout_index`]) that temporarily move
/// `state.xkb_runtime` out of `state` while restoring the physical keymap.
pub(crate) fn reconcile_modifiers_for_physical_layout(
    state: &mut KylverState,
    physical_layout: u32,
    allow_focus_delivery: bool,
) {
    if state.core.is_locked() {
        state.sync_lock_keyboard_focus();
    }

    let keyboard = state.keyboard.clone();
    let before_mods = keyboard.modifier_state();
    let target_mods = state.virtual_keyboards.effective_modifiers();
    let target_group = state
        .virtual_keyboards
        .effective_layout_group(physical_layout);

    let layout_count = keyboard.with_xkb_state(state, |ctx| {
        let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
        u32::try_from(xkb.layouts().count()).unwrap_or(0)
    });
    let clamped_group = if layout_count > 0 {
        target_group.min(layout_count.saturating_sub(1))
    } else {
        0
    };

    let needs_update = modifier_flags_differ(&before_mods, &target_mods)
        || before_mods.serialized.layout_effective != clamped_group
        || before_mods.serialized.latched != 0
        || (before_mods.serialized.depressed != 0 && !has_any_modifier_flag(&target_mods));

    if !needs_update {
        return;
    }

    // Smithay 0.7's `KeyboardHandle::set_modifier_state` resets `xkb::State`'s locked layout to 0
    // while leaving `mods_state.serialized.layout_effective` at the pre-call value. When the
    // target group is 0 and the previous layout was non-zero, transition layout to 0 first so
    // `mods_state.serialized.layout_effective` stays accurate (when `clamped_group > 0`, the
    // subsequent `ctx.set_layout(Layout(clamped_group))` transitions `0 -> clamped_group` and
    // always resyncs `mods_state` via `update_with`).
    let mut broadcasted_by_xkb = false;
    if clamped_group == 0 && before_mods.serialized.layout_effective != 0 {
        keyboard.with_xkb_state(state, |mut ctx| {
            ctx.set_layout(Layout(0));
        });
        broadcasted_by_xkb = true;
    }

    let _ = keyboard.set_modifier_state(target_mods);
    let mid_serialized = keyboard.modifier_state().serialized;

    keyboard.with_xkb_state(state, |mut ctx| {
        ctx.set_layout(Layout(clamped_group));
    });

    let after_mods = keyboard.modifier_state();
    state.modifiers = after_mods;
    let next_locks = KeyboardLockState {
        caps_lock: after_mods.caps_lock,
        num_lock: after_mods.num_lock,
    };
    let locks_changed = state.keyboard_locks != next_locks;
    if locks_changed {
        state.keyboard_locks = next_locks;
        if !state.virtual_keyboards.has_active_virtual_keymap() {
            state.push_shell_state_snapshot();
        }
    }
    let _ = state.sync_led_state_from_keyboard();
    state.disarm_key_repeat_for_modifiers();

    // `with_xkb_state` already emits `KeyboardTarget::modifiers` when the final `set_layout`
    // mutated state (`after_mods.serialized != mid_serialized`). Emit here if the final state
    // differs from `before_mods` (or if an earlier pre-reset emitted stale modifiers before
    // `set_modifier_state` applied `target_mods`).
    if (after_mods.serialized != before_mods.serialized || broadcasted_by_xkb)
        && after_mods.serialized == mid_serialized
        && allow_focus_delivery
        && (!state.core.is_locked()
            || matches!(keyboard.current_focus(), Some(FocusTarget::LockSurface(_))))
        && let Some(focus) = keyboard.current_focus()
    {
        let seat = state.seat.clone();
        KeyboardTarget::modifiers(
            &focus,
            &seat,
            state,
            after_mods,
            SERIAL_COUNTER.next_serial(),
        );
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
        let keycode = entry.keycode;
        if entry.echoed_from_physical {
            if !state.virtual_keyboards.any_holds_key(keycode) && !state.core.is_locked() {
                state.handle_ime_echoed_virtual_key(
                    keycode,
                    KeyState::Released,
                    0,
                    None,
                    entry.mods_changed_on_press,
                );
            }
            continue;
        }
        let still_held = state.xkb_runtime.pressed_keycodes().contains(&keycode)
            || state.virtual_keyboards.any_holds_key(keycode);
        if still_held {
            continue;
        }
        if !state.core.is_locked() {
            state.handle_key_event(keycode, KeyState::Released, 0);
        } else {
            let keyboard = state.keyboard.clone();
            let release_serial = SERIAL_COUNTER.next_serial();
            let _ = keyboard.input::<(), _>(
                state,
                keycode,
                KeyState::Released,
                release_serial,
                0,
                |state, modifiers, _| {
                    state.modifiers = *modifiers;
                    let _ = state.take_suppressed_key(keycode);
                    FilterResult::Intercept(())
                },
            );
        }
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
                let canonical = compiled.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
                let layout_count = compiled.num_layouts();
                let xkb_state = xkb::State::new(&compiled);

                if let Some(inst) = state.virtual_keyboards.instances.get_mut(&data.id) {
                    inst.keymap_text = Some(canonical);
                    inst.keymap_generation = inst.keymap_generation.wrapping_add(1);
                    inst.xkb_state = Some(xkb_state);
                    inst.layout_count = layout_count;
                }
            }
            zwp_virtual_keyboard_v1::Request::Key {
                time,
                key,
                state: raw_state,
            } => {
                let Some(inst) = state.virtual_keyboards.instances.get(&data.id) else {
                    return;
                };
                if !inst.valid_seat {
                    return;
                }
                if inst.keymap_text.is_none() {
                    resource
                        .post_error(VirtualKeyboardError::NoKeymap, "`key` sent before keymap.");
                    return;
                }

                let keycode = Keycode::new(key.saturating_add(8));
                let key_state = if raw_state == 1 {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };

                let _dispatch_guard = state.ime.enter_virtual_keyboard_dispatch();
                ensure_virtual_keymap_active(state, data.id);
                let has_ime_grab = crate::ime::has_ime_keyboard_grab(state);

                match key_state {
                    KeyState::Pressed => {
                        let already_pressed_by_self = state
                            .virtual_keyboards
                            .instances
                            .get(&data.id)
                            .is_some_and(|inst| {
                                inst.pressed_keys.iter().any(|k| k.keycode == keycode)
                            });
                        if already_pressed_by_self {
                            return;
                        }
                        let other_vk_holds =
                            state.virtual_keyboards.other_vk_holds_key(data.id, keycode);
                        let grabbed_snapshot = has_ime_grab
                            .then(|| state.ime.grabbed_physical_key(keycode))
                            .flatten();
                        let physically_held =
                            state.xkb_runtime.pressed_keycodes().contains(&keycode);
                        let echoed_from_physical =
                            has_ime_grab && (grabbed_snapshot.is_some() || physically_held);

                        if echoed_from_physical {
                            let mods_changed_on_press =
                                grabbed_snapshot.is_some_and(|snap| snap.mods_changed);
                            if let Some(inst) = state.virtual_keyboards.instances.get_mut(&data.id)
                            {
                                if inst.pressed_keys.len() >= MAX_TRACKED_VK_PRESSED_KEYS {
                                    inst.pressed_keys.remove(0);
                                }
                                inst.pressed_keys.push(PressedVirtualKey {
                                    keycode,
                                    echoed_from_physical: true,
                                    mods_changed_on_press,
                                });
                            }
                            if !other_vk_holds {
                                state.handle_ime_echoed_virtual_key(
                                    keycode,
                                    KeyState::Pressed,
                                    time,
                                    grabbed_snapshot,
                                    mods_changed_on_press,
                                );
                            }
                        } else {
                            let held_elsewhere = physically_held || other_vk_holds;
                            if let Some(inst) = state.virtual_keyboards.instances.get_mut(&data.id)
                            {
                                if inst.pressed_keys.len() >= MAX_TRACKED_VK_PRESSED_KEYS {
                                    inst.pressed_keys.remove(0);
                                }
                                inst.pressed_keys.push(PressedVirtualKey {
                                    keycode,
                                    echoed_from_physical: false,
                                    mods_changed_on_press: false,
                                });
                                if let Some(vk_xkb) = inst.xkb_state.as_mut() {
                                    let _ = vk_xkb.update_key(keycode, xkb::KeyDirection::Down);
                                    inst.modifiers.mods.update_with(vk_xkb);
                                }
                            }

                            if !held_elsewhere {
                                state.handle_key_event(keycode, KeyState::Pressed, time);
                            }
                        }
                    }
                    KeyState::Released => {
                        let mut removed_entry: Option<PressedVirtualKey> = None;
                        if let Some(inst) = state.virtual_keyboards.instances.get_mut(&data.id)
                            && let Some(pos) =
                                inst.pressed_keys.iter().position(|k| k.keycode == keycode)
                        {
                            let entry = inst.pressed_keys.remove(pos);
                            if !entry.echoed_from_physical
                                && let Some(vk_xkb) = inst.xkb_state.as_mut()
                            {
                                let _ = vk_xkb.update_key(keycode, xkb::KeyDirection::Up);
                                inst.modifiers.mods.update_with(vk_xkb);
                            }
                            removed_entry = Some(entry);
                        }

                        let other_vk_holds =
                            state.virtual_keyboards.other_vk_holds_key(data.id, keycode);
                        if let Some(entry) = removed_entry
                            && entry.echoed_from_physical
                        {
                            if !other_vk_holds {
                                state.handle_ime_echoed_virtual_key(
                                    keycode,
                                    KeyState::Released,
                                    time,
                                    None,
                                    entry.mods_changed_on_press,
                                );
                            }
                        } else {
                            let was_in_self = removed_entry.is_some();
                            let still_held_elsewhere =
                                state.xkb_runtime.pressed_keycodes().contains(&keycode)
                                    || other_vk_holds;
                            if !still_held_elsewhere
                                && (was_in_self || state.keyboard.pressed_keys().contains(&keycode))
                            {
                                state.handle_key_event(keycode, KeyState::Released, time);
                            }
                            apply_effective_modifiers(state, true);
                        }
                    }
                }
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                let Some(inst) = state.virtual_keyboards.instances.get(&data.id) else {
                    return;
                };
                if !inst.valid_seat {
                    return;
                }
                if inst.keymap_text.is_none() {
                    resource.post_error(
                        VirtualKeyboardError::NoKeymap,
                        "`modifiers` sent before keymap.",
                    );
                    return;
                }

                let _dispatch_guard = state.ime.enter_virtual_keyboard_dispatch();
                ensure_virtual_keymap_active(state, data.id);
                let has_ime_grab = crate::ime::has_ime_keyboard_grab(state);
                let is_ime_client =
                    state
                        .virtual_keyboards
                        .instances
                        .get(&data.id)
                        .is_some_and(|inst| {
                            state.ime.input_method_client_id() == Some(&inst.client_id)
                        });

                let mut computed_vk_mods: Option<ModifiersState> = None;
                if let Some(inst) = state.virtual_keyboards.instances.get_mut(&data.id)
                    && let Some(vk_xkb) = inst.xkb_state.as_mut()
                {
                    let clamped_group = if inst.layout_count > 0 {
                        group % inst.layout_count
                    } else {
                        0
                    };
                    let _ = vk_xkb.update_mask(
                        mods_depressed,
                        mods_latched,
                        mods_locked,
                        0,
                        0,
                        clamped_group,
                    );
                    let mut vk_mods = ModifiersState::default();
                    vk_mods.update_with(vk_xkb);
                    computed_vk_mods = Some(vk_mods);
                    if !(has_ime_grab && is_ime_client) {
                        inst.modifiers.mods = vk_mods;
                        inst.modifiers.group = (clamped_group != 0).then_some(clamped_group);
                    }
                }

                if has_ime_grab && is_ime_client {
                    if let Some(vk_mods) = computed_vk_mods
                        && !state.core.is_locked()
                        && let Some(focus) = state.keyboard.current_focus()
                    {
                        let seat = state.seat.clone();
                        KeyboardTarget::modifiers(
                            &focus,
                            &seat,
                            state,
                            vk_mods,
                            SERIAL_COUNTER.next_serial(),
                        );
                    }
                } else {
                    let before_serialized = state.keyboard.modifier_state().serialized;
                    apply_effective_modifiers(state, true);
                    // While an IME grab is active, the focused client may not have received
                    // prior physical modifier updates even if `state.keyboard` already matched
                    // `target_mods`. Deliver the effective modifiers to the focused client.
                    if has_ime_grab
                        && state.keyboard.modifier_state().serialized == before_serialized
                        && !state.core.is_locked()
                        && let Some(focus) = state.keyboard.current_focus()
                    {
                        let seat = state.seat.clone();
                        let mods = state.keyboard.modifier_state();
                        KeyboardTarget::modifiers(
                            &focus,
                            &seat,
                            state,
                            mods,
                            SERIAL_COUNTER.next_serial(),
                        );
                    }
                }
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
