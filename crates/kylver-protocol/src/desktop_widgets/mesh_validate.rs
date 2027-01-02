// SPDX-License-Identifier: MIT

use super::codec::{validate_opacity, validate_radius, validate_rect};
use super::records::{DesktopMeshRecord, MeshPointWire};
use super::{DesktopWireError, MAX_MESH_DIM, MAX_POINTS_PER_MESH, MIN_MESH_DIM};

const BOUNDARY_EPS: f32 = 1e-6;
const MIN_CELL_JACOBIAN: f64 = 1e-5;

pub(crate) fn validate_mesh_record(m: &DesktopMeshRecord) -> Result<(), DesktopWireError> {
    let expected = validate_mesh_dimensions(m)?;
    if expected != m.points.len() {
        return Err(DesktopWireError::CountMismatch {
            field: "mesh.points",
            expected,
            actual: m.points.len(),
        });
    }
    validate_mesh_bounds(m)?;
    for (i, pt) in m.points.iter().enumerate() {
        validate_mesh_point(pt, i)?;
    }
    validate_corners(m)?;
    validate_boundaries(m)?;
    validate_cells(m)
}

fn validate_mesh_dimensions(m: &DesktopMeshRecord) -> Result<usize, DesktopWireError> {
    let valid_dims = (MIN_MESH_DIM..=MAX_MESH_DIM).contains(&m.rows)
        && (MIN_MESH_DIM..=MAX_MESH_DIM).contains(&m.cols);
    if !valid_dims {
        return Err(DesktopWireError::InvalidMeshDimensions {
            rows: m.rows,
            cols: m.cols,
        });
    }
    let expected = (m.rows as usize) * (m.cols as usize);
    if expected > MAX_POINTS_PER_MESH {
        return Err(DesktopWireError::LimitExceeded {
            field: "mesh.points",
            actual: expected,
            max: MAX_POINTS_PER_MESH,
        });
    }
    Ok(expected)
}

fn validate_mesh_bounds(m: &DesktopMeshRecord) -> Result<(), DesktopWireError> {
    validate_rect(m.bounds, "mesh.bounds")?;
    validate_rect(m.clip_rect, "mesh.clip_rect")?;
    validate_radius(m.clip_radius, "mesh.clip_radius")?;
    validate_opacity(m.opacity, "mesh.opacity")
}

fn validate_mesh_point(pt: &MeshPointWire, index: usize) -> Result<(), DesktopWireError> {
    if ![pt.x, pt.y, pt.r, pt.g, pt.b, pt.a]
        .into_iter()
        .all(f32::is_finite)
    {
        return Err(DesktopWireError::NonFiniteFloat {
            field: "mesh.point",
        });
    }
    if !(0.0..=1.0).contains(&pt.x) || !(0.0..=1.0).contains(&pt.y) {
        return Err(DesktopWireError::MeshPointOutOfBounds(index));
    }
    if ![pt.r, pt.g, pt.b, pt.a]
        .into_iter()
        .all(|c| (0.0..=1.0).contains(&c))
    {
        return Err(DesktopWireError::MeshColorOutOfBounds(index));
    }
    Ok(())
}

fn validate_corners(m: &DesktopMeshRecord) -> Result<(), DesktopWireError> {
    let rows = m.rows as usize;
    let cols = m.cols as usize;
    let corners = [
        (0, 0, 0.0_f32, 0.0_f32),
        (0, cols - 1, 1.0, 0.0),
        (rows - 1, 0, 0.0, 1.0),
        (rows - 1, cols - 1, 1.0, 1.0),
    ];
    for (r, c, ex, ey) in corners {
        let index = r * cols + c;
        let p = m.points[index];
        if (p.x - ex).abs() > BOUNDARY_EPS || (p.y - ey).abs() > BOUNDARY_EPS {
            return Err(DesktopWireError::InvalidMeshCorner(index));
        }
    }
    Ok(())
}

fn validate_boundaries(m: &DesktopMeshRecord) -> Result<(), DesktopWireError> {
    let rows = m.rows as usize;
    let cols = m.cols as usize;
    validate_edge(m, true, 0, 0.0)?;
    validate_edge(m, true, rows - 1, 1.0)?;
    validate_edge(m, false, 0, 0.0)?;
    validate_edge(m, false, cols - 1, 1.0)
}

fn validate_edge(
    m: &DesktopMeshRecord,
    is_row: bool,
    fixed_idx: usize,
    expected_fixed: f32,
) -> Result<(), DesktopWireError> {
    let rows = m.rows as usize;
    let cols = m.cols as usize;
    let len = if is_row { cols } else { rows };
    let mut prev_along = -1.0_f32;
    for step in 0..len {
        let (row, col) = if is_row {
            (fixed_idx, step)
        } else {
            (step, fixed_idx)
        };
        let index = row * cols + col;
        let p = m.points[index];
        let (fixed_val, along_val) = if is_row { (p.y, p.x) } else { (p.x, p.y) };
        if (fixed_val - expected_fixed).abs() > BOUNDARY_EPS {
            return Err(DesktopWireError::InvalidMeshBoundary(index));
        }
        if step > 0 && along_val <= prev_along {
            return Err(DesktopWireError::UnorderedMeshBoundary(index));
        }
        prev_along = along_val;
    }
    Ok(())
}

fn validate_cells(m: &DesktopMeshRecord) -> Result<(), DesktopWireError> {
    let rows = m.rows as usize;
    let cols = m.cols as usize;
    let param_corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
    for row in 0..(rows - 1) {
        for col in 0..(cols - 1) {
            let cell = [
                m.points[row * cols + col],
                m.points[row * cols + col + 1],
                m.points[(row + 1) * cols + col],
                m.points[(row + 1) * cols + col + 1],
            ];
            let valid = param_corners
                .into_iter()
                .all(|uv| cell_jacobian_det(cell, uv) >= MIN_CELL_JACOBIAN);
            if !valid {
                return Err(DesktopWireError::DegenerateMeshCell { row, col });
            }
        }
    }
    Ok(())
}

fn point_xy(pt: MeshPointWire) -> (f64, f64) {
    (f64::from(pt.x), f64::from(pt.y))
}

fn cell_jacobian_det(cell: [MeshPointWire; 4], uv: (f64, f64)) -> f64 {
    let (u, v) = uv;
    let p00 = point_xy(cell[0]);
    let p10 = point_xy(cell[1]);
    let p01 = point_xy(cell[2]);
    let p11 = point_xy(cell[3]);
    let dx_du = (1.0 - v) * (p10.0 - p00.0) + v * (p11.0 - p01.0);
    let dy_du = (1.0 - v) * (p10.1 - p00.1) + v * (p11.1 - p01.1);
    let dx_dv = (1.0 - u) * (p01.0 - p00.0) + u * (p11.0 - p10.0);
    let dy_dv = (1.0 - u) * (p01.1 - p00.1) + u * (p11.1 - p10.1);
    dx_du * dy_dv - dy_du * dx_dv
}
