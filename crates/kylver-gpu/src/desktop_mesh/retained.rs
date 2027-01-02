// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::desktop_widgets::animation::{
    Easing, EvalRequest, Keyframe, LoopDirection, TrackEvalContext, TrackKind, TrackSample,
};
use kylver_core::desktop_widgets::mesh::MeshGrid;
use kylver_protocol::desktop_widgets::{
    DesktopDrawRangeRecord, DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopWidgetRecord, TRACK_FLAG_ALTERNATE, TRACK_FLAG_REDUCED_MOTION_SNAP,
    TRACK_FLAG_REVERSE, TrackEasingWire, TrackKindWire, TrackPropertyKind, WIDGET_FLAG_PRIVATE,
    WIDGET_FLAG_VISIBLE, WireRect, validate_scene_revision,
};

use super::shader::build_validated_mesh_grid;

#[derive(Debug, Clone, PartialEq)]
pub struct RetainedMeshEntry {
    pub record: DesktopMeshRecord,
    pub grid: MeshGrid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesktopTrackSampleOutcome {
    pub has_active_tracks: bool,
    pub completed_tracks_mask: u64,
    pub damaged_widgets: Vec<u16>,
    pub damage_rects: Vec<WireRect>,
    pub sampled_values: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct RetainedDesktopPlane {
    header: DesktopSceneHeader,
    widgets: Vec<DesktopWidgetRecord>,
    meshes: Vec<RetainedMeshEntry>,
    tracks: Vec<DesktopTrackRecord>,
    draw_ranges: Vec<DesktopDrawRangeRecord>,
    prev_bounds_by_slot: BTreeMap<u16, WireRect>,
    last_track_values: Vec<f32>,
    completed_tracks_mask: u64,
    sample_revision: u64,
    gpu_epoch: u64,
}

impl RetainedDesktopPlane {
    pub fn from_revision(rev: DesktopSceneRevision) -> Result<Self, (u32, String)> {
        validate_scene_revision(&rev).map_err(|err| (0, err.to_string()))?;
        let mut meshes = Vec::with_capacity(rev.meshes.len());
        for (idx, mesh) in rev.meshes.iter().enumerate() {
            let grid = build_validated_mesh_grid(mesh)
                .map_err(|reason| (idx as u32, format!("invalid mesh {idx}: {reason}")))?;
            meshes.push(RetainedMeshEntry {
                record: mesh.clone(),
                grid,
            });
        }
        let prev_bounds_by_slot = rev
            .widgets
            .iter()
            .map(|w| (w.placement_slot, w.bounds))
            .collect();
        let track_count = rev.tracks.len();
        Ok(Self {
            header: rev.header,
            widgets: rev.widgets,
            meshes,
            tracks: rev.tracks,
            draw_ranges: rev.draw_ranges,
            prev_bounds_by_slot,
            last_track_values: vec![f32::NAN; track_count],
            completed_tracks_mask: 0,
            sample_revision: 1,
            gpu_epoch: 1,
        })
    }

    #[must_use]
    pub const fn header(&self) -> DesktopSceneHeader {
        self.header
    }

    #[must_use]
    pub fn widgets(&self) -> &[DesktopWidgetRecord] {
        &self.widgets
    }

    #[must_use]
    pub fn meshes(&self) -> &[RetainedMeshEntry] {
        &self.meshes
    }

    #[must_use]
    pub fn tracks(&self) -> &[DesktopTrackRecord] {
        &self.tracks
    }

    #[must_use]
    pub fn draw_ranges(&self) -> &[DesktopDrawRangeRecord] {
        &self.draw_ranges
    }

    #[must_use]
    pub const fn sample_revision(&self) -> u64 {
        self.sample_revision
    }

    #[must_use]
    pub const fn gpu_epoch(&self) -> u64 {
        self.gpu_epoch
    }

    #[must_use]
    pub const fn completed_tracks_mask(&self) -> u64 {
        self.completed_tracks_mask
    }

    #[must_use]
    pub fn has_private_widgets(&self) -> bool {
        self.widgets
            .iter()
            .any(|w| (w.flags & WIDGET_FLAG_PRIVATE) != 0)
    }

    #[must_use]
    pub fn visible_widget_mask(&self) -> u64 {
        let mut mask = 0_u64;
        for w in &self.widgets {
            if (w.flags & WIDGET_FLAG_VISIBLE) != 0 && w.placement_slot < 64 {
                mask |= 1_u64 << w.placement_slot;
            }
        }
        mask
    }

    pub fn apply_revision(
        &mut self,
        rev: DesktopSceneRevision,
    ) -> Result<Vec<WireRect>, (u32, String)> {
        let next = Self::from_revision(rev)?;
        let damage = self.compute_swap_damage(&next);
        let sample_rev = self.sample_revision.saturating_add(1);
        let gpu_epoch = self.gpu_epoch;
        *self = next;
        self.sample_revision = sample_rev;
        self.gpu_epoch = gpu_epoch;
        Ok(damage)
    }

    #[must_use]
    pub fn compute_swap_damage(&self, next: &Self) -> Vec<WireRect> {
        let next_by_slot: BTreeMap<u16, &DesktopWidgetRecord> =
            next.widgets.iter().map(|w| (w.placement_slot, w)).collect();
        let mut rects: Vec<WireRect> = self
            .widgets
            .iter()
            .filter_map(|old_w| {
                self.diff_widget_bounds(
                    next,
                    old_w,
                    next_by_slot.get(&old_w.placement_slot).copied(),
                )
            })
            .collect();
        rects.extend(
            next.widgets
                .iter()
                .filter(|new_w| !self.prev_bounds_by_slot.contains_key(&new_w.placement_slot))
                .map(|new_w| new_w.bounds),
        );
        rects
    }

    fn diff_widget_bounds(
        &self,
        next: &Self,
        old_w: &DesktopWidgetRecord,
        new_opt: Option<&DesktopWidgetRecord>,
    ) -> Option<WireRect> {
        let Some(new_w) = new_opt else {
            return Some(old_w.bounds);
        };
        let dirty = widget_record_changed(old_w, new_w)
            || self.widget_meshes_differ(next, old_w.placement_slot);
        dirty.then(|| union_wire_rect(old_w.bounds, new_w.bounds))
    }

    fn widget_meshes_differ(&self, next: &Self, slot: u16) -> bool {
        let old_iter = self.meshes.iter().filter(|m| m.record.widget_slot == slot);
        let new_iter = next.meshes.iter().filter(|m| m.record.widget_slot == slot);
        let old_vec: Vec<&DesktopMeshRecord> = old_iter.map(|m| &m.record).collect();
        let new_vec: Vec<&DesktopMeshRecord> = new_iter.map(|m| &m.record).collect();
        old_vec != new_vec
    }

    pub fn sample_tracks(
        &mut self,
        now_ms: u64,
        visible_mask: u64,
        reduced_motion: bool,
    ) -> DesktopTrackSampleOutcome {
        let mut outcome = DesktopTrackSampleOutcome {
            has_active_tracks: false,
            completed_tracks_mask: self.completed_tracks_mask,
            damaged_widgets: Vec::new(),
            damage_rects: Vec::new(),
            sampled_values: Vec::with_capacity(self.tracks.len()),
        };
        for (idx, track) in self.tracks.iter().enumerate() {
            if !slot_is_visible(visible_mask, track.widget_slot) {
                let cached = self.last_track_values.get(idx).copied().unwrap_or(f32::NAN);
                outcome.sampled_values.push(cached);
                continue;
            }
            let sample = eval_wire_track(track, now_ms, reduced_motion);
            let value_changed = update_cached_value(&mut self.last_track_values, idx, sample.value);
            outcome.sampled_values.push(sample.value);
            let newly_completed =
                mark_completed_bit(&mut outcome.completed_tracks_mask, idx, sample.completed);
            apply_visible_track_sample(
                &self.widgets,
                TrackDamageCtx {
                    widget_slot: track.widget_slot,
                    active: sample.active,
                    dirty: sample.active || value_changed || newly_completed,
                },
                &mut outcome,
            );
        }
        let changed = !outcome.damaged_widgets.is_empty()
            || outcome.completed_tracks_mask != self.completed_tracks_mask;
        if changed {
            self.sample_revision = self.sample_revision.saturating_add(1);
        }
        self.completed_tracks_mask = outcome.completed_tracks_mask;
        outcome
    }

    pub fn notify_gpu_reset(&mut self) -> Result<(), (u32, String)> {
        for (idx, entry) in self.meshes.iter_mut().enumerate() {
            entry.grid =
                build_validated_mesh_grid(&entry.record).map_err(|reason| (idx as u32, reason))?;
        }
        self.gpu_epoch = self.gpu_epoch.saturating_add(1);
        self.sample_revision = self.sample_revision.saturating_add(1);
        Ok(())
    }

    pub fn clear_sensitive_for_lock(&mut self) {
        self.widgets.clear();
        self.meshes.clear();
        self.tracks.clear();
        self.draw_ranges.clear();
        self.prev_bounds_by_slot.clear();
        self.last_track_values.clear();
        self.completed_tracks_mask = 0;
        self.sample_revision = self.sample_revision.saturating_add(1);
    }

    #[must_use]
    pub fn mesh_points_animated(&self, track: &DesktopTrackRecord) -> bool {
        track.property_kind == TrackPropertyKind::MeshPoints
    }
}

fn eval_wire_track(track: &DesktopTrackRecord, now_ms: u64, global_reduced: bool) -> TrackSample {
    let reduced_motion = global_reduced || (track.flags & TRACK_FLAG_REDUCED_MOTION_SNAP) != 0;
    let easing = match track.easing {
        TrackEasingWire::Linear => Easing::Linear,
        TrackEasingWire::EaseIn => Easing::EaseIn,
        TrackEasingWire::EaseOut => Easing::EaseOut,
        TrackEasingWire::EaseInOut => Easing::EaseInOut,
        TrackEasingWire::Spring => Easing::Spring {
            stiffness: 180.0,
            damping: 20.0,
        },
    };
    let keyframes: Vec<Keyframe> = track
        .keyframes
        .iter()
        .map(|k| Keyframe {
            offset: k.offset,
            value: k.value,
        })
        .collect();
    let kind = match track.track_kind {
        TrackKindWire::Tween => TrackKind::Tween {
            from: track.from_value,
            to: track.target_value,
            duration_ms: track.duration_ms,
            easing,
        },
        TrackKindWire::Keyframes => TrackKind::Keyframes {
            keyframes,
            duration_ms: track.duration_ms,
            easing,
        },
        TrackKindWire::Loop => {
            let direction = if (track.flags & TRACK_FLAG_ALTERNATE) != 0 {
                LoopDirection::Alternate
            } else if (track.flags & TRACK_FLAG_REVERSE) != 0 {
                LoopDirection::Reverse
            } else {
                LoopDirection::Forward
            };
            TrackKind::Loop {
                keyframes,
                period_ms: track.duration_ms,
                direction,
                rest: track.rest_value,
            }
        }
        TrackKindWire::WallSweep => TrackKind::WallSweep {
            anchor_clock_ms: track.start_ms,
            anchor_mono_ms: track.start_ms,
            period_ms: track.duration_ms,
            from_deg: track.from_value,
            span_deg: track.target_value - track.from_value,
        },
    };
    kind.evaluate(EvalRequest {
        start_ms: track.start_ms,
        ctx: TrackEvalContext {
            now_ms,
            reduced_motion,
            clock_discontinuity: false,
        },
    })
}

#[must_use]
pub fn union_wire_rect(a: WireRect, b: WireRect) -> WireRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    WireRect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn widget_record_changed(old_w: &DesktopWidgetRecord, new_w: &DesktopWidgetRecord) -> bool {
    old_w.bounds != new_w.bounds
        || old_w.opacity != new_w.opacity
        || old_w.flags != new_w.flags
        || old_w.draw_range_start != new_w.draw_range_start
        || old_w.draw_range_len != new_w.draw_range_len
}

fn update_cached_value(cache: &mut [f32], idx: usize, next: f32) -> bool {
    let prev = cache.get(idx).copied().unwrap_or(f32::NAN);
    let changed = prev.is_nan() || (next - prev).abs() > 1e-5;
    if let Some(slot) = cache.get_mut(idx) {
        *slot = next;
    }
    changed
}

fn mark_completed_bit(mask: &mut u64, idx: usize, completed: bool) -> bool {
    if !completed || idx >= 64 {
        return false;
    }
    let bit = 1_u64 << idx;
    let newly_set = (*mask & bit) == 0;
    *mask |= bit;
    newly_set
}

fn slot_is_visible(visible_mask: u64, widget_slot: u16) -> bool {
    widget_slot < 64 && (visible_mask & (1_u64 << widget_slot)) != 0
}

struct TrackDamageCtx {
    widget_slot: u16,
    active: bool,
    dirty: bool,
}

fn apply_visible_track_sample(
    widgets: &[DesktopWidgetRecord],
    ctx: TrackDamageCtx,
    outcome: &mut DesktopTrackSampleOutcome,
) {
    outcome.has_active_tracks |= ctx.active;
    if !ctx.dirty || outcome.damaged_widgets.contains(&ctx.widget_slot) {
        return;
    }
    if let Some(w) = widgets.iter().find(|w| w.placement_slot == ctx.widget_slot) {
        outcome.damaged_widgets.push(ctx.widget_slot);
        outcome.damage_rects.push(w.bounds);
    }
}
