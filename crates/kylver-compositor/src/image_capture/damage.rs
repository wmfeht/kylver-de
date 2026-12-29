// SPDX-License-Identifier: MIT

use kylver_gpu::{CaptureTargetContents, PhysicalRect};

use crate::backend::damage::{FrameDamage, coalesce_damage_rects};

pub const MAX_CAPTURE_DAMAGE_RECTS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SessionDamage {
    #[default]
    None,
    Full,
    Rects(Vec<PhysicalRect>),
}

impl SessionDamage {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::None => true,
            Self::Full => false,
            Self::Rects(rects) => rects.is_empty(),
        }
    }

    #[must_use]
    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full)
    }

    #[must_use]
    pub fn is_due(&self, has_delivered_frame: bool) -> bool {
        !has_delivered_frame || !self.is_empty()
    }

    pub fn mark_full(&mut self) {
        *self = Self::Full;
    }

    pub fn take(&mut self) -> Self {
        std::mem::take(self)
    }

    pub fn add_rect(&mut self, rect: PhysicalRect, bounds: (u32, u32)) {
        self.add_rects(std::slice::from_ref(&rect), bounds);
    }

    pub fn add_rects(&mut self, rects: &[PhysicalRect], bounds: (u32, u32)) {
        if rects.is_empty() || matches!(self, Self::Full) {
            return;
        }
        if bounds.0 == 0 || bounds.1 == 0 {
            *self = Self::Full;
            return;
        }
        let mut combined = match std::mem::take(self) {
            Self::None => Vec::with_capacity(rects.len()),
            Self::Full => {
                *self = Self::Full;
                return;
            }
            Self::Rects(mut existing) => {
                existing.reserve(rects.len());
                existing
            }
        };
        combined.extend_from_slice(rects);
        *self = from_frame_damage(coalesce_damage_rects(
            &combined,
            bounds.0,
            bounds.1,
            MAX_CAPTURE_DAMAGE_RECTS,
        ));
    }

    pub fn merge_from(&mut self, other: &Self, bounds: (u32, u32)) {
        match other {
            Self::None => {}
            Self::Full => *self = Self::Full,
            Self::Rects(rects) => self.add_rects(rects, bounds),
        }
    }

    pub fn restore(&mut self, prior: &Self, bounds: (u32, u32)) {
        self.merge_from(prior, bounds);
    }

    #[must_use]
    pub fn to_protocol_rects(
        &self,
        bounds: (u32, u32),
        has_delivered_frame: bool,
    ) -> Vec<PhysicalRect> {
        let (width, height) = bounds;
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let full = PhysicalRect::new(0, 0, width, height);
        if !has_delivered_frame || matches!(self, Self::Full) {
            return vec![full];
        }
        let Self::Rects(rects) = self else {
            return Vec::new();
        };
        if rects.is_empty() {
            return Vec::new();
        }
        match coalesce_damage_rects(rects, width, height, MAX_CAPTURE_DAMAGE_RECTS) {
            FrameDamage::Full => vec![full],
            FrameDamage::Rects(out) => out,
        }
    }

    #[must_use]
    pub fn bounding_rect(&self, bounds: (u32, u32)) -> Option<[u32; 4]> {
        let (width, height) = bounds;
        if width == 0 || height == 0 {
            return None;
        }
        match self {
            Self::None => None,
            Self::Full => Some([0, 0, width, height]),
            Self::Rects(rects) => rect_list_bounds(rects, width, height),
        }
    }
}

#[must_use]
pub fn from_frame_damage(damage: FrameDamage) -> SessionDamage {
    match damage {
        FrameDamage::Full => SessionDamage::Full,
        FrameDamage::Rects(rects) if rects.is_empty() => SessionDamage::None,
        FrameDamage::Rects(rects) => SessionDamage::Rects(rects),
    }
}

#[must_use]
pub fn union_session_and_client_damage(
    session_damage: &SessionDamage,
    client_damage_rects: &[[i32; 4]],
    bounds: (u32, u32),
    has_delivered_frame: bool,
) -> (Vec<PhysicalRect>, CaptureTargetContents) {
    let (width, height) = bounds;
    if width == 0 || height == 0 {
        return (Vec::new(), CaptureTargetContents::Discard);
    }
    let full = PhysicalRect::new(0, 0, width, height);
    if !has_delivered_frame || session_damage.is_full() || client_damage_rects.is_empty() {
        return (vec![full], CaptureTargetContents::Discard);
    }
    let Some(client_rects) = validate_client_damage_rects(client_damage_rects, width, height)
    else {
        return (vec![full], CaptureTargetContents::Discard);
    };
    let mut combined = client_rects;
    if let SessionDamage::Rects(session_rects) = session_damage {
        combined.extend_from_slice(session_rects);
    }
    match coalesce_damage_rects(&combined, width, height, MAX_CAPTURE_DAMAGE_RECTS) {
        FrameDamage::Full => (vec![full], CaptureTargetContents::Discard),
        FrameDamage::Rects(rects) if rects.is_empty() => {
            (vec![full], CaptureTargetContents::Discard)
        }
        FrameDamage::Rects(rects) => (rects, CaptureTargetContents::Preserve),
    }
}

fn validate_client_damage_rects(
    raw: &[[i32; 4]],
    width: u32,
    height: u32,
) -> Option<Vec<PhysicalRect>> {
    let max_x = i64::from(width);
    let max_y = i64::from(height);
    let mut valid = Vec::with_capacity(raw.len());
    for &[x, y, w, h] in raw {
        if w <= 0 || h <= 0 {
            return None;
        }
        let x0 = i64::from(x).clamp(0, max_x);
        let y0 = i64::from(y).clamp(0, max_y);
        let x1 = i64::from(x).saturating_add(i64::from(w)).clamp(0, max_x);
        let y1 = i64::from(y).saturating_add(i64::from(h)).clamp(0, max_y);
        if x1 > x0 && y1 > y0 {
            let rx = u32::try_from(x0).ok()?;
            let ry = u32::try_from(y0).ok()?;
            let rw = u32::try_from(x1 - x0).ok()?;
            let rh = u32::try_from(y1 - y0).ok()?;
            valid.push(PhysicalRect::new(rx, ry, rw, rh));
        }
    }
    (!valid.is_empty()).then_some(valid)
}

#[must_use]
pub fn rect_list_bounds(rects: &[PhysicalRect], width: u32, height: u32) -> Option<[u32; 4]> {
    let mut min_x = width;
    let mut min_y = height;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    for r in rects {
        if r.width == 0 || r.height == 0 {
            continue;
        }
        let x0 = r.x.min(width);
        let y0 = r.y.min(height);
        let x1 = r.x.saturating_add(r.width).min(width);
        let y1 = r.y.saturating_add(r.height).min(height);
        if x1 > x0 && y1 > y0 {
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        }
    }
    (max_x > min_x && max_y > min_y).then_some([min_x, min_y, max_x - min_x, max_y - min_y])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_damage_accumulates_and_coalesces_within_cap() {
        let bounds = (1920, 1080);
        let mut fast = SessionDamage::None;
        let mut slow = SessionDamage::None;
        for i in 0..24u32 {
            let rect = PhysicalRect::new(i * 40, (i % 4) * 80, 16, 16);
            fast.add_rect(rect, bounds);
            slow.add_rect(rect, bounds);
            let fast_taken = fast.take();
            assert!(!fast_taken.is_empty());
            assert!(fast.is_empty());
        }
        let slow_rects = slow.to_protocol_rects(bounds, true);
        assert!(!slow_rects.is_empty());
        assert!(slow_rects.len() <= MAX_CAPTURE_DAMAGE_RECTS);
    }

    #[test]
    fn session_damage_restore_merges_prior_with_mid_flight_rects() {
        let bounds = (400, 300);
        let mut session = SessionDamage::None;
        let prior = SessionDamage::Rects(vec![PhysicalRect::new(10, 10, 20, 20)]);
        session.add_rect(PhysicalRect::new(200, 150, 30, 30), bounds);
        session.restore(&prior, bounds);
        let rects = session.to_protocol_rects(bounds, true);
        assert_eq!(rects.len(), 2);
        assert!(rects.contains(&PhysicalRect::new(10, 10, 20, 20)));
        assert!(rects.contains(&PhysicalRect::new(200, 150, 30, 30)));
        session.restore(&SessionDamage::Full, bounds);
        assert!(session.is_full());
    }

    #[test]
    fn union_session_and_client_damage_handles_preserve_and_discard() {
        let bounds = (640, 480);
        let session_rects = SessionDamage::Rects(vec![PhysicalRect::new(10, 10, 20, 20)]);

        let (rects, contents) =
            union_session_and_client_damage(&session_rects, &[[100, 120, 40, 50]], bounds, true);
        assert_eq!(contents, CaptureTargetContents::Preserve);
        assert_eq!(rects.len(), 2);
        assert!(rects.contains(&PhysicalRect::new(10, 10, 20, 20)));
        assert!(rects.contains(&PhysicalRect::new(100, 120, 40, 50)));

        let (_, first_frame) =
            union_session_and_client_damage(&session_rects, &[[100, 120, 40, 50]], bounds, false);
        assert_eq!(first_frame, CaptureTargetContents::Discard);

        let (_, empty_client) = union_session_and_client_damage(&session_rects, &[], bounds, true);
        assert_eq!(empty_client, CaptureTargetContents::Discard);

        let (_, invalid_client) =
            union_session_and_client_damage(&session_rects, &[[0, 0, -5, 10]], bounds, true);
        assert_eq!(invalid_client, CaptureTargetContents::Discard);

        let (full_rects, full_session) = union_session_and_client_damage(
            &SessionDamage::Full,
            &[[10, 10, 20, 20]],
            bounds,
            true,
        );
        assert_eq!(full_session, CaptureTargetContents::Discard);
        assert_eq!(full_rects, vec![PhysicalRect::new(0, 0, 640, 480)]);

        let (_, covers_output) =
            union_session_and_client_damage(&session_rects, &[[0, 0, 640, 480]], bounds, true);
        assert_eq!(covers_output, CaptureTargetContents::Discard);
    }
}
