// SPDX-License-Identifier: MIT

use super::color::{Channel, PremulRgba};
use super::mesh::{MIN_CELL_JACOBIAN, MeshCell, MeshError, MeshGrid, MeshPoint};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshTransitionMode {
    Interpolate,
    Crossfade,
    Snap,
}

#[must_use]
pub fn classify_mesh_transition(
    from: &MeshGrid,
    to: &MeshGrid,
    allow_crossfade: bool,
) -> MeshTransitionMode {
    if find_unsafe_transition_cell(from, to).is_none() {
        return MeshTransitionMode::Interpolate;
    }
    if allow_crossfade {
        MeshTransitionMode::Crossfade
    } else {
        MeshTransitionMode::Snap
    }
}

#[must_use]
pub fn find_unsafe_transition_cell(from: &MeshGrid, to: &MeshGrid) -> Option<(usize, usize)> {
    if !from.same_topology(to) {
        return Some((0, 0));
    }
    for row in 0..(from.rows() - 1) {
        for col in 0..(from.cols() - 1) {
            if !cell_transition_is_safe(from.cell(row, col), to.cell(row, col)) {
                return Some((row, col));
            }
        }
    }
    None
}

// For a linear move between two cells, each corner Jacobian determinant is quadratic in t in [0, 1].
#[must_use]
pub fn cell_transition_is_safe(from: MeshCell, to: MeshCell) -> bool {
    let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    corners
        .into_iter()
        .all(|(u, v)| corner_det_min_on_unit_interval(from, to, u, v) >= MIN_CELL_JACOBIAN)
}

fn corner_det_min_on_unit_interval(from: MeshCell, to: MeshCell, u: f64, v: f64) -> f64 {
    let (du0, dv0) = cell_partials(from, u, v);
    let (du1, dv1) = cell_partials(to, u, v);
    let ddu = (du1.0 - du0.0, du1.1 - du0.1);
    let ddv = (dv1.0 - dv0.0, dv1.1 - dv0.1);

    let c = cross2(du0, dv0);
    let b = cross2(du0, ddv) + cross2(ddu, dv0);
    let a = cross2(ddu, ddv);

    let mut min_det = c.min(a + b + c);
    if a > 0.0 {
        let t_star = -b / (2.0 * a);
        if t_star > 0.0 && t_star < 1.0 {
            min_det = min_det.min(a * t_star * t_star + b * t_star + c);
        }
    }
    min_det
}

fn cell_partials(cell: MeshCell, u: f64, v: f64) -> ((f64, f64), (f64, f64)) {
    let [p00, p10, p01, p11] = cell.corners_f64();
    let du = (
        (1.0 - v) * (p10.0 - p00.0) + v * (p11.0 - p01.0),
        (1.0 - v) * (p10.1 - p00.1) + v * (p11.1 - p01.1),
    );
    let dv = (
        (1.0 - u) * (p01.0 - p00.0) + u * (p11.0 - p10.0),
        (1.0 - u) * (p01.1 - p00.1) + u * (p11.1 - p10.1),
    );
    (du, dv)
}

fn cross2(a: (f64, f64), b: (f64, f64)) -> f64 {
    a.0 * b.1 - a.1 * b.0
}

pub fn interpolate_mesh_grid(
    from: &MeshGrid,
    to: &MeshGrid,
    t: f32,
) -> Result<MeshGrid, MeshError> {
    if !from.same_topology(to) {
        return Err(MeshError::TopologyMismatch);
    }
    if let Some((row, col)) = find_unsafe_transition_cell(from, to) {
        return Err(MeshError::UnsafeTransition { row, col });
    }
    let u = t.clamp(0.0, 1.0);
    let inv = 1.0 - u;
    let points = from
        .points()
        .iter()
        .zip(to.points().iter())
        .map(|(a, b)| {
            let color = a
                .color
                .to_premul_linear()
                .lerp(b.color.to_premul_linear(), Channel(u))
                .to_srgba();
            MeshPoint {
                x: a.x * inv + b.x * u,
                y: a.y * inv + b.y * u,
                color,
            }
        })
        .collect();
    MeshGrid::new(from.rows(), from.cols(), points)
}

#[must_use]
pub fn sample_mesh_transition(
    from: &MeshGrid,
    to: &MeshGrid,
    state: (f32, MeshTransitionMode),
    point: (f32, f32),
) -> Option<PremulRgba> {
    let (t, mode) = state;
    let u = t.clamp(0.0, 1.0);
    match mode {
        MeshTransitionMode::Snap => to.sample_at(point.0, point.1),
        MeshTransitionMode::Crossfade => {
            let a = from
                .sample_at(point.0, point.1)
                .unwrap_or(PremulRgba::TRANSPARENT);
            let b = to
                .sample_at(point.0, point.1)
                .unwrap_or(PremulRgba::TRANSPARENT);
            Some(a.lerp(b, Channel(u)))
        }
        MeshTransitionMode::Interpolate => interpolate_mesh_grid(from, to, u)
            .ok()
            .and_then(|grid| grid.sample_at(point.0, point.1)),
    }
}
