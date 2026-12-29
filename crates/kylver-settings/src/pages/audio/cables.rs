// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_kit::KylverLook;
use kylver_services::{AudioStream, AudioStreamDirection, ObservedRoute, PipeWireSnapshot};
use rune::{Color, El, LineCap, Shape, canvas_with};

use crate::controls::{panel_border, readable_accent_ink};
use crate::state::{ActiveAudioWireDrag, AudioGraphGeometry, PendingAudioMove};

use super::model::AppRoutingEntry;

const CABLE_HANDLE_RATIO: f32 = 0.75;
const MIN_BEZIER_STEPS: usize = 8;
const MAX_BEZIER_STEPS: usize = 64;
const BEZIER_TOLERANCE_PX: f32 = 0.25;
const DASH_LEN: f32 = 7.0;
const GAP_LEN: f32 = 5.0;
const DOT_GRID_STEP: f32 = 18.0;

pub(super) struct CableScene<'a> {
    pub snapshot: &'a PipeWireSnapshot,
    pub entries: &'a [AppRoutingEntry<'a>],
    pub selected_entry_id: Option<&'a str>,
    pub geometry: &'a AudioGraphGeometry,
    pub drag: Option<&'a ActiveAudioWireDrag>,
    pub pending: &'a BTreeMap<u32, PendingAudioMove>,
    pub canvas_bg: Color,
}

#[derive(Clone, Debug)]
struct CableSpec {
    from: [f32; 2],
    to: [f32; 2],
    selected: bool,
    dashed: bool,
    accent: bool,
}

#[derive(Clone, Copy)]
struct CablePalette {
    muted: Color,
    accent: Color,
    canvas_bg: Color,
}

pub(super) fn graph_background_and_cables(look: &KylverLook, scene: &CableScene<'_>) -> El {
    let cables = collect_cables(scene);
    let dot_color = look.kit.alpha(panel_border(look), 0.35);
    let palette = CablePalette {
        muted: readable_accent_ink(
            look,
            scene.canvas_bg,
            Color::TRANSPARENT,
            look.kit.c.text_muted,
        ),
        accent: look.kit.c.bg_accent,
        canvas_bg: scene.canvas_bg,
    };

    canvas_with(move |size, _scale| {
        let mut shape = Shape::new();
        draw_dot_grid(&mut shape, size, dot_color);
        for cable in cables.iter().filter(|c| !c.selected) {
            let pts = sample_cubic_cable(cable.from, cable.to);
            paint_cable(&mut shape, cable, pts, palette);
        }
        for cable in cables.iter().filter(|c| c.selected) {
            let pts = sample_cubic_cable(cable.from, cable.to);
            // Background-colored gap under selected cables prevents crossings from looking like junctions.
            shape = shape.stroke_with(pts.clone(), false, 7.0, LineCap::Round, palette.canvas_bg);
            paint_cable(&mut shape, cable, pts, palette);
        }
        shape
    })
    .key("audio-graph-cables")
    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
    .a11y_hidden()
}

fn draw_dot_grid(shape: &mut Shape, size: [f32; 2], color: Color) {
    let cols = ((size[0] / DOT_GRID_STEP).floor() as usize).min(120);
    let rows = ((size[1] / DOT_GRID_STEP).floor() as usize).min(80);
    let mut current = std::mem::take(shape);
    for r in 1..rows {
        let y = r as f32 * DOT_GRID_STEP;
        for c in 1..cols {
            let x = c as f32 * DOT_GRID_STEP;
            current = current.rounded_rect([x - 0.75, y - 0.75, 1.5, 1.5], 0.75, color);
        }
    }
    *shape = current;
}

fn paint_cable(shape: &mut Shape, cable: &CableSpec, pts: Vec<[f32; 2]>, palette: CablePalette) {
    let color = if cable.accent || cable.selected {
        palette.accent
    } else {
        palette.muted
    };
    let width = if cable.selected { 2.8 } else { 1.75 };
    let mut current = std::mem::take(shape);
    if cable.dashed {
        for seg in dash_polyline(&pts, DASH_LEN, GAP_LEN) {
            current = current.stroke_with(seg, false, width, LineCap::Round, color);
        }
    } else {
        current = current.stroke_with(pts, false, width, LineCap::Round, color);
    }
    *shape = current;
}

fn collect_cables(scene: &CableScene<'_>) -> Vec<CableSpec> {
    let mut cables = Vec::new();
    for entry in scene.entries {
        let is_selected = scene.selected_entry_id == Some(entry.entry_id.as_str());
        for stream in entry.streams() {
            push_stream_cables(&mut cables, scene, stream, is_selected);
        }
    }
    if let Some(drag_cable) = active_drag_cable(scene) {
        cables.push(drag_cable);
    }
    cables
}

fn active_drag_cable(scene: &CableScene<'_>) -> Option<CableSpec> {
    let active = scene.drag.filter(|d| d.dragging)?;
    let from = scene
        .geometry
        .app_socket_local(active.stream.node_id, active.direction)?;
    let to = active
        .snapped_device_id
        .and_then(|id| scene.geometry.device_socket_local(id))
        .unwrap_or_else(|| scene.geometry.to_canvas_local(active.pointer_window));
    Some(CableSpec {
        from,
        to,
        selected: true,
        dashed: false,
        accent: true,
    })
}

fn push_stream_cables(
    out: &mut Vec<CableSpec>,
    scene: &CableScene<'_>,
    stream: &AudioStream,
    is_selected: bool,
) {
    let Some(app_pt) = scene.geometry.app_socket_local(stream.id, stream.direction) else {
        return;
    };
    let pending = scene.pending.get(&stream.id);
    let in_flight = is_stream_in_flight(scene, stream.id, pending.is_some());
    if let Some(current) = build_observed_cable(scene, stream, app_pt, (is_selected, in_flight)) {
        out.push(current);
    }
    if let Some(target) =
        pending.and_then(|p| build_pending_cable(scene, stream.direction, app_pt, p))
    {
        out.push(target);
    }
}

fn is_stream_in_flight(scene: &CableScene<'_>, stream_id: u32, has_pending: bool) -> bool {
    let being_dragged = scene
        .drag
        .is_some_and(|d| d.dragging && d.stream.node_id == stream_id);
    being_dragged || has_pending
}

fn build_observed_cable(
    scene: &CableScene<'_>,
    stream: &AudioStream,
    app_pt: [f32; 2],
    flags: (bool, bool),
) -> Option<CableSpec> {
    let (is_selected, in_flight) = flags;
    let ObservedRoute::Direct { device_id, .. } = scene.snapshot.stream_route(stream.id) else {
        return None;
    };
    let dev_pt = scene.geometry.device_socket_local(device_id)?;
    let (from, to) = orient_endpoints(stream.direction, dev_pt, app_pt);
    let active_highlight = is_selected && !in_flight;
    Some(CableSpec {
        from,
        to,
        selected: active_highlight,
        dashed: in_flight,
        accent: active_highlight,
    })
}

fn build_pending_cable(
    scene: &CableScene<'_>,
    direction: AudioStreamDirection,
    app_pt: [f32; 2],
    pending: &PendingAudioMove,
) -> Option<CableSpec> {
    let target_pt = scene
        .geometry
        .device_socket_local(pending.to_device.node_id)?;
    let (from, to) = orient_endpoints(direction, target_pt, app_pt);
    Some(CableSpec {
        from,
        to,
        selected: true,
        dashed: true,
        accent: true,
    })
}

fn orient_endpoints(
    direction: AudioStreamDirection,
    device_pt: [f32; 2],
    app_pt: [f32; 2],
) -> ([f32; 2], [f32; 2]) {
    match direction {
        AudioStreamDirection::Record => (device_pt, app_pt),
        AudioStreamDirection::Playback => (app_pt, device_pt),
    }
}

#[must_use]
pub(super) fn cable_handle_length(dx: f32) -> f32 {
    dx.abs() * CABLE_HANDLE_RATIO
}

fn is_straight_span(dx: f32, dy: f32) -> bool {
    !(dx.is_finite() && dy.is_finite()) || dx < 1e-3 || dy < 1e-3
}

#[must_use]
pub(super) fn cable_bezier_steps(from: [f32; 2], to: [f32; 2]) -> usize {
    let dx = (to[0] - from[0]).abs();
    let dy = (to[1] - from[1]).abs();
    if is_straight_span(dx, dy) {
        return 1;
    }
    let handle = cable_handle_length(dx);
    // Wang's formula bounds uniform-t chord deviation within BEZIER_TOLERANCE_PX.
    let d = (3.0 * handle - dx).hypot(dy);
    let steps = (0.75 * d / BEZIER_TOLERANCE_PX).sqrt().ceil();
    if !steps.is_finite() {
        return MIN_BEZIER_STEPS;
    }
    (steps as usize).clamp(MIN_BEZIER_STEPS, MAX_BEZIER_STEPS)
}

#[must_use]
pub(super) fn sample_cubic_cable(from: [f32; 2], to: [f32; 2]) -> Vec<[f32; 2]> {
    let steps = cable_bezier_steps(from, to);
    if steps == 1 {
        return vec![from, to];
    }
    let dx = (to[0] - from[0]).abs();
    let handle = cable_handle_length(dx);
    let dir = if to[0] >= from[0] { 1.0 } else { -1.0 };
    let c1 = [from[0] + handle * dir, from[1]];
    let c2 = [to[0] - handle * dir, to[1]];
    let ctrl = [from, c1, c2, to];
    (0..=steps)
        .map(|i| eval_cubic(ctrl, i as f32 / steps as f32))
        .collect()
}

fn eval_cubic(p: [[f32; 2]; 4], t: f32) -> [f32; 2] {
    let u = 1.0 - t;
    let x = u * u * u * p[0][0]
        + 3.0 * u * u * t * p[1][0]
        + 3.0 * u * t * t * p[2][0]
        + t * t * t * p[3][0];
    let y = u * u * u * p[0][1]
        + 3.0 * u * u * t * p[1][1]
        + 3.0 * u * t * t * p[2][1]
        + t * t * t * p[3][1];
    [x, y]
}

struct DashAccumulator {
    dash: f32,
    gap: f32,
    drawing: bool,
    remaining: f32,
    current: Vec<[f32; 2]>,
    out: Vec<Vec<[f32; 2]>>,
}

impl DashAccumulator {
    fn new(dash: f32, gap: f32) -> Self {
        Self {
            dash,
            gap,
            drawing: true,
            remaining: dash,
            current: Vec::new(),
            out: Vec::new(),
        }
    }

    fn push_segment(&mut self, mut a: [f32; 2], b: [f32; 2]) {
        let mut seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        while seg_len > 1e-3 {
            let step = seg_len.min(self.remaining);
            let frac = step / seg_len;
            let next = [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac];
            self.record_step(a, next);
            a = next;
            seg_len -= step;
            self.remaining -= step;
            self.flip_if_exhausted();
        }
    }

    fn record_step(&mut self, a: [f32; 2], next: [f32; 2]) {
        if !self.drawing {
            return;
        }
        if self.current.is_empty() {
            self.current.push(a);
        }
        self.current.push(next);
    }

    fn flip_if_exhausted(&mut self) {
        if self.remaining > 1e-3 {
            return;
        }
        if self.drawing && self.current.len() >= 2 {
            self.out.push(std::mem::take(&mut self.current));
        }
        self.drawing = !self.drawing;
        self.remaining = if self.drawing { self.dash } else { self.gap };
    }

    fn finish(mut self) -> Vec<Vec<[f32; 2]>> {
        if self.drawing && self.current.len() >= 2 {
            self.out.push(self.current);
        }
        self.out
    }
}

fn dash_polyline(pts: &[[f32; 2]], dash: f32, gap: f32) -> Vec<Vec<[f32; 2]>> {
    let mut acc = DashAccumulator::new(dash, gap);
    for pair in pts.windows(2) {
        acc.push_segment(pair[0], pair[1]);
    }
    acc.finish()
}

#[cfg(test)]
mod tests;
