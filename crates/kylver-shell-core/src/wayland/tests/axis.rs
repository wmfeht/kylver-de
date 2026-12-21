// SPDX-License-Identifier: MIT

use rune::{GesturePhase, Mods};
use wayland_client::protocol::wl_pointer::{self, Axis, AxisSource};
use wayland_client::protocol::wl_seat;
use wayland_client::{Proxy, WEnum};

use super::harness::DispatchHarness;
use crate::wayland::{PointerAxisState, WHEEL_DETENT_POINTS, WaylandEvent};

#[test]
fn discrete_wheel_v120_scales_to_full_detent_without_double_counting_axis() {
    let mut axis = PointerAxisState::new();
    let plain = Mods::default();

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, 120);
    axis.on_axis(Axis::VerticalScroll, 15.0);
    let down = axis.flush(100.0, 200.0, plain, true).expect("down wheel");
    assert_eq!(down.x, 100.0);
    assert_eq!(down.y, 200.0);
    assert_eq!(down.dx, 0.0);
    assert_eq!(down.dy, -WHEEL_DETENT_POINTS);
    assert_eq!(down.ticks, Some(-1.0));
    assert_eq!(down.ticks_x, Some(0.0));
    assert!(!down.precise);
    assert!(down.notch);
    assert_eq!(down.phase, GesturePhase::Moved);

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, -120);
    axis.on_axis(Axis::VerticalScroll, -15.0);
    let up = axis.flush(100.0, 200.0, plain, true).expect("up wheel");
    assert_eq!(up.dy, WHEEL_DETENT_POINTS);
    assert_eq!(up.ticks, Some(1.0));
    assert!(up.notch);

    // Compositor scroll_factor = 2.0 doubles v120 to 240; must not double-scale.
    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, 240);
    axis.on_axis(Axis::VerticalScroll, 30.0);
    let fast = axis.flush(10.0, 20.0, plain, true).expect("scaled wheel");
    assert_eq!(fast.dy, -2.0 * WHEEL_DETENT_POINTS);
    assert_eq!(fast.ticks, Some(-2.0));
    assert!(fast.notch);

    // Horizontal tilt / wheel.
    axis.on_axis_source(AxisSource::WheelTilt);
    axis.on_axis_value120(Axis::HorizontalScroll, -120);
    axis.on_axis(Axis::HorizontalScroll, -15.0);
    let horiz = axis.flush(10.0, 20.0, plain, true).expect("horiz wheel");
    assert_eq!(horiz.dx, WHEEL_DETENT_POINTS);
    assert_eq!(horiz.dy, 0.0);
    assert_eq!(horiz.ticks_x, Some(1.0));
    assert_eq!(horiz.ticks, Some(0.0));
    assert!(horiz.notch);
}

#[test]
fn hires_fractional_v120_scales_proportionally_and_accumulates_within_frame() {
    let mut axis = PointerAxisState::new();
    let plain = Mods::default();

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, 30);
    axis.on_axis(Axis::VerticalScroll, 3.75);
    let quarter = axis.flush(50.0, 60.0, plain, true).expect("quarter step");
    assert_eq!(quarter.dy, -(WHEEL_DETENT_POINTS * 0.25));
    assert_eq!(quarter.ticks, Some(-0.25));
    assert!(!quarter.precise);
    assert!(!quarter.notch);

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, -30);
    axis.on_axis(Axis::VerticalScroll, -3.75);
    let up_quarter = axis.flush(50.0, 60.0, plain, true).expect("up quarter");
    assert_eq!(up_quarter.dy, WHEEL_DETENT_POINTS * 0.25);
    assert_eq!(up_quarter.ticks, Some(0.25));
    assert!(!up_quarter.notch);

    // Two 60-unit events within one frame sum to one full detent.
    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, 60);
    axis.on_axis_value120(Axis::VerticalScroll, 60);
    let merged = axis.flush(50.0, 60.0, plain, true).expect("merged frame");
    assert_eq!(merged.dy, -WHEEL_DETENT_POINTS);
    assert_eq!(merged.ticks, Some(-1.0));
    assert!(merged.notch);

    // Flushing again with no new events returns None.
    assert!(axis.flush(50.0, 60.0, plain, true).is_none());
}

#[test]
fn axis_discrete_and_wheel_angle_fallbacks_preserve_detent_distance() {
    let mut axis = PointerAxisState::new();
    let plain = Mods::default();

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_discrete(Axis::VerticalScroll, 1);
    axis.on_axis(Axis::VerticalScroll, 15.0);
    let discrete = axis.flush(0.0, 0.0, plain, true).expect("discrete wheel");
    assert_eq!(discrete.dy, -WHEEL_DETENT_POINTS);
    assert_eq!(discrete.ticks, Some(-1.0));
    assert!(!discrete.precise);
    assert!(discrete.notch);

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis(Axis::VerticalScroll, 15.0);
    let angle = axis.flush(0.0, 0.0, plain, true).expect("angle fallback");
    assert_eq!(angle.dy, -WHEEL_DETENT_POINTS);
    assert_eq!(angle.ticks, Some(-1.0));
    assert!(!angle.precise);
    assert!(angle.notch);
}

#[test]
fn continuous_touchpad_preserves_1_to_1_pixels_and_gesture_phases() {
    let mut axis = PointerAxisState::new();
    let plain = Mods::default();

    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis(Axis::VerticalScroll, 8.5);
    let began = axis.flush(20.0, 30.0, plain, true).expect("finger began");
    assert_eq!(began.dx, 0.0);
    assert_eq!(began.dy, -8.5);
    assert!(began.precise);
    assert!(!began.notch);
    assert_eq!(began.ticks, None);
    assert_eq!(began.phase, GesturePhase::Began);

    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis(Axis::VerticalScroll, 12.0);
    let moved = axis.flush(20.0, 30.0, plain, true).expect("finger moved");
    assert_eq!(moved.dy, -12.0);
    assert!(moved.precise);
    assert_eq!(moved.phase, GesturePhase::Moved);

    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis_stop(Axis::VerticalScroll);
    let ended = axis.flush(20.0, 30.0, plain, true).expect("finger ended");
    assert_eq!(ended.dx, 0.0);
    assert_eq!(ended.dy, 0.0);
    assert!(ended.precise);
    assert_eq!(ended.phase, GesturePhase::Ended);

    // Redundant stop while idle emits nothing.
    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis_stop(Axis::VerticalScroll);
    assert!(axis.flush(20.0, 30.0, plain, true).is_none());

    // Continuous source (TrackPoint / nested pixel delta) stays 1:1 logical pixels.
    axis.on_axis_source(AxisSource::Continuous);
    axis.on_axis(Axis::HorizontalScroll, -6.0);
    let cont = axis.flush(20.0, 30.0, plain, true).expect("continuous");
    assert_eq!(cont.dx, 6.0);
    assert_eq!(cont.dy, 0.0);
    assert!(cont.precise);
    assert_eq!(cont.phase, GesturePhase::Began);
}

#[test]
fn shift_routes_wheel_horizontally_and_reset_clears_pending_and_gesture() {
    let mut axis = PointerAxisState::new();
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };

    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, 120);
    let shifted = axis.flush(0.0, 0.0, shift, true).expect("shift wheel");
    assert_eq!(shifted.dx, -WHEEL_DETENT_POINTS);
    assert_eq!(shifted.dy, 0.0);
    assert_eq!(shifted.ticks, Some(-1.0));
    assert_eq!(shifted.unrouted_dy, Some(-WHEEL_DETENT_POINTS));

    // Phased finger scroll keeps its vertical axis under Shift.
    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis(Axis::VerticalScroll, 10.0);
    let finger = axis.flush(0.0, 0.0, shift, true).expect("shift finger");
    assert_eq!(finger.dx, 0.0);
    assert_eq!(finger.dy, -10.0);
    assert_eq!(finger.unrouted_dy, None);
    assert_eq!(finger.phase, GesturePhase::Began);

    // Non-finite wire values are sanitized to zero and ignored.
    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis(Axis::VerticalScroll, f64::NAN);
    assert!(axis.flush(0.0, 0.0, Mods::default(), true).is_none());

    // Pending event + active gesture are both cleared by reset().
    axis.on_axis_source(AxisSource::Wheel);
    axis.on_axis_value120(Axis::VerticalScroll, 120);
    axis.reset();
    assert!(axis.flush(0.0, 0.0, Mods::default(), true).is_none());

    axis.on_axis_source(AxisSource::Finger);
    axis.on_axis(Axis::VerticalScroll, 5.0);
    let restarted = axis
        .flush(0.0, 0.0, Mods::default(), true)
        .expect("restarted finger");
    assert_eq!(restarted.phase, GesturePhase::Began);
}

#[test]
fn wayland_shell_state_dispatches_pointer_axis_v120_and_clears_on_leave() {
    let mut h = DispatchHarness::new();
    h.global(1, "wl_compositor", 5);
    h.global(2, "wl_seat", 9);
    let seat = h.state.seat.clone().expect("seat");
    h.dispatch(
        &seat,
        wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(wl_seat::Capability::Pointer),
        },
    );
    let surface = h.surface();
    let surface_id = surface.id();
    let pointer = h.state.pointer.clone().expect("pointer");

    h.dispatch(
        &pointer,
        wl_pointer::Event::Enter {
            serial: 1,
            surface: surface.clone(),
            surface_x: 40.0,
            surface_y: 80.0,
        },
    );
    let _ = h.state.drain_events();

    h.dispatch(
        &pointer,
        wl_pointer::Event::AxisSource {
            axis_source: WEnum::Value(AxisSource::Wheel),
        },
    );
    h.dispatch(
        &pointer,
        wl_pointer::Event::AxisValue120 {
            axis: WEnum::Value(Axis::VerticalScroll),
            value120: 120,
        },
    );
    h.dispatch(
        &pointer,
        wl_pointer::Event::Axis {
            time: 10,
            axis: WEnum::Value(Axis::VerticalScroll),
            value: 15.0,
        },
    );
    h.dispatch(&pointer, wl_pointer::Event::Frame);

    let events = h.state.drain_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        WaylandEvent::PointerScroll {
            surface_id: sid,
            event,
        } => {
            assert_eq!(*sid, surface_id);
            assert_eq!(event.x, 40.0);
            assert_eq!(event.y, 80.0);
            assert_eq!(event.dy, -WHEEL_DETENT_POINTS);
            assert_eq!(event.ticks, Some(-1.0));
            assert!(event.notch);
            assert!(!event.precise);
        }
        other => panic!("expected PointerScroll, got {other:?}"),
    }

    // Leave mid-frame drops pending axis data.
    h.dispatch(
        &pointer,
        wl_pointer::Event::AxisValue120 {
            axis: WEnum::Value(Axis::VerticalScroll),
            value120: 120,
        },
    );
    h.dispatch(&pointer, wl_pointer::Event::Leave { serial: 2, surface });
    h.dispatch(&pointer, wl_pointer::Event::Frame);
    let leave_events = h.state.drain_events();
    assert_eq!(leave_events.len(), 1);
    assert!(matches!(leave_events[0], WaylandEvent::PointerLeave { .. }));
}
