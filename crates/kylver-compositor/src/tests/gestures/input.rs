// SPDX-License-Identifier: MIT

//! Synthetic wheel and swipe events fed through the normal Smithay input path.

use smithay::backend::input::{
    Axis, AxisRelativeDirection, AxisSource, Device, DeviceCapability, Event, GestureBeginEvent,
    GestureEndEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
    InputBackend, InputEvent, PointerAxisEvent, UnusedEvent,
};

pub(super) const TOUCHPAD: TestDevice = TestDevice {
    id: "test-touchpad",
    name: "Test Touchpad",
};
pub(super) const SWIPE: TestDevice = TestDevice {
    id: "swipe-dev",
    name: "SwipeDev",
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct TestDevice {
    id: &'static str,
    name: &'static str,
}

impl Device for TestDevice {
    fn id(&self) -> String {
        self.id.to_owned()
    }

    fn name(&self) -> String {
        self.name.to_owned()
    }

    fn has_capability(&self, _cap: DeviceCapability) -> bool {
        true
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

impl TestDevice {
    fn event<T>(self, time_ms: u32, data: T) -> TestEvent<T> {
        TestEvent {
            device: self,
            time_ms,
            data,
        }
    }

    pub(super) fn wheel(self, dx: f64, dy: f64, time: u32) -> InputEvent<TestBackend> {
        InputEvent::PointerAxis {
            event: self.event(time, Delta { dx, dy }),
        }
    }

    pub(super) fn begin(self, fingers: u32, time: u32) -> InputEvent<TestBackend> {
        InputEvent::GestureSwipeBegin {
            event: self.event(time, Begin { fingers }),
        }
    }

    pub(super) fn update(self, dx: f64, dy: f64, time: u32) -> InputEvent<TestBackend> {
        InputEvent::GestureSwipeUpdate {
            event: self.event(time, Delta { dx, dy }),
        }
    }

    pub(super) fn end(self, time: u32) -> InputEvent<TestBackend> {
        InputEvent::GestureSwipeEnd {
            event: self.event(time, End { cancelled: false }),
        }
    }

    pub(super) fn cancel(self, time: u32) -> InputEvent<TestBackend> {
        InputEvent::GestureSwipeEnd {
            event: self.event(time, End { cancelled: true }),
        }
    }
}

pub(super) struct TestEvent<T> {
    device: TestDevice,
    time_ms: u32,
    data: T,
}

impl<T> Event<TestBackend> for TestEvent<T> {
    fn time(&self) -> u64 {
        u64::from(self.time_ms) * 1000
    }

    fn device(&self) -> TestDevice {
        self.device
    }
}

pub(super) struct Begin {
    fingers: u32,
}

impl GestureBeginEvent<TestBackend> for TestEvent<Begin> {
    fn fingers(&self) -> u32 {
        self.data.fingers
    }
}
impl GestureSwipeBeginEvent<TestBackend> for TestEvent<Begin> {}

pub(super) struct Delta {
    dx: f64,
    dy: f64,
}

impl GestureSwipeUpdateEvent<TestBackend> for TestEvent<Delta> {
    fn delta_x(&self) -> f64 {
        self.data.dx
    }

    fn delta_y(&self) -> f64 {
        self.data.dy
    }
}

impl PointerAxisEvent<TestBackend> for TestEvent<Delta> {
    fn amount(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Horizontal => Some(self.data.dx),
            Axis::Vertical => Some(self.data.dy),
        }
    }

    fn amount_v120(&self, _axis: Axis) -> Option<f64> {
        None
    }

    fn source(&self) -> AxisSource {
        AxisSource::Wheel
    }

    fn relative_direction(&self, _axis: Axis) -> AxisRelativeDirection {
        AxisRelativeDirection::Identical
    }
}

pub(super) struct End {
    cancelled: bool,
}

impl GestureEndEvent<TestBackend> for TestEvent<End> {
    fn cancelled(&self) -> bool {
        self.data.cancelled
    }
}
impl GestureSwipeEndEvent<TestBackend> for TestEvent<End> {}

pub(super) struct TestBackend;

impl InputBackend for TestBackend {
    type Device = TestDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = TestEvent<Delta>;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = TestEvent<Begin>;
    type GestureSwipeUpdateEvent = TestEvent<Delta>;
    type GestureSwipeEndEvent = TestEvent<End>;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}
