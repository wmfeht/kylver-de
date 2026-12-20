// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn dispatch_two_contacts(
    h: &mut DispatchHarness,
    touch: &wl_touch::WlTouch,
    surf_a: wl_surface::WlSurface,
    surf_b: wl_surface::WlSurface,
) {
    h.dispatch(
        touch,
        wl_touch::Event::Down {
            serial: 1,
            time: 100,
            surface: surf_a,
            id: 0,
            x: 20.0,
            y: 30.0,
        },
    );
    h.dispatch(
        touch,
        wl_touch::Event::Down {
            serial: 2,
            time: 110,
            surface: surf_b,
            id: 1,
            x: 80.0,
            y: 90.0,
        },
    );
    h.dispatch(
        touch,
        wl_touch::Event::Motion {
            time: 120,
            id: 0,
            x: 25.0,
            y: 45.0,
        },
    );
    h.dispatch(
        touch,
        wl_touch::Event::Up {
            serial: 3,
            time: 140,
            id: 0,
        },
    );
    h.dispatch(touch, wl_touch::Event::Cancel);
}

pub(super) fn assert_touch_starts(events: &[WaylandEvent], id_a: &ObjectId, id_b: &ObjectId) {
    assert!(matches!(
        &events[0],
        WaylandEvent::Touch {
            surface_id,
            id: 0,
            phase: TouchPhase::Started,
            x,
            y,
            time_ms: 100,
        } if surface_id == id_a && (*x - 20.0).abs() < 0.01 && (*y - 30.0).abs() < 0.01
    ));
    assert!(matches!(
        &events[1],
        WaylandEvent::Touch {
            surface_id,
            id: 1,
            phase: TouchPhase::Started,
            ..
        } if surface_id == id_b
    ));
}

pub(super) fn assert_touch_finishes(events: &[WaylandEvent], id_a: &ObjectId, id_b: &ObjectId) {
    assert!(matches!(
        &events[2],
        WaylandEvent::Touch {
            surface_id,
            id: 0,
            phase: TouchPhase::Moved,
            x,
            y,
            time_ms: 120,
        } if surface_id == id_a && (*x - 25.0).abs() < 0.01 && (*y - 45.0).abs() < 0.01
    ));
    assert!(matches!(
        &events[3],
        WaylandEvent::Touch {
            surface_id,
            id: 0,
            phase: TouchPhase::Ended,
            x,
            y,
            time_ms: 140,
        } if surface_id == id_a && (*x - 25.0).abs() < 0.01 && (*y - 45.0).abs() < 0.01
    ));
    assert!(matches!(
        &events[4],
        WaylandEvent::Touch {
            surface_id,
            id: 1,
            phase: TouchPhase::Cancelled,
            ..
        } if surface_id == id_b
    ));
}
