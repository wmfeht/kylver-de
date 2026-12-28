// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_gpu::PhysicalRect;

use super::{DamageElementKey, OutputSceneSnapshot, TrackedDamageElement};

pub(super) struct ChangedRegions {
    pub(super) rects: Vec<PhysicalRect>,
    pub(super) blur_halo_hit: bool,
}

pub(super) fn changed_regions(
    prev: &OutputSceneSnapshot,
    current: &OutputSceneSnapshot,
) -> Option<ChangedRegions> {
    let prev_index: HashMap<_, _> = prev
        .elements
        .iter()
        .enumerate()
        .map(|(idx, e)| (e.key, idx))
        .collect();
    let positions = current
        .elements
        .iter()
        .filter_map(|e| prev_index.get(&e.key));
    if !positions.is_sorted() {
        return None;
    }

    let current_keys: HashSet<_> = current.elements.iter().map(|e| e.key).collect();
    let mut damage = Regions::default();
    for removed in prev
        .elements
        .iter()
        .filter(|e| !current_keys.contains(&e.key))
    {
        damage.add_element(0, removed);
    }
    for (idx, element) in current.elements.iter().enumerate() {
        match prev_index.get(&element.key) {
            Some(&prev_idx) => damage.add_changes(idx, &prev.elements[prev_idx], element),
            None => damage.add_element(idx, element),
        }
    }
    if !damage.tagged.is_empty() {
        damage.expand_blur(&current.elements);
    }
    Some(ChangedRegions {
        rects: damage.tagged.into_iter().map(|(_, rect)| rect).collect(),
        blur_halo_hit: damage.blur_halo_hit,
    })
}

#[derive(Default)]
struct Regions {
    tagged: Vec<(usize, PhysicalRect)>,
    blur_halo_hit: bool,
}

impl Regions {
    fn add(&mut self, z_layer: usize, rect: PhysicalRect) {
        if !rect.is_empty() {
            self.tagged.push((z_layer, rect));
        }
    }

    fn add_halo(&mut self, z_layer: usize, element: &TrackedDamageElement) {
        if let Some(halo) = element.blur_halo_bounds {
            self.blur_halo_hit = true;
            self.add(z_layer, halo);
        }
    }

    fn add_element(&mut self, z_layer: usize, element: &TrackedDamageElement) {
        self.add(z_layer, element.visual_bounds);
        self.add_halo(z_layer, element);
    }

    fn can_diff_chrome_ring(prev: &TrackedDamageElement, current: &TrackedDamageElement) -> bool {
        matches!(current.key, DamageElementKey::WindowChrome(_))
            && prev.state_hash == current.state_hash
            && prev.content_bounds == current.content_bounds
            && prev.blur_halo_bounds.is_none()
            && current.blur_halo_bounds.is_none()
            && prev.committed_damage.is_some()
            && current.committed_damage.is_some()
    }

    fn is_structure_changed(prev: &TrackedDamageElement, current: &TrackedDamageElement) -> bool {
        prev.visual_bounds != current.visual_bounds
            || prev.content_bounds != current.content_bounds
            || prev.blur_halo_bounds != current.blur_halo_bounds
            || prev.state_hash != current.state_hash
    }

    fn add_ring_strips(&mut self, z_layer: usize, element: &TrackedDamageElement) {
        if let Some(rects) = &element.committed_damage {
            for &rect in rects {
                self.add(z_layer, rect);
            }
        }
    }

    fn try_add_chrome_ring_changes(
        &mut self,
        idx: usize,
        prev: &TrackedDamageElement,
        current: &TrackedDamageElement,
    ) -> bool {
        if !Self::can_diff_chrome_ring(prev, current) {
            return false;
        }
        if prev.surface_commit != current.surface_commit
            || prev.visual_bounds != current.visual_bounds
        {
            self.add_ring_strips(idx, prev);
            self.add_ring_strips(idx, current);
        }
        true
    }

    fn add_changes(
        &mut self,
        idx: usize,
        prev: &TrackedDamageElement,
        current: &TrackedDamageElement,
    ) {
        if self.try_add_chrome_ring_changes(idx, prev, current) {
            return;
        }
        if Self::is_structure_changed(prev, current) {
            // Preserve insertion order for tie-breaking during clip coalescing.
            self.add(idx, prev.visual_bounds);
            self.add(idx, current.visual_bounds);
            self.add_halo(idx, prev);
            self.add_halo(idx, current);
        } else if prev.surface_commit != current.surface_commit {
            // Commit-only foreground changes sit above `idx` so a blurred panel's own commit
            // does not invalidate its cached backdrop, while still affecting higher panels.
            self.add_commit(idx.saturating_add(1), current);
        }
    }

    fn add_commit(&mut self, z_layer: usize, element: &TrackedDamageElement) {
        if let Some(rects) = &element.committed_damage {
            for &rect in rects {
                self.add(z_layer, rect);
            }
        } else {
            self.add(
                z_layer,
                element.content_bounds.unwrap_or(element.visual_bounds),
            );
        }
    }

    // A newly damaged panel may overlap another panel visited earlier in the pass.
    fn expand_blur(&mut self, elements: &[TrackedDamageElement]) {
        let mut panels: Vec<_> = elements
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| e.blur_halo_bounds.map(|halo| (idx, e.visual_bounds, halo)))
            .collect();
        while !panels.is_empty() {
            let remaining = panels.len();
            panels.retain(|&(panel_idx, visual, halo)| {
                let behind_hit = self
                    .tagged
                    .iter()
                    .any(|&(z, r)| z <= panel_idx && r.intersects(halo));
                if !behind_hit {
                    return true;
                }
                self.blur_halo_hit = true;
                let above = panel_idx.saturating_add(1);
                self.add(above, visual);
                self.add(above, halo);
                false
            });
            if panels.len() == remaining {
                break;
            }
        }
    }
}
