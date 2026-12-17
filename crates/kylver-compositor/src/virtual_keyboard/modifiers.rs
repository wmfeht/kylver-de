// SPDX-License-Identifier: MIT

//! Merge physical and virtual modifier flags and reconcile the seat's XKB state.

use std::sync::PoisonError;

use kylver_protocol::ipc::KeyboardLockState;
use smithay::{
    input::keyboard::{KeyboardHandle, KeyboardTarget, Layout, ModifiersState},
    utils::SERIAL_COUNTER,
};

use super::{ModifierMask, VirtualKeyboardId, VirtualKeyboardInstance, VirtualModifiers};
use crate::{focus::FocusTarget, state::KylverState};

/// A default state has no active flags. Ignore serialized masks, as for seat updates.
pub(super) fn has_any_modifier_flag(mods: &ModifiersState) -> bool {
    modifier_flags_differ(mods, &ModifiersState::default())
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

/// Reconciles `state.keyboard`'s live modifier mask and layout group with the union of physical
/// modifiers and all currently live virtual keyboards, broadcasting `wl_keyboard::modifiers`
/// once to the focused surface when delivery is permitted and the serialized state changed.
pub(super) fn apply_effective_modifiers(state: &mut KylverState, allow_focus_delivery: bool) {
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
    let clamped_group = seat_layout_group(state, &keyboard, physical_layout);
    if !needs_modifier_update(&before_mods, &target_mods, clamped_group) {
        return;
    }

    // Smithay 0.7's `KeyboardHandle::set_modifier_state` resets `xkb::State`'s locked layout to 0
    // while leaving `mods_state.serialized.layout_effective` at the pre-call value. When the
    // target group is 0 and the previous layout was non-zero, transition layout to 0 first so
    // `mods_state.serialized.layout_effective` stays accurate (when `clamped_group > 0`, the
    // subsequent `ctx.set_layout(Layout(clamped_group))` transitions `0 -> clamped_group` and
    // always resyncs `mods_state` via `update_with`).
    let reset_layout = clamped_group == 0 && before_mods.serialized.layout_effective != 0;
    if reset_layout {
        keyboard.with_xkb_state(state, |mut ctx| {
            ctx.set_layout(Layout(0));
        });
    }

    let _ = keyboard.set_modifier_state(target_mods);
    let mid_serialized = keyboard.modifier_state().serialized;

    keyboard.with_xkb_state(state, |mut ctx| {
        ctx.set_layout(Layout(clamped_group));
    });

    let after_mods = keyboard.modifier_state();
    sync_modifier_state(state, after_mods);

    // The final set_layout broadcasts changes itself. A pre-reset may have sent stale flags.
    let needs_broadcast = after_mods.serialized != before_mods.serialized || reset_layout;
    if needs_broadcast && after_mods.serialized == mid_serialized {
        deliver_focus_modifiers(state, &keyboard, after_mods, allow_focus_delivery);
    }
}

fn seat_layout_group(
    state: &mut KylverState,
    keyboard: &KeyboardHandle<KylverState>,
    physical_layout: u32,
) -> u32 {
    let target_group = state
        .virtual_keyboards
        .effective_layout_group(physical_layout);

    let layout_count = keyboard.with_xkb_state(state, |ctx| {
        let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
        u32::try_from(xkb.layouts().count()).unwrap_or(0)
    });
    target_group.min(layout_count.saturating_sub(1))
}

fn needs_modifier_update(before: &ModifiersState, target: &ModifiersState, group: u32) -> bool {
    modifier_flags_differ(before, target)
        || before.serialized.layout_effective != group
        || before.serialized.latched != 0
        || (before.serialized.depressed != 0 && !has_any_modifier_flag(target))
}

fn sync_modifier_state(state: &mut KylverState, after_mods: ModifiersState) {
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
}

fn deliver_focus_modifiers(
    state: &mut KylverState,
    keyboard: &KeyboardHandle<KylverState>,
    after_mods: ModifiersState,
    allow_focus_delivery: bool,
) {
    if !allow_focus_delivery {
        return;
    }
    if state.core.is_locked()
        && !matches!(keyboard.current_focus(), Some(FocusTarget::LockSurface(_)))
    {
        return;
    }
    if let Some(focus) = keyboard.current_focus() {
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

impl VirtualKeyboardInstance {
    fn update_mask(&mut self, mask: ModifierMask) -> Option<VirtualModifiers> {
        let xkb = self.xkb_state.as_mut()?;
        let group = mask.group.checked_rem(self.layout_count).unwrap_or(0);
        let _ = xkb.update_mask(mask.depressed, mask.latched, mask.locked, 0, 0, group);
        let mut mods = ModifiersState::default();
        mods.update_with(xkb);
        Some(VirtualModifiers {
            mods,
            group: (group != 0).then_some(group),
        })
    }
}

fn send_grab_modifiers(state: &mut KylverState, mods: ModifiersState) {
    if !state.core.is_locked()
        && let Some(focus) = state.keyboard.current_focus()
    {
        let seat = state.seat.clone();
        KeyboardTarget::modifiers(&focus, &seat, state, mods, SERIAL_COUNTER.next_serial());
    }
}

pub(super) fn dispatch_modifiers(
    state: &mut KylverState,
    id: VirtualKeyboardId,
    mask: ModifierMask,
) {
    let has_grab = crate::ime::has_ime_keyboard_grab(state);
    if let Some(inst) = state.virtual_keyboards.instances.get_mut(&id) {
        let computed = inst.update_mask(mask);
        if has_grab && state.ime.input_method_client_id() == Some(&inst.client_id) {
            // An IME echo updates the client, not the device's contribution to seat modifiers.
            if let Some(modifiers) = computed {
                send_grab_modifiers(state, modifiers.mods);
            }
            return;
        }
        if let Some(modifiers) = computed {
            inst.modifiers = modifiers;
        }
    }

    let before = state.keyboard.modifier_state().serialized;
    apply_effective_modifiers(state, true);
    // The grab may have hidden physical updates even if the seat already matched the target.
    let effective = state.keyboard.modifier_state();
    if has_grab && effective.serialized == before {
        send_grab_modifiers(state, effective);
    }
}
