// SPDX-License-Identifier: MIT

//! Input wake classification, lock-screen key suppression and standby rendering.

use super::NestedInputBackend;
use crate::dpms::OutputPowerState;
use crate::{
    dpms::{DpmsController, InputWakeKind, classify_evdev_key_wake},
    state::KylverState,
};
use kylver_core::DpmsMode;
use smithay::backend::input::{
    ButtonState, InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent,
};
use std::time::Instant;

/// Pure render plan for simulated DPMS parity in the nested `winit` backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestedDpmsRenderAction {
    /// DPMS is powered on: run normal Stage B scene compositing when dirty.
    RenderScene,
    /// DPMS is powered off and the solid-black standby frame has not yet been presented (or needs
    /// repaint after resize/expose): clear the swapchain to opaque black without compositing.
    RenderBlackClear,
    /// DPMS is powered off and the solid-black frame is already displayed: pause all scene
    /// redraws until wake-on-input or a forced resize/expose repaint.
    PauseRedraw,
}

/// Computes the deterministic nested backend render action from `dpms_on`, whether the solid-black
/// DPMS standby frame has already been presented (`black_presented`), and whether a resize/expose
/// requires repainting the black standby surface (`force_repaint`).
#[must_use]
pub const fn plan_nested_dpms_render(
    dpms_on: bool,
    black_presented: bool,
    force_repaint: bool,
) -> NestedDpmsRenderAction {
    if dpms_on {
        NestedDpmsRenderAction::RenderScene
    } else if !black_presented || force_repaint {
        NestedDpmsRenderAction::RenderBlackClear
    } else {
        NestedDpmsRenderAction::PauseRedraw
    }
}

pub(super) struct WakeInput {
    pub(super) kind: InputWakeKind,
    key: Option<(u32, KeyState, bool)>,
    pub(super) is_release: bool,
}

impl WakeInput {
    pub(super) fn classify(state: &KylverState, input: &InputEvent<NestedInputBackend>) -> Self {
        let non_shift_mod = state.modifiers.ctrl || state.modifiers.alt || state.modifiers.logo;
        let (wake_kind, key_info, is_release) = match input {
            InputEvent::Keyboard { event } => {
                let raw_keycode = event.key_code().raw();
                let key_state = event.state();
                let (evdev_kind, is_printable) =
                    classify_evdev_key_wake(event.scancode(), non_shift_mod);
                let wake_kind = match key_state {
                    KeyState::Pressed => evdev_kind,
                    KeyState::Released => InputWakeKind::Other,
                };
                (
                    wake_kind,
                    Some((raw_keycode, key_state, is_printable)),
                    key_state == KeyState::Released,
                )
            }
            InputEvent::PointerButton { event } => {
                let btn_state = event.state();
                let wake_kind = match btn_state {
                    ButtonState::Pressed => InputWakeKind::Pointer,
                    ButtonState::Released => InputWakeKind::Other,
                };
                (wake_kind, None, btn_state == ButtonState::Released)
            }
            InputEvent::PointerMotionAbsolute { .. }
            | InputEvent::PointerAxis { .. }
            | InputEvent::GesturePinchBegin { .. } => (InputWakeKind::Pointer, None, false),
            InputEvent::TouchDown { .. } => (InputWakeKind::Touch, None, false),
            InputEvent::TouchMotion { .. } | InputEvent::GesturePinchUpdate { .. } => {
                (InputWakeKind::Other, None, false)
            }
            InputEvent::TouchUp { .. }
            | InputEvent::TouchCancel { .. }
            | InputEvent::TouchFrame { .. }
            | InputEvent::GesturePinchEnd { .. } => (InputWakeKind::Other, None, true),
            _ => (InputWakeKind::Other, None, false),
        };
        Self {
            kind: wake_kind,
            key: key_info,
            is_release,
        }
    }

    pub(super) fn swallowed_release(&self, dpms: &mut DpmsController) -> bool {
        let Some((code, KeyState::Released, _)) = self.key else {
            return false;
        };
        dpms.take_swallowed_wake_keycode(code)
    }

    pub(super) fn swallow_press(
        &self,
        dpms: &mut DpmsController,
        state: &KylverState,
        now: Instant,
    ) -> bool {
        let Some((code, KeyState::Pressed, printable)) = self.key else {
            return false;
        };
        dpms.has_pending_wake_key_swallow()
            && dpms.evaluate_wake_key_press(state.core.is_locked(), printable, now, code)
    }
}

/// Tracks the core power transition separately from what reached the swapchain.
pub(super) struct Standby {
    pub(super) controller: DpmsController,
    last_core_on: bool,
    pub(super) black_presented: bool,
    force_repaint: bool,
}

impl Standby {
    pub(super) fn new(state: &KylverState) -> Self {
        let mut dpms = DpmsController::new();
        if let Some(primary) = state.primary_output() {
            dpms.register_output(&primary.info.name, OutputPowerState::On);
        }

        Self {
            controller: dpms,
            last_core_on: state.core.is_dpms_on(),
            black_presented: false,
            force_repaint: false,
        }
    }

    pub(super) fn is_on(&self) -> bool {
        self.last_core_on
    }

    pub(super) fn record_wake(&mut self, state: &KylverState) {
        self.last_core_on = state.core.is_dpms_on();
    }

    pub(super) fn exposed(&mut self, state: &KylverState) {
        if !state.core.is_dpms_on() {
            self.force_repaint = true;
        }
    }

    fn apply(&mut self, powered: bool) {
        let mode = if powered { DpmsMode::On } else { DpmsMode::Off };
        let _ = self.controller.apply_mode(mode, Instant::now());
        if powered {
            self.controller.clear_wake_key_swallow();
        }
    }

    pub(super) fn plan(
        &mut self,
        state: &mut KylverState,
        needs_redraw: &mut bool,
    ) -> NestedDpmsRenderAction {
        if let Some((powered, _)) = state.take_pending_dpms_apply() {
            self.last_core_on = state.core.is_dpms_on();
            self.apply(powered);
        }
        let on = state.core.is_dpms_on();
        if on != self.last_core_on {
            self.last_core_on = on;
            self.apply(on);
        }
        if on && self.black_presented {
            self.black_presented = false;
            self.force_repaint = false;
            set_lock_output_power(state, true);
            *needs_redraw = true;
        }
        plan_nested_dpms_render(on, self.black_presented, self.force_repaint)
    }

    pub(super) fn presented_black(&mut self, state: &mut KylverState, needs_redraw: &mut bool) {
        self.black_presented = true;
        self.force_repaint = false;
        *needs_redraw = false;
        set_lock_output_power(state, false);
    }

    pub(super) fn repaint_black(&mut self) {
        self.force_repaint = true;
    }
}

fn set_lock_output_power(state: &mut KylverState, powered: bool) {
    if let Some(primary_id) = state.primary_output().map(|out| out.id) {
        let _ = state.set_output_powered_for_lock(primary_id, powered);
    }
}
