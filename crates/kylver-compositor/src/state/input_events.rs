// SPDX-License-Identifier: MIT

//! Top-level backend [`InputEvent`] dispatch, absolute pointer mapping, and pointer scroll axis
//! handling on [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, KeyModifiers};
use kylver_tokens::{DEFAULT_SCROLL_FACTOR, MAX_SCROLL_FACTOR, MIN_SCROLL_FACTOR};
use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, Device, Event, GestureBeginEvent, GestureEndEvent,
        GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, Switch,
        SwitchState, SwitchToggleEvent, TouchEvent,
    },
    input::pointer::AxisFrame,
    utils::{Logical, Point},
};

use super::{InputDeviceContext, KylverState};

struct ResolvedScrollAxis {
    source: AxisSource,
    horizontal: f64,
    vertical: f64,
    horizontal_v120: Option<f64>,
    vertical_v120: Option<f64>,
}

fn resolve_axis_deltas<B: InputBackend, E: PointerAxisEvent<B>>(
    event: &E,
    scroll_factor: f64,
) -> ResolvedScrollAxis {
    let horizontal_v120 = event
        .amount_v120(Axis::Horizontal)
        .filter(|v| v.is_finite())
        .map(|v| v * scroll_factor);
    let vertical_v120 = event
        .amount_v120(Axis::Vertical)
        .filter(|v| v.is_finite())
        .map(|v| v * scroll_factor);
    let horizontal = event
        .amount(Axis::Horizontal)
        .filter(|v| v.is_finite())
        .map(|v| v * scroll_factor)
        .or_else(|| horizontal_v120.map(|v| v * 15.0 / 120.0))
        .unwrap_or(0.0);
    let vertical = event
        .amount(Axis::Vertical)
        .filter(|v| v.is_finite())
        .map(|v| v * scroll_factor)
        .or_else(|| vertical_v120.map(|v| v * 15.0 / 120.0))
        .unwrap_or(0.0);
    ResolvedScrollAxis {
        source: event.source(),
        horizontal,
        vertical,
        horizontal_v120,
        vertical_v120,
    }
}

fn apply_axis_v120(mut frame: AxisFrame, resolved: &ResolvedScrollAxis) -> AxisFrame {
    if !matches!(resolved.source, AxisSource::Wheel | AxisSource::WheelTilt) {
        return frame;
    }
    if let Some(steps) = resolved
        .horizontal_v120
        .map(|v| v.round() as i32)
        .filter(|&v| v != 0)
    {
        frame = frame.v120(Axis::Horizontal, steps);
    }
    if let Some(steps) = resolved
        .vertical_v120
        .map(|v| v.round() as i32)
        .filter(|&v| v != 0)
    {
        frame = frame.v120(Axis::Vertical, steps);
    }
    frame
}

fn build_pointer_axis_frame<B: InputBackend, E: PointerAxisEvent<B>>(
    event: &E,
    resolved: &ResolvedScrollAxis,
) -> AxisFrame {
    let mut frame = AxisFrame::new(event.time_msec()).source(resolved.source);
    if resolved.horizontal != 0.0 {
        frame = frame
            .value(Axis::Horizontal, resolved.horizontal)
            .relative_direction(Axis::Horizontal, event.relative_direction(Axis::Horizontal));
    }
    if resolved.vertical != 0.0 {
        frame = frame
            .value(Axis::Vertical, resolved.vertical)
            .relative_direction(Axis::Vertical, event.relative_direction(Axis::Vertical));
    }
    frame = apply_axis_v120(frame, resolved);
    if resolved.source == AxisSource::Finger {
        if event.amount(Axis::Horizontal) == Some(0.0) {
            frame = frame.stop(Axis::Horizontal);
        }
        if event.amount(Axis::Vertical) == Some(0.0) {
            frame = frame.stop(Axis::Vertical);
        }
    }
    frame
}

impl KylverState {
    fn resolve_scroll_factor(&self, device_ctx: Option<&InputDeviceContext>, dev_id: &str) -> f64 {
        let raw = device_ctx.map(|ctx| ctx.scroll_factor).unwrap_or_else(|| {
            self.device_scroll_factors
                .get(dev_id)
                .copied()
                .unwrap_or(DEFAULT_SCROLL_FACTOR)
        });
        if raw.is_finite() {
            raw.clamp(MIN_SCROLL_FACTOR, MAX_SCROLL_FACTOR)
        } else {
            DEFAULT_SCROLL_FACTOR
        }
    }

    fn handle_pointer_motion_absolute<B: InputBackend>(
        &mut self,
        event: B::PointerMotionAbsoluteEvent,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        let dev_id = event.device().id();
        let mapped_output = self
            .resolve_mapped_output(device_ctx, &dev_id)
            .map(str::to_owned);
        let single_independent = self
            .outputs
            .iter()
            .filter(|out| out.enabled && out.is_independent())
            .count()
            == 1;
        let pos: Point<f64, Logical> = if mapped_output.is_some() || single_independent {
            self.map_absolute_event_to_logical(&event, mapped_output.as_deref())
        } else if let Some(bounds) = self.outputs.independent_bounding_rect() {
            let span_w = (bounds.width.round() as i32).max(1);
            let span_h = (bounds.height.round() as i32).max(1);
            let rel = event.position_transformed((span_w, span_h).into());
            (f64::from(bounds.x) + rel.x, f64::from(bounds.y) + rel.y).into()
        } else {
            let out_size = self.core.output_size();
            event.position_transformed((out_size.width, out_size.height).into())
        };
        self.apply_pointer_motion(pos, event.time_msec());
    }

    fn handle_pointer_axis_event<B: InputBackend>(
        &mut self,
        event: B::PointerAxisEvent,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        self.notify_user_activity(Instant::now());
        let dev_id = event.device().id();
        let scroll_factor = self.resolve_scroll_factor(device_ctx, &dev_id);
        let resolved = resolve_axis_deltas(&event, scroll_factor);

        let overview_scroll = !self.core.is_locked()
            && self.core.is_overview_active()
            && !self.shell.is_capture_overlay_visible();
        if overview_scroll {
            self.handle_overview_scroll_axis(resolved.horizontal, resolved.vertical);
            return;
        }
        if !self.core.is_locked() && self.is_mod_held() {
            if resolved.horizontal != 0.0 || resolved.vertical != 0.0 {
                self.dispatch(Action::LayoutScrollAxis {
                    dx: resolved.horizontal as f32,
                    dy: resolved.vertical as f32,
                    modifiers: KeyModifiers {
                        mod_key: true,
                        shift: self.modifiers.shift,
                        ctrl: self.modifiers.ctrl,
                    },
                });
            }
            return;
        }

        let frame = build_pointer_axis_frame(&event, &resolved);
        let pointer = self.pointer.clone();
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    fn dispatch_touch_or_gesture_event<B: InputBackend>(
        &mut self,
        event: InputEvent<B>,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        match event {
            InputEvent::TouchDown { event } => {
                let dev_id = event.device().id();
                let mapped = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let pos = self.map_absolute_event_to_logical(&event, mapped.as_deref());
                self.handle_touch_down(event.slot(), pos, event.time_msec());
            }
            InputEvent::TouchMotion { event } => {
                let dev_id = event.device().id();
                let mapped = self
                    .resolve_mapped_output(device_ctx, &dev_id)
                    .map(str::to_owned);
                let pos = self.map_absolute_event_to_logical(&event, mapped.as_deref());
                self.handle_touch_motion(event.slot(), pos, event.time_msec());
            }
            InputEvent::TouchUp { event } => {
                self.handle_touch_up(event.slot(), event.time_msec());
            }
            InputEvent::TouchCancel { event } => self.handle_touch_cancel(event.slot()),
            InputEvent::TouchFrame { .. } => self.handle_touch_frame(),
            InputEvent::GestureSwipeBegin { event } => {
                self.handle_swipe_begin(super::input_gestures::SwipeBeginInput {
                    fingers: event.fingers(),
                    time_ms: event.time_msec(),
                });
            }
            InputEvent::GestureSwipeUpdate { event } => {
                self.handle_swipe_update(event.delta(), event.time_msec());
            }
            InputEvent::GestureSwipeEnd { event } => {
                self.handle_swipe_end(super::input_gestures::SwipeEndInput {
                    cancelled: event.cancelled(),
                    time_ms: event.time_msec(),
                });
            }
            InputEvent::GesturePinchBegin { event } => {
                self.handle_pinch_begin(event.fingers(), event.time_msec());
            }
            InputEvent::GesturePinchUpdate { event } => {
                self.handle_pinch_update(
                    event.delta(),
                    event.scale(),
                    event.rotation(),
                    event.time_msec(),
                );
            }
            InputEvent::GesturePinchEnd { event } => {
                self.handle_pinch_end(event.cancelled(), event.time_msec());
            }
            InputEvent::GestureHoldBegin { event } => {
                self.handle_hold_begin(event.fingers(), event.time_msec());
            }
            InputEvent::GestureHoldEnd { event } => {
                self.handle_hold_end(event.cancelled(), event.time_msec());
            }
            other => self.dispatch_tablet_or_switch_event(other, device_ctx),
        }
    }

    fn dispatch_tablet_or_switch_event<B: InputBackend>(
        &mut self,
        event: InputEvent<B>,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        match event {
            InputEvent::TabletToolProximity { event } => {
                self.handle_tablet_tool_proximity::<B>(event, device_ctx);
            }
            InputEvent::TabletToolAxis { event } => {
                self.handle_tablet_tool_axis::<B>(event, device_ctx);
            }
            InputEvent::TabletToolTip { event } => {
                self.handle_tablet_tool_tip::<B>(event, device_ctx);
            }
            InputEvent::TabletToolButton { event } => {
                self.handle_tablet_tool_button::<B>(event);
            }
            InputEvent::SwitchToggle { event }
                if event.switch() == Some(Switch::Lid) && event.state() == SwitchState::Off =>
            {
                self.notify_user_activity(Instant::now());
            }
            _ => {}
        }
    }

    /// Processes a backend input event (keyboard shortcuts, pointer focus, touch, gestures,
    /// graphics tablet tools, and forwarding).
    pub fn handle_input_event<B: InputBackend>(&mut self, event: InputEvent<B>) {
        self.handle_input_event_with_device_context(event, None);
    }

    /// Processes a backend input event with optional originating hardware [`InputDeviceContext`]
    /// (`scroll_factor` and `mapped_output`), falling back to cached per-device maps keyed by
    /// `Event::device(&event).id()`.
    pub fn handle_input_event_with_device_context<B: InputBackend>(
        &mut self,
        event: InputEvent<B>,
        device_ctx: Option<&InputDeviceContext>,
    ) {
        match event {
            InputEvent::Keyboard { event } => {
                self.handle_key_event(event.key_code(), event.state(), Event::time_msec(&event));
            }
            InputEvent::PointerMotion { event } => {
                let _ = self.apply_relative_pointer_motion(
                    event.delta(),
                    event.delta_unaccel(),
                    event.time_msec(),
                    event.time(),
                );
            }
            InputEvent::PointerMotionAbsolute { event } => {
                self.handle_pointer_motion_absolute::<B>(event, device_ctx);
            }
            InputEvent::PointerButton { event } => {
                self.apply_pointer_button(event.button_code(), event.state(), event.time_msec());
            }
            InputEvent::PointerAxis { event } => {
                self.handle_pointer_axis_event::<B>(event, device_ctx);
            }
            other => self.dispatch_touch_or_gesture_event(other, device_ctx),
        }
    }
}
