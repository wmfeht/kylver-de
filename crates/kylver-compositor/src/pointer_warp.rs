// SPDX-License-Identifier: MIT

use smithay::{
    input::pointer::{MotionEvent, PointerHandle},
    reexports::{
        wayland_protocols::wp::pointer_warp::v1::server::wp_pointer_warp_v1::{
            self, WpPointerWarpV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            protocol::{wl_pointer::WlPointer, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER, Serial},
    wayland::{
        compositor::{RegionAttributes, SurfaceAttributes, get_parent, with_states},
        seat::WaylandFocus,
    },
};

use crate::{
    focus::FocusTarget,
    input_capture::InputOwner,
    state::{
        ActivePointerConstraint, KylverState, WarpRootPlacement, subsurface_root_and_offset,
        surface_local_logical_size,
    },
};

pub const WP_POINTER_WARP_VERSION: u32 = 1;

pub fn register_pointer_warp_global(display_handle: &DisplayHandle) {
    // Standard Wayland protocol: advertise to all clients including security-context sandboxes.
    display_handle.create_global::<KylverState, WpPointerWarpV1, ()>(WP_POINTER_WARP_VERSION, ());
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PointerWarpGate {
    pub(crate) input_owner: InputOwner,
    pub(crate) overview_active: bool,
    pub(crate) compositor_grab_active: bool,
    pub(crate) dnd_active: bool,
}

#[must_use]
pub(crate) const fn pointer_warp_allowed(gate: PointerWarpGate) -> bool {
    matches!(
        gate.input_owner,
        InputOwner::Compositor | InputOwner::ShortcutInhibited
    ) && !gate.overview_active
        && !gate.compositor_grab_active
        && !gate.dnd_active
}

#[must_use]
pub(crate) fn validate_warp_coords(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Option<Point<f64, Logical>> {
    let finite = x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite();
    if !finite || width <= 0.0 || height <= 0.0 {
        return None;
    }
    if x < 0.0 || y < 0.0 || x >= width || y >= height {
        return None;
    }
    Some((x, y).into())
}

fn surface_accepts_input_point(surface: &WlSurface, raw_local: Point<f64, Logical>) -> bool {
    let surf_pt: Point<i32, Logical> = raw_local.to_i32_round();
    with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceAttributes>()
            .current()
            .input_region
            .as_ref()
            .is_none_or(|region| region.contains(surf_pt))
    })
}

fn resolved_surface_size(
    surface: &WlSurface,
    is_root: bool,
    placement: &WarpRootPlacement,
) -> Option<(f64, f64)> {
    if is_root && placement.is_x11() {
        return placement
            .fallback_size()
            .filter(|sz| sz.width > 0 && sz.height > 0)
            .map(|sz| (f64::from(sz.width), f64::from(sz.height)));
    }
    with_states(surface, |states| {
        surface_local_logical_size(states, false, None)
    })
    .filter(|sz| sz.w > 0 && sz.h > 0)
    .map(|sz| (f64::from(sz.w), f64::from(sz.h)))
}

fn unscale_client_point(
    raw: Point<f64, Logical>,
    xw_scale: Option<(f64, f64)>,
) -> Point<f64, Logical> {
    match xw_scale {
        Some((sx, sy)) if sx > 0.0 && sy > 0.0 => (raw.x / sx, raw.y / sy).into(),
        _ => raw,
    }
}

fn scale_client_point(
    logical: Point<f64, Logical>,
    xw_scale: Option<(f64, f64)>,
) -> Point<f64, Logical> {
    match xw_scale {
        Some((sx, sy)) => (logical.x * sx, logical.y * sy).into(),
        None => logical,
    }
}

fn subsurface_chain_mapped(surface: &WlSurface, root: &WlSurface) -> bool {
    let mut cur = surface.clone();
    for _ in 0..KylverState::MAX_SURFACE_PARENT_DEPTH {
        if cur.id() == root.id() {
            return true;
        }
        let Some(parent) = get_parent(&cur) else {
            return false;
        };
        if parent == cur {
            return false;
        }
        if cur.id() != surface.id() {
            let mapped = with_states(&cur, |states| {
                surface_local_logical_size(states, false, None)
            })
            .is_some_and(|sz| sz.w > 0 && sz.h > 0);
            if !mapped {
                return false;
            }
        }
        cur = parent;
    }
    false
}

struct ResolvedWarpRequest {
    focus: FocusTarget,
    focused_wl: WlSurface,
    target_root: WlSurface,
    root_local: Point<f64, Logical>,
    unclamped_global: Point<f64, Logical>,
    global: Point<f64, Logical>,
    placement: WarpRootPlacement,
}

impl KylverState {
    fn pointer_warp_gate(&self) -> PointerWarpGate {
        PointerWarpGate {
            input_owner: self.input_owner(),
            overview_active: self.core.is_overview_active(),
            compositor_grab_active: self.core.active_grab().is_some(),
            dnd_active: self.dnd_active,
        }
    }

    fn validate_warp_authority(
        &self,
        client: &Client,
        surface: &WlSurface,
        pointer: &WlPointer,
        serial: u32,
    ) -> Option<(FocusTarget, WlSurface)> {
        if !surface.is_alive() || !pointer.is_alive() {
            return None;
        }
        let client_id = client.id();
        if surface.client().map(|c| c.id()) != Some(client_id.clone())
            || pointer.client().map(|c| c.id()) != Some(client_id.clone())
        {
            return None;
        }
        if PointerHandle::from_resource(pointer).as_ref() != Some(&self.pointer) {
            return None;
        }
        if !pointer_warp_allowed(self.pointer_warp_gate()) {
            return None;
        }
        if self.pointer.last_enter() != Some(Serial::from(serial)) {
            return None;
        }
        let focus = self.pointer.current_focus()?;
        let focused_wl = focus.wl_surface().map(std::borrow::Cow::into_owned)?;
        if !focused_wl.is_alive()
            || !focused_wl.same_client_as(&surface.id())
            || focused_wl.client().map(|c| c.id()) != Some(client_id)
        {
            return None;
        }
        Some((focus, focused_wl))
    }

    fn resolve_warp_request(
        &self,
        client: &Client,
        surface: &WlSurface,
        pointer: &WlPointer,
        (x, y): (f64, f64),
        serial: u32,
    ) -> Option<ResolvedWarpRequest> {
        let (focus, focused_wl) = self.validate_warp_authority(client, surface, pointer, serial)?;
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let (target_root, target_sub_offset) = subsurface_root_and_offset(surface)?;
        let (focused_root, _) = subsurface_root_and_offset(&focused_wl)?;
        if target_root != focused_root || !target_root.same_client_as(&surface.id()) {
            return None;
        }
        if !subsurface_chain_mapped(surface, &target_root) {
            return None;
        }
        let placement = self.warp_root_placement(&target_root)?;
        let is_root = surface.id() == target_root.id();
        if !is_root && resolved_surface_size(&target_root, true, &placement).is_none() {
            return None;
        }
        let (width, height) = resolved_surface_size(surface, is_root, &placement)?;
        let raw_local: Point<f64, Logical> = (x, y).into();
        let logical_local = unscale_client_point(raw_local, self.xwayland_surface_scale(surface));
        let validated_local =
            validate_warp_coords(logical_local.x, logical_local.y, width, height)?;
        if !surface_accepts_input_point(surface, raw_local) {
            return None;
        }
        let root_local: Point<f64, Logical> = (
            validated_local.x + f64::from(target_sub_offset.x),
            validated_local.y + f64::from(target_sub_offset.y),
        )
            .into();
        let unclamped_global = placement.project_root_local(root_local)?;
        let global = self.clamp_pointer(unclamped_global);
        Some(ResolvedWarpRequest {
            focus,
            focused_wl,
            target_root,
            root_local,
            unclamped_global,
            global,
            placement,
        })
    }

    fn warp_hit_matches_target_root(
        &self,
        under: Option<&(FocusTarget, Point<f64, Logical>)>,
        target_root: &WlSurface,
    ) -> bool {
        let Some((target, _)) = under else {
            return false;
        };
        let Some(hit_wl) = target.wl_surface() else {
            return false;
        };
        if !hit_wl.same_client_as(&target_root.id()) {
            return false;
        }
        subsurface_root_and_offset(&hit_wl)
            .is_some_and(|(hit_root, _)| hit_root.id() == target_root.id())
    }

    fn resolve_confined_warp_local(
        &self,
        req: &ResolvedWarpRequest,
        focused_sub_offset: Point<i32, Logical>,
        focused_size: (f64, f64),
        region: Option<&RegionAttributes>,
    ) -> Option<Point<f64, Logical>> {
        let xw_scale = self.xwayland_surface_scale(&req.focused_wl);
        let raw_root_local: Point<f64, Logical> = (
            req.root_local.x - f64::from(focused_sub_offset.x),
            req.root_local.y - f64::from(focused_sub_offset.y),
        )
            .into();
        let requested_local = validate_warp_coords(
            raw_root_local.x,
            raw_root_local.y,
            focused_size.0,
            focused_size.1,
        )?;
        let requested_raw = scale_client_point(requested_local, xw_scale);
        if region.is_some_and(|r| !r.contains(requested_raw.to_i32_round())) {
            return None;
        }
        if req.global == req.unclamped_global {
            if !req.placement.root_local_in_content(req.root_local) {
                return None;
            }
            return Some(requested_local);
        }
        // Unproject clamped global coordinates through the exact root placement so delivered
        // surface-local motion and region checks match the actual landed cursor position.
        let clamped_root_local = req.placement.unproject_root_local(req.global)?;
        if !req.placement.root_local_in_content(clamped_root_local) {
            return None;
        }
        let clamped_raw_local: Point<f64, Logical> = (
            clamped_root_local.x - f64::from(focused_sub_offset.x),
            clamped_root_local.y - f64::from(focused_sub_offset.y),
        )
            .into();
        let clamped_local = validate_warp_coords(
            clamped_raw_local.x,
            clamped_raw_local.y,
            focused_size.0,
            focused_size.1,
        )?;
        let clamped_raw = scale_client_point(clamped_local, xw_scale);
        if region.is_some_and(|r| !r.contains(clamped_raw.to_i32_round())) {
            return None;
        }
        Some(clamped_local)
    }

    fn apply_confined_pointer_warp(
        &mut self,
        req: &ResolvedWarpRequest,
        region: Option<&RegionAttributes>,
    ) {
        let Some((focused_root, focused_sub_offset)) = subsurface_root_and_offset(&req.focused_wl)
        else {
            return;
        };
        let is_root = req.focused_wl.id() == focused_root.id();
        let Some(focused_size) = resolved_surface_size(&req.focused_wl, is_root, &req.placement)
        else {
            return;
        };
        let Some(focused_local) =
            self.resolve_confined_warp_local(req, focused_sub_offset, focused_size, region)
        else {
            return;
        };
        let origin: Point<f64, Logical> = (
            req.global.x - focused_local.x,
            req.global.y - focused_local.y,
        )
            .into();
        self.auto_centered_pointer = None;
        self.pointer_location = req.global;
        self.sync_image_copy_cursors();
        self.last_pointer_surface_local = Some(focused_local);
        let motion_serial = SERIAL_COUNTER.next_serial();
        let time = self.elapsed_ms();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            Some((req.focus.clone(), origin)),
            &MotionEvent {
                location: req.global,
                serial: motion_serial,
                time,
            },
        );
        pointer.frame(self);
        self.sync_cursor_output_membership();
        self.needs_redraw = true;
    }

    fn apply_unconstrained_pointer_warp(
        &mut self,
        next: Point<f64, Logical>,
        under: Option<(FocusTarget, Point<f64, Logical>)>,
    ) {
        self.auto_centered_pointer = None;
        self.pointer_location = next;
        self.sync_image_copy_cursors();
        if !self.pointer.is_grabbed() {
            self.record_pointer_motion_target(under.as_ref(), next);
        }
        let motion_serial = SERIAL_COUNTER.next_serial();
        let time = self.elapsed_ms();
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location: next,
                serial: motion_serial,
                time,
            },
        );
        pointer.frame(self);
        self.sync_cursor_output_membership();
        if !self.core.is_locked()
            && let Some((ref target, origin)) = under
        {
            self.try_activate_pointer_constraint(target, origin);
        }
        self.needs_redraw = true;
    }

    fn handle_warp_pointer(
        &mut self,
        client: &Client,
        surface: &WlSurface,
        pointer: &WlPointer,
        coords: (f64, f64),
        serial: u32,
    ) {
        let Some(req) = self.resolve_warp_request(client, surface, pointer, coords, serial) else {
            return;
        };
        match self.query_active_pointer_constraint(&req.focused_wl) {
            ActivePointerConstraint::Locked => {}
            ActivePointerConstraint::Confined(region) => {
                self.apply_confined_pointer_warp(&req, region.as_ref());
            }
            ActivePointerConstraint::None => {
                let under = self.surface_under_point(req.global);
                if !self.warp_hit_matches_target_root(under.as_ref(), &req.target_root) {
                    return;
                }
                self.apply_unconstrained_pointer_warp(req.global, under);
            }
        }
    }
}

impl GlobalDispatch<WpPointerWarpV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpPointerWarpV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpPointerWarpV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &WpPointerWarpV1,
        request: wp_pointer_warp_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_pointer_warp_v1::Request::Destroy => {}
            wp_pointer_warp_v1::Request::WarpPointer {
                surface,
                pointer,
                x,
                y,
                serial,
            } => {
                state.handle_warp_pointer(client, &surface, &pointer, (x, y), serial);
            }
            _ => {}
        }
    }
}
