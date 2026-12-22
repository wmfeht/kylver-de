// SPDX-License-Identifier: MIT

//! Route host events through DPMS, decorations and the compositor seat, in that order.

use super::{
    NestedEvent, NestedInputBackend,
    dpms::WakeInput,
    output::{apply_nested_scale_120, scale_factor_to_scale_120},
    ssd::Decorations,
};
use crate::{
    dpms::{DpmsController, should_wake_on_input},
    ssd_input::SsdCursorIcon,
    state::KylverState,
};
use kylver_core::{Action, DpmsMode, Size};
use smithay::backend::input::{ButtonState, InputEvent, PointerButtonEvent};
use std::time::Instant;

/// Outcome returned by [`super::apply_nested_event`] describing side effects for the nested event loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NestedEventOutcome {
    /// Whether the nested compositor should render a fresh frame.
    pub needs_redraw: bool,
    /// Clamped non-zero `(width, height)` if the host window was resized and the `wgpu::Surface`
    /// must be reconfigured.
    pub resized: Option<(u32, u32)>,
    /// New fractional `scale_120` numerator when the host window's DPI scale factor changed.
    pub scale_120_changed: Option<u32>,
    /// Updated SSD cursor icon when pointer hover transitioned over window chrome.
    pub ssd_cursor_icon: Option<SsdCursorIcon>,
    /// `true` when the event (press or matching release) was consumed by in-compositor SSD chrome
    /// rather than forwarded to a Wayland/X11 client surface.
    pub ssd_consumed: bool,
    /// `true` when this input event woke the nested backend out of simulated DPMS off.
    pub dpms_woken: bool,
    /// `true` when this key press or matching release was swallowed by locked DPMS wake-key
    /// hygiene rather than forwarded to clients.
    pub wake_key_swallowed: bool,
}

pub(super) struct InputDispatch<'a> {
    pub(super) state: &'a mut KylverState,
    pub(super) decorations: Decorations<'a>,
    pub(super) dpms: &'a mut DpmsController,
}

impl InputDispatch<'_> {
    pub(super) fn apply(&mut self, event: NestedEvent, now: Instant) -> NestedEventOutcome {
        let mut outcome = NestedEventOutcome::default();

        match event {
            NestedEvent::CloseRequested => {
                self.state.should_quit = true;
            }
            NestedEvent::Resized { width, height } => {
                let clamped_w = width.max(1);
                let clamped_h = height.max(1);
                let phys_w = i32::try_from(clamped_w).unwrap_or(i32::MAX);
                let phys_h = i32::try_from(clamped_h).unwrap_or(i32::MAX);
                self.state.resize_output(Size::new(phys_w, phys_h));
                outcome.resized = Some((clamped_w, clamped_h));
                outcome.needs_redraw = true;
            }
            NestedEvent::ScaleFactorChanged { scale_factor } => {
                let scale_120 = scale_factor_to_scale_120(scale_factor);
                let _ = apply_nested_scale_120(self.state, scale_120);
                outcome.scale_120_changed = Some(scale_120);
                outcome.needs_redraw = true;
            }
            NestedEvent::RedrawRequested => {
                outcome.needs_redraw = true;
            }
            NestedEvent::Occluded(hidden) => {
                self.state.set_broker_badge_occluded(hidden);
                outcome.needs_redraw = !hidden && self.state.broker_activity;
            }
            NestedEvent::FocusChanged(false) => self.lose_focus(&mut outcome),
            NestedEvent::FocusChanged(true) => {}
            NestedEvent::Input(input) => self.route(input, now, &mut outcome),
        }
        outcome
    }

    fn lose_focus(&mut self, outcome: &mut NestedEventOutcome) {
        self.state.invalidate_broker_badge();
        self.state.handle_pinch_end(true, self.state.elapsed_ms());
        self.state.clear_suppressed_keys();
        self.state.clear_suppressed_pointer_buttons();
        self.decorations.buttons.clear();
        self.dpms.clear_wake_key_swallow();
        if self.decorations.hover.clear() {
            outcome.needs_redraw = true;
            outcome.ssd_cursor_icon = Some(SsdCursorIcon::Default);
        }
    }

    fn route(
        &mut self,
        input: InputEvent<NestedInputBackend>,
        now: Instant,
        outcome: &mut NestedEventOutcome,
    ) {
        let wake = WakeInput::classify(self.state, &input);
        if wake.swallowed_release(self.dpms) {
            outcome.wake_key_swallowed = true;
            return;
        }
        if !self.state.core.is_dpms_on() {
            if !should_wake_on_input(wake.kind) {
                self.release_while_asleep(input, wake.is_release, outcome);
                return;
            }
            self.state.dispatch(Action::SetDpms(DpmsMode::On));
            let _ = self.dpms.apply_mode(DpmsMode::On, now);
            self.dpms.record_wake(now, self.state.core.is_locked());
            outcome.dpms_woken = true;
            outcome.needs_redraw = true;
        }
        // A locked wake key may be swallowed even though wake itself requests redraw.
        if wake.swallow_press(self.dpms, self.state, now) {
            outcome.wake_key_swallowed = true;
            return;
        }
        outcome.needs_redraw = true;
        self.deliver(input, outcome);
    }

    // Forward releases to clear modifiers, grabs and touches without waking or repainting.
    fn release_while_asleep(
        &mut self,
        input: InputEvent<NestedInputBackend>,
        is_release: bool,
        outcome: &mut NestedEventOutcome,
    ) {
        if is_release {
            self.deliver(input, outcome);
        }
    }

    fn deliver(&mut self, input: InputEvent<NestedInputBackend>, outcome: &mut NestedEventOutcome) {
        match input {
            InputEvent::PointerMotionAbsolute { .. } => {
                self.state.handle_input_event::<NestedInputBackend>(input);
                self.decorations.moved(self.state, outcome);
            }
            InputEvent::PointerButton { event } => {
                match event.state() {
                    ButtonState::Pressed => {
                        self.decorations
                            .press(self.state, event.button_code(), outcome)
                    }
                    ButtonState::Released => {
                        self.decorations
                            .release(self.state, event.button_code(), outcome)
                    }
                }
                if !outcome.ssd_consumed {
                    self.state.handle_input_event::<NestedInputBackend>(
                        InputEvent::PointerButton { event },
                    );
                }
            }
            other @ (InputEvent::TouchDown { .. }
            | InputEvent::TouchMotion { .. }
            | InputEvent::TouchUp { .. }) => {
                self.state.handle_input_event::<NestedInputBackend>(other);
                self.state.handle_touch_frame();
            }
            other => {
                self.state.handle_input_event::<NestedInputBackend>(other);
            }
        }
    }
}
