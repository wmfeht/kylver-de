// SPDX-License-Identifier: MIT

//! Unified seat focus target covering native Wayland surfaces ([`WlSurface`], `xdg_popup`s) and
//! XWayland windows ([`X11Surface`]) so X11 clients properly receive X11 `SetInputFocus` and
//! `WM_TAKE_FOCUS` alongside Wayland `wl_keyboard::enter`.

use std::borrow::Cow;

use smithay::{
    backend::input::{KeyState, Keycode},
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
    reexports::wayland_server::{
        Resource,
        backend::{ClientId, ObjectId},
        protocol::{wl_keyboard::KeyState as WlKeyState, wl_surface::WlSurface},
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER, Serial},
    wayland::seat::WaylandFocus,
    xwayland::X11Surface,
};

use crate::state::KylverState;

/// Unified keyboard, pointer, and touch focus target for native Wayland windows, privileged
/// out-of-process `kylver-shell` panels, `ext-session-lock-v1` lock surfaces, and XWayland
/// surfaces.
///
/// Delegating [`KeyboardTarget`] directly to [`X11Surface`] is required so Smithay sends X11
/// `SetInputFocus` and ICCCM `WM_TAKE_FOCUS` when focusing Steam, Proton, or legacy X11 games.
#[derive(Debug, Clone, PartialEq)]
pub enum FocusTarget {
    /// Native Wayland `wl_surface` (toplevels, popups, subsurfaces).
    Wayland(WlSurface),
    /// Privileged out-of-process `kylver-shell` panel `wl_surface`.
    ShellPanel(WlSurface),
    /// Active `ext-session-lock-v1` lock screen `wl_surface` (exclusive input target while locked).
    LockSurface(WlSurface),
    /// XWayland `X11Surface` (managed X11 windows and override-redirect windows).
    X11(X11Surface),
}

impl From<WlSurface> for FocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self::Wayland(surface)
    }
}

impl From<PopupKind> for FocusTarget {
    fn from(popup: PopupKind) -> Self {
        Self::Wayland(popup.wl_surface().clone())
    }
}

impl From<X11Surface> for FocusTarget {
    fn from(surface: X11Surface) -> Self {
        Self::X11(surface)
    }
}

impl IsAlive for FocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => s.alive(),
            Self::X11(x) => x.alive(),
        }
    }
}

impl WaylandFocus for FocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => Some(Cow::Borrowed(s)),
            Self::X11(x) => x.wl_surface().map(Cow::Owned),
        }
    }

    fn same_client_as(&self, object_id: &ObjectId) -> bool {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                s.same_client_as(object_id)
            }
            Self::X11(x) => x.wl_surface().is_some_and(|s| s.same_client_as(object_id)),
        }
    }
}

struct SeatInput<'a> {
    target: &'a FocusTarget,
    seat: &'a Seat<KylverState>,
    data: &'a mut KylverState,
}

impl SeatInput<'_> {
    // Smithay targets are not object-safe. Dispatch on the original surface so X11
    // retains its focus handling and synchronization with the paired wl_surface.
    fn send<E>(
        self,
        event: E,
        native: impl FnOnce(&WlSurface, &Seat<KylverState>, &mut KylverState, E),
        x11: impl FnOnce(&X11Surface, &Seat<KylverState>, &mut KylverState, E),
    ) {
        match self.target {
            FocusTarget::Wayland(s) | FocusTarget::ShellPanel(s) | FocusTarget::LockSurface(s) => {
                native(s, self.seat, self.data, event);
            }
            FocusTarget::X11(x) => x11(x, self.seat, self.data, event),
        }
    }

    fn send_sequenced<E>(
        self,
        (event, serial): (E, Serial),
        native: impl FnOnce(&WlSurface, &Seat<KylverState>, &mut KylverState, E, Serial),
        x11: impl FnOnce(&X11Surface, &Seat<KylverState>, &mut KylverState, E, Serial),
    ) {
        self.send(
            event,
            |s, seat, data, e| native(s, seat, data, e, serial),
            |x, seat, data, e| x11(x, seat, data, e, serial),
        );
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SynthesizedKey {
    pub(crate) keycode: Keycode,
    pub(crate) synth_mods: ModifiersState,
    pub(crate) restore_mods: ModifiersState,
    pub(crate) time: u32,
}

impl FocusTarget {
    pub(crate) fn send_synthesized_copy_paste(
        &self,
        seat: &Seat<KylverState>,
        state: &mut KylverState,
        key: SynthesizedKey,
    ) -> Option<(Serial, ClientId)> {
        let surface = self.wl_surface()?;
        let client = surface.client()?;
        let kbds: Vec<_> = state.keyboard.client_keyboards(&client).collect();
        if kbds.is_empty() {
            return None;
        }
        let evdev = key.keycode.raw().saturating_sub(8);
        KeyboardTarget::modifiers(
            self,
            seat,
            state,
            key.synth_mods,
            SERIAL_COUNTER.next_serial(),
        );
        let press_serial = SERIAL_COUNTER.next_serial();
        for kbd in &kbds {
            kbd.key(press_serial.into(), key.time, evdev, WlKeyState::Pressed);
        }
        let release_serial = SERIAL_COUNTER.next_serial();
        for kbd in &kbds {
            kbd.key(release_serial.into(), key.time, evdev, WlKeyState::Released);
        }
        KeyboardTarget::modifiers(
            self,
            seat,
            state,
            key.restore_mods,
            SERIAL_COUNTER.next_serial(),
        );
        Some((press_serial, client.id()))
    }

    fn input<'a>(
        &'a self,
        seat: &'a Seat<KylverState>,
        data: &'a mut KylverState,
    ) -> SeatInput<'a> {
        SeatInput {
            target: self,
            seat,
            data,
        }
    }

    fn pointer_scale(&self, data: &KylverState) -> Option<(f64, f64)> {
        match self {
            Self::X11(x) => data.xwayland_pointer_scale_for_x11(x),
            _ => None,
        }
    }

    fn scaled_event<'a, E: Clone>(
        &self,
        data: &KylverState,
        event: &'a E,
        scale: impl FnOnce(&mut E, (f64, f64)),
    ) -> Cow<'a, E> {
        let mut event = Cow::Borrowed(event);
        if let Some(factors) = self.pointer_scale(data) {
            scale(event.to_mut(), factors);
        }
        event
    }

    fn adjusted_location(
        &self,
        data: &KylverState,
        base: Point<f64, Logical>,
        override_pos: Option<Point<f64, Logical>>,
    ) -> Point<f64, Logical> {
        let mut loc = override_pos
            .and_then(|pos| data.transformed_surface_local_for_target(self, pos))
            .unwrap_or(base);
        if let Some((sx, sy)) = self.pointer_scale(data) {
            loc = (loc.x * sx, loc.y * sy).into();
        }
        loc
    }

    fn pointer_motion<'a>(
        &self,
        data: &KylverState,
        event: &'a MotionEvent,
    ) -> Cow<'a, MotionEvent> {
        let loc = self.adjusted_location(data, event.location, Some(data.pointer_location));
        if loc == event.location {
            Cow::Borrowed(event)
        } else {
            let mut owned = event.clone();
            owned.location = loc;
            Cow::Owned(owned)
        }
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
        data.ime.client_keys.reset(&keys);
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) => {
                KeyboardTarget::enter(s, seat, data, keys, serial);
            }
            Self::LockSurface(s) => {
                // Deliver `wl_keyboard::enter` directly to the lock client without delegating to
                // `<WlSurface as KeyboardTarget>::enter`, which unconditionally binds
                // `zwp_text_input_v3` focus and emits `zwp_text_input_v3::enter`.
                if let Some(keyboard) = seat.get_keyboard()
                    && let Some(client) = s.client()
                {
                    let pressed: Vec<u8> = keys
                        .iter()
                        .flat_map(|h| h.raw_code().raw().saturating_sub(8).to_ne_bytes())
                        .collect();
                    for kbd in keyboard.client_keyboards(&client) {
                        kbd.enter(serial.into(), s, pressed.clone());
                    }
                }
            }
            Self::X11(x) => KeyboardTarget::enter(x, seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<KylverState>, data: &mut KylverState, serial: Serial) {
        data.ime.client_keys.reset(&[]);
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) => {
                KeyboardTarget::leave(s, seat, data, serial);
            }
            Self::LockSurface(s) => {
                // Deliver `wl_keyboard::leave` directly without touching `zwp_text_input_v3` or
                // `zwp_input_method_v2`.
                if let Some(keyboard) = seat.get_keyboard()
                    && let Some(client) = s.client()
                {
                    for kbd in keyboard.client_keyboards(&client) {
                        kbd.leave(serial.into(), s);
                    }
                }
            }
            Self::X11(x) => KeyboardTarget::leave(x, seat, data, serial),
        }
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
        data.ime.client_keys.record(key.raw_code(), state);
        self.input(seat, data).send(
            key,
            |s, seat, data, key| KeyboardTarget::key(s, seat, data, key, state, serial, time),
            |x, seat, data, key| KeyboardTarget::key(x, seat, data, key, state, serial, time),
        );
    }

    fn modifiers(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        self.input(seat, data).send_sequenced(
            (modifiers, serial),
            KeyboardTarget::modifiers,
            KeyboardTarget::modifiers,
        );
    }
}

impl PointerTarget<KylverState> for FocusTarget {
    fn enter(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &MotionEvent) {
        let event = self.pointer_motion(data, event);
        self.input(seat, data)
            .send(event.as_ref(), PointerTarget::enter, PointerTarget::enter);
    }

    fn motion(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &MotionEvent) {
        let event = self.pointer_motion(data, event);
        self.input(seat, data)
            .send(event.as_ref(), PointerTarget::motion, PointerTarget::motion);
    }

    fn relative_motion(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &RelativeMotionEvent,
    ) {
        let event = self.scaled_event(data, event, |e, (sx, sy)| {
            e.delta = (e.delta.x * sx, e.delta.y * sy).into();
            e.delta_unaccel = (e.delta_unaccel.x * sx, e.delta_unaccel.y * sy).into();
        });
        self.input(seat, data).send(
            event.as_ref(),
            PointerTarget::relative_motion,
            PointerTarget::relative_motion,
        );
    }

    fn button(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &ButtonEvent) {
        self.input(seat, data)
            .send(event, PointerTarget::button, PointerTarget::button);
    }

    fn axis(&self, seat: &Seat<KylverState>, data: &mut KylverState, mut frame: AxisFrame) {
        if let Some((sx, sy)) = self.pointer_scale(data) {
            frame.axis.0 *= sx;
            frame.axis.1 *= sy;
        }
        self.input(seat, data)
            .send(frame, PointerTarget::axis, PointerTarget::axis);
    }

    fn frame(&self, seat: &Seat<KylverState>, data: &mut KylverState) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::frame(s, seat, data);
            }
            Self::X11(x) => PointerTarget::frame(x, seat, data),
        }
    }

    fn gesture_swipe_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeBeginEvent,
    ) {
        self.input(seat, data).send(
            event,
            PointerTarget::gesture_swipe_begin,
            PointerTarget::gesture_swipe_begin,
        );
    }

    fn gesture_swipe_update(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeUpdateEvent,
    ) {
        let event = self.scaled_event(data, event, |e, (sx, sy)| {
            e.delta = (e.delta.x * sx, e.delta.y * sy).into();
        });
        self.input(seat, data).send(
            event.as_ref(),
            PointerTarget::gesture_swipe_update,
            PointerTarget::gesture_swipe_update,
        );
    }

    fn gesture_swipe_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeEndEvent,
    ) {
        self.input(seat, data).send(
            event,
            PointerTarget::gesture_swipe_end,
            PointerTarget::gesture_swipe_end,
        );
    }

    fn gesture_pinch_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchBeginEvent,
    ) {
        self.input(seat, data).send(
            event,
            PointerTarget::gesture_pinch_begin,
            PointerTarget::gesture_pinch_begin,
        );
    }

    fn gesture_pinch_update(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchUpdateEvent,
    ) {
        let event = self.scaled_event(data, event, |e, (sx, sy)| {
            e.delta = (e.delta.x * sx, e.delta.y * sy).into();
        });
        self.input(seat, data).send(
            event.as_ref(),
            PointerTarget::gesture_pinch_update,
            PointerTarget::gesture_pinch_update,
        );
    }

    fn gesture_pinch_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchEndEvent,
    ) {
        self.input(seat, data).send(
            event,
            PointerTarget::gesture_pinch_end,
            PointerTarget::gesture_pinch_end,
        );
    }

    fn gesture_hold_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureHoldBeginEvent,
    ) {
        self.input(seat, data).send(
            event,
            PointerTarget::gesture_hold_begin,
            PointerTarget::gesture_hold_begin,
        );
    }

    fn gesture_hold_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureHoldEndEvent,
    ) {
        self.input(seat, data).send(
            event,
            PointerTarget::gesture_hold_end,
            PointerTarget::gesture_hold_end,
        );
    }

    fn leave(&self, seat: &Seat<KylverState>, data: &mut KylverState, serial: Serial, time: u32) {
        self.input(seat, data).send(
            serial,
            |s, seat, data, serial| PointerTarget::leave(s, seat, data, serial, time),
            |x, seat, data, serial| PointerTarget::leave(x, seat, data, serial, time),
        );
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
        let loc = self.adjusted_location(
            data,
            event.location,
            data.touch_location_for_slot(event.slot),
        );
        let mut owned;
        let ev = if loc == event.location {
            event
        } else {
            owned = event.clone();
            owned.location = loc;
            &owned
        };
        self.input(seat, data)
            .send_sequenced((ev, seq), TouchTarget::down, TouchTarget::down);
    }

    fn up(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &UpEvent, seq: Serial) {
        self.input(seat, data)
            .send_sequenced((event, seq), TouchTarget::up, TouchTarget::up);
    }

    fn motion(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &TouchMotionEvent,
        seq: Serial,
    ) {
        let loc = self.adjusted_location(
            data,
            event.location,
            data.touch_location_for_slot(event.slot),
        );
        let mut owned;
        let ev = if loc == event.location {
            event
        } else {
            owned = event.clone();
            owned.location = loc;
            &owned
        };
        self.input(seat, data)
            .send_sequenced((ev, seq), TouchTarget::motion, TouchTarget::motion);
    }

    fn frame(&self, seat: &Seat<KylverState>, data: &mut KylverState, seq: Serial) {
        self.input(seat, data)
            .send(seq, TouchTarget::frame, TouchTarget::frame);
    }

    fn cancel(&self, seat: &Seat<KylverState>, data: &mut KylverState, seq: Serial) {
        self.input(seat, data)
            .send(seq, TouchTarget::cancel, TouchTarget::cancel);
    }

    fn shape(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &ShapeEvent,
        seq: Serial,
    ) {
        self.input(seat, data)
            .send_sequenced((event, seq), TouchTarget::shape, TouchTarget::shape);
    }

    fn orientation(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &OrientationEvent,
        seq: Serial,
    ) {
        self.input(seat, data).send_sequenced(
            (event, seq),
            TouchTarget::orientation,
            TouchTarget::orientation,
        );
    }
}
