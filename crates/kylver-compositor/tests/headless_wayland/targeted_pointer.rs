// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::automation::command::{Event, ScrollPx};
use wl_pointer::{
    Axis::{HorizontalScroll, VerticalScroll},
    ButtonState::{Pressed, Released},
};

#[path = "scaled_pointer.rs"]
mod scaled_pointer;

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;

struct Target<'a> {
    handle: &'a HeadlessHandle,
    window: WindowId,
    revision: u64,
    frame: u64,
}

impl Target<'_> {
    fn send(&self, event: Event, dry_run: bool) -> Option<bool> {
        self.handle
            .send_window_pointer(self.window, self.revision, dry_run, self.frame, event)
            .expect("send pointer gesture")
    }

    fn refresh(&mut self) {
        self.revision = self
            .handle
            .compositor_snapshot()
            .expect("scene")
            .structural_revision;
        self.frame = self
            .handle
            .sample_window(self.window)
            .expect("sample")
            .expect("frame");
    }
}

fn mapped(run: impl FnOnce(Target<'_>, &mut Session, &ManagedTestWindow)) {
    let harness = TestHarness::start_virtual(Size::new(1000, 600));
    let handle = &harness.handle;
    let mut session = harness.connect();
    session.bind_pointer("bind pointer");
    let win = session.map(1);
    session.sync("map");
    handle.advance_animations(1500).expect("settle");
    session.sync("settled");
    session.state.last_pointer_local = None;
    session.state.pointer_motion_count = 0;
    let window = handle.window_poses().expect("poses")[0].id;
    let mut target = Target {
        handle,
        window,
        revision: 0,
        frame: 0,
    };
    target.refresh();
    run(target, &mut session, &win);
    win.destroy();
    session.try_roundtrip();
    harness.handle.stop().expect("clean shutdown");
}

fn scroll(steps: [i32; 2]) -> Event {
    Event::ScrollPx {
        scroll_px: ScrollPx {
            point: [2, 2],
            steps,
        },
    }
}

fn drag() -> Event {
    Event::DragPx {
        drag_px: [[1, 2], [3, 2]],
    }
}

fn assert_untouched(session: &mut Session) {
    session.sync("observe pointer");
    assert_eq!(session.state.pointer_motion_count, 0);
    assert!(session.state.last_pointer_local.is_none());
    assert!(session.state.pointer_buttons.is_empty());
    assert!(session.state.pointer_axis_events.is_empty());
}

#[test]
fn delivers_buttons_hover_and_discrete_wheel_to_the_client() {
    mapped(|target, session, win| {
        let hover = Event::HoverPx { hover_px: [1, 2] };
        let secondary = Event::SecondaryClickPx {
            secondary_click_px: [2, 2],
        };
        let double = Event::DoubleClickPx {
            double_click_px: [3, 2],
        };
        for event in [
            hover.clone(),
            secondary.clone(),
            double.clone(),
            scroll([-2, 3]),
            drag(),
        ] {
            assert_eq!(target.send(event, true), Some(true));
        }
        assert_untouched(session);
        assert_eq!(target.send(hover, false), Some(true));
        session.sync("hover");
        assert_eq!(
            session.state.pointer_entered_surface,
            Some(win.surface.id())
        );
        assert_eq!(session.state.last_pointer_local, Some((1.5, 2.5)));
        assert!(session.state.pointer_buttons.is_empty());

        assert_eq!(target.send(secondary, false), Some(true));
        assert_eq!(target.send(double, false), Some(true));
        assert_eq!(target.send(scroll([-2, 3]), false), Some(true));
        session.sync("buttons and scroll");
        assert_eq!(
            session.state.pointer_buttons,
            [
                (RIGHT, Pressed),
                (RIGHT, Released),
                (LEFT, Pressed),
                (LEFT, Released),
                (LEFT, Pressed),
                (LEFT, Released),
            ]
        );
        assert_eq!(
            session.state.pointer_steps,
            [(HorizontalScroll, -2), (VerticalScroll, 3)]
        );
        assert!(
            session
                .state
                .pointer_axis_events
                .contains(&(HorizontalScroll, -30.))
        );
        assert!(
            session
                .state
                .pointer_axis_events
                .contains(&(VerticalScroll, 45.))
        );
    });
}

#[test]
fn drag_moves_while_pressed_and_releases_before_next_click() {
    mapped(|target, session, _| {
        assert_eq!(target.send(drag(), false), Some(true));
        session.sync("drag");
        assert_eq!(session.state.pointer_press_local, Some((1.5, 2.5)));
        assert_eq!(session.state.last_pointer_local, Some((3.5, 2.5)));
        assert!(session.state.pointer_motion_count >= 2);
        assert_eq!(
            session.state.pointer_buttons,
            [(LEFT, Pressed), (LEFT, Released)]
        );
        assert_eq!(
            target
                .handle
                .click_window_pixel(target.window, target.revision, false, target.frame, [2, 2])
                .expect("legacy click"),
            Some(true)
        );
        session.sync("click");
        assert_eq!(session.state.pointer_buttons.len(), 4);
    });
}

#[test]
fn invalid_and_stale_commands_send_no_input() {
    mapped(|mut target, session, _| {
        for event in [
            Event::Down { down: LEFT },
            Event::ClickPx { click_px: [2, 2] },
            Event::HoverPx {
                hover_px: [u32::MAX, 1],
            },
            Event::DragPx {
                drag_px: [[2, 2], [2, 2]],
            },
            Event::DragPx {
                drag_px: [[2, 2], [4, 2]],
            },
            scroll([0, 0]),
            scroll([0, -11]),
            scroll([i32::MIN, 1]),
        ] {
            assert_eq!(target.send(event, false), Some(false));
        }
        target.revision += 1;
        assert_eq!(target.send(drag(), false), Some(false));
        target.revision -= 1;
        target.frame += 1;
        assert_eq!(target.send(drag(), false), None);
        assert_untouched(session);
    });
}

#[test]
fn drag_rejects_input_holes_and_crossing_a_child_surface_before_moving() {
    mapped(|mut target, session, win| {
        let compositor = session.state.compositor.clone().expect("compositor");
        let region = compositor.create_region(&session.qh, ());
        region.add(0, 0, 4, 4);
        region.subtract(2, 0, 1, 4);
        win.surface.set_input_region(Some(&region));
        win.surface.commit();
        session.sync("input hole");
        target.refresh();
        assert_eq!(target.send(drag(), false), Some(false));
        assert_untouched(session);

        let child = compositor.create_surface(&session.qh, ());
        let subsurface = session
            .state
            .subcompositor
            .as_ref()
            .expect("subcompositor")
            .get_subsurface(&child, &win.surface, &session.qh, ());
        let stripe = compositor.create_region(&session.qh, ());
        stripe.add(2, 0, 1, 4);
        child.set_input_region(Some(&stripe));
        child.attach(Some(&win.buffer), 0, 0);
        child.commit();
        win.surface.set_input_region(None);
        win.surface.commit();
        session.sync("child stripe");
        target.refresh();
        for x in 1..=3 {
            assert_eq!(
                target.send(Event::HoverPx { hover_px: [x, 2] }, true),
                Some(true)
            );
        }
        assert_eq!(target.send(drag(), false), Some(false));
        assert_untouched(session);
        stripe.destroy();
        region.destroy();
        subsurface.destroy();
        child.destroy();
    });
}

#[test]
fn fresh_frame_cannot_target_an_unfocused_window() {
    mapped(|mut target, session, _| {
        let other = session.map(2);
        session.sync("map second window");
        target.handle.advance_animations(1500).expect("settle");
        session.sync("second window focused");
        target.refresh();
        let scene = target.handle.compositor_snapshot().expect("scene");
        assert_ne!(scene.focused_window_id, Some(target.window.0));
        session.state.last_pointer_local = None;
        session.state.pointer_motion_count = 0;
        assert_eq!(target.send(drag(), false), Some(false));
        assert_untouched(session);
        other.destroy();
    });
}
