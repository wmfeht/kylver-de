// SPDX-License-Identifier: MIT

//! Host button mappings and Smithay pointer events.

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisRelativeDirection, AxisSource, ButtonState, Event,
    PointerAxisEvent, PointerButtonEvent, PointerMotionAbsoluteEvent,
};
use winit::event::{MouseButton, MouseScrollDelta};

use super::adapter::{NestedInputBackend, NestedInputDevice};

/// Linux input event code for the primary (left) mouse button (`BTN_LEFT`).
pub const BTN_LEFT: u32 = 0x110;

/// Linux input event code for the secondary (right) mouse button (`BTN_RIGHT`).
pub const BTN_RIGHT: u32 = 0x111;

/// Linux input event code for the middle mouse button (`BTN_MIDDLE`).
pub const BTN_MIDDLE: u32 = 0x112;

/// Linux input event code for the forward side mouse button (`BTN_FORWARD`).
pub const BTN_FORWARD: u32 = 0x115;

/// Linux input event code for the back side mouse button (`BTN_BACK`).
pub const BTN_BACK: u32 = 0x116;

/// Converts an Xorg button number (`1=Left`, `2=Middle`, `3=Right`, `8+=BTN_SIDE..`) to the
/// corresponding Linux evdev/libinput button code (matching `xf86-input-libinput`).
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

/// Maps a `winit` [`MouseButton`] to its Linux evdev button code (`BTN_LEFT`, `BTN_RIGHT`,
/// `BTN_MIDDLE`, etc.), applying Xorg-to-libinput translation for `MouseButton::Other` on X11.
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

/// Translated absolute pointer motion event for [`NestedInputBackend`].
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

/// Translated pointer button event for [`NestedInputBackend`].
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

/// Translated pointer scroll axis event for [`NestedInputBackend`].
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
