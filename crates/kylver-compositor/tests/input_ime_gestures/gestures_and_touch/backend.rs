// SPDX-License-Identifier: MIT

//! Synthetic touchpad and touchscreen events for the Smithay input path.
use smithay::backend::input::{
    AbsolutePositionEvent, Device, DeviceCapability, Event as InputEventTrait, GestureBeginEvent,
    GestureEndEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, InputBackend, TouchDownEvent, TouchEvent, TouchFrameEvent,
    TouchMotionEvent, TouchSlot, TouchUpEvent, UnusedEvent,
};
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct TestInputDevice {
    pub(super) id: &'static str,
    pub(super) is_touch: bool,
}

impl Device for TestInputDevice {
    fn id(&self) -> String {
        self.id.to_owned()
    }
    fn name(&self) -> String {
        format!("Test {}", self.id)
    }
    fn has_capability(&self, cap: DeviceCapability) -> bool {
        if self.is_touch {
            cap == DeviceCapability::Touch
        } else {
            cap == DeviceCapability::Gesture
        }
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

pub(super) struct MockGestureBegin {
    pub(super) fingers: u32,
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockGestureBegin {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GestureBeginEvent<TestInputBackend> for MockGestureBegin {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}
impl GestureSwipeBeginEvent<TestInputBackend> for MockGestureBegin {}
impl GesturePinchBeginEvent<TestInputBackend> for MockGestureBegin {}
impl GestureHoldBeginEvent<TestInputBackend> for MockGestureBegin {}

pub(super) struct MockSwipeUpdate {
    pub(super) dx: f64,
    pub(super) dy: f64,
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockSwipeUpdate {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GestureSwipeUpdateEvent<TestInputBackend> for MockSwipeUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }
    fn delta_y(&self) -> f64 {
        self.dy
    }
}

pub(super) struct MockPinchUpdate {
    pub(super) dx: f64,
    pub(super) dy: f64,
    pub(super) scale: f64,
    pub(super) rotation: f64,
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockPinchUpdate {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GesturePinchUpdateEvent<TestInputBackend> for MockPinchUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }
    fn delta_y(&self) -> f64 {
        self.dy
    }
    fn scale(&self) -> f64 {
        self.scale
    }
    fn rotation(&self) -> f64 {
        self.rotation
    }
}

pub(super) struct MockGestureEnd {
    pub(super) cancelled: bool,
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockGestureEnd {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchpad0",
            is_touch: false,
        }
    }
}
impl GestureEndEvent<TestInputBackend> for MockGestureEnd {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}
impl GestureSwipeEndEvent<TestInputBackend> for MockGestureEnd {}
impl GesturePinchEndEvent<TestInputBackend> for MockGestureEnd {}
impl GestureHoldEndEvent<TestInputBackend> for MockGestureEnd {}

pub(super) struct MockTouchPosEvent {
    pub(super) slot: TouchSlot,
    pub(super) x_norm: f64,
    pub(super) y_norm: f64,
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockTouchPosEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchscreen0",
            is_touch: true,
        }
    }
}
impl TouchEvent<TestInputBackend> for MockTouchPosEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}
impl AbsolutePositionEvent<TestInputBackend> for MockTouchPosEvent {
    fn x(&self) -> f64 {
        self.x_norm
    }
    fn y(&self) -> f64 {
        self.y_norm
    }
    fn x_transformed(&self, width: i32) -> f64 {
        self.x_norm * f64::from(width)
    }
    fn y_transformed(&self, height: i32) -> f64 {
        self.y_norm * f64::from(height)
    }
}
impl TouchDownEvent<TestInputBackend> for MockTouchPosEvent {}
impl TouchMotionEvent<TestInputBackend> for MockTouchPosEvent {}

pub(super) struct MockTouchUpEvent {
    pub(super) slot: TouchSlot,
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockTouchUpEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchscreen0",
            is_touch: true,
        }
    }
}
impl TouchEvent<TestInputBackend> for MockTouchUpEvent {
    fn slot(&self) -> TouchSlot {
        self.slot
    }
}
impl TouchUpEvent<TestInputBackend> for MockTouchUpEvent {}

pub(super) struct MockTouchFrameEvent {
    pub(super) time_us: u64,
}
impl InputEventTrait<TestInputBackend> for MockTouchFrameEvent {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> TestInputDevice {
        TestInputDevice {
            id: "touchscreen0",
            is_touch: true,
        }
    }
}
impl TouchFrameEvent<TestInputBackend> for MockTouchFrameEvent {}

pub(super) struct TestInputBackend;
impl InputBackend for TestInputBackend {
    type Device = TestInputDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = MockGestureBegin;
    type GestureSwipeUpdateEvent = MockSwipeUpdate;
    type GestureSwipeEndEvent = MockGestureEnd;
    type GesturePinchBeginEvent = MockGestureBegin;
    type GesturePinchUpdateEvent = MockPinchUpdate;
    type GesturePinchEndEvent = MockGestureEnd;
    type GestureHoldBeginEvent = MockGestureBegin;
    type GestureHoldEndEvent = MockGestureEnd;
    type TouchDownEvent = MockTouchPosEvent;
    type TouchUpEvent = MockTouchUpEvent;
    type TouchMotionEvent = MockTouchPosEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = MockTouchFrameEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}
