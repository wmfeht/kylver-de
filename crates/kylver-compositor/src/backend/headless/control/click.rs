// SPDX-License-Identifier: MIT

use kylver_core::{Rect, WindowId};
use kylver_protocol::automation::command::{Event, ScrollPx};
use smithay::{
    backend::{
        input::{Axis, AxisSource, ButtonState},
        renderer::buffer_dimensions,
    },
    desktop::PopupManager,
    input::pointer::{AxisFrame, ButtonEvent, MotionEvent},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Buffer, Logical, Point, Rectangle, SERIAL_COUNTER, Size},
    wayland::{
        compositor::{BufferAssignment, SurfaceAttributes, with_states},
        viewporter::ViewportCachedState,
    },
};

use super::{HeadlessControl, HeadlessHandle, LoopData};
use crate::{
    backend::scene::{HeadlessViewport, headless_surface_tree},
    focus::FocusTarget,
    state::{KylverState, window_geometry_offset},
};

mod drag;

type Position = Point<f64, Logical>;
type Pixel = [u32; 2];

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

pub(in crate::backend::headless) struct Gesture {
    start: Pixel,
    action: Action,
}

enum Action {
    Hover,
    Click { button: u32, count: u8 },
    Scroll([i32; 2]),
    Drag(Pixel),
}

impl Gesture {
    fn from_event(event: Event) -> Option<Self> {
        let (start, action) = match event {
            Event::HoverPx { hover_px } => (hover_px, Action::Hover),
            Event::SecondaryClickPx { secondary_click_px } => (
                secondary_click_px,
                Action::Click {
                    button: BTN_RIGHT,
                    count: 1,
                },
            ),
            Event::DoubleClickPx { double_click_px } => (
                double_click_px,
                Action::Click {
                    button: BTN_LEFT,
                    count: 2,
                },
            ),
            Event::ScrollPx { scroll_px } if ScrollPx::valid_steps(scroll_px.steps) => {
                (scroll_px.point, Action::Scroll(scroll_px.steps))
            }
            Event::DragPx {
                drag_px: [start, end],
            } if drag::valid(start, end) => (start, Action::Drag(end)),
            _ => return None,
        };
        Some(Self { start, action })
    }
}

struct Hit {
    location: Position,
    target: FocusTarget,
    origin: Position,
}

impl HeadlessHandle {
    pub fn click_window_pixel(
        &self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        point: [u32; 2],
    ) -> anyhow::Result<Option<bool>> {
        let gesture = Gesture {
            start: point,
            action: Action::Click {
                button: BTN_LEFT,
                count: 1,
            },
        };
        self.request_pointer(window, revision, dry_run, frame_id, gesture)
    }

    pub fn send_window_pointer(
        &self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        event: Event,
    ) -> anyhow::Result<Option<bool>> {
        let Some(gesture) = Gesture::from_event(event) else {
            return Ok(Some(false));
        };
        self.request_pointer(window, revision, dry_run, frame_id, gesture)
    }

    fn request_pointer(
        &self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        gesture: Gesture,
    ) -> anyhow::Result<Option<bool>> {
        self.request(
            |reply| HeadlessControl::WindowPointer {
                window,
                revision,
                dry_run,
                frame_id,
                gesture,
                reply,
            },
            "headless compositor exited during targeted pointer input",
        )
    }
}

fn accepts(surface: &WlSurface, local: Position) -> Option<bool> {
    with_states(surface, |states| {
        let mut attrs = states.cached_state.get::<SurfaceAttributes>();
        let attrs = attrs.current();
        let BufferAssignment::NewBuffer(buf) = attrs.buffer.as_ref()? else {
            return None;
        };
        let viewport = *states.cached_state.get::<ViewportCachedState>().current();
        accepts_point(attrs, buffer_dimensions(buf)?, viewport, local)
    })
}

fn accepts_point(
    attrs: &SurfaceAttributes,
    size: Size<i32, Buffer>,
    viewport: ViewportCachedState,
    local: Position,
) -> Option<bool> {
    let view = HeadlessViewport::new(
        size,
        attrs.buffer_scale,
        attrs.buffer_transform.into(),
        viewport,
    )?;
    let point = local.to_i32_floor();
    Some(
        Rectangle::from_size(view.destination).contains(point)
            && attrs
                .input_region
                .as_ref()
                .is_none_or(|region| region.contains(point)),
    )
}

pub(super) fn pointer_blocked(state: &KylverState) -> bool {
    state.pointer.is_grabbed()
        || state.dnd_active
        || state.core.active_grab().is_some()
        || state.has_active_pointer_constraint()
        || state
            .windows
            .values()
            .filter_map(|w| w.as_wayland())
            .any(|w| {
                PopupManager::popups_for_surface(w.wl_surface())
                    .next()
                    .is_some()
            })
}

struct HitTest<'a> {
    state: &'a KylverState,
    content: Rect,
    origin: Position,
    layers: Vec<(WlSurface, Point<i32, Logical>)>,
    size: (u32, u32),
}

impl<'a> HitTest<'a> {
    fn new(state: &'a KylverState, window: WindowId, size: (u32, u32)) -> Option<Self> {
        let pose = state.visual_pose(window)?;
        if (pose.scale - 1.).abs() > 1e-4 || pose.rotation.abs() > 1e-4 || pointer_blocked(state) {
            return None;
        }
        let root = state.windows.get(&window)?.as_wayland()?.wl_surface();
        let geo = window_geometry_offset(root);
        let content = crate::ssd_input::window_content_insets(
            state,
            window,
            kylver_ssd::SsdNegotiationPolicy::default(),
        )
        .content_rect(pose.rect);
        let (dx, dy) = state.resize_anchor_offset_for_window(window, content);
        let origin: Position = (
            f64::from((content.x + dx).round()) - f64::from(geo.x),
            f64::from((content.y + dy).round()) - f64::from(geo.y),
        )
            .into();
        Some(Self {
            state,
            content,
            origin,
            layers: headless_surface_tree(root)?,
            size,
        })
    }

    fn at(&self, point: Pixel) -> Option<Hit> {
        if point[0] >= self.size.0 || point[1] >= self.size.1 {
            return None;
        }
        let Self {
            state,
            origin,
            content,
            layers,
            ..
        } = self;
        let local: Position = (f64::from(point[0]) + 0.5, f64::from(point[1]) + 0.5).into();
        let location = *origin + local;
        if !(f64::from(content.x)..f64::from(content.x + content.width)).contains(&location.x)
            || !(f64::from(content.y)..f64::from(content.y + content.height)).contains(&location.y)
        {
            return None;
        }
        state.output_at_point(location)?;
        let (FocusTarget::Wayland(hit), _) = state.surface_under_point(location)? else {
            return None;
        };
        if !layers.iter().any(|(layer, _)| layer == &hit) {
            return None;
        }
        // The headless host keeps wl_shm buffers in SurfaceAttributes instead of a renderer tree.
        for (layer, offset) in layers.iter().rev() {
            if !layer.is_alive() {
                return None;
            }
            if accepts(layer, local - offset.to_f64())? {
                return Some(Hit {
                    location,
                    target: FocusTarget::Wayland(layer.clone()),
                    origin: *origin + offset.to_f64(),
                });
            }
        }
        None
    }

    fn preflight(&self, gesture: &Gesture) -> Option<(Hit, Vec<Position>)> {
        let hit = self.at(gesture.start)?;
        let path = match gesture.action {
            Action::Drag(end) => drag::path(gesture.start, end, |point| {
                let next = self.at(point)?;
                (next.target == hit.target && next.origin == hit.origin).then_some(next.location)
            })?,
            _ => Vec::new(),
        };
        Some((hit, path))
    }
}

impl LoopData {
    pub(super) fn window_pointer(
        &mut self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        gesture: Gesture,
    ) -> Option<bool> {
        let Some((frame, pixels)) = self.capture_window(window, revision) else {
            return Some(false);
        };
        if frame.id != frame_id {
            return None;
        }
        if !frame.input_regions_complete {
            return Some(false);
        }
        let Some((hit, path)) = HitTest::new(&self.state, window, pixels.dimensions())
            .and_then(|test| test.preflight(&gesture))
        else {
            return Some(false);
        };
        if !dry_run {
            self.send_gesture(hit, gesture.action, path);
        }
        Some(true)
    }

    fn send_gesture(&mut self, hit: Hit, action: Action, path: Vec<Position>) {
        let time = self.input_time_ms();
        self.targeted_motion(&hit, hit.location, time);
        // Keep every press and release on the verified surface in this one compositor turn.
        match action {
            Action::Hover => {}
            Action::Click { button, count } => {
                for _ in 0..count {
                    self.targeted_button(button, ButtonState::Pressed, time);
                    self.targeted_button(button, ButtonState::Released, time);
                }
            }
            Action::Drag(_) => {
                self.targeted_button(BTN_LEFT, ButtonState::Pressed, time);
                for location in path {
                    self.targeted_motion(&hit, location, time);
                }
                self.targeted_button(BTN_LEFT, ButtonState::Released, time);
            }
            Action::Scroll(steps) => self.targeted_scroll(steps, time),
        }
    }

    fn targeted_motion(&mut self, hit: &Hit, location: Position, time: u32) {
        let pointer = self.state.pointer.clone();
        self.state.pointer_location = location;
        let focus = Some((hit.target.clone(), hit.origin));
        self.state
            .record_pointer_motion_target(focus.as_ref(), location);
        pointer.motion(
            &mut self.state,
            focus,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut self.state);
    }

    fn targeted_button(&mut self, button: u32, state: ButtonState, time: u32) {
        let pointer = self.state.pointer.clone();
        pointer.button(
            &mut self.state,
            &ButtonEvent {
                button,
                state,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut self.state);
    }

    fn targeted_scroll(&mut self, steps: [i32; 2], time: u32) {
        let pointer = self.state.pointer.clone();
        let mut frame = AxisFrame::new(time).source(AxisSource::Wheel);
        for (axis, delta) in [Axis::Horizontal, Axis::Vertical].into_iter().zip(steps) {
            if delta != 0 {
                frame = frame
                    .value(axis, f64::from(delta) * 15.)
                    .v120(axis, delta * 120);
            }
        }
        pointer.axis(&mut self.state, frame);
        pointer.frame(&mut self.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::{
        reexports::wayland_server::protocol::wl_output::Transform,
        wayland::compositor::{RectangleKind, RegionAttributes},
    };

    #[test]
    fn headless_capture_scaled_child_does_not_intercept_parent_pixels() {
        let mut attrs = SurfaceAttributes::default();
        attrs.buffer_scale = 2;
        let hit = |x, y| {
            accepts_point(
                &attrs,
                (200, 100).into(),
                ViewportCachedState::default(),
                (x, y).into(),
            )
            .expect("valid viewport")
        };
        assert!(hit(99.5, 49.5));
        assert!(!hit(150.5, 25.5));
        assert!(!hit(100., 0.5));
        assert!(!hit(0.5, 50.));
        assert!(!hit(-0.5, 0.5));
    }

    #[test]
    fn headless_capture_rotated_layer_uses_surface_local_input_region() {
        let mut attrs = SurfaceAttributes::default();
        attrs.buffer_transform = Transform::_90;
        attrs.input_region = Some(RegionAttributes {
            rects: vec![(
                RectangleKind::Add,
                Rectangle::new((2, 150).into(), (140, 60).into()),
            )],
        });
        let hit = |x, y| {
            accepts_point(
                &attrs,
                (200, 100).into(),
                ViewportCachedState::default(),
                (x, y).into(),
            )
            .expect("valid viewport")
        };
        assert!(hit(99.5, 199.5));
        assert!(!hit(100.5, 199.5));
        assert!(!hit(99.5, 200.5));
        assert!(!hit(1.5, 151.5));
        assert!(!hit(2.5, 149.5));
    }

    #[test]
    fn headless_capture_stretched_child_accepts_only_destination_pixels() {
        let attrs = SurfaceAttributes::default();
        let viewport = ViewportCachedState {
            src: Some(Rectangle::new((3., 0.).into(), (2., 3.).into())),
            dst: Some((20, 1).into()),
        };
        let hit = |x, y| accepts_point(&attrs, (6, 4).into(), viewport, (x, y).into());
        assert_eq!(hit(19.5, 0.5), Some(true));
        assert_eq!(hit(20., 0.5), Some(false));
        assert_eq!(hit(0.5, 1.), Some(false));
        assert_eq!(
            accepts_point(&attrs, (4, 4).into(), viewport, (0.5, 0.5).into()),
            None
        );
    }
}
