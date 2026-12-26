// SPDX-License-Identifier: MIT

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, Event,
    PointerAxisEvent, PointerButtonEvent, PointerMotionAbsoluteEvent,
};
use winit::event::{MouseButton, MouseScrollDelta};

use super::adapter::{NestedInputBackend, NestedInputDevice};

pub const BTN_LEFT: u32 = 0x110;

pub const BTN_RIGHT: u32 = 0x111;

pub const BTN_MIDDLE: u32 = 0x112;

pub const BTN_FORWARD: u32 = 0x115;

pub const BTN_BACK: u32 = 0x116;

#[must_use]
pub const fn xorg_mouse_to_libinput(xorg: u32) -> u32 {
    match xorg {
        0 => 0,
        1 => BTN_LEFT,
        2 => BTN_MIDDLE,
        3 => BTN_RIGHT,
        _ => xorg.saturating_sub(8).saturating_add(0x113),
    }
}

#[must_use]
pub const fn map_mouse_button(button: MouseButton, is_x11: bool) -> u32 {
    match button {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => BTN_RIGHT,
        MouseButton::Middle => BTN_MIDDLE,
        MouseButton::Forward => BTN_FORWARD,
        MouseButton::Back => BTN_BACK,
        MouseButton::Other(code) => {
            if is_x11 {
                xorg_mouse_to_libinput(code as u32)
            } else {
                code as u32
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedPointerMotionAbsoluteEvent {
    pub(super) time_us: u64,
    pub(super) normalized_x: f64,
    pub(super) normalized_y: f64,
    pub(super) phys_x: f64,
    pub(super) phys_y: f64,
}

impl Event<NestedInputBackend> for NestedPointerMotionAbsoluteEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl PointerMotionAbsoluteEvent<NestedInputBackend> for NestedPointerMotionAbsoluteEvent {}

impl AbsolutePositionEvent<NestedInputBackend> for NestedPointerMotionAbsoluteEvent {
    fn x(&self) -> f64 {
        self.phys_x
    }

    fn y(&self) -> f64 {
        self.phys_y
    }

    fn x_transformed(&self, width: i32) -> f64 {
        (self.normalized_x * f64::from(width.max(0))).max(0.0)
    }

    fn y_transformed(&self, height: i32) -> f64 {
        (self.normalized_y * f64::from(height.max(0))).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedPointerButtonEvent {
    pub(super) time_us: u64,
    pub(super) button_code: u32,
    pub(super) state: ButtonState,
}

impl Event<NestedInputBackend> for NestedPointerButtonEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl PointerButtonEvent<NestedInputBackend> for NestedPointerButtonEvent {
    fn button_code(&self) -> u32 {
        self.button_code
    }

    fn state(&self) -> ButtonState {
        self.state
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedPointerAxisEvent {
    pub(super) time_us: u64,
    pub(super) delta: MouseScrollDelta,
}

impl Event<NestedInputBackend> for NestedPointerAxisEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl PointerAxisEvent<NestedInputBackend> for NestedPointerAxisEvent {
    fn source(&self) -> AxisSource {
        match self.delta {
            MouseScrollDelta::LineDelta(_, _) => AxisSource::Wheel,
            MouseScrollDelta::PixelDelta(_) => AxisSource::Continuous,
        }
    }

    fn amount(&self, axis: Axis) -> Option<f64> {
        match (axis, self.delta) {
            (Axis::Horizontal, MouseScrollDelta::PixelDelta(delta)) => Some(-delta.x),
            (Axis::Vertical, MouseScrollDelta::PixelDelta(delta)) => Some(-delta.y),
            (_, MouseScrollDelta::LineDelta(_, _)) => None,
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match (axis, self.delta) {
            (Axis::Horizontal, MouseScrollDelta::LineDelta(x, _)) => Some(-f64::from(x) * 120.0),
            (Axis::Vertical, MouseScrollDelta::LineDelta(_, y)) => Some(-f64::from(y) * 120.0),
            (_, MouseScrollDelta::PixelDelta(_)) => None,
        }
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}
