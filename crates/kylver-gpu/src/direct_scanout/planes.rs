// SPDX-License-Identifier: MIT

//! Deterministic overlay matching, preferring unused planes before rerouting.
use super::{
    OverlayBlockerKind, OverlayPlaneAssignment, OverlayPlaneCaps, OverlayPromotionCandidate,
};

/// Assigns each promotable overlay candidate to a distinct compatible hardware overlay plane using
/// deterministic augmenting-path bipartite matching.
pub(super) fn assign_overlay_planes(
    overlay_planes: &[OverlayPlaneCaps],
    to_promote: &[OverlayPromotionCandidate],
) -> Result<Vec<OverlayPlaneAssignment>, OverlayBlockerKind> {
    if to_promote.is_empty() {
        return Ok(Vec::new());
    }

    let unique_planes = distinct_planes(overlay_planes);
    let mut matching = PlaneMatching {
        overlays: to_promote,
        planes: &unique_planes,
        overlay_for_plane: vec![None; unique_planes.len()],
        plane_for_overlay: vec![None; to_promote.len()],
    };
    for (idx, overlay) in to_promote.iter().enumerate() {
        if !matching.augment(idx, &mut vec![false; unique_planes.len()]) {
            return Err(overlay.kind);
        }
    }
    matching.assignments()
}

fn distinct_planes(overlay_planes: &[OverlayPlaneCaps]) -> Vec<&OverlayPlaneCaps> {
    // Deduplicate overlay planes by `plane_index` while preserving caller order so no two
    // assignments can ever target the same hardware plane index.
    let mut unique_planes: Vec<&OverlayPlaneCaps> = Vec::with_capacity(overlay_planes.len());
    for plane in overlay_planes {
        if !unique_planes
            .iter()
            .any(|existing| existing.plane_index == plane.plane_index)
        {
            unique_planes.push(plane);
        }
    }
    unique_planes
}

struct PlaneMatching<'a> {
    overlays: &'a [OverlayPromotionCandidate],
    planes: &'a [&'a OverlayPlaneCaps],
    overlay_for_plane: Vec<Option<usize>>,
    plane_for_overlay: Vec<Option<usize>>,
}

impl PlaneMatching<'_> {
    fn compatible(&self, plane: usize, overlay: usize) -> bool {
        let caps = self.planes[plane];
        caps.supports_alpha && caps.supports_format(self.overlays[overlay].format)
    }

    fn bind(&mut self, plane: usize, overlay: usize) {
        self.overlay_for_plane[plane] = Some(overlay);
        self.plane_for_overlay[overlay] = Some(plane);
    }

    fn augment(&mut self, overlay: usize, visited: &mut [bool]) -> bool {
        let free = (0..self.planes.len()).find(|&i| {
            !visited[i] && self.overlay_for_plane[i].is_none() && self.compatible(i, overlay)
        });
        if let Some(i) = free {
            visited[i] = true;
            self.bind(i, overlay);
            return true;
        }
        self.reroute(overlay, visited)
    }

    fn reroute(&mut self, overlay: usize, visited: &mut [bool]) -> bool {
        for i in 0..self.planes.len() {
            if visited[i] || !self.compatible(i, overlay) {
                continue;
            }
            visited[i] = true;
            if let Some(prev) = self.overlay_for_plane[i]
                && self.augment(prev, visited)
            {
                self.bind(i, overlay);
                return true;
            }
        }
        false
    }

    fn assignments(&self) -> Result<Vec<OverlayPlaneAssignment>, OverlayBlockerKind> {
        let mut assignments = Vec::with_capacity(self.overlays.len());
        for (overlay_idx, overlay) in self.overlays.iter().enumerate() {
            let Some(plane_slot) = self.plane_for_overlay[overlay_idx] else {
                return Err(overlay.kind);
            };
            assignments.push(OverlayPlaneAssignment {
                plane_index: self.planes[plane_slot].plane_index,
                panel_id: overlay.panel_id,
                dst_rect: overlay.rect,
                format: overlay.format,
            });
        }
        Ok(assignments)
    }
}
