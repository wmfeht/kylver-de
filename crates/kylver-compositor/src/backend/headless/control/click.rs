// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use smithay::{
    backend::{input::ButtonState, renderer::buffer_dimensions},
    desktop::PopupManager,
    input::pointer::{ButtonEvent, MotionEvent},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::compositor::{BufferAssignment, SurfaceAttributes, with_states},
};

use super::{HeadlessControl, HeadlessHandle, LoopData};
use crate::{
    backend::scene::headless_surface_tree,
    focus::FocusTarget,
    state::{KylverState, window_geometry_offset},
};

type Position = Point<f64, Logical>;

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
        self.request(
            |reply| HeadlessControl::ClickWindowPixel {
                window,
                revision,
                dry_run,
                frame_id,
                point,
                reply,
            },
            "headless compositor exited during targeted click",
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
        let size = buffer_dimensions(buf)?;
        Some(
            (0.0..f64::from(size.w)).contains(&local.x)
                && (0.0..f64::from(size.h)).contains(&local.y)
                && attrs
                    .input_region
                    .as_ref()
                    .is_none_or(|region| region.contains(local.to_i32_floor())),
        )
    })
}

fn pointer_blocked(state: &KylverState) -> bool {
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

fn pixel_hit(state: &KylverState, window: WindowId, point: [u32; 2]) -> Option<Hit> {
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
    let local: Position = (f64::from(point[0]) + 0.5, f64::from(point[1]) + 0.5).into();
    let location = origin + local;
    if !(f64::from(content.x)..f64::from(content.x + content.width)).contains(&location.x)
        || !(f64::from(content.y)..f64::from(content.y + content.height)).contains(&location.y)
    {
        return None;
    }
    state.output_at_point(location)?;
    let (FocusTarget::Wayland(hit), _) = state.surface_under_point(location)? else {
        return None;
    };
    let layers = headless_surface_tree(root)?;
    if !layers.iter().any(|(layer, _)| layer == &hit) {
        return None;
    }
    // The headless host keeps wl_shm buffers in SurfaceAttributes instead of a renderer tree.
    for (layer, offset) in layers.into_iter().rev() {
        if !layer.is_alive() {
            return None;
        }
        if accepts(&layer, local - offset.to_f64())? {
            return Some(Hit {
                location,
                target: FocusTarget::Wayland(layer),
                origin: origin + offset.to_f64(),
            });
        }
    }
    None
}

impl LoopData {
    pub(super) fn click_window_pixel(
        &mut self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        frame_id: u64,
        point: [u32; 2],
    ) -> Option<bool> {
        let Some((frame, pixels)) = self.capture_window(window, revision) else {
            return Some(false);
        };
        if frame.id != frame_id {
            return None;
        }
        if !frame.input_regions_complete
            || point[0] >= pixels.width()
            || point[1] >= pixels.height()
        {
            return Some(false);
        }
        let Some(hit) = pixel_hit(&self.state, window, point) else {
            return Some(false);
        };
        if !dry_run {
            self.send_click(hit);
        }
        Some(true)
    }

    fn send_click(&mut self, hit: Hit) {
        let pointer = self.state.pointer.clone();
        let time = self.input_time_ms();
        self.state.pointer_location = hit.location;
        let focus = Some((hit.target, hit.origin));
        self.state
            .record_pointer_motion_target(focus.as_ref(), hit.location);
        pointer.motion(
            &mut self.state,
            focus,
            &MotionEvent {
                location: hit.location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(&mut self.state);
        // Keep press and release on the verified surface in this one compositor turn.
        for state in [ButtonState::Pressed, ButtonState::Released] {
            pointer.button(
                &mut self.state,
                &ButtonEvent {
                    button: 0x110,
                    state,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(&mut self.state);
        }
    }
}
