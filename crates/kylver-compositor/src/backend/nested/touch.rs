// SPDX-License-Identifier: MIT

//! Smithay touch contacts, frames and pinch gestures.

use smithay::backend::input::{
    AbsolutePositionEvent, Event, GestureBeginEvent, GestureEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, InputEvent, TouchCancelEvent, TouchDownEvent,
    TouchEvent, TouchFrameEvent, TouchMotionEvent, TouchSlot, TouchUpEvent,
};
use winit::event::TouchPhase;

use super::adapter::{NestedEvent, NestedInputBackend, NestedInputDevice};

/// Maps a `winit` touch finger identifier (`u64`) to a Smithay [`TouchSlot`].
#[must_use]
pub fn winit_touch_id_to_slot(id: u64) -> TouchSlot {
    TouchSlot::from(Some((id & (u32::MAX as u64)) as u32))
}

/// Translated touch down or touch motion event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedTouchPositionEvent {
    pub(super) time_us: u64,
    pub(super) slot: TouchSlot,
    pub(super) normalized_x: f64,
    pub(super) normalized_y: f64,
    pub(super) phys_x: f64,
    pub(super) phys_y: f64,
}

impl Event<NestedInputBackend> for NestedTouchPositionEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchEvent<NestedInputBackend> for NestedTouchPositionEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl AbsolutePositionEvent<NestedInputBackend> for NestedTouchPositionEvent {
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

impl TouchDownEvent<NestedInputBackend> for NestedTouchPositionEvent {}
impl TouchMotionEvent<NestedInputBackend> for NestedTouchPositionEvent {}

/// Translated touch contact release event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedTouchUpEvent {
    pub(super) time_us: u64,
    pub(super) slot: TouchSlot,
}

impl Event<NestedInputBackend> for NestedTouchUpEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchEvent<NestedInputBackend> for NestedTouchUpEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchUpEvent<NestedInputBackend> for NestedTouchUpEvent {}

/// Translated touch cancellation event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedTouchCancelEvent {
    pub(super) time_us: u64,
    pub(super) slot: TouchSlot,
}

impl Event<NestedInputBackend> for NestedTouchCancelEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchEvent<NestedInputBackend> for NestedTouchCancelEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}

impl TouchCancelEvent<NestedInputBackend> for NestedTouchCancelEvent {}

/// Translated touch frame terminator event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedTouchFrameEvent {
    pub(super) time_us: u64,
}

impl Event<NestedInputBackend> for NestedTouchFrameEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl TouchFrameEvent<NestedInputBackend> for NestedTouchFrameEvent {}

/// Translated pinch-gesture begin event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedGesturePinchBeginEvent {
    pub(super) time_us: u64,
    pub(super) fingers: u32,
}

impl Event<NestedInputBackend> for NestedGesturePinchBeginEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl GestureBeginEvent<NestedInputBackend> for NestedGesturePinchBeginEvent {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl GesturePinchBeginEvent<NestedInputBackend> for NestedGesturePinchBeginEvent {}

/// Translated pinch-gesture update event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NestedGesturePinchUpdateEvent {
    pub(super) time_us: u64,
    pub(super) scale: f64,
}

impl Event<NestedInputBackend> for NestedGesturePinchUpdateEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl GesturePinchUpdateEvent<NestedInputBackend> for NestedGesturePinchUpdateEvent {
    fn delta_x(&self) -> f64 {
        0.0
    }

    fn delta_y(&self) -> f64 {
        0.0
    }

    fn scale(&self) -> f64 {
        self.scale
    }

    fn rotation(&self) -> f64 {
        0.0
    }
}

/// Translated pinch-gesture end/cancel event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedGesturePinchEndEvent {
    pub(super) time_us: u64,
    pub(super) cancelled: bool,
}

impl Event<NestedInputBackend> for NestedGesturePinchEndEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl GestureEndEvent<NestedInputBackend> for NestedGesturePinchEndEvent {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl GesturePinchEndEvent<NestedInputBackend> for NestedGesturePinchEndEvent {}

impl NestedTouchPositionEvent {
    pub(super) fn into_event(self, phase: TouchPhase) -> NestedEvent {
        match phase {
            TouchPhase::Started => NestedEvent::Input(InputEvent::TouchDown { event: self }),
            TouchPhase::Moved => NestedEvent::Input(InputEvent::TouchMotion { event: self }),
            TouchPhase::Ended => NestedEvent::Input(InputEvent::TouchUp {
                event: NestedTouchUpEvent {
                    time_us: self.time_us,
                    slot: self.slot,
                },
            }),
            TouchPhase::Cancelled => NestedEvent::Input(InputEvent::TouchCancel {
                event: NestedTouchCancelEvent {
                    time_us: self.time_us,
                    slot: self.slot,
                },
            }),
        }
    }
}
