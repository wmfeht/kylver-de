// SPDX-License-Identifier: MIT

use super::*;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event as InputEventTrait,
    InputBackend, ProximityState, TabletToolAxisEvent, TabletToolButtonEvent,
    TabletToolCapabilities, TabletToolDescriptor, TabletToolEvent, TabletToolProximityEvent,
    TabletToolTipEvent, TabletToolTipState, TabletToolType, UnusedEvent,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pen {
    Stylus,
    PressureOnly,
}
impl Device for Pen {
    fn id(&self) -> String {
        match self {
            Self::Stylus => "wacom0",
            Self::PressureOnly => "wacom-pressure",
        }
        .to_owned()
    }
    fn name(&self) -> String {
        match self {
            Self::Stylus => "Test Wacom Pen",
            Self::PressureOnly => "Test Pressure Pen",
        }
        .to_owned()
    }
    fn has_capability(&self, cap: DeviceCapability) -> bool {
        cap == DeviceCapability::TabletTool
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        Some((0x056a, 0x0374))
    }
    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

pub(in crate::state::tests) struct Sample {
    pen: Pen,
    pressure_changed: bool,
    x: f64,
    y: f64,
    pressure: f64,
    proximity: ProximityState,
    tip: TabletToolTipState,
    button: u32,
    button_state: ButtonState,
    time_us: u64,
}

impl Sample {
    pub fn at(x: f64, y: f64, time_us: u64) -> Self {
        Self {
            pen: Pen::Stylus,
            x: x / 1280.0,
            y: y / 720.0,
            pressure: 0.5,
            pressure_changed: true,
            proximity: ProximityState::In,
            tip: TabletToolTipState::Up,
            button: 0,
            button_state: ButtonState::Released,
            time_us,
        }
    }
    pub fn pressure(time_us: u64, changed: Option<f64>) -> Self {
        Self {
            pen: Pen::PressureOnly,
            pressure: changed.unwrap_or_default(),
            pressure_changed: changed.is_some(),
            ..Self::at(200.0, 200.0, time_us)
        }
    }
    pub fn proximity(mut self, state: &mut KylverState, proximity: ProximityState) {
        self.proximity = proximity;
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolProximity {
            event: self,
        });
    }
    pub fn axis(mut self, state: &mut KylverState, tip: TabletToolTipState) {
        self.tip = tip;
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolAxis { event: self });
    }
    pub fn tip(mut self, state: &mut KylverState, tip: TabletToolTipState) {
        self.tip = tip;
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolTip { event: self });
    }
    pub fn side_button(
        mut self,
        state: &mut KylverState,
        tip: TabletToolTipState,
        button_state: ButtonState,
    ) {
        self.tip = tip;
        self.button = 0x14b;
        self.button_state = button_state;
        state.handle_input_event::<TabletTestBackend>(InputEvent::TabletToolButton { event: self });
    }
}
impl InputEventTrait<TabletTestBackend> for Sample {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> Pen {
        self.pen
    }
}
impl TabletToolEvent<TabletTestBackend> for Sample {
    fn delta_x(&self) -> f64 {
        0.0
    }
    fn delta_y(&self) -> f64 {
        0.0
    }
    fn distance(&self) -> f64 {
        0.0
    }
    fn distance_has_changed(&self) -> bool {
        false
    }
    fn pressure(&self) -> f64 {
        self.pressure
    }
    fn pressure_has_changed(&self) -> bool {
        self.pressure_changed
    }
    fn slider_position(&self) -> f64 {
        0.0
    }
    fn slider_has_changed(&self) -> bool {
        false
    }
    fn tilt_x(&self) -> f64 {
        if self.pen == Pen::Stylus { 12.0 } else { 0.0 }
    }
    fn tilt_x_has_changed(&self) -> bool {
        self.pen == Pen::Stylus
    }
    fn tilt_y(&self) -> f64 {
        if self.pen == Pen::Stylus { -8.0 } else { 0.0 }
    }
    fn tilt_y_has_changed(&self) -> bool {
        self.pen == Pen::Stylus
    }
    fn rotation(&self) -> f64 {
        0.0
    }
    fn rotation_has_changed(&self) -> bool {
        false
    }
    fn wheel_delta(&self) -> f64 {
        0.0
    }
    fn wheel_delta_discrete(&self) -> i32 {
        0
    }
    fn wheel_has_changed(&self) -> bool {
        false
    }
    fn tool(&self) -> TabletToolDescriptor {
        match self.pen {
            Pen::Stylus => TabletToolDescriptor {
                tool_type: TabletToolType::Pen,
                hardware_serial: 42,
                hardware_id_wacom: 7,
                capabilities: TabletToolCapabilities::PRESSURE | TabletToolCapabilities::TILT,
            },
            Pen::PressureOnly => TabletToolDescriptor {
                tool_type: TabletToolType::Pen,
                hardware_serial: 99,
                hardware_id_wacom: 11,
                capabilities: TabletToolCapabilities::PRESSURE,
            },
        }
    }
}
impl AbsolutePositionEvent<TabletTestBackend> for Sample {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
    fn x_transformed(&self, width: i32) -> f64 {
        self.x * f64::from(width)
    }
    fn y_transformed(&self, height: i32) -> f64 {
        self.y * f64::from(height)
    }
}
impl TabletToolAxisEvent<TabletTestBackend> for Sample {}
impl TabletToolProximityEvent<TabletTestBackend> for Sample {
    fn state(&self) -> ProximityState {
        self.proximity
    }
}
impl TabletToolTipEvent<TabletTestBackend> for Sample {
    fn tip_state(&self) -> TabletToolTipState {
        self.tip
    }
}
impl TabletToolButtonEvent<TabletTestBackend> for Sample {
    fn button(&self) -> u32 {
        self.button
    }
    fn seat_button_count(&self) -> u32 {
        u32::from(self.pen == Pen::Stylus)
    }
    fn button_state(&self) -> ButtonState {
        self.button_state
    }
}

struct TabletTestBackend;
impl InputBackend for TabletTestBackend {
    type Device = Pen;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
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
    type TabletToolAxisEvent = Sample;
    type TabletToolProximityEvent = Sample;
    type TabletToolTipEvent = Sample;
    type TabletToolButtonEvent = Sample;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}
