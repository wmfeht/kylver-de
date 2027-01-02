// SPDX-License-Identifier: MIT

use super::color::{DitherMode, Opacity, PixelCoord, PremulRgba};
use super::mesh::{MAX_RASTER_DIM, MeshCell, MeshError, MeshGrid};

const SOLVE_EPS: f64 = 1e-10;
const UV_TOL: f64 = 1e-6;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RasterOptions {
    pub width: u32,
    pub height: u32,
    pub opacity: f32,
    pub dither: bool,
}

impl RasterOptions {
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            opacity: 1.0,
            dither: false,
        }
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        let valid_dims = (1..=MAX_RASTER_DIM).contains(&self.width)
            && (1..=MAX_RASTER_DIM).contains(&self.height);
        valid_dims && self.opacity.is_finite() && (0.0..=1.0).contains(&self.opacity)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct UnitUv {
    u: f64,
    v: f64,
}

impl UnitUv {
    fn from_clamped(uv: (f64, f64)) -> Option<Self> {
        let valid = (-UV_TOL..=(1.0 + UV_TOL)).contains(&uv.0)
            && (-UV_TOL..=(1.0 + UV_TOL)).contains(&uv.1);
        valid.then_some(Self {
            u: uv.0.clamp(0.0, 1.0),
            v: uv.1.clamp(0.0, 1.0),
        })
    }

    fn from_unit(uv: (f32, f32)) -> Option<Self> {
        let valid = (0.0..=1.0).contains(&uv.0) && (0.0..=1.0).contains(&uv.1);
        valid.then_some(Self {
            u: f64::from(uv.0),
            v: f64::from(uv.1),
        })
    }

    const fn as_pair(self) -> (f64, f64) {
        (self.u, self.v)
    }

    fn owns_cell(self, cell_idx: (usize, usize), grid_dims: (usize, usize)) -> bool {
        let in_u = self.u >= 0.0 && (self.u < 1.0 || cell_idx.1 + 2 == grid_dims.1);
        let in_v = self.v >= 0.0 && (self.v < 1.0 || cell_idx.0 + 2 == grid_dims.0);
        in_u && in_v
    }
}

struct QuadBasis {
    e: (f64, f64),
    f: (f64, f64),
    g: (f64, f64),
    h: (f64, f64),
}

impl QuadBasis {
    fn from_cell(cell: MeshCell, target: (f64, f64)) -> Self {
        let [p00, p10, p01, p11] = cell.corners_f64();
        Self {
            e: (p10.0 - p00.0, p10.1 - p00.1),
            f: (p01.0 - p00.0, p01.1 - p00.1),
            g: (p00.0 - p10.0 + p11.0 - p01.0, p00.1 - p10.1 + p11.1 - p01.1),
            h: (target.0 - p00.0, target.1 - p00.1),
        }
    }

    fn cross(a: (f64, f64), b: (f64, f64)) -> f64 {
        a.0 * b.1 - a.1 * b.0
    }

    fn solve(&self) -> Option<UnitUv> {
        if self.g.0.abs() + self.g.1.abs() <= SOLVE_EPS {
            self.solve_affine()
        } else {
            self.solve_quadratic()
        }
    }

    fn solve_affine(&self) -> Option<UnitUv> {
        let det = Self::cross(self.e, self.f);
        if det.abs() <= SOLVE_EPS {
            return None;
        }
        UnitUv::from_clamped((
            Self::cross(self.h, self.f) / det,
            Self::cross(self.e, self.h) / det,
        ))
    }

    fn solve_quadratic(&self) -> Option<UnitUv> {
        let k2 = Self::cross(self.g, self.f);
        let k1 = Self::cross(self.e, self.f) + Self::cross(self.h, self.g);
        let k0 = Self::cross(self.h, self.e);
        if k2.abs() <= SOLVE_EPS {
            return (k1.abs() > SOLVE_EPS)
                .then_some(-k0 / k1)
                .and_then(|v| self.recover_u(v));
        }
        let disc = k1 * k1 - 4.0 * k2 * k0;
        if disc < -SOLVE_EPS {
            return None;
        }
        let root = disc.max(0.0).sqrt();
        // Citardauq form avoids cancellation when k1^2 >> 4*k2*k0.
        let q = -0.5 * (k1 + root.copysign(k1));
        let v1 = q / k2;
        let v2 = (q.abs() > SOLVE_EPS).then_some(k0 / q);
        self.recover_u(v1)
            .or_else(|| v2.and_then(|v| self.recover_u(v)))
    }

    fn recover_u(&self, v: f64) -> Option<UnitUv> {
        if !(-UV_TOL..=(1.0 + UV_TOL)).contains(&v) {
            return None;
        }
        let dx = self.e.0 + self.g.0 * v;
        let dy = self.e.1 + self.g.1 * v;
        let u = if dx.abs() >= dy.abs() {
            if dx.abs() <= SOLVE_EPS {
                return None;
            }
            (self.h.0 - self.f.0 * v) / dx
        } else {
            if dy.abs() <= SOLVE_EPS {
                return None;
            }
            (self.h.1 - self.f.1 * v) / dy
        };
        UnitUv::from_clamped((u, v))
    }
}

#[must_use]
pub fn eval_bilinear(corners: [(f64, f64); 4], u: f64, v: f64) -> (f64, f64) {
    let [p00, p10, p01, p11] = corners;
    let w00 = (1.0 - u) * (1.0 - v);
    let w10 = u * (1.0 - v);
    let w01 = (1.0 - u) * v;
    let w11 = u * v;
    (
        w00 * p00.0 + w10 * p10.0 + w01 * p01.0 + w11 * p11.0,
        w00 * p00.1 + w10 * p10.1 + w01 * p01.1 + w11 * p11.1,
    )
}

#[must_use]
pub fn inverse_bilinear(cell: MeshCell, px: f64, py: f64) -> Option<(f64, f64)> {
    QuadBasis::from_cell(cell, (px, py))
        .solve()
        .map(UnitUv::as_pair)
}

impl MeshGrid {
    #[must_use]
    pub fn sample_at(&self, x: f32, y: f32) -> Option<PremulRgba> {
        let target = UnitUv::from_unit((x, y))?;
        let mut fallback = None;
        for row in 0..(self.rows() - 1) {
            for col in 0..(self.cols() - 1) {
                let Some((color, owned)) = self.sample_cell_candidate((row, col), target) else {
                    continue;
                };
                if owned {
                    return Some(color);
                }
                fallback = fallback.or(Some(color));
            }
        }
        fallback
    }

    fn sample_cell_candidate(
        &self,
        cell_idx: (usize, usize),
        target: UnitUv,
    ) -> Option<(PremulRgba, bool)> {
        let cell = self.cell(cell_idx.0, cell_idx.1);
        let uv = QuadBasis::from_cell(cell, target.as_pair()).solve()?;
        let owned = uv.owns_cell(cell_idx, (self.rows(), self.cols()));
        Some((cell.sample_color(uv.u, uv.v), owned))
    }

    pub fn rasterize_rgba8(&self, opts: RasterOptions) -> Result<Vec<u8>, MeshError> {
        if !opts.is_valid() {
            return Err(MeshError::InvalidRasterOptions);
        }
        let mut out = Vec::with_capacity((opts.width * opts.height * 4) as usize);
        let inv_w = 1.0 / opts.width as f32;
        let inv_h = 1.0 / opts.height as f32;
        for py in 0..opts.height {
            let y = (py as f32 + 0.5) * inv_h;
            for px in 0..opts.width {
                let x = (px as f32 + 0.5) * inv_w;
                let color = self
                    .sample_at(x, y)
                    .unwrap_or(PremulRgba::TRANSPARENT)
                    .scale_opacity(Opacity(opts.opacity));
                out.extend_from_slice(&color.to_srgba8_dithered(
                    PixelCoord::new(px, py),
                    DitherMode::from_bool(opts.dither),
                ));
            }
        }
        Ok(out)
    }
}
