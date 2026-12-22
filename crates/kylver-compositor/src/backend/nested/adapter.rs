// SPDX-License-Identifier: MIT

//! Translate winit input without requiring a display or a running compositor.

use smithay::backend::input::{
    ButtonState, Device, DeviceCapability, Event, InputBackend, InputEvent, KeyState,
    KeyboardKeyEvent, Keycode, TouchSlot, UnusedEvent,
};
use std::path::PathBuf;
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, MouseButton, MouseScrollDelta, Touch, TouchPhase, WindowEvent},
    keyboard::{NativeKeyCode, PhysicalKey},
    platform::scancode::PhysicalKeyExtScancode,
    window::CursorIcon,
};

use super::{pointer::*, touch::*};
use crate::ssd_input::SsdCursorIcon;

/// Marker type implementing [`smithay::backend::input::InputBackend`] for translated nested
/// `winit` input events fed into [`crate::state::KylverState::handle_input_event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NestedInputBackend;

/// Virtual input device descriptor attached to translated nested `winit` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedInputDevice;

impl Device for NestedInputDevice {
    fn id(&self) -> String {
        String::from("winit-nested")
    }

    fn name(&self) -> String {
        String::from("kylver nested winit virtual input")
    }

    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Keyboard
                | DeviceCapability::Pointer
                | DeviceCapability::Touch
                | DeviceCapability::Gesture
        )
    }

    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }

    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

/// Translated keyboard key event for [`NestedInputBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedKeyboardEvent {
    pub(super) time_us: u64,
    pub(super) scancode: u32,
    pub(super) count: u32,
    pub(super) state: KeyState,
}

impl NestedKeyboardEvent {
    /// Returns the raw Linux evdev scancode (before the `+ 8` XKB offset).
    #[must_use]
    pub const fn scancode(&self) -> u32 {
        self.scancode
    }
}

impl Event<NestedInputBackend> for NestedKeyboardEvent {
    fn time(&self) -> u64 {
        self.time_us
    }

    fn device(&self) -> NestedInputDevice {
        NestedInputDevice
    }
}

impl KeyboardKeyEvent<NestedInputBackend> for NestedKeyboardEvent {
    fn key_code(&self) -> Keycode {
        Keycode::from(self.scancode.saturating_add(8))
    }

    fn state(&self) -> KeyState {
        self.state
    }

    fn count(&self) -> u32 {
        self.count
    }
}

impl InputBackend for NestedInputBackend {
    type Device = NestedInputDevice;
    type KeyboardKeyEvent = NestedKeyboardEvent;
    type PointerAxisEvent = NestedPointerAxisEvent;
    type PointerButtonEvent = NestedPointerButtonEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = NestedPointerMotionAbsoluteEvent;

    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = NestedGesturePinchBeginEvent;
    type GesturePinchUpdateEvent = NestedGesturePinchUpdateEvent;
    type GesturePinchEndEvent = NestedGesturePinchEndEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;

    type TouchDownEvent = NestedTouchPositionEvent;
    type TouchUpEvent = NestedTouchUpEvent;
    type TouchMotionEvent = NestedTouchPositionEvent;
    type TouchCancelEvent = NestedTouchCancelEvent;
    type TouchFrameEvent = NestedTouchFrameEvent;

    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;

    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// High-level event translated from a `winit::event::WindowEvent` for the nested backend.
#[derive(Debug)]
pub enum NestedEvent {
    /// Host window physical dimensions changed.
    Resized {
        /// New physical width in pixels.
        width: u32,
        /// New physical height in pixels.
        height: u32,
    },
    /// Host window DPI scale factor changed (`WindowEvent::ScaleFactorChanged`).
    ScaleFactorChanged {
        /// New host scale factor reported by `winit` (e.g. `1.0`, `1.25`, `1.5`, `2.0`).
        scale_factor: f64,
    },
    /// Host window close button or WM close signal was triggered.
    CloseRequested,
    /// Host requested a repaint.
    RedrawRequested,
    /// Host window keyboard focus changed.
    FocusChanged(bool),
    Occluded(bool),
    /// Translated input event ready for [`crate::state::KylverState::handle_input_event`].
    Input(InputEvent<NestedInputBackend>),
}

/// Maps a `winit` [`PhysicalKey`] to its Linux evdev scancode (before the `+ 8` XKB offset).
///
/// Returns `None` for [`NativeKeyCode::Unidentified`] or non-Linux native keycodes that have no
/// evdev mapping.
#[must_use]
pub fn map_physical_key_scancode(key: PhysicalKey) -> Option<u32> {
    if matches!(key, PhysicalKey::Unidentified(NativeKeyCode::Unidentified)) {
        return None;
    }
    key.to_scancode()
}

/// Maps an [`SsdCursorIcon`] to the corresponding host `winit` [`CursorIcon`].
#[must_use]
pub const fn map_ssd_cursor_icon(icon: SsdCursorIcon) -> CursorIcon {
    match icon {
        SsdCursorIcon::Default => CursorIcon::Default,
        SsdCursorIcon::Grab => CursorIcon::Grab,
        SsdCursorIcon::Pointer => CursorIcon::Pointer,
        SsdCursorIcon::ResizeN => CursorIcon::NResize,
        SsdCursorIcon::ResizeS => CursorIcon::SResize,
        SsdCursorIcon::ResizeE => CursorIcon::EResize,
        SsdCursorIcon::ResizeW => CursorIcon::WResize,
        SsdCursorIcon::ResizeNE => CursorIcon::NeResize,
        SsdCursorIcon::ResizeNW => CursorIcon::NwResize,
        SsdCursorIcon::ResizeSE => CursorIcon::SeResize,
        SsdCursorIcon::ResizeSW => CursorIcon::SwResize,
    }
}

const fn map_element_state_to_key(state: ElementState) -> KeyState {
    match state {
        ElementState::Pressed => KeyState::Pressed,
        ElementState::Released => KeyState::Released,
    }
}

const fn map_element_state_to_button(state: ElementState) -> ButtonState {
    match state {
        ElementState::Pressed => ButtonState::Pressed,
        ElementState::Released => ButtonState::Released,
    }
}

/// Stateful, display-independent adapter translating `winit::event::WindowEvent`s into
/// [`NestedEvent`]s suitable for [`crate::state::KylverState::handle_input_event`].
#[derive(Debug, Clone)]
pub struct NestedInputAdapter {
    window_width: u32,
    window_height: u32,
    is_x11: bool,
    key_counter: u32,
    pinch_scale: f64,
    pinch_active: bool,
}

impl NestedInputAdapter {
    /// Creates a new [`NestedInputAdapter`] initialized with the window's physical `(width,
    /// height)` and host windowing protocol flag (`is_x11`).
    #[must_use]
    pub const fn new(width: u32, height: u32, is_x11: bool) -> Self {
        Self {
            window_width: width,
            window_height: height,
            is_x11,
            key_counter: 0,
            pinch_scale: 1.0,
            pinch_active: false,
        }
    }

    /// Updates the tracked physical window dimensions used to normalize pointer coordinates.
    pub const fn set_window_size(&mut self, width: u32, height: u32) {
        self.window_width = width;
        self.window_height = height;
    }

    /// Returns the currently tracked `(width, height)` in physical pixels.
    #[must_use]
    pub const fn window_size(&self) -> (u32, u32) {
        (self.window_width, self.window_height)
    }

    /// Returns the number of currently held physical keys tracked by this adapter.
    #[must_use]
    pub const fn pressed_key_count(&self) -> u32 {
        self.key_counter
    }

    /// Translates a live `winit` [`WindowEvent`] into a [`NestedEvent`] at microsecond timestamp
    /// `time_us`.
    pub fn translate_window_event(
        &mut self,
        event: &WindowEvent,
        time_us: u64,
    ) -> Option<NestedEvent> {
        match event {
            WindowEvent::Resized(size) => Some(self.translate_resize(size.width, size.height)),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                Some(self.translate_scale_factor_changed(*scale_factor))
            }
            WindowEvent::RedrawRequested => Some(NestedEvent::RedrawRequested),
            WindowEvent::CloseRequested => Some(NestedEvent::CloseRequested),
            WindowEvent::Occluded(hidden) => Some(NestedEvent::Occluded(*hidden)),
            WindowEvent::Focused(focused) => {
                if !*focused {
                    self.end_pinch();
                }
                Some(NestedEvent::FocusChanged(*focused))
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => self.translate_keyboard_input(
                event.physical_key,
                event.state,
                event.repeat,
                *is_synthetic,
                time_us,
            ),
            WindowEvent::CursorMoved { position, .. } => {
                Some(self.translate_cursor_moved(*position, time_us))
            }
            WindowEvent::MouseInput { state, button, .. } => {
                Some(self.translate_mouse_button(*button, *state, time_us))
            }
            WindowEvent::MouseWheel { delta, .. } => {
                Some(self.translate_mouse_wheel(*delta, time_us))
            }
            WindowEvent::Touch(touch) => Some(self.translate_touch(*touch, time_us)),
            WindowEvent::PinchGesture { delta, phase, .. } => {
                Some(self.translate_pinch_gesture(*delta, *phase, time_us))
            }
            _ => None,
        }
    }

    /// Translates a host window resize into [`NestedEvent::Resized`], updating tracked window
    /// dimensions.
    pub const fn translate_resize(&mut self, width: u32, height: u32) -> NestedEvent {
        self.window_width = width;
        self.window_height = height;
        NestedEvent::Resized { width, height }
    }

    /// Translates a host DPI scale factor change into [`NestedEvent::ScaleFactorChanged`].
    #[must_use]
    pub const fn translate_scale_factor_changed(&self, scale_factor: f64) -> NestedEvent {
        NestedEvent::ScaleFactorChanged { scale_factor }
    }

    pub(super) fn key_event(
        &mut self,
        physical_key: PhysicalKey,
        state: ElementState,
        time_us: u64,
    ) -> Option<NestedEvent> {
        let scancode = map_physical_key_scancode(physical_key)?;
        match state {
            ElementState::Pressed => {
                self.key_counter = self.key_counter.saturating_add(1);
            }
            ElementState::Released => {
                self.key_counter = self.key_counter.saturating_sub(1);
            }
        }
        Some(NestedEvent::Input(InputEvent::Keyboard {
            event: NestedKeyboardEvent {
                time_us,
                scancode,
                count: self.key_counter,
                state: map_element_state_to_key(state),
            },
        }))
    }

    /// Translates a `winit` cursor position into [`InputEvent::PointerMotionAbsolute`].
    #[must_use]
    pub fn translate_cursor_moved(
        &self,
        position: PhysicalPosition<f64>,
        time_us: u64,
    ) -> NestedEvent {
        let (normalized_x, normalized_y) = self.normalize(position);
        NestedEvent::Input(InputEvent::PointerMotionAbsolute {
            event: NestedPointerMotionAbsoluteEvent {
                time_us,
                normalized_x,
                normalized_y,
                phys_x: position.x,
                phys_y: position.y,
            },
        })
    }

    fn normalize(&self, position: PhysicalPosition<f64>) -> (f64, f64) {
        let normalized_x = if self.window_width > 0 {
            position.x / f64::from(self.window_width)
        } else {
            0.0
        };
        let normalized_y = if self.window_height > 0 {
            position.y / f64::from(self.window_height)
        } else {
            0.0
        };
        (normalized_x, normalized_y)
    }

    /// Translates a `winit` mouse button event into [`InputEvent::PointerButton`].
    #[must_use]
    pub fn translate_mouse_button(
        &self,
        button: MouseButton,
        state: ElementState,
        time_us: u64,
    ) -> NestedEvent {
        NestedEvent::Input(InputEvent::PointerButton {
            event: NestedPointerButtonEvent {
                time_us,
                button_code: map_mouse_button(button, self.is_x11),
                state: map_element_state_to_button(state),
            },
        })
    }

    /// Translates a `winit` scroll wheel / touchpad delta into [`InputEvent::PointerAxis`].
    #[must_use]
    pub const fn translate_mouse_wheel(
        &self,
        delta: MouseScrollDelta,
        time_us: u64,
    ) -> NestedEvent {
        NestedEvent::Input(InputEvent::PointerAxis {
            event: NestedPointerAxisEvent { time_us, delta },
        })
    }

    /// Translates a `winit` [`Touch`] event (`Started`, `Moved`, `Ended`, `Cancelled`) into the
    /// corresponding [`InputEvent::TouchDown`] / [`InputEvent::TouchMotion`] /
    /// [`InputEvent::TouchUp`] / [`InputEvent::TouchCancel`] event.
    #[must_use]
    pub fn translate_touch(&self, touch: Touch, time_us: u64) -> NestedEvent {
        self.translate_touch_parts(touch.id, touch.phase, touch.location, time_us)
    }

    pub(super) fn touch_position(
        &self,
        slot: TouchSlot,
        location: PhysicalPosition<f64>,
        time_us: u64,
    ) -> NestedTouchPositionEvent {
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        let phys_x = finite(location.x);
        let phys_y = finite(location.y);
        let (x, y) = self.normalize(PhysicalPosition::new(phys_x, phys_y));
        NestedTouchPositionEvent {
            time_us,
            slot,
            normalized_x: x.clamp(0.0, 1.0),
            normalized_y: y.clamp(0.0, 1.0),
            phys_x,
            phys_y,
        }
    }

    /// Translates a `winit` `WindowEvent::PinchGesture` (`delta`, `phase`) into the corresponding
    /// [`InputEvent::GesturePinchBegin`] / [`InputEvent::GesturePinchUpdate`] /
    /// [`InputEvent::GesturePinchEnd`] event, accumulating `delta` into a strictly positive
    /// Wayland pinch scale factor (`0.01..=100.0`) and guarding against `NaN`/infinite deltas.
    #[must_use]
    pub fn translate_pinch_gesture(
        &mut self,
        delta: f64,
        phase: TouchPhase,
        time_us: u64,
    ) -> NestedEvent {
        match phase {
            TouchPhase::Started => {
                self.begin_pinch();
                NestedEvent::Input(InputEvent::GesturePinchBegin {
                    event: NestedGesturePinchBeginEvent {
                        time_us,
                        fingers: 2,
                    },
                })
            }
            TouchPhase::Moved => {
                if !self.pinch_active {
                    self.begin_pinch();
                }
                if delta.is_finite() {
                    self.pinch_scale = (self.pinch_scale + delta).clamp(0.01, 100.0);
                }
                NestedEvent::Input(InputEvent::GesturePinchUpdate {
                    event: NestedGesturePinchUpdateEvent {
                        time_us,
                        scale: self.pinch_scale,
                    },
                })
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.end_pinch();
                NestedEvent::Input(InputEvent::GesturePinchEnd {
                    event: NestedGesturePinchEndEvent {
                        time_us,
                        cancelled: phase == TouchPhase::Cancelled,
                    },
                })
            }
        }
    }

    fn begin_pinch(&mut self) {
        self.pinch_scale = 1.0;
        self.pinch_active = true;
    }

    fn end_pinch(&mut self) {
        self.pinch_scale = 1.0;
        self.pinch_active = false;
    }
}
