// SPDX-License-Identifier: MIT

use super::color::{Channel, PremulRgba, Rgba, smoothstep};

pub const MIN_MESH_DIM: usize = 2;
pub const MAX_MESH_DIM: usize = 8;
pub const MAX_MESH_POINTS: usize = 64;
pub const MIN_CELL_JACOBIAN: f64 = 1e-5;
pub const MAX_RASTER_DIM: u32 = 512;

const BOUNDARY_EPS: f32 = 1e-6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshPoint {
    pub x: f32,
    pub y: f32,
    pub color: Rgba,
}

impl MeshPoint {
    #[must_use]
    pub const fn new(x: f32, y: f32, color: Rgba) -> Self {
        Self { x, y, color }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshCell {
    pub p00: MeshPoint,
    pub p10: MeshPoint,
    pub p01: MeshPoint,
    pub p11: MeshPoint,
}

impl MeshCell {
    #[must_use]
    pub fn corners_f64(self) -> [(f64, f64); 4] {
        [
            (f64::from(self.p00.x), f64::from(self.p00.y)),
            (f64::from(self.p10.x), f64::from(self.p10.y)),
            (f64::from(self.p01.x), f64::from(self.p01.y)),
            (f64::from(self.p11.x), f64::from(self.p11.y)),
        ]
    }

    #[must_use]
    pub fn jacobian_det(self, u: f64, v: f64) -> f64 {
        let [p00, p10, p01, p11] = self.corners_f64();
        let dx_du = (1.0 - v) * (p10.0 - p00.0) + v * (p11.0 - p01.0);
        let dy_du = (1.0 - v) * (p10.1 - p00.1) + v * (p11.1 - p01.1);
        let dx_dv = (1.0 - u) * (p01.0 - p00.0) + u * (p11.0 - p10.0);
        let dy_dv = (1.0 - u) * (p01.1 - p00.1) + u * (p11.1 - p10.1);
        dx_du * dy_dv - dy_du * dx_dv
    }

    #[must_use]
    pub fn sample_color(self, u: f64, v: f64) -> PremulRgba {
        let su = Channel(smoothstep(Channel(u as f32)));
        let sv = Channel(smoothstep(Channel(v as f32)));
        let c00 = self.p00.color.to_premul_linear();
        let c10 = self.p10.color.to_premul_linear();
        let c01 = self.p01.color.to_premul_linear();
        let c11 = self.p11.color.to_premul_linear();
        let top = c00.lerp(c10, su);
        let bot = c01.lerp(c11, su);
        top.lerp(bot, sv)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshError {
    InvalidDimensions { rows: usize, cols: usize },
    PointCountMismatch { expected: usize, actual: usize },
    NonFinitePoint { index: usize },
    OutOfBoundsPoint { index: usize },
    InvalidColor { index: usize },
    InvalidCorner { index: usize },
    InvalidBoundaryEdge { index: usize },
    UnorderedBoundary { index: usize },
    DegenerateCell { row: usize, col: usize },
    InvalidRasterOptions,
    TopologyMismatch,
    UnsafeTransition { row: usize, col: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeshGrid {
    rows: usize,
    cols: usize,
    points: Vec<MeshPoint>,
}

impl MeshGrid {
    pub fn new(rows: usize, cols: usize, points: Vec<MeshPoint>) -> Result<Self, MeshError> {
        let grid = Self { rows, cols, points };
        grid.validate()?;
        Ok(grid)
    }

    #[must_use]
    pub const fn rows(&self) -> usize {
        self.rows
    }

    #[must_use]
    pub const fn cols(&self) -> usize {
        self.cols
    }

    #[must_use]
    pub fn points(&self) -> &[MeshPoint] {
        &self.points
    }

    #[must_use]
    pub fn point(&self, row: usize, col: usize) -> MeshPoint {
        self.points[row * self.cols + col]
    }

    #[must_use]
    pub fn cell(&self, row: usize, col: usize) -> MeshCell {
        MeshCell {
            p00: self.point(row, col),
            p10: self.point(row, col + 1),
            p01: self.point(row + 1, col),
            p11: self.point(row + 1, col + 1),
        }
    }

    #[must_use]
    pub fn same_topology(&self, other: &Self) -> bool {
        self.rows == other.rows && self.cols == other.cols
    }

    pub fn validate(&self) -> Result<(), MeshError> {
        if !(MIN_MESH_DIM..=MAX_MESH_DIM).contains(&self.rows)
            || !(MIN_MESH_DIM..=MAX_MESH_DIM).contains(&self.cols)
        {
            return Err(MeshError::InvalidDimensions {
                rows: self.rows,
                cols: self.cols,
            });
        }
        let expected = self.rows * self.cols;
        if expected > MAX_MESH_POINTS || self.points.len() != expected {
            return Err(MeshError::PointCountMismatch {
                expected,
                actual: self.points.len(),
            });
        }
        self.validate_points()?;
        self.validate_corners()?;
        self.validate_boundaries()?;
        self.validate_cells()
    }

    fn validate_points(&self) -> Result<(), MeshError> {
        for (index, p) in self.points.iter().enumerate() {
            if !p.x.is_finite() || !p.y.is_finite() {
                return Err(MeshError::NonFinitePoint { index });
            }
            if !(0.0..=1.0).contains(&p.x) || !(0.0..=1.0).contains(&p.y) {
                return Err(MeshError::OutOfBoundsPoint { index });
            }
            if !p.color.is_valid() {
                return Err(MeshError::InvalidColor { index });
            }
        }
        Ok(())
    }

    fn validate_corners(&self) -> Result<(), MeshError> {
        let last_r = self.rows - 1;
        let last_c = self.cols - 1;
        let corners = [
            (0, 0, 0.0_f32, 0.0_f32),
            (0, last_c, 1.0, 0.0),
            (last_r, 0, 0.0, 1.0),
            (last_r, last_c, 1.0, 1.0),
        ];
        for (r, c, ex, ey) in corners {
            let index = r * self.cols + c;
            let p = self.points[index];
            if (p.x - ex).abs() > BOUNDARY_EPS || (p.y - ey).abs() > BOUNDARY_EPS {
                return Err(MeshError::InvalidCorner { index });
            }
        }
        Ok(())
    }

    fn validate_boundaries(&self) -> Result<(), MeshError> {
        let last_r = self.rows - 1;
        let last_c = self.cols - 1;
        self.validate_edge(true, 0, 0.0)?;
        self.validate_edge(true, last_r, 1.0)?;
        self.validate_edge(false, 0, 0.0)?;
        self.validate_edge(false, last_c, 1.0)
    }

    fn validate_edge(
        &self,
        is_row: bool,
        fixed_idx: usize,
        expected_fixed: f32,
    ) -> Result<(), MeshError> {
        let len = if is_row { self.cols } else { self.rows };
        let mut prev_along = -1.0_f32;
        for step in 0..len {
            let (row, col) = if is_row {
                (fixed_idx, step)
            } else {
                (step, fixed_idx)
            };
            let index = row * self.cols + col;
            let p = self.points[index];
            let (fixed_val, along_val) = if is_row { (p.y, p.x) } else { (p.x, p.y) };
            if (fixed_val - expected_fixed).abs() > BOUNDARY_EPS {
                return Err(MeshError::InvalidBoundaryEdge { index });
            }
            if step > 0 && along_val <= prev_along {
                return Err(MeshError::UnorderedBoundary { index });
            }
            prev_along = along_val;
        }
        Ok(())
    }

    // The bilinear Jacobian determinant is affine in (u, v), so checking the 4 corners bounds the cell.
    fn validate_cells(&self) -> Result<(), MeshError> {
        let param_corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
        for row in 0..(self.rows - 1) {
            for col in 0..(self.cols - 1) {
                let cell = self.cell(row, col);
                let valid = param_corners
                    .into_iter()
                    .all(|(u, v)| cell.jacobian_det(u, v) >= MIN_CELL_JACOBIAN);
                if !valid {
                    return Err(MeshError::DegenerateCell { row, col });
                }
            }
        }
        Ok(())
    }
}
