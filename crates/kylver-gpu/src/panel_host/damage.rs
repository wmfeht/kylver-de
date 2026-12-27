// SPDX-License-Identifier: MIT

use std::collections::VecDeque;

use rune::render::{Instance, Kind};

use crate::PhysicalRect;

const DAMAGE_HISTORY_LEN: usize = 16;
const MAX_DAMAGE_RECTS: usize = 8;
const MERGE_GAP_PX: u32 = 16;
const FULL_DAMAGE_AREA_NUMERATOR: u64 = 3;
const FULL_DAMAGE_AREA_DENOMINATOR: u64 = 5;

#[derive(Clone, Copy, Debug)]
pub(super) struct PanelBounds {
    width: u32,
    height: u32,
    width_i32: i32,
    height_i32: i32,
}

impl PanelBounds {
    fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            width,
            height,
            width_i32: i32::try_from(width).ok()?,
            height_i32: i32::try_from(height).ok()?,
        })
    }

    fn area(self) -> u64 {
        u64::from(self.width).saturating_mul(u64::from(self.height))
    }

    fn instance_rect(self, inst: &Instance) -> Option<PhysicalRect> {
        let [x0, y0, x1, y1] = inst.pixel_bounds(self.width_i32, self.height_i32);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some(PhysicalRect::new(
            u32::try_from(x0).ok()?,
            u32::try_from(y0).ok()?,
            u32::try_from(x1 - x0).ok()?,
            u32::try_from(y1 - y0).ok()?,
        ))
    }
}

#[derive(Debug, Default)]
pub(super) struct PanelDamageHistory {
    base_seq: Option<u32>,
    entries: VecDeque<(u32, Option<Vec<PhysicalRect>>)>,
}

impl PanelDamageHistory {
    pub(super) fn clear(&mut self) {
        self.base_seq = None;
        self.entries.clear();
    }

    pub(super) fn record(&mut self, frame_seq: u32, rects: Option<Vec<PhysicalRect>>) {
        if self.entries.len() == DAMAGE_HISTORY_LEN
            && let Some((evicted_seq, _)) = self.entries.pop_front()
        {
            self.base_seq = Some(evicted_seq);
        }
        self.entries.push_back((frame_seq, rects));
    }

    pub(super) fn damage_since(
        &self,
        prev_seq: u32,
        current_seq: u32,
        panel_size: (u32, u32),
    ) -> Option<Vec<PhysicalRect>> {
        if prev_seq == current_seq {
            return Some(Vec::new());
        }
        if self.entries.back().map(|(seq, _)| *seq) != Some(current_seq) {
            return None;
        }
        let bounds = PanelBounds::new(panel_size.0, panel_size.1)?;
        let start = self.start_index_after(prev_seq)?;
        let mut combined = Vec::new();
        for (_, entry) in self.entries.iter().skip(start) {
            combined.extend_from_slice(entry.as_ref()?);
        }
        coalesce_panel_rects(combined, bounds)
    }

    fn start_index_after(&self, prev_seq: u32) -> Option<usize> {
        if self.base_seq == Some(prev_seq) {
            return Some(0);
        }
        self.entries
            .iter()
            .position(|(seq, _)| *seq == prev_seq)
            .map(|idx| idx + 1)
    }
}

pub(super) fn diff_instance_damage(
    prev: &[Instance],
    next: &[Instance],
    size: (u32, u32),
) -> Option<Vec<PhysicalRect>> {
    let bounds = PanelBounds::new(size.0, size.1)?;
    if has_global_dependency(prev) || has_global_dependency(next) {
        return None;
    }

    let prefix = common_prefix_len(prev, next);
    if prefix == prev.len() && prefix == next.len() {
        return Some(Vec::new());
    }
    let suffix = common_suffix_len(&prev[prefix..], &next[prefix..]);

    let rects = if prev.len() == next.len() {
        SameLenDiff::new(bounds).collect(prev, next)?
    } else {
        collect_changed_slice_damage(
            bounds,
            &prev[..prefix],
            &prev[prefix..prev.len() - suffix],
            &next[prefix..next.len() - suffix],
        )?
    };
    coalesce_panel_rects(rects, bounds)
}

fn instances_equal(a: &Instance, b: &Instance) -> bool {
    bytemuck::bytes_of(a) == bytemuck::bytes_of(b)
}

fn has_global_dependency(instances: &[Instance]) -> bool {
    instances
        .iter()
        .any(|inst| matches!(inst.kind(), Some(Kind::BackdropBlur | Kind::Effect)))
}

fn layer_has_spatial_spread(inst: &Instance) -> bool {
    !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.params[2].is_finite()
        || inst.params[2] != 0.0
        || inst.params[3] != 0.0
        || inst.layer_transform().is_some()
}

fn common_prefix_len(prev: &[Instance], next: &[Instance]) -> usize {
    prev.iter()
        .zip(next.iter())
        .take_while(|(a, b)| instances_equal(a, b))
        .count()
}

fn common_suffix_len(prev: &[Instance], next: &[Instance]) -> usize {
    prev.iter()
        .rev()
        .zip(next.iter().rev())
        .take_while(|(a, b)| instances_equal(a, b))
        .count()
}

#[derive(Clone, Copy)]
struct LayerFrame {
    spatial: bool,
    all_dirty: bool,
}

struct SameLenDiff {
    bounds: PanelBounds,
    stack: Vec<LayerFrame>,
    rects: Vec<PhysicalRect>,
}

impl SameLenDiff {
    fn new(bounds: PanelBounds) -> Self {
        Self {
            bounds,
            stack: Vec::new(),
            rects: Vec::new(),
        }
    }

    fn collect(mut self, prev: &[Instance], next: &[Instance]) -> Option<Vec<PhysicalRect>> {
        for (a, b) in prev.iter().zip(next.iter()) {
            self.visit_pair(a, b)?;
        }
        self.stack.is_empty().then_some(self.rects)
    }

    fn visit_pair(&mut self, a: &Instance, b: &Instance) -> Option<()> {
        let (ka, kb) = (a.kind(), b.kind());
        if ka == Some(Kind::Layer) || kb == Some(Kind::Layer) {
            return self.push_layer(a, b);
        }
        if ka == Some(Kind::LayerEnd) || kb == Some(Kind::LayerEnd) {
            return (ka == Some(Kind::LayerEnd) && kb == Some(Kind::LayerEnd))
                .then(|| self.stack.pop())
                .flatten()
                .map(|_| ());
        }
        self.visit_leaf(a, b)
    }

    fn push_layer(&mut self, a: &Instance, b: &Instance) -> Option<()> {
        if a.kind() != Some(Kind::Layer) || b.kind() != Some(Kind::Layer) {
            return None;
        }
        let parent = self.stack.last().copied().unwrap_or(LayerFrame {
            spatial: false,
            all_dirty: false,
        });
        let spatial = parent.spatial || layer_has_spatial_spread(a) || layer_has_spatial_spread(b);
        let all_dirty = parent.all_dirty || !instances_equal(a, b);
        if all_dirty && spatial {
            return None;
        }
        self.stack.push(LayerFrame { spatial, all_dirty });
        Some(())
    }

    fn visit_leaf(&mut self, a: &Instance, b: &Instance) -> Option<()> {
        let top = self.stack.last().copied();
        let dirty = !instances_equal(a, b) || top.is_some_and(|f| f.all_dirty);
        if !dirty {
            return Some(());
        }
        if top.is_some_and(|f| f.spatial) {
            return None;
        }
        self.push_rect(a);
        self.push_rect(b);
        Some(())
    }

    fn push_rect(&mut self, inst: &Instance) {
        if let Some(rect) = self.bounds.instance_rect(inst) {
            self.rects.push(rect);
        }
    }
}

fn layer_depth_balanced(slice: &[Instance]) -> bool {
    let mut depth = 0_usize;
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => {
                let Some(next_depth) = depth.checked_sub(1) else {
                    return false;
                };
                depth = next_depth;
            }
            _ => {}
        }
    }
    depth == 0
}

fn collect_changed_slice_damage(
    bounds: PanelBounds,
    prefix: &[Instance],
    prev_mid: &[Instance],
    next_mid: &[Instance],
) -> Option<Vec<PhysicalRect>> {
    if !layer_depth_balanced(prefix) {
        return None;
    }
    let mut rects = Vec::new();
    for inst in prev_mid.iter().chain(next_mid.iter()) {
        if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
            return None;
        }
        if let Some(r) = bounds.instance_rect(inst) {
            rects.push(r);
        }
    }
    Some(rects)
}

fn rects_near_or_overlapping(a: PhysicalRect, b: PhysicalRect) -> bool {
    let ax1 = a.right().saturating_add(MERGE_GAP_PX);
    let ay1 = a.bottom().saturating_add(MERGE_GAP_PX);
    let bx1 = b.right().saturating_add(MERGE_GAP_PX);
    let by1 = b.bottom().saturating_add(MERGE_GAP_PX);
    a.x <= bx1 && b.x <= ax1 && a.y <= by1 && b.y <= ay1
}

fn insert_coalesced_rect(merged: &mut Vec<PhysicalRect>, mut rect: PhysicalRect) {
    let mut idx = 0;
    while idx < merged.len() {
        if rects_near_or_overlapping(merged[idx], rect) {
            rect = rect.union(merged.swap_remove(idx));
            idx = 0;
        } else {
            idx += 1;
        }
    }
    merged.push(rect);
}

fn merge_pair_with_min_waste(rects: &mut Vec<PhysicalRect>) {
    let mut best_pair = (0, 1);
    let mut best_waste = u64::MAX;
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            let u = rects[i].union(rects[j]);
            let waste = rect_area(u).saturating_sub(rect_area(rects[i]) + rect_area(rects[j]));
            if waste < best_waste {
                best_waste = waste;
                best_pair = (i, j);
            }
        }
    }
    let (i, j) = best_pair;
    let merged = rects[i].union(rects[j]);
    rects[i] = merged;
    rects.swap_remove(j);
}

fn rect_area(r: PhysicalRect) -> u64 {
    u64::from(r.width).saturating_mul(u64::from(r.height))
}

fn coalesce_panel_rects(raw: Vec<PhysicalRect>, bounds: PanelBounds) -> Option<Vec<PhysicalRect>> {
    let mut merged: Vec<PhysicalRect> = Vec::new();
    for rect in raw.into_iter().filter(|r| !r.is_empty()) {
        insert_coalesced_rect(&mut merged, rect);
    }

    while merged.len() > MAX_DAMAGE_RECTS {
        merge_pair_with_min_waste(&mut merged);
    }

    let total_area = bounds.area();
    let damaged_area: u64 = merged.iter().copied().map(rect_area).sum();
    if total_area > 0
        && damaged_area.saturating_mul(FULL_DAMAGE_AREA_DENOMINATOR)
            > total_area.saturating_mul(FULL_DAMAGE_AREA_NUMERATOR)
    {
        return None;
    }

    Some(merged)
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable;
    use rune::render::{
        Instance, KIND_BACKDROP_BLUR, KIND_LAYER, KIND_LAYER_END, KIND_RECT, NO_CLIP,
    };

    use super::{DAMAGE_HISTORY_LEN, PanelDamageHistory, diff_instance_damage};
    use crate::PhysicalRect;

    fn rect_inst(rect: [f32; 4], r: f32) -> Instance {
        let mut inst = Instance::zeroed();
        inst.rect = rect;
        inst.clip = NO_CLIP;
        inst.fill = [r, 0.2, 0.2, 1.0];
        inst.params[1] = KIND_RECT;
        inst
    }

    fn layer_inst(blur_param: f32) -> Instance {
        let mut inst = Instance::zeroed();
        inst.rect = [0.0, 0.0, 200.0, 200.0];
        inst.clip = NO_CLIP;
        inst.params[1] = KIND_LAYER;
        inst.params[2] = blur_param;
        inst
    }

    fn layer_end_inst() -> Instance {
        let mut inst = Instance::zeroed();
        inst.params[1] = KIND_LAYER_END;
        inst
    }

    #[test]
    fn diff_handles_plain_and_spatial_layers_backdrop_blur_and_length_changes() {
        let bg = rect_inst([0.0, 0.0, 640.0, 360.0], 0.1);
        let a = rect_inst([40.0, 50.0, 32.0, 24.0], 0.2);
        let b = rect_inst([40.0, 50.0, 32.0, 24.0], 0.8);

        let plain_prev = [bg, layer_inst(0.0), a, layer_end_inst()];
        let plain_next = [bg, layer_inst(0.0), b, layer_end_inst()];
        let plain_dmg =
            diff_instance_damage(&plain_prev, &plain_next, (640, 360)).expect("plain layer diff");
        assert_eq!(plain_dmg, vec![PhysicalRect::new(39, 49, 34, 26)]);

        let blurred_prev = [bg, layer_inst(8.0), a, layer_end_inst()];
        let blurred_next = [bg, layer_inst(8.0), b, layer_end_inst()];
        assert_eq!(
            diff_instance_damage(&blurred_prev, &blurred_next, (640, 360)),
            None
        );

        let mut blur_node = rect_inst([10.0, 10.0, 50.0, 50.0], 0.5);
        blur_node.params[1] = KIND_BACKDROP_BLUR;
        assert_eq!(
            diff_instance_damage(&[bg, blur_node], &[bg, b], (640, 360)),
            None
        );

        let appended = diff_instance_damage(&[bg], &[bg, b], (640, 360)).expect("append diff");
        assert_eq!(appended, vec![PhysicalRect::new(39, 49, 34, 26)]);
    }

    #[test]
    fn damage_history_eviction_and_full_commit_fail_closed() {
        let mut history = PanelDamageHistory::default();
        let size = (640, 360);
        let r1 = PhysicalRect::new(10, 10, 20, 20);
        let r2 = PhysicalRect::new(200, 10, 20, 20);
        history.record(1, None);
        history.record(2, Some(vec![r1]));
        history.record(3, Some(vec![r2]));
        assert_eq!(history.damage_since(1, 3, size), Some(vec![r1, r2]));

        for seq in 4..=(DAMAGE_HISTORY_LEN as u32 + 4) {
            history.record(seq, Some(vec![r1]));
        }
        let latest = DAMAGE_HISTORY_LEN as u32 + 4;
        assert_eq!(history.damage_since(1, latest, size), None);
        assert_eq!(
            history.damage_since(latest - 1, latest, size),
            Some(vec![r1])
        );
    }
}
