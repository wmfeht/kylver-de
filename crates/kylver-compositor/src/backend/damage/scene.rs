// SPDX-License-Identifier: MIT

//! Scene differencing before output clipping and buffer-age accumulation.

use std::collections::{HashMap, HashSet};

use kylver_gpu::PhysicalRect;

use super::{OutputSceneSnapshot, TrackedDamageElement};

/// Restacking shared elements invalidates the entire output (`None`).
pub(super) fn changed_regions(
    prev: &OutputSceneSnapshot,
    current: &OutputSceneSnapshot,
) -> Option<Vec<PhysicalRect>> {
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
        damage.add_element(removed);
    }
    for element in &current.elements {
        match prev_index.get(&element.key) {
            Some(&idx) => damage.add_changes(&prev.elements[idx], element),
            None => damage.add_element(element),
        }
    }
    if !damage.rects.is_empty() {
        damage.expand_blur(&current.elements);
    }
    Some(damage.rects)
}

#[derive(Default)]
struct Regions {
    rects: Vec<PhysicalRect>,
}

impl Regions {
    fn add(&mut self, rect: PhysicalRect) {
        if !rect.is_empty() {
            self.rects.push(rect);
        }
    }

    fn add_halo(&mut self, element: &TrackedDamageElement) {
        if let Some(halo) = element.blur_halo_bounds {
            self.add(halo);
        }
    }

    fn add_element(&mut self, element: &TrackedDamageElement) {
        self.add(element.visual_bounds);
        self.add_halo(element);
    }

    fn add_changes(&mut self, prev: &TrackedDamageElement, current: &TrackedDamageElement) {
        let structure_changed = prev.visual_bounds != current.visual_bounds
            || prev.content_bounds != current.content_bounds
            || prev.blur_halo_bounds != current.blur_halo_bounds
            || prev.state_hash != current.state_hash;
        if structure_changed {
            // Preserve insertion order for tie-breaking during clip coalescing.
            self.add(prev.visual_bounds);
            self.add(current.visual_bounds);
            self.add_halo(prev);
            self.add_halo(current);
        } else if prev.surface_commit != current.surface_commit {
            self.add_commit(current);
        }
    }

    fn add_commit(&mut self, element: &TrackedDamageElement) {
        if let Some(rects) = &element.committed_damage {
            for &rect in rects {
                self.add(rect);
            }
        } else {
            self.add(element.content_bounds.unwrap_or(element.visual_bounds));
        }
    }

    // A newly damaged panel may overlap another panel visited earlier in the pass.
    fn expand_blur(&mut self, elements: &[TrackedDamageElement]) {
        let mut panels: Vec<_> = elements
            .iter()
            .filter_map(|e| e.blur_halo_bounds.map(|halo| (e.visual_bounds, halo)))
            .collect();
        while !panels.is_empty() {
            let remaining = panels.len();
            panels.retain(|&(visual, halo)| {
                if !self.rects.iter().any(|r| r.intersects(halo)) {
                    return true;
                }
                self.add(visual);
                self.add(halo);
                false
            });
            if panels.len() == remaining {
                break;
            }
        }
    }
}
