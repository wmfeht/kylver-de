//! Unified seat focus target covering native Wayland surfaces ([`WlSurface`], `xdg_popup`s) and
//! XWayland windows ([`X11Surface`]) so X11 clients properly receive X11 `SetInputFocus` and
//! `WM_TAKE_FOCUS` alongside Wayland `wl_keyboard::enter`.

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
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Serial},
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

impl KeyboardTarget<KylverState> for FocusTarget {
    fn enter(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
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
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                KeyboardTarget::key(s, seat, data, key, state, serial, time);
            }
            Self::X11(x) => KeyboardTarget::key(x, seat, data, key, state, serial, time),
        }
    }

    fn modifiers(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                KeyboardTarget::modifiers(s, seat, data, modifiers, serial);
            }
            Self::X11(x) => KeyboardTarget::modifiers(x, seat, data, modifiers, serial),
        }
    }
}

impl PointerTarget<KylverState> for FocusTarget {
    fn enter(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &MotionEvent) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::enter(s, seat, data, event);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.location = (event.location.x * sx, event.location.y * sy).into();
                    PointerTarget::enter(x, seat, data, &scaled);
                } else {
                    PointerTarget::enter(x, seat, data, event);
                }
            }
        }
    }

    fn motion(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &MotionEvent) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::motion(s, seat, data, event);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.location = (event.location.x * sx, event.location.y * sy).into();
                    PointerTarget::motion(x, seat, data, &scaled);
                } else {
                    PointerTarget::motion(x, seat, data, event);
                }
            }
        }
    }

    fn relative_motion(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &RelativeMotionEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::relative_motion(s, seat, data, event);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.delta = (event.delta.x * sx, event.delta.y * sy).into();
                    scaled.delta_unaccel =
                        (event.delta_unaccel.x * sx, event.delta_unaccel.y * sy).into();
                    PointerTarget::relative_motion(x, seat, data, &scaled);
                } else {
                    PointerTarget::relative_motion(x, seat, data, event);
                }
            }
        }
    }

    fn button(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &ButtonEvent) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::button(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::button(x, seat, data, event),
        }
    }

    fn axis(&self, seat: &Seat<KylverState>, data: &mut KylverState, mut frame: AxisFrame) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::axis(s, seat, data, frame);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    frame.axis.0 *= sx;
                    frame.axis.1 *= sy;
                }
                PointerTarget::axis(x, seat, data, frame);
            }
        }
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
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_swipe_begin(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::gesture_swipe_begin(x, seat, data, event),
        }
    }

    fn gesture_swipe_update(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeUpdateEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_swipe_update(s, seat, data, event);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.delta = (event.delta.x * sx, event.delta.y * sy).into();
                    PointerTarget::gesture_swipe_update(x, seat, data, &scaled);
                } else {
                    PointerTarget::gesture_swipe_update(x, seat, data, event);
                }
            }
        }
    }

    fn gesture_swipe_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureSwipeEndEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_swipe_end(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::gesture_swipe_end(x, seat, data, event),
        }
    }

    fn gesture_pinch_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchBeginEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_pinch_begin(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::gesture_pinch_begin(x, seat, data, event),
        }
    }

    fn gesture_pinch_update(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchUpdateEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_pinch_update(s, seat, data, event);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.delta = (event.delta.x * sx, event.delta.y * sy).into();
                    PointerTarget::gesture_pinch_update(x, seat, data, &scaled);
                } else {
                    PointerTarget::gesture_pinch_update(x, seat, data, event);
                }
            }
        }
    }

    fn gesture_pinch_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GesturePinchEndEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_pinch_end(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::gesture_pinch_end(x, seat, data, event),
        }
    }

    fn gesture_hold_begin(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureHoldBeginEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_hold_begin(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::gesture_hold_begin(x, seat, data, event),
        }
    }

    fn gesture_hold_end(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &GestureHoldEndEvent,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::gesture_hold_end(s, seat, data, event);
            }
            Self::X11(x) => PointerTarget::gesture_hold_end(x, seat, data, event),
        }
    }

    fn leave(&self, seat: &Seat<KylverState>, data: &mut KylverState, serial: Serial, time: u32) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                PointerTarget::leave(s, seat, data, serial, time);
            }
            Self::X11(x) => PointerTarget::leave(x, seat, data, serial, time),
        }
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
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::down(s, seat, data, event, seq);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.location = (event.location.x * sx, event.location.y * sy).into();
                    TouchTarget::down(x, seat, data, &scaled, seq);
                } else {
                    TouchTarget::down(x, seat, data, event, seq);
                }
            }
        }
    }

    fn up(&self, seat: &Seat<KylverState>, data: &mut KylverState, event: &UpEvent, seq: Serial) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::up(s, seat, data, event, seq);
            }
            Self::X11(x) => TouchTarget::up(x, seat, data, event, seq),
        }
    }

    fn motion(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &TouchMotionEvent,
        seq: Serial,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::motion(s, seat, data, event, seq);
            }
            Self::X11(x) => {
                if let Some((sx, sy)) = data.xwayland_pointer_scale_for_x11(x) {
                    let mut scaled = event.clone();
                    scaled.location = (event.location.x * sx, event.location.y * sy).into();
                    TouchTarget::motion(x, seat, data, &scaled, seq);
                } else {
                    TouchTarget::motion(x, seat, data, event, seq);
                }
            }
        }
    }

    fn frame(&self, seat: &Seat<KylverState>, data: &mut KylverState, seq: Serial) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::frame(s, seat, data, seq);
            }
            Self::X11(x) => TouchTarget::frame(x, seat, data, seq),
        }
    }

    fn cancel(&self, seat: &Seat<KylverState>, data: &mut KylverState, seq: Serial) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::cancel(s, seat, data, seq);
            }
            Self::X11(x) => TouchTarget::cancel(x, seat, data, seq),
        }
    }

    fn shape(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &ShapeEvent,
        seq: Serial,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::shape(s, seat, data, event, seq);
            }
            Self::X11(x) => TouchTarget::shape(x, seat, data, event, seq),
        }
    }

    fn orientation(
        &self,
        seat: &Seat<KylverState>,
        data: &mut KylverState,
        event: &OrientationEvent,
        seq: Serial,
    ) {
        match self {
            Self::Wayland(s) | Self::ShellPanel(s) | Self::LockSurface(s) => {
                TouchTarget::orientation(s, seat, data, event, seq);
            }
            Self::X11(x) => TouchTarget::orientation(x, seat, data, event, seq),
        }
    }
}
