//! Seat focus target wrapper enabling Smithay [`PopupManager`](smithay::desktop::PopupManager)
//! keyboard & pointer popup grabs alongside normal [`WlSurface`] focus.

use std::borrow::Cow;

use smithay::{
    backend::input::KeyState,
    desktop::PopupKind,
    input::{
        Seat,
        keyboard::{KeyboardTarget, KeysymHandle, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
            PointerTarget, RelativeMotionEvent,
        },
        touch::{
            DownEvent, MotionEvent as TouchMotionEvent, OrientationEvent, ShapeEvent, TouchTarget,
            UpEvent,
        },
    },
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Serial},
    wayland::seat::WaylandFocus,
};

use crate::state::KylverState;

/// Unified keyboard, pointer, and touch focus target wrapping a [`WlSurface`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FocusTarget(pub WlSurface);

impl From<WlSurface> for FocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self(surface)
    }
}

impl From<PopupKind> for FocusTarget {
    fn from(popup: PopupKind) -> Self {
        Self(popup.wl_surface().clone())
    }
}

impl IsAlive for FocusTarget {
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl WaylandFocus for FocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(&self.0))
    }

    fn same_client_as(&self, object_id: &ObjectId) -> bool {
        self.0.same_client_as(object_id)
    }
}

impl KeyboardTarget<KylverState> for FocusTarget {
    fn enter(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        KeyboardTarget::enter(&self.0, seat, data, keys, serial);
    }

    fn leave(&self, seat: &Seat<KylverState>, data: &mut KylverState, serial: Serial) {
        KeyboardTarget::leave(&self.0, seat, data, serial);
    }

    fn key(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        KeyboardTarget::key(&self.0, seat, data, key, state, serial, time);
    }

    fn modifiers(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        KeyboardTarget::modifiers(&self.0, seat, data, modifiers, serial);
    }
}

impl PointerTarget<KylverState> for FocusTarget {
    fn enter(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &MotionEvent) {
        PointerTarget::enter(&self.0, seat, data, event);
    }

    fn motion(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &MotionEvent) {
        PointerTarget::motion(&self.0, seat, data, event);
    }

    fn relative_motion(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &RelativeMotionEvent,
    ) {
        PointerTarget::relative_motion(&self.0, seat, data, event);
    }

    fn button(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &ButtonEvent) {
        PointerTarget::button(&self.0, seat, data, event);
    }

    fn axis(&self, seat: &Seat<KylverState>, data: &mut KylverState, frame: AxisFrame) {
        PointerTarget::axis(&self.0, seat, data, frame);
    }

    fn frame(&self, seat: &Seat<KylverState>, data: &mut KylverState) {
        PointerTarget::frame(&self.0, seat, data);
    }

    fn gesture_swipe_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeBeginEvent,
    ) {
        PointerTarget::gesture_swipe_begin(&self.0, seat, data, event);
    }

    fn gesture_swipe_update(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeUpdateEvent,
    ) {
        PointerTarget::gesture_swipe_update(&self.0, seat, data, event);
    }

    fn gesture_swipe_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeEndEvent,
    ) {
        PointerTarget::gesture_swipe_end(&self.0, seat, data, event);
    }

    fn gesture_pinch_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchBeginEvent,
    ) {
        PointerTarget::gesture_pinch_begin(&self.0, seat, data, event);
    }

    fn gesture_pinch_update(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchUpdateEvent,
    ) {
        PointerTarget::gesture_pinch_update(&self.0, seat, data, event);
    }

    fn gesture_pinch_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchEndEvent,
    ) {
        PointerTarget::gesture_pinch_end(&self.0, seat, data, event);
    }

    fn gesture_hold_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureHoldBeginEvent,
    ) {
        PointerTarget::gesture_hold_begin(&self.0, seat, data, event);
    }

    fn gesture_hold_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureHoldEndEvent,
    ) {
        PointerTarget::gesture_hold_end(&self.0, seat, data, event);
    }

    fn leave(&self, seat: &Seat<KylverState>, data: &mut KylverState, serial: Serial, time: u32) {
        PointerTarget::leave(&self.0, seat, data, serial, time);
    }
}

impl TouchTarget<KylverState> for FocusTarget {
    fn down(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &DownEvent,
        seq: Serial,
    ) {
        TouchTarget::down(&self.0, seat, data, event, seq);
    }

    fn up(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &UpEvent, seq: Serial) {
        TouchTarget::up(&self.0, seat, data, event, seq);
    }

    fn motion(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &TouchMotionEvent,
        seq: Serial,
    ) {
        TouchTarget::motion(&self.0, seat, data, event, seq);
    }

    fn frame(&self, seat: &Seat<KylverState>, data: &mut KylverState, seq: Serial) {
        TouchTarget::frame(&self.0, seat, data, seq);
    }

    fn cancel(&self, seat: &Seat<KylverState>, data: &mut KylverState, seq: Serial) {
        TouchTarget::cancel(&self.0, seat, data, seq);
    }

    fn shape(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &ShapeEvent,
        seq: Serial,
    ) {
        TouchTarget::shape(&self.0, seat, data, event, seq);
    }

    fn orientation(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &OrientationEvent,
        seq: Serial,
    ) {
        TouchTarget::orientation(&self.0, seat, data, event, seq);
    }
}
