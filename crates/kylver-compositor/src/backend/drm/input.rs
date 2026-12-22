// SPDX-License-Identifier: MIT

//! Libinput device tracking, keyboard LED synchronization, input wake classification, SSD pointer
//! routing, and DRM input event dispatch.

use std::{
    collections::{BTreeMap, HashMap},
    time::Instant,
};

use kylver_core::{Action, DpmsMode, OutputId, WindowId};
use smithay::{
    backend::{
        input::{
            ButtonState, Event as InputEventTrait, InputBackend, InputEvent, KeyState,
            KeyboardKeyEvent, PointerButtonEvent, Switch, SwitchState, SwitchToggleEvent,
        },
        libinput::LibinputInputBackend,
        session::Session,
    },
    input::keyboard::LedState,
    reexports::input::{
        Device as LibinputDevice, DeviceCapability as LibinputDeviceCapability,
        Event as LibinputEvent, Led as LibinputLed,
        event::{
            DeviceEvent as LibinputDeviceEvent, EventTrait as LibinputEventTrait,
            SwitchEvent as LibinputSwitchEvent,
        },
    },
};
use tracing::{debug, info, warn};

use super::{
    cursor_plan::{PointerMotionCommitContext, should_use_cursor_plane_only_commit},
    cursor_sync::{
        PointerMotionTransition, apply_cursor_plane_only_pointer_motion,
        current_cursor_owner_output, pointer_obstructed_above_windows, sync_all_hw_cursors,
    },
    dpms_lid::{
        DrmPowerKeyAction, classify_drm_power_key_action, handle_lid_switch_toggle,
        sync_core_dpms_mode, try_reprobe_empty_outputs_on_wake, wake_drm_slots,
    },
    runtime::DrmRuntime,
};
use crate::{
    dpms::{InputWakeKind, classify_evdev_key_wake},
    input_config::DeviceRegistry,
    ssd_input::{SsdPointerOutcome, route_ssd_button_press_with_policy},
    state::InputDeviceContext,
};

/// Abstraction over a `libinput` device handle for keyboard LED synchronization, allowing
/// deterministic unit testing without physical `/dev/input` hardware.
pub(super) trait KeyboardLedDevice {
    /// Returns the kernel sysfs device name (e.g. `"event3"`).
    fn sysname(&self) -> &str;

    /// Returns `true` when the device advertises keyboard capability
    /// (`LIBINPUT_DEVICE_CAP_KEYBOARD`).
    fn has_keyboard_capability(&self) -> bool;

    /// Programs the device's physical LEDs to match `leds`.
    fn led_update(&mut self, leds: LibinputLed);
}

impl KeyboardLedDevice for LibinputDevice {
    fn sysname(&self) -> &str {
        Self::sysname(self)
    }

    fn has_keyboard_capability(&self) -> bool {
        self.has_capability(LibinputDeviceCapability::Keyboard)
    }

    fn led_update(&mut self, leds: LibinputLed) {
        Self::led_update(self, leds);
    }
}

/// Converts Smithay's XKB [`LedState`] into the `libinput` [`LibinputLed`] bitmask covering Caps
/// Lock, Num Lock, and Scroll Lock (every LED flag exposed by `libinput`).
pub(super) fn led_state_to_libinput_leds(led_state: LedState) -> LibinputLed {
    LibinputLed::from(led_state)
}

/// Tracks keyboard-capable `libinput` devices on the DRM backend and synchronizes their physical
/// Caps/Num/Scroll Lock LEDs with Smithay's active XKB [`LedState`].
#[derive(Debug)]
pub(super) struct KeyboardLedTracker<D> {
    devices: BTreeMap<String, D>,
}

impl<D> Default for KeyboardLedTracker<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D> KeyboardLedTracker<D> {
    /// Creates an empty [`KeyboardLedTracker`].
    pub(super) const fn new() -> Self {
        Self {
            devices: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.devices.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    #[cfg(test)]
    pub(super) fn get(&self, sysname: &str) -> Option<&D> {
        self.devices.get(sysname)
    }
}

impl<D: KeyboardLedDevice> KeyboardLedTracker<D> {
    /// Tracks `device` if it has keyboard capability (deduplicating by sysname) and immediately
    /// applies `current_led_state` to its physical LEDs.
    ///
    /// Non-keyboard devices are ignored and return `false`.
    pub(super) fn on_device_added(&mut self, mut device: D, current_led_state: LedState) -> bool {
        if !device.has_keyboard_capability() {
            return false;
        }
        device.led_update(led_state_to_libinput_leds(current_led_state));
        let sysname = device.sysname().to_owned();
        self.devices.insert(sysname, device);
        true
    }

    /// Removes a disconnected device by sysname, returning `true` if it was tracked as a keyboard.
    pub(super) fn on_device_removed(&mut self, device: &D) -> bool {
        self.devices.remove(device.sysname()).is_some()
    }

    /// Applies `led_state` to every currently tracked keyboard device, returning the number of
    /// devices updated.
    pub(super) fn apply_led_state(&mut self, led_state: LedState) -> usize {
        let leds = led_state_to_libinput_leds(led_state);
        for device in self.devices.values_mut() {
            device.led_update(leds);
        }
        self.devices.len()
    }

    /// Applies `pending_led_state` across all tracked keyboards when present, returning the number
    /// of updated devices (or `None` if no LED change was pending).
    pub(super) fn flush_pending(&mut self, pending_led_state: Option<LedState>) -> Option<usize> {
        pending_led_state.map(|led_state| self.apply_led_state(led_state))
    }

    /// Unconditionally re-applies `current_led_state` across every tracked keyboard device after
    /// VT resume (`SessionEvent::ActivateSession`) so physical LEDs stay synchronized even if
    /// another VT modified them while paused.
    pub(super) fn reapply_on_resume(&mut self, current_led_state: LedState) -> usize {
        self.apply_led_state(current_led_state)
    }
}

/// Classifies a Smithay [`InputEvent`] into its [`InputWakeKind`] and optional keyboard tuple
/// `(raw_xkb_keycode, key_state, is_printable)` for DPMS wake and locked wake-keystroke hygiene.
///
/// Only `KeyState::Pressed` and `ButtonState::Pressed` classify as wake-triggering input;
/// `Released` events classify as [`InputWakeKind::Other`] so releasing a key/button held when
/// DPMS engaged never wakes sleeping displays, while still returning keyboard key info so
/// suppressed wake-key releases are matched cleanly.
pub(super) fn classify_drm_input_wake<B: InputBackend>(
    event: &InputEvent<B>,
    non_shift_mod_held: bool,
) -> (InputWakeKind, Option<(u32, KeyState, bool)>) {
    match event {
        InputEvent::Keyboard { event } => {
            let raw_keycode = event.key_code().raw();
            let evdev = raw_keycode.saturating_sub(8);
            let key_state = event.state();
            let (evdev_kind, is_printable) = classify_evdev_key_wake(evdev, non_shift_mod_held);
            let wake_kind = match key_state {
                KeyState::Pressed => evdev_kind,
                KeyState::Released => InputWakeKind::Other,
            };
            (wake_kind, Some((raw_keycode, key_state, is_printable)))
        }
        InputEvent::PointerButton { event } => match event.state() {
            ButtonState::Pressed => (InputWakeKind::Pointer, None),
            ButtonState::Released => (InputWakeKind::Other, None),
        },
        InputEvent::PointerMotion { .. }
        | InputEvent::PointerMotionAbsolute { .. }
        | InputEvent::PointerAxis { .. }
        | InputEvent::GestureSwipeBegin { .. }
        | InputEvent::GestureSwipeUpdate { .. }
        | InputEvent::GestureSwipeEnd { .. }
        | InputEvent::GesturePinchBegin { .. }
        | InputEvent::GesturePinchUpdate { .. }
        | InputEvent::GesturePinchEnd { .. }
        | InputEvent::GestureHoldBegin { .. }
        | InputEvent::GestureHoldEnd { .. } => (InputWakeKind::Pointer, None),
        InputEvent::TouchDown { .. }
        | InputEvent::TouchMotion { .. }
        | InputEvent::TouchUp { .. }
        | InputEvent::TouchCancel { .. }
        | InputEvent::TouchFrame { .. } => (InputWakeKind::Touch, None),
        InputEvent::TabletToolAxis { .. }
        | InputEvent::TabletToolProximity { .. }
        | InputEvent::TabletToolTip { .. }
        | InputEvent::TabletToolButton { .. } => (InputWakeKind::Tablet, None),
        InputEvent::SwitchToggle { event } => match (event.switch(), event.state()) {
            (Some(Switch::Lid), SwitchState::On) => (InputWakeKind::LidClose, None),
            (Some(Switch::Lid), SwitchState::Off) => (InputWakeKind::LidOpen, None),
            _ => (InputWakeKind::Other, None),
        },
        InputEvent::DeviceAdded { .. }
        | InputEvent::DeviceRemoved { .. }
        | InputEvent::Special { .. } => (InputWakeKind::Other, None),
    }
}

/// Synchronizes tracked `libinput` device summaries, per-device scroll multipliers, and output
/// mappings from [`DrmRuntime::devices`] into [`crate::state::KylverState`].
pub(super) fn sync_drm_device_registry(rt: &mut DrmRuntime) {
    let summaries = rt.devices.summaries();
    let mut scroll_factors = HashMap::with_capacity(summaries.len());
    let mut mapped_outputs = HashMap::new();
    for summary in &summaries {
        scroll_factors.insert(
            summary.sysname.clone(),
            rt.devices.scroll_factor_for_sysname(&summary.sysname),
        );
        if let Some(output) = rt.devices.mapped_output_for_sysname(&summary.sysname) {
            mapped_outputs.insert(summary.sysname.clone(), output.to_owned());
        }
    }
    rt.state
        .sync_device_registry_state(summaries, scroll_factors, mapped_outputs);
}

/// Extracts [`InputDeviceContext`] (`sysname`, `scroll_factor`, `mapped_output`) for a
/// `libinput`-originated [`InputEvent`] from [`DeviceRegistry`].
fn extract_drm_device_context(
    devices: &DeviceRegistry,
    event: &InputEvent<LibinputInputBackend>,
) -> Option<InputDeviceContext> {
    let device = extract_libinput_event_device(event)?;
    let sysname = device.sysname();
    Some(InputDeviceContext {
        sysname: Some(sysname.to_owned()),
        scroll_factor: devices.scroll_factor_for_sysname(sysname),
        mapped_output: devices
            .mapped_output_for_sysname(sysname)
            .map(str::to_owned),
    })
}

fn extract_libinput_event_device(
    event: &InputEvent<LibinputInputBackend>,
) -> Option<LibinputDevice> {
    let device = match event {
        InputEvent::Keyboard { event } => InputEventTrait::device(event),
        InputEvent::PointerMotion { event } => InputEventTrait::device(event),
        InputEvent::PointerMotionAbsolute { event } => InputEventTrait::device(event),
        InputEvent::PointerButton { event } => InputEventTrait::device(event),
        InputEvent::PointerAxis { event } => InputEventTrait::device(event),
        InputEvent::GestureSwipeBegin { event } => InputEventTrait::device(event),
        InputEvent::GestureSwipeUpdate { event } => InputEventTrait::device(event),
        InputEvent::GestureSwipeEnd { event } => InputEventTrait::device(event),
        InputEvent::GesturePinchBegin { event } => InputEventTrait::device(event),
        InputEvent::GesturePinchUpdate { event } => InputEventTrait::device(event),
        InputEvent::GesturePinchEnd { event } => InputEventTrait::device(event),
        InputEvent::GestureHoldBegin { event } => InputEventTrait::device(event),
        InputEvent::GestureHoldEnd { event } => InputEventTrait::device(event),
        InputEvent::TouchDown { event } => InputEventTrait::device(event),
        InputEvent::TouchMotion { event } => InputEventTrait::device(event),
        InputEvent::TouchUp { event } => InputEventTrait::device(event),
        InputEvent::TouchCancel { event } => InputEventTrait::device(event),
        InputEvent::TouchFrame { event } => InputEventTrait::device(event),
        InputEvent::TabletToolAxis { event } => InputEventTrait::device(event),
        InputEvent::TabletToolProximity { event } => InputEventTrait::device(event),
        InputEvent::TabletToolTip { event } => InputEventTrait::device(event),
        InputEvent::TabletToolButton { event } => InputEventTrait::device(event),
        InputEvent::SwitchToggle { event } => InputEventTrait::device(event),
        InputEvent::DeviceAdded { .. }
        | InputEvent::DeviceRemoved { .. }
        | InputEvent::Special { .. } => return None,
    };
    Some(device)
}

/// Dispatches and drains queued `libinput` device and switch events placed in `libinput`'s
/// userspace ring buffer by `udev_assign_seat` or `Libinput::resume()` without making the epoll
/// fd readable.
pub(super) fn drain_pending_libinput_events(rt: &mut DrmRuntime) {
    if let Err(err) = rt.libinput_context.dispatch() {
        warn!(error = %err, "failed to dispatch pending libinput events");
        return;
    }
    let pending: Vec<LibinputEvent> = (&mut rt.libinput_context).collect();
    for event in pending {
        match event {
            LibinputEvent::Device(LibinputDeviceEvent::Added(ev)) => {
                handle_drm_input(
                    rt,
                    InputEvent::DeviceAdded {
                        device: LibinputEventTrait::device(&ev),
                    },
                );
            }
            LibinputEvent::Device(LibinputDeviceEvent::Removed(ev)) => {
                handle_drm_input(
                    rt,
                    InputEvent::DeviceRemoved {
                        device: LibinputEventTrait::device(&ev),
                    },
                );
            }
            LibinputEvent::Switch(LibinputSwitchEvent::Toggle(ev)) => {
                handle_drm_input(rt, InputEvent::SwitchToggle { event: ev });
            }
            _ => {}
        }
    }
}

pub(super) fn flush_pending_drm_keyboard_leds(rt: &mut DrmRuntime) {
    let pending = rt.state.take_pending_led_state();
    if let Some(updated) = rt.keyboard_leds.flush_pending(pending) {
        debug!(
            led_state = ?pending,
            updated,
            "applied pending XKB LED state to libinput keyboard devices"
        );
    }
}

pub(super) fn reapply_drm_keyboard_leds_on_resume(rt: &mut DrmRuntime) {
    let _ = rt.state.take_pending_led_state();
    let led_state = rt.state.current_led_state();
    let updated = rt.keyboard_leds.reapply_on_resume(led_state);
    debug!(
        ?led_state,
        updated, "reapplied XKB LED state across libinput keyboard devices after VT resume"
    );
}

pub(super) fn handle_drm_input(rt: &mut DrmRuntime, event: InputEvent<LibinputInputBackend>) {
    if let Some(ipc) = &mut rt.ipc_server {
        if matches!(&event, InputEvent::DeviceRemoved { device } if device.has_capability(LibinputDeviceCapability::Keyboard))
        {
            ipc.suspend_broker(&rt.state);
        }
        if ipc.intercept_broker_stop(&rt.state, &event) {
            return;
        }
    }
    let Some(event) = intercept_device_hotplug_event(rt, event) else {
        return;
    };

    let now = Instant::now();
    if try_handle_lid_switch_event(rt, &event, now) {
        return;
    }

    let non_shift_mod_held = has_non_shift_modifier(rt);
    let (wake_kind, key_info) = classify_drm_input_wake(&event, non_shift_mod_held);
    if try_handle_hardware_power_key(rt, key_info) {
        return;
    }

    let (woke_dpms, swallowed) = process_dpms_wake_and_swallow(rt, wake_kind, key_info, now);
    if swallowed {
        finalize_swallowed_wake_input(&mut rt.state, woke_dpms, now);
        return;
    }
    if try_intercept_ssd_button_event(rt, &event) {
        return;
    }

    dispatch_regular_drm_input(rt, event, woke_dpms);
}

/// Notifies `ext-idle-notify-v1` monitors when a swallowed first wake keystroke woke DPMS so
/// idle timers reset even though the keystroke itself is withheld from focused surfaces.
pub(super) fn finalize_swallowed_wake_input(
    state: &mut crate::state::KylverState,
    woke_dpms: bool,
    now: Instant,
) {
    if woke_dpms {
        state.notify_user_activity(now);
    }
}

fn has_non_shift_modifier(rt: &DrmRuntime) -> bool {
    rt.state.modifiers.ctrl || rt.state.modifiers.alt || rt.state.modifiers.logo
}

fn try_handle_lid_switch_event(
    rt: &mut DrmRuntime,
    event: &InputEvent<LibinputInputBackend>,
    now: Instant,
) -> bool {
    let InputEvent::SwitchToggle { event } = event else {
        return false;
    };
    if SwitchToggleEvent::switch(event) != Some(Switch::Lid) {
        return false;
    }
    handle_lid_switch_toggle(rt, SwitchToggleEvent::state(event) == SwitchState::On, now);
    true
}

fn try_intercept_ssd_button_event(
    rt: &mut DrmRuntime,
    event: &InputEvent<LibinputInputBackend>,
) -> bool {
    match event {
        InputEvent::PointerButton { event } => try_handle_ssd_pointer_button(rt, event),
        _ => false,
    }
}

fn intercept_device_hotplug_event(
    rt: &mut DrmRuntime,
    event: InputEvent<LibinputInputBackend>,
) -> Option<InputEvent<LibinputInputBackend>> {
    match event {
        InputEvent::DeviceAdded { device } => {
            let input_cfg = rt.state.input_config();
            let led_state = rt.state.current_led_state();
            let summary = rt.devices.on_device_added(device.clone(), &input_cfg);
            let led_synced = rt.keyboard_leds.on_device_added(device, led_state);
            debug!(
                sysname = %summary.sysname,
                name = %summary.name,
                kind = %summary.kind,
                led_synced,
                "registered hotplugged libinput device"
            );
            sync_drm_device_registry(rt);
            None
        }
        InputEvent::DeviceRemoved { device } => {
            let sysname = device.sysname().to_owned();
            let removed = rt.devices.on_device_removed(&device);
            let led_removed = rt.keyboard_leds.on_device_removed(&device);
            debug!(
                sysname = %sysname,
                removed,
                led_removed,
                "removed disconnected libinput device"
            );
            sync_drm_device_registry(rt);
            None
        }
        other => Some(other),
    }
}

fn try_handle_hardware_power_key(
    rt: &mut DrmRuntime,
    key_info: Option<(u32, KeyState, bool)>,
) -> bool {
    let Some((raw_keycode, key_state, _)) = key_info else {
        return false;
    };
    let power_action = classify_drm_power_key_action(raw_keycode, rt.power_button_action);
    if power_action == DrmPowerKeyAction::None {
        return false;
    }
    if key_state == KeyState::Released {
        return true;
    }
    execute_drm_power_key_action(rt, raw_keycode, power_action);
    true
}

fn execute_drm_power_key_action(
    rt: &mut DrmRuntime,
    raw_keycode: u32,
    power_action: DrmPowerKeyAction,
) {
    match power_action {
        DrmPowerKeyAction::None | DrmPowerKeyAction::Ignore => {}
        DrmPowerKeyAction::Suspend => {
            info!(
                raw_keycode,
                "hardware sleep/suspend key pressed; requesting logind Suspend"
            );
            let _ = rt.logind.suspend();
        }
        DrmPowerKeyAction::PowerOff => {
            info!(
                raw_keycode,
                "hardware power button pressed; requesting logind PowerOff"
            );
            let _ = rt.logind.power_off();
        }
        DrmPowerKeyAction::Lock => {
            info!(
                raw_keycode,
                "hardware power button pressed; locking session"
            );
            if !rt.state.core.is_locked() {
                rt.state.dispatch(Action::LockSession);
            }
            rt.mark_all_enabled_outputs_dirty();
        }
        DrmPowerKeyAction::ShowPowerMenu => {
            if !rt.state.core.is_locked() && rt.state.shell.is_connected() {
                let seq = rt.state.shell.next_command_seq();
                if rt
                    .state
                    .shell
                    .send_shell_command(seq, "kylver.power", "toggle", "[]")
                    .is_ok()
                {
                    rt.mark_all_enabled_outputs_dirty();
                }
            }
        }
    }
}

fn process_dpms_wake_and_swallow(
    rt: &mut DrmRuntime,
    wake_kind: InputWakeKind,
    key_info: Option<(u32, KeyState, bool)>,
    now: Instant,
) -> (bool, bool) {
    // Swallow the matching release of a previously swallowed locked wake keystroke.
    if let Some((raw_keycode, KeyState::Released, _)) = key_info
        && rt.dpms.take_swallowed_wake_keycode(raw_keycode)
    {
        return (false, true);
    }

    // Wake sleeping wake-eligible outputs on qualifying user input.
    let mut woke_dpms = false;
    if rt.dpms.should_wake_on_input(wake_kind) {
        woke_dpms = wake_drm_slots(rt, Some(wake_kind), None, now);
        if woke_dpms {
            sync_core_dpms_mode(rt, DpmsMode::On);
        }
    }
    if !woke_dpms && try_reprobe_empty_outputs_on_wake(rt, wake_kind, now) {
        woke_dpms = true;
    }

    // When waking while locked, consume the very first wake keystroke (unless an explicit
    // printable character arrived at or after `dpms_wake_grace`).
    if should_swallow_locked_wake_key(rt, key_info, now) {
        return (woke_dpms, true);
    }

    (woke_dpms, false)
}

fn should_swallow_locked_wake_key(
    rt: &mut DrmRuntime,
    key_info: Option<(u32, KeyState, bool)>,
    now: Instant,
) -> bool {
    let Some((raw_keycode, KeyState::Pressed, is_printable)) = key_info else {
        return false;
    };
    if !rt.dpms.has_pending_wake_key_swallow() {
        return false;
    }
    let swallowed =
        rt.dpms
            .evaluate_wake_key_press(rt.state.core.is_locked(), is_printable, now, raw_keycode);
    if swallowed {
        debug!(
            raw_keycode,
            is_printable, "swallowed first DPMS wake keystroke while session locked"
        );
    }
    swallowed
}

fn try_handle_ssd_pointer_button(
    rt: &mut DrmRuntime,
    event: &<LibinputInputBackend as InputBackend>::PointerButtonEvent,
) -> bool {
    const BTN_LEFT: u32 = 0x110;

    let button = event.button_code();
    let btn_state = event.state();

    if btn_state == ButtonState::Released && rt.consumed_ssd_buttons.remove(&button) {
        if rt.state.core.active_grab().is_some() {
            rt.state.dispatch(Action::EndGrab);
        }
        let _ = rt.scene.ssd_hover.update_from_pointer_with_policy(
            &rt.state,
            rt.state.pointer_location.x as f32,
            rt.state.pointer_location.y as f32,
            rt.scene.ssd_negotiation(),
        );
        rt.mark_all_enabled_outputs_dirty();
        return true;
    }

    if !can_route_ssd_button_press(rt, btn_state) {
        return false;
    }

    let px = rt.state.pointer_location.x as f32;
    let py = rt.state.pointer_location.y as f32;
    let SsdPointerOutcome::HandledAction {
        window_id,
        action,
        close_window,
        ..
    } = route_ssd_button_press_with_policy(
        &rt.state,
        px,
        py,
        button == BTN_LEFT,
        rt.scene.ssd_negotiation(),
    )
    else {
        return false;
    };

    rt.consumed_ssd_buttons.insert(button);
    if close_window {
        let _ = rt.state.close_window(window_id);
    } else if let Some(act) = action {
        rt.state.dispatch(act);
    }
    let _ = rt.scene.ssd_hover.update_from_pointer_with_policy(
        &rt.state,
        px,
        py,
        rt.scene.ssd_negotiation(),
    );
    rt.mark_all_enabled_outputs_dirty();
    true
}

fn can_route_ssd_button_press(rt: &DrmRuntime, btn_state: ButtonState) -> bool {
    if btn_state != ButtonState::Pressed {
        return false;
    }
    let mod_held = rt.state.is_mod_held();
    if mod_held || rt.state.core.active_grab().is_some() {
        return false;
    }
    !rt.state.pointer.is_grabbed() && !pointer_obstructed_above_windows(&rt.state)
}

struct PreInputSnapshot {
    is_pointer_motion: bool,
    prev_focused_window: Option<WindowId>,
    prev_focused_output: OutputId,
    prev_cursor_owner: Option<OutputId>,
    prev_owner_was_hw_active: bool,
    prev_other_hw_cursor_active: bool,
}

fn capture_pre_input_snapshot(
    rt: &DrmRuntime,
    event: &InputEvent<LibinputInputBackend>,
) -> PreInputSnapshot {
    let is_pointer_motion = matches!(
        event,
        InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. }
    );
    let (prev_cursor_owner, prev_owner_was_hw_active, prev_other_hw_cursor_active) =
        if is_pointer_motion {
            capture_cursor_ownership_state(rt)
        } else {
            (None, false, false)
        };
    PreInputSnapshot {
        is_pointer_motion,
        prev_focused_window: rt.state.core.focused_window(),
        prev_focused_output: rt.state.core.focused_output(),
        prev_cursor_owner,
        prev_owner_was_hw_active,
        prev_other_hw_cursor_active,
    }
}

fn capture_cursor_ownership_state(rt: &DrmRuntime) -> (Option<OutputId>, bool, bool) {
    let owner = current_cursor_owner_output(rt);
    let owner_active = owner
        .and_then(|id| rt.outputs.get(&id))
        .is_some_and(|slot| slot.hw_cursor.is_active());
    let other_active = rt
        .outputs
        .iter()
        .any(|(&id, slot)| Some(id) != owner && slot.hw_cursor.is_active());
    (owner, owner_active, other_active)
}

fn dispatch_regular_drm_input(
    rt: &mut DrmRuntime,
    event: InputEvent<LibinputInputBackend>,
    woke_dpms: bool,
) {
    let pre = capture_pre_input_snapshot(rt, &event);
    let device_ctx = extract_drm_device_context(&rt.devices, &event);
    rt.state
        .handle_input_event_with_device_context::<LibinputInputBackend>(event, device_ctx.as_ref());
    flush_pending_drm_keyboard_leds(rt);

    let ssd_hover_changed = refresh_ssd_hover_after_input(rt);
    let next_cursor_owner = sync_all_hw_cursors(rt);
    let vt_switch_pending = apply_pending_vt_switch(rt);

    let commit_ctx = PointerMotionCommitContext {
        is_pointer_motion: pre.is_pointer_motion,
        woke_dpms,
        ssd_hover_changed,
        active_grab: rt.state.core.active_grab().is_some(),
        overview_active: rt.state.core.is_overview_active(),
        dnd_active: rt.state.dnd_active || rt.state.dnd_icon.is_some(),
        pointer_constraint_active: rt.state.has_active_pointer_constraint(),
        state_needs_redraw: rt.state.needs_redraw,
        focused_window_changed: rt.state.core.focused_window() != pre.prev_focused_window,
        focused_output_changed: rt.state.core.focused_output() != pre.prev_focused_output,
        cursor_owner_output_changed: pre.prev_cursor_owner != next_cursor_owner,
        vt_switch_pending,
    };

    if should_use_cursor_plane_only_commit(commit_ctx) {
        apply_cursor_plane_only_pointer_motion(
            rt,
            PointerMotionTransition {
                owner_output: next_cursor_owner,
                prev_owner_output: pre.prev_cursor_owner,
                prev_owner_was_hw_active: pre.prev_owner_was_hw_active,
                prev_other_hw_cursor_active: pre.prev_other_hw_cursor_active,
            },
        );
    } else {
        rt.mark_all_enabled_outputs_dirty();
    }
}

fn should_clear_ssd_hover(rt: &DrmRuntime) -> bool {
    rt.state.core.is_locked()
        || rt.state.core.active_grab().is_some()
        || rt.state.has_popup_grab()
        || rt.state.dnd_active
        || pointer_obstructed_above_windows(&rt.state)
}

fn refresh_ssd_hover_after_input(rt: &mut DrmRuntime) -> bool {
    if should_clear_ssd_hover(rt) {
        rt.scene.ssd_hover.clear()
    } else {
        rt.scene.ssd_hover.update_from_pointer_with_policy(
            &rt.state,
            rt.state.pointer_location.x as f32,
            rt.state.pointer_location.y as f32,
            rt.scene.ssd_negotiation(),
        )
    }
}

fn read_current_active_vt() -> Option<i32> {
    if let Ok(raw) = std::fs::read_to_string("/sys/class/tty/tty0/active")
        && let Some(num) = raw.trim().strip_prefix("tty")
        && let Ok(vt) = num.parse::<i32>()
    {
        return Some(vt);
    }
    std::env::var("XDG_VTNR")
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
}

fn apply_pending_vt_switch(rt: &mut DrmRuntime) -> bool {
    let Some(vt) = rt.state.take_pending_vt_switch() else {
        return false;
    };
    if read_current_active_vt() == Some(vt) {
        debug!(vt, "ignoring no-op VT switch to currently active VT");
        return false;
    }

    let mut reset_any_hdr = false;
    if rt.session_active {
        for slot in rt.outputs.values_mut() {
            if !slot.is_active() || !slot.hdr_enabled {
                continue;
            }
            slot.hdr.reset(&rt.drm, slot.connector);
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
            }
            reset_any_hdr = true;
        }
    }

    info!(vt, "switching virtual terminal via libseat");
    if let Err(err) = rt.session.change_vt(vt) {
        warn!(vt, error = %err, "failed to switch virtual terminal");
        if reset_any_hdr {
            for slot in rt.outputs.values_mut() {
                if slot.is_active() && slot.hdr_enabled {
                    slot.hdr_needs_modeset_commit = true;
                    slot.needs_redraw = true;
                }
            }
        }
    } else if reset_any_hdr {
        rt.vt_switch_hdr_recovery_deadline =
            Some(std::time::Instant::now() + super::hdr::VT_SWITCH_HDR_RECOVERY_TIMEOUT);
    }
    true
}
