// SPDX-License-Identifier: MIT

use smithay::backend::input::{
    Device, DeviceCapability, Event as InputEventTrait, InputBackend, InputEvent, Switch,
    SwitchState, SwitchToggleEvent, UnusedEvent,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DummyDevice;
impl Device for DummyDevice {
    fn id(&self) -> String {
        "dummy".to_owned()
    }
    fn name(&self) -> String {
        "dummy".to_owned()
    }
    fn has_capability(&self, _: DeviceCapability) -> bool {
        false
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<std::path::PathBuf> {
        None
    }
}

struct DummySwitchEvent {
    switch: Option<Switch>,
    state: SwitchState,
    time: u64,
}
impl InputEventTrait<SwitchTestBackend> for DummySwitchEvent {
    fn time(&self) -> u64 {
        self.time
    }
    fn device(&self) -> DummyDevice {
        DummyDevice
    }
}
impl SwitchToggleEvent<SwitchTestBackend> for DummySwitchEvent {
    fn switch(&self) -> Option<Switch> {
        self.switch
    }
    fn state(&self) -> SwitchState {
        self.state
    }
}

struct SwitchTestBackend;
impl InputBackend for SwitchTestBackend {
    type Device = DummyDevice;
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
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = DummySwitchEvent;
    type SpecialEvent = UnusedEvent;
}

use crate::state::KylverState;

pub(super) fn toggle_lid(compositor: &mut KylverState, state: SwitchState, time: u64) {
    compositor.handle_input_event::<SwitchTestBackend>(InputEvent::SwitchToggle {
        event: DummySwitchEvent {
            switch: Some(Switch::Lid),
            state,
            time,
        },
    });
}
