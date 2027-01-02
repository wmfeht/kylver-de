// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::color::{Channel, DitherMode, Opacity, PixelCoord, PremulRgba};
use kylver_core::desktop_widgets::mesh::MeshCell;
use kylver_protocol::desktop_widgets::WireRect;

const SOLVE_EPS: f64 = 1e-10;
const UV_TOL: f64 = 1e-5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshCellCoeffs {
    pub p00: [f32; 2],
    pub p10: [f32; 2],
    pub p01: [f32; 2],
    pub p11: [f32; 2],
    pub c00: [f32; 4],
    pub c10: [f32; 4],
    pub c01: [f32; 4],
    pub c11: [f32; 4],
}

impl MeshCellCoeffs {
    #[must_use]
    pub fn from_cell(cell: MeshCell) -> Self {
        let c00 = cell.p00.color.to_premul_linear();
        let c10 = cell.p10.color.to_premul_linear();
        let c01 = cell.p01.color.to_premul_linear();
        let c11 = cell.p11.color.to_premul_linear();
        Self {
            p00: [cell.p00.x, cell.p00.y],
            p10: [cell.p10.x, cell.p10.y],
            p01: [cell.p01.x, cell.p01.y],
            p11: [cell.p11.x, cell.p11.y],
            c00: [c00.r, c00.g, c00.b, c00.a],
            c10: [c10.r, c10.g, c10.b, c10.a],
            c01: [c01.r, c01.g, c01.b, c01.a],
            c11: [c11.r, c11.g, c11.b, c11.a],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshClipSpec {
    pub rect: WireRect,
    pub radius: f32,
}

#[must_use]
fn cross2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

struct QuadSolveTerms {
    e: [f64; 2],
    f: [f64; 2],
    g: [f64; 2],
    h: [f64; 2],
}

impl QuadSolveTerms {
    fn from_cell(cell: &MeshCellCoeffs, target: [f32; 2]) -> Self {
        let p00 = [f64::from(cell.p00[0]), f64::from(cell.p00[1])];
        let p10 = [f64::from(cell.p10[0]), f64::from(cell.p10[1])];
        let p01 = [f64::from(cell.p01[0]), f64::from(cell.p01[1])];
        let p11 = [f64::from(cell.p11[0]), f64::from(cell.p11[1])];
        Self {
            e: [p10[0] - p00[0], p10[1] - p00[1]],
            f: [p01[0] - p00[0], p01[1] - p00[1]],
            g: [
                p00[0] - p10[0] + p11[0] - p01[0],
                p00[1] - p10[1] + p11[1] - p01[1],
            ],
            h: [f64::from(target[0]) - p00[0], f64::from(target[1]) - p00[1]],
        }
    }

    fn recover_u(&self, v: f64) -> Option<[f64; 2]> {
        if !(-UV_TOL..=(1.0 + UV_TOL)).contains(&v) {
            return None;
        }
        let dx = self.e[0] + self.g[0] * v;
        let dy = self.e[1] + self.g[1] * v;
        let u = if dx.abs() >= dy.abs() {
            if dx.abs() <= SOLVE_EPS {
                return None;
            }
            (self.h[0] - self.f[0] * v) / dx
        } else {
            if dy.abs() <= SOLVE_EPS {
                return None;
            }
            (self.h[1] - self.f[1] * v) / dy
        };
        if !(-UV_TOL..=(1.0 + UV_TOL)).contains(&u) {
            return None;
        }
        Some([u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)])
    }

    fn solve_affine(&self) -> Option<[f64; 2]> {
        let det = cross2(self.e, self.f);
        if det.abs() <= SOLVE_EPS {
            return None;
        }
        let u = cross2(self.h, self.f) / det;
        let v = cross2(self.e, self.h) / det;
        let valid =
            (-UV_TOL..=(1.0 + UV_TOL)).contains(&u) && (-UV_TOL..=(1.0 + UV_TOL)).contains(&v);
        valid.then_some([u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)])
    }

    fn solve_quadratic(&self) -> Option<[f64; 2]> {
        let k2 = cross2(self.g, self.f);
        let k1 = cross2(self.e, self.f) + cross2(self.h, self.g);
        let k0 = cross2(self.h, self.e);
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
        let q = -0.5 * (k1 + root.copysign(k1));
        let v1 = q / k2;
        let v2 = (q.abs() > SOLVE_EPS).then_some(k0 / q);
        self.recover_u(v1)
            .or_else(|| v2.and_then(|v| self.recover_u(v)))
    }
}

#[must_use]
pub fn solve_cell_uv_cpu(cell: &MeshCellCoeffs, target: [f32; 2]) -> Option<[f32; 2]> {
    let terms = QuadSolveTerms::from_cell(cell, target);
    let uv = if terms.g[0].abs() + terms.g[1].abs() <= SOLVE_EPS {
        terms.solve_affine()
    } else {
        terms.solve_quadratic()
    }?;
    Some([uv[0] as f32, uv[1] as f32])
}

#[must_use]
pub fn smoothstep_unit(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[must_use]
pub fn clip_coverage(screen_xy: [f32; 2], clip: MeshClipSpec) -> f32 {
    let half_w = clip.rect.width * 0.5;
    let half_h = clip.rect.height * 0.5;
    if half_w <= 0.0 || half_h <= 0.0 {
        return 0.0;
    }
    let px = (screen_xy[0] - (clip.rect.x + half_w)).abs();
    let py = (screen_xy[1] - (clip.rect.y + half_h)).abs();
    let r = clip.radius.max(0.0).min(half_w.min(half_h));
    let qx = px - half_w + r;
    let qy = py - half_h + r;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    let dist = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r;
    (0.5 - dist).clamp(0.0, 1.0)
}

#[must_use]
pub fn eval_mesh_cell_fragment_linear(
    cell: &MeshCellCoeffs,
    local_uv: [f32; 2],
    coverage: f32,
    opacity: f32,
) -> Option<PremulRgba> {
    let uv = solve_cell_uv_cpu(cell, local_uv)?;
    let su = Channel(smoothstep_unit(uv[0]));
    let sv = Channel(smoothstep_unit(uv[1]));
    let c00 = PremulRgba::from_array(cell.c00);
    let c10 = PremulRgba::from_array(cell.c10);
    let c01 = PremulRgba::from_array(cell.c01);
    let c11 = PremulRgba::from_array(cell.c11);
    let top = c00.lerp(c10, su);
    let bot = c01.lerp(c11, su);
    let scale = Opacity(coverage.clamp(0.0, 1.0) * opacity.clamp(0.0, 1.0));
    Some(top.lerp(bot, sv).scale_opacity(scale))
}

#[must_use]
pub fn encode_srgba8_widget_dither(color: PremulRgba, pixel: PixelCoord, dither: bool) -> [u8; 4] {
    color.to_srgba8_dithered(pixel, DitherMode::from_bool(dither))
}
