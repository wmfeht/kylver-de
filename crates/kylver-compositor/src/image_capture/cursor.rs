// SPDX-License-Identifier: MIT

use super::*;

impl ImageCopyCursorSession {
    pub(super) fn leave_on_lock(&mut self) {
        if !self.entered {
            return;
        }
        self.entered = false;
        self.last_position = None;
        self.last_hotspot = None;
        if self.resource.is_alive() {
            self.resource.leave();
        }
    }

    pub(super) fn stop(&mut self) {
        self.stopped = true;
        if self.entered {
            self.entered = false;
            if self.resource.is_alive() {
                self.resource.leave();
            }
        }
    }

    fn enter(&mut self, pos: (i32, i32), hotspot: (i32, i32)) {
        self.entered = true;
        self.resource.enter();
        self.resource.position(pos.0, pos.1);
        self.resource.hotspot(hotspot.0, hotspot.1);
        self.last_position = Some(pos);
        self.last_hotspot = Some(hotspot);
    }

    fn reset_position(&mut self) {
        self.entered = false;
        self.last_position = None;
        self.last_hotspot = None;
    }

    fn update(&mut self, inside_state: Option<CursorPosition>) {
        if !self.resource.is_alive() {
            return;
        }
        match inside_state {
            Some((pos, hotspot)) => {
                if !self.entered {
                    self.enter(pos, hotspot);
                } else {
                    if self.last_position != Some(pos) {
                        self.resource.position(pos.0, pos.1);
                        self.last_position = Some(pos);
                    }
                    if self.last_hotspot != Some(hotspot) {
                        self.resource.hotspot(hotspot.0, hotspot.1);
                        self.last_hotspot = Some(hotspot);
                    }
                }
            }
            None => {
                if self.entered {
                    self.reset_position();
                    self.resource.leave();
                }
            }
        }
    }
}

type CursorPosition = ((i32, i32), (i32, i32));

fn cursor_position(
    geom: &ResolvedTargetGeometry,
    pointer: smithay::utils::Point<f64, smithay::utils::Logical>,
    spr: &CursorSprite,
) -> Option<CursorPosition> {
    let local_x = pointer.x - f64::from(geom.output_logical_rect.x);
    let local_y = pointer.y - f64::from(geom.output_logical_rect.y);
    let (phys_x, phys_y) = logical_point_to_physical_transformed(
        (local_x, local_y),
        (
            f64::from(geom.output_logical_rect.width.max(1.0)),
            f64::from(geom.output_logical_rect.height.max(1.0)),
        ),
        geom.target_spec.physical_size,
        geom.target_spec.transform,
    );
    let px = (phys_x - f64::from(geom.crop.x)).round() as i32;
    let py = (phys_y - f64::from(geom.crop.y)).round() as i32;
    let cur_w = i32::try_from(spr.width).unwrap_or(1);
    let cur_h = i32::try_from(spr.height).unwrap_or(1);
    let target_w = i32::try_from(geom.crop.width).unwrap_or(1);
    let target_h = i32::try_from(geom.crop.height).unwrap_or(1);
    let left = px.saturating_sub(spr.hotspot_x);
    let top = py.saturating_sub(spr.hotspot_y);
    let right = left.saturating_add(cur_w);
    let bottom = top.saturating_add(cur_h);
    let intersects = left < target_w && right > 0 && top < target_h && bottom > 0;
    intersects.then_some(((px, py), (spr.hotspot_x, spr.hotspot_y)))
}

fn cursor_rect(
    geom: &ResolvedTargetGeometry,
    pointer: smithay::utils::Point<f64, smithay::utils::Logical>,
    spr: &CursorSprite,
) -> Option<kylver_gpu::PhysicalRect> {
    let ((px, py), (hx, hy)) = cursor_position(geom, pointer, spr)?;
    let target_w = i64::from(geom.crop.width);
    let target_h = i64::from(geom.crop.height);
    let left = (i64::from(px) - i64::from(hx)).clamp(0, target_w);
    let top = (i64::from(py) - i64::from(hy)).clamp(0, target_h);
    let right = (i64::from(px) - i64::from(hx) + i64::from(spr.width)).clamp(0, target_w);
    let bottom = (i64::from(py) - i64::from(hy) + i64::from(spr.height)).clamp(0, target_h);
    let w = u32::try_from(right - left).ok()?;
    let h = u32::try_from(bottom - top).ok()?;
    (w > 0 && h > 0).then(|| {
        kylver_gpu::PhysicalRect::new(
            u32::try_from(left).unwrap_or(0),
            u32::try_from(top).unwrap_or(0),
            w,
            h,
        )
    })
}

impl KylverState {
    pub fn sync_image_copy_cursors(&mut self) {
        let current_sig = current_cursor_signature(&self.cursor_status);
        let cursor_image_changed = self
            .image_capture
            .last_cursor_signature
            .as_ref()
            .is_some_and(|prev| *prev != current_sig);
        self.image_capture.last_cursor_signature = Some(current_sig);

        let pointer_tuple = (self.pointer_location.x, self.pointer_location.y);
        let pointer_moved = self
            .image_capture
            .last_pointer_location
            .is_none_or(|(px, py)| {
                (px - pointer_tuple.0).abs() > f64::EPSILON
                    || (py - pointer_tuple.1).abs() > f64::EPSILON
            });
        self.image_capture.last_pointer_location = Some(pointer_tuple);

        if self.image_capture.cursor_sessions.is_empty()
            && !self
                .image_capture
                .sessions
                .values()
                .any(ImageCopySession::tracks_cursor)
        {
            return;
        }
        if self.capture_blocked() {
            self.image_capture.abort_all_for_session_lock();
            return;
        }

        if cursor_image_changed {
            self.image_capture.mark_cursor_dirty(true);
            self.refresh_paint_cursor_rects_after_image_change();
        } else if pointer_moved {
            self.mark_paint_cursor_sessions_for_pointer_move();
        }

        let sprite = resolve_current_cursor_sprite(&self.cursor_status);
        let pointer = self.pointer_location;
        let cursor_ids: Vec<ImageCopyCursorSessionId> =
            self.image_capture.cursor_sessions.keys().copied().collect();

        for cursor_id in cursor_ids {
            self.sync_cursor_session(cursor_id, pointer, sprite.as_ref());
        }
    }

    fn refresh_paint_cursor_rects_after_image_change(&mut self) {
        let targets: Vec<(ImageCopySessionId, CaptureSourceTarget)> = self
            .image_capture
            .sessions
            .iter()
            .filter(|(_, s)| s.tracks_damage() && s.paint_cursors())
            .map(|(&id, s)| (id, s.target.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        let sprite = resolve_current_cursor_sprite(&self.cursor_status);
        let pointer = self.pointer_location;
        for (session_id, target) in targets {
            let new_rect = resolve_target_geometry(self, &target).and_then(|geom| {
                sprite
                    .as_ref()
                    .and_then(|spr| cursor_rect(&geom, pointer, spr))
            });
            if let Some(session) = self.image_capture.sessions.get_mut(&session_id) {
                session.last_cursor_rect = new_rect;
                session.last_cursor_inside = new_rect.is_some();
            }
        }
    }

    fn mark_paint_cursor_sessions_for_pointer_move(&mut self) {
        let targets: Vec<(ImageCopySessionId, CaptureSourceTarget)> = self
            .image_capture
            .sessions
            .iter()
            .filter(|(_, s)| s.tracks_damage() && s.paint_cursors())
            .map(|(&id, s)| (id, s.target.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        let sprite = resolve_current_cursor_sprite(&self.cursor_status);
        let pointer = self.pointer_location;
        for (session_id, target) in targets {
            let (new_rect, bounds) = match resolve_target_geometry(self, &target) {
                Some(geom) => (
                    sprite
                        .as_ref()
                        .and_then(|spr| cursor_rect(&geom, pointer, spr)),
                    (geom.crop.width, geom.crop.height),
                ),
                None => (None, (0, 0)),
            };
            self.image_capture
                .update_paint_cursor_rect(session_id, new_rect, bounds);
        }
    }

    fn sync_cursor_session(
        &mut self,
        cursor_id: ImageCopyCursorSessionId,
        pointer: smithay::utils::Point<f64, smithay::utils::Logical>,
        sprite: Option<&CursorSprite>,
    ) {
        let Some((target, stopped)) = self
            .image_capture
            .cursor_sessions
            .get(&cursor_id)
            .map(|c| (c.target.clone(), c.stopped))
        else {
            return;
        };
        if stopped {
            return;
        }
        let Some(geom) = resolve_target_geometry(self, &target) else {
            self.image_capture.stop_sessions_matching(|t| *t == target);
            return;
        };

        let inside_state = sprite.and_then(|spr| cursor_position(&geom, pointer, spr));
        if let Some(cursor) = self.image_capture.cursor_sessions.get_mut(&cursor_id) {
            cursor.update(inside_state);
        }
    }
}

fn current_cursor_signature(status: &CursorImageStatus) -> CursorSignature {
    match status {
        CursorImageStatus::Hidden => CursorSignature::Hidden,
        CursorImageStatus::Named(icon) => CursorSignature::Named(*icon),
        CursorImageStatus::Surface(surf) => {
            let hotspot = compositor::with_states(surf, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|data| {
                        let guard = data
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (guard.hotspot.x, guard.hotspot.y)
                    })
                    .unwrap_or((0, 0))
            });
            CursorSignature::Surface {
                object_id: surf.id().protocol_id(),
                hotspot,
            }
        }
    }
}

pub(super) fn resolve_current_cursor_sprite(status: &CursorImageStatus) -> Option<CursorSprite> {
    match status {
        CursorImageStatus::Hidden => None,
        CursorImageStatus::Named(icon) => Some(fallback_cursor_sprite(*icon)),
        CursorImageStatus::Surface(surf) => {
            let mut sprite = fallback_cursor_sprite(CursorIcon::Default);
            let hotspot = compositor::with_states(surf, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .map(|data| {
                        let guard = data
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        (guard.hotspot.x, guard.hotspot.y)
                    })
                    .unwrap_or((sprite.hotspot_x, sprite.hotspot_y))
            });
            sprite.hotspot_x = hotspot.0;
            sprite.hotspot_y = hotspot.1;
            Some(sprite)
        }
    }
}
