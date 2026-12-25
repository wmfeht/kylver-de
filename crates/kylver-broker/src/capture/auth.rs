// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::time::Instant;

use kylver_protocol::automation::{Capability, ErrorCode};

use crate::grants::{Access, Caller, Grants, Permit, Target};

use super::{FrameIdentity, Rect, RgbaFrame, SnapshotState, SurfaceGeometry};

#[cfg(test)]
mod tests;

const BYTES_PER_PIXEL: usize = 4;

#[derive(Clone, Debug)]
pub struct Readback {
    pub frame: RgbaFrame,
    pub surface_bounds_px: Rect,
    pub state: SnapshotState,
}

#[derive(Clone, Debug)]
pub struct CaptureSpec<'a> {
    pub surface: &'a str,
    pub generation: u64,
    pub region_px: Option<Rect>,
    pub before: SnapshotState,
}

#[derive(Clone, Debug)]
pub struct ZoomSpec<'a> {
    pub parent_capture_id: &'a str,
    pub surface: &'a str,
    pub generation: u64,
    pub region_px: Rect,
    pub before: SnapshotState,
}

#[derive(Clone, Debug)]
pub struct CapturedFrame {
    pub capture_id: String,
    pub surface: String,
    pub parent: Option<String>,
    pub identity: FrameIdentity,
    pub geometry: SurfaceGeometry,
    pub surface_origin_px: [u32; 2],
    pub crop_offset_px: [u32; 2],
    pub native_frame: RgbaFrame,
    pub png: Vec<u8>,
}

impl CapturedFrame {
    pub const fn size_px(&self) -> [u32; 2] {
        self.native_frame.size_px()
    }
}

#[derive(Default)]
pub struct CaptureRegistry {
    next_id: u64,
    entries: HashMap<String, CapturedFrame>,
    active_by_surface: HashMap<String, String>,
}

impl CaptureRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_for_surface(&self, surface: &str) -> Option<&CapturedFrame> {
        let id = self.active_by_surface.get(surface)?;
        self.entries.get(id)
    }

    pub fn get_active(&self, capture_id: &str) -> Option<&CapturedFrame> {
        let entry = self.entries.get(capture_id)?;
        let root_id = self.active_by_surface.get(&entry.surface)?;
        match &entry.parent {
            None if capture_id == root_id => Some(entry),
            Some(parent_id) if parent_id == root_id => Some(entry),
            _ => None,
        }
    }

    pub fn invalidate_surface(&mut self, surface: &str) {
        self.active_by_surface.remove(surface);
        self.entries.retain(|_, frame| frame.surface != surface);
    }

    pub fn clear(&mut self) {
        self.active_by_surface.clear();
        self.entries.clear();
    }

    fn alloc_id(&mut self) -> Result<String, ErrorCode> {
        self.next_id = self.next_id.checked_add(1).ok_or(ErrorCode::Unavailable)?;
        Ok(format!("c{}", self.next_id))
    }

    fn record_root(&mut self, frame: CapturedFrame) {
        let surface = frame.surface.clone();
        let id = frame.capture_id.clone();
        self.entries.retain(|_, entry| entry.surface != surface);
        self.active_by_surface.insert(surface, id.clone());
        self.entries.insert(id, frame);
    }

    fn record_zoom(&mut self, frame: CapturedFrame) {
        self.entries.insert(frame.capture_id.clone(), frame);
    }
}

pub fn capture_access(surface: &str, generation: u64) -> Access {
    Access {
        capability: Capability::Capture,
        target: Target::Surface(surface.to_owned()),
        generation,
    }
}

pub fn authorize_capture(
    grants: &mut Grants,
    caller: &Caller,
    access: &Access,
    now: Instant,
) -> Result<Permit, ErrorCode> {
    if access.capability != Capability::Capture {
        return Err(ErrorCode::Denied);
    }
    grants.acquire(caller, access, now)
}

pub fn rect_valid(rect: Rect) -> Result<(), ErrorCode> {
    if is_empty_rect(rect) || rect_overflows(rect) {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}

const fn is_empty_rect([_, _, w, h]: Rect) -> bool {
    w == 0 || h == 0
}

const fn rect_overflows([x, y, w, h]: Rect) -> bool {
    x.checked_add(w).is_none() || y.checked_add(h).is_none()
}

pub fn rect_contains(outer: Rect, inner: Rect) -> bool {
    let [ox, oy, ow, oh] = outer;
    let [inner_x, inner_y, inner_w, inner_h] = inner;
    let (Some(or), Some(ob)) = (ox.checked_add(ow), oy.checked_add(oh)) else {
        return false;
    };
    let (Some(ir), Some(ib)) = (inner_x.checked_add(inner_w), inner_y.checked_add(inner_h)) else {
        return false;
    };
    inner_w > 0 && inner_h > 0 && inner_x >= ox && inner_y >= oy && ir <= or && ib <= ob
}

pub fn crop_rgba(frame: &RgbaFrame, rect: Rect) -> Result<RgbaFrame, ErrorCode> {
    rect_valid(rect)?;
    let frame_bounds = [0, 0, frame.width(), frame.height()];
    if !rect_contains(frame_bounds, rect) {
        return Err(ErrorCode::InvalidArgument);
    }
    let [x, y, w, h] = rect;
    let row_bytes = (w as usize)
        .checked_mul(BYTES_PER_PIXEL)
        .ok_or(ErrorCode::InvalidArgument)?;
    let total = row_bytes
        .checked_mul(h as usize)
        .ok_or(ErrorCode::InvalidArgument)?;
    let src = frame.pixels();
    let stride = frame.width() as usize * BYTES_PER_PIXEL;
    let mut dst = Vec::with_capacity(total);
    for row in 0..h as usize {
        let start = (y as usize + row) * stride + x as usize * BYTES_PER_PIXEL;
        dst.extend_from_slice(&src[start..start + row_bytes]);
    }
    RgbaFrame::new(w, h, dst)
}

pub fn crop_surface_rgba(
    frame: &RgbaFrame,
    surface_bounds: Rect,
    requested_region: Option<Rect>,
) -> Result<(RgbaFrame, Rect), ErrorCode> {
    rect_valid(surface_bounds)?;
    let frame_bounds = [0, 0, frame.width(), frame.height()];
    if !rect_contains(frame_bounds, surface_bounds) {
        return Err(ErrorCode::Blocked);
    }
    let crop_rect = match requested_region {
        Some(region) => {
            rect_valid(region)?;
            if !rect_contains(surface_bounds, region) {
                return Err(ErrorCode::Blocked);
            }
            region
        }
        None => surface_bounds,
    };
    let cropped = crop_rgba(frame, crop_rect)?;
    Ok((cropped, crop_rect))
}

pub fn revalidate_capture(
    before: &SnapshotState,
    after: &SnapshotState,
    permit: &Permit,
    now: Instant,
) -> Result<(), ErrorCode> {
    after.protection.check()?;
    if permit.cancellation().cancelled(now) {
        return Err(ErrorCode::Revoked);
    }
    if !before.matches(after) {
        return Err(ErrorCode::StaleFrame);
    }
    Ok(())
}

fn access_matches_spec(access: &Access, spec: &CaptureSpec<'_>) -> bool {
    access.capability == Capability::Capture
        && access.generation == spec.generation
        && matches!(&access.target, Target::Surface(surface) if surface == spec.surface)
}

pub struct AuthContext<'a> {
    pub grants: &'a mut Grants,
    pub caller: &'a Caller,
    pub registry: &'a mut CaptureRegistry,
    pub now: Instant,
}

impl AuthContext<'_> {
    pub fn execute_capture(
        &mut self,
        spec: &CaptureSpec<'_>,
        readback: impl FnOnce() -> Result<Readback, ErrorCode>,
        revalidate: impl FnOnce() -> SnapshotState,
    ) -> Result<CapturedFrame, ErrorCode> {
        let access = capture_access(spec.surface, spec.generation);
        let permit = authorize_capture(self.grants, self.caller, &access, self.now)?;
        self.execute_with_permit((&access, permit, spec), readback, revalidate)
    }

    pub fn execute_with_permit(
        &mut self,
        (access, permit, spec): (&Access, Permit, &CaptureSpec<'_>),
        readback: impl FnOnce() -> Result<Readback, ErrorCode>,
        revalidate: impl FnOnce() -> SnapshotState,
    ) -> Result<CapturedFrame, ErrorCode> {
        self.preflight_spec(access, &permit, spec)?;
        let shot = readback()?;
        shot.state.protection.check()?;
        let expected_size = spec.before.geometry.displayed_pixel_size()?;
        if [shot.surface_bounds_px[2], shot.surface_bounds_px[3]] != expected_size
            || !spec.before.matches(&shot.state)
        {
            return Err(ErrorCode::StaleFrame);
        }
        let (cropped, crop_rect) =
            crop_surface_rgba(&shot.frame, shot.surface_bounds_px, spec.region_px)?;
        let after = revalidate();
        revalidate_capture(&spec.before, &after, &permit, self.now)?;
        self.grants.finish(self.caller, access, permit, self.now)?;
        let png = cropped.encode_png()?;
        let capture_id = self.registry.alloc_id()?;
        let captured = CapturedFrame {
            capture_id,
            surface: spec.surface.to_owned(),
            parent: None,
            identity: after.identity,
            geometry: after.geometry,
            surface_origin_px: [shot.surface_bounds_px[0], shot.surface_bounds_px[1]],
            crop_offset_px: [
                crop_rect[0] - shot.surface_bounds_px[0],
                crop_rect[1] - shot.surface_bounds_px[1],
            ],
            native_frame: cropped,
            png,
        };
        self.registry.record_root(captured.clone());
        Ok(captured)
    }

    fn preflight_spec(
        &self,
        access: &Access,
        permit: &Permit,
        spec: &CaptureSpec<'_>,
    ) -> Result<(), ErrorCode> {
        if !access_matches_spec(access, spec) {
            return Err(ErrorCode::Denied);
        }
        spec.before.protection.check()?;
        spec.before.geometry.validate()?;
        if permit.cancellation().cancelled(self.now) {
            return Err(ErrorCode::Revoked);
        }
        if spec.before.identity.generation != spec.generation {
            return Err(ErrorCode::StaleFrame);
        }
        Ok(())
    }

    pub fn execute_zoom(
        &mut self,
        spec: &ZoomSpec<'_>,
        revalidate: impl FnOnce() -> SnapshotState,
    ) -> Result<CapturedFrame, ErrorCode> {
        let access = capture_access(spec.surface, spec.generation);
        self.grants.has_active(self.caller, &access, self.now)?;
        spec.before.protection.check()?;
        spec.before.geometry.validate()?;
        let parent = self
            .registry
            .get_active(spec.parent_capture_id)
            .ok_or(ErrorCode::StaleCapture)?
            .clone();
        if parent.surface != spec.surface || parent.identity.generation != spec.generation {
            return Err(ErrorCode::StaleCapture);
        }
        if parent.parent.is_some() {
            return Err(ErrorCode::InvalidArgument);
        }
        let parent_state = SnapshotState {
            identity: parent.identity,
            geometry: parent.geometry,
            protection: spec.before.protection,
        };
        if !parent_state.matches(&spec.before) {
            return Err(ErrorCode::StaleFrame);
        }
        let permit = authorize_capture(self.grants, self.caller, &access, self.now)?;
        let cropped = crop_rgba(&parent.native_frame, spec.region_px)?;
        let after = revalidate();
        revalidate_capture(&parent_state, &after, &permit, self.now)?;
        self.grants.finish(self.caller, &access, permit, self.now)?;
        let png = cropped.encode_png()?;
        let capture_id = self.registry.alloc_id()?;
        let zoomed = CapturedFrame {
            capture_id,
            surface: parent.surface,
            parent: Some(parent.capture_id),
            identity: after.identity,
            geometry: after.geometry,
            surface_origin_px: parent.surface_origin_px,
            crop_offset_px: [
                parent.crop_offset_px[0].saturating_add(spec.region_px[0]),
                parent.crop_offset_px[1].saturating_add(spec.region_px[1]),
            ],
            native_frame: cropped,
            png,
        };
        self.registry.record_zoom(zoomed.clone());
        Ok(zoomed)
    }
}
