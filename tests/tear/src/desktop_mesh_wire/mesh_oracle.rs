// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::{
    Channel, MAX_RASTER_DIM, MeshGrid, MeshPoint, Opacity, PixelCoord, PremulRgba, RasterOptions,
    Rgba, composite_isolated_group, deterministic_dither, eval_bilinear, inverse_bilinear,
    parse_hex_color, smoothstep,
};

use super::rng::Rng64;

pub type CheckErr = (String, String);

pub fn fail(name: &str, msg: impl Into<String>) -> CheckErr {
    (name.to_owned(), msg.into())
}

pub struct GridSpec {
    pub dim: usize,
    pub seed: u64,
    pub jitter_scale: f32,
}

pub struct MutSpec {
    pub kind: u8,
    pub dim: usize,
    pub seed: u64,
}

pub struct OracleSpec {
    pub dim: usize,
    pub seed: u64,
    pub dither: bool,
}

pub fn build_valid_points(spec: &GridSpec, rng: &mut Rng64) -> Vec<MeshPoint> {
    let step = 1.0 / (spec.dim - 1) as f32;
    let max_jit = step * spec.jitter_scale;
    let mut pts = Vec::with_capacity(spec.dim * spec.dim);
    for r in 0..spec.dim {
        for c in 0..spec.dim {
            let mut x = c as f32 * step;
            let mut y = r as f32 * step;
            if c > 0 && c + 1 < spec.dim {
                x += rng.range_f32(-max_jit, max_jit);
            }
            if r > 0 && r + 1 < spec.dim {
                y += rng.range_f32(-max_jit, max_jit);
            }
            let color = Rgba::from_array([
                rng.next_f32(),
                rng.next_f32(),
                rng.next_f32(),
                rng.range_f32(0.0, 1.0),
            ]);
            pts.push(MeshPoint::new(x, y, color));
        }
    }
    pts
}

pub fn build_valid_grid(spec: GridSpec) -> Result<MeshGrid, CheckErr> {
    let mut rng = Rng64::new(spec.seed);
    let pts = build_valid_points(&spec, &mut rng);
    MeshGrid::new(spec.dim, spec.dim, pts)
        .map_err(|e| fail("valid-grid-accepted", format!("{e:?}")))
}

pub fn check_valid_grid(spec: GridSpec) -> Result<(), CheckErr> {
    let grid = build_valid_grid(spec)?;
    grid.validate()
        .map_err(|e| fail("valid-grid-recheck", format!("{e:?}")))
}

pub fn check_invalid_mutation(spec: MutSpec) -> Result<(), CheckErr> {
    let mut rng = Rng64::new(spec.seed);
    let mut pts = build_valid_points(
        &GridSpec {
            dim: spec.dim,
            seed: spec.seed,
            jitter_scale: 0.1,
        },
        &mut rng,
    );
    let (rows, cols) = apply_mutation(spec.kind, spec.dim, &mut pts, &mut rng);
    if MeshGrid::new(rows, cols, pts).is_ok() {
        return Err(fail(
            "invalid-mesh-rejected",
            format!(
                "mutation kind={} dim={} seed={} unexpectedly accepted",
                spec.kind, spec.dim, spec.seed
            ),
        ));
    }
    Ok(())
}

fn apply_mutation(kind: u8, d: usize, pts: &mut Vec<MeshPoint>, rng: &mut Rng64) -> (usize, usize) {
    match kind {
        0 => mutate_non_finite(pts, rng),
        1 => mutate_out_of_bounds(pts, rng),
        2 => mutate_corner(d, pts, rng),
        3 => mutate_edge_off(d, pts, rng),
        4 => mutate_color_invalid(pts, rng),
        5 => swap_boundary_pair(d, pts),
        6 => mutate_interior_fold(d, pts),
        _ => return mutate_bad_shape(d, pts),
    }
    (d, d)
}

fn mutate_non_finite(pts: &mut [MeshPoint], rng: &mut Rng64) {
    let vals = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let idx = rng.range_usize(pts.len());
    let val = vals[rng.range_usize(vals.len())];
    if (rng.next_u64() & 1) == 0 {
        pts[idx].x = val;
    } else {
        pts[idx].y = val;
    }
}

fn mutate_out_of_bounds(pts: &mut [MeshPoint], rng: &mut Rng64) {
    let idx = rng.range_usize(pts.len());
    let val = if (rng.next_u64() & 1) == 0 {
        -0.01 - rng.next_f32()
    } else {
        1.01 + rng.next_f32()
    };
    if (rng.next_u64() & 2) == 0 {
        pts[idx].x = val;
    } else {
        pts[idx].y = val;
    }
}

fn mutate_corner(d: usize, pts: &mut [MeshPoint], rng: &mut Rng64) {
    let corners = [0, d - 1, (d - 1) * d, d * d - 1];
    let idx = corners[rng.range_usize(corners.len())];
    let delta = 0.01 + rng.range_f32(0.0, 0.2);
    if pts[idx].x < 0.5 {
        pts[idx].x += delta;
    } else {
        pts[idx].x -= delta;
    }
}

fn mutate_edge_off(d: usize, pts: &mut [MeshPoint], rng: &mut Rng64) {
    if d >= 3 {
        pts[1].y = 0.02 + rng.range_f32(0.0, 0.1);
    } else {
        pts[0].y = 0.05;
    }
}

fn mutate_color_invalid(pts: &mut [MeshPoint], rng: &mut Rng64) {
    let idx = rng.range_usize(pts.len());
    let bad = match rng.range_usize(4) {
        0 => f32::NAN,
        1 => f32::INFINITY,
        2 => -0.05,
        _ => 1.05,
    };
    match rng.range_usize(4) {
        0 => pts[idx].color.r = bad,
        1 => pts[idx].color.g = bad,
        2 => pts[idx].color.b = bad,
        _ => pts[idx].color.a = bad,
    }
}

fn swap_boundary_pair(d: usize, pts: &mut [MeshPoint]) {
    if d >= 3 {
        let a = pts[1].x;
        let b = pts[2].x.min(0.99);
        pts[1].x = b;
        pts[2].x = a.max(0.01);
        if pts[2].x > pts[1].x {
            pts.swap(1, 2);
        }
    } else {
        pts[0].x = pts[1].x;
    }
}

fn mutate_interior_fold(d: usize, pts: &mut [MeshPoint]) {
    if d >= 3 {
        pts[d + 1].x = 0.99;
        pts[d + 1].y = 0.99;
    } else {
        pts[0].x = 0.5;
    }
}

fn mutate_bad_shape(d: usize, pts: &mut Vec<MeshPoint>) -> (usize, usize) {
    match d {
        2 => (1, 2),
        3 => {
            pts.pop();
            (3, 3)
        }
        _ => (9, 8),
    }
}

pub fn check_oracle_smooth_and_alpha(spec: OracleSpec) -> Result<(), CheckErr> {
    let grid = build_valid_grid(GridSpec {
        dim: spec.dim,
        seed: spec.seed,
        jitter_scale: 0.2,
    })?;
    let opts = RasterOptions {
        width: 16,
        height: 16,
        opacity: 0.75,
        dither: spec.dither,
    };
    let pixels = grid
        .rasterize_rgba8(opts)
        .map_err(|e| fail("rasterize-valid", format!("{e:?}")))?;
    if pixels.len() != 16 * 16 * 4 {
        return Err(fail("rasterize-len", "unexpected pixel buffer size"));
    }
    check_sample_bounds_and_corners(&grid)?;
    check_raster_matches_sample(&grid, &pixels, opts)?;
    check_invalid_raster_options(&grid)?;
    check_zero_alpha_zero_rgb()
}

fn check_sample_bounds_and_corners(grid: &MeshGrid) -> Result<(), CheckErr> {
    let dim = grid.rows();
    for r in 0..dim {
        for c in 0..dim {
            let p = grid.point(r, c);
            let sample = grid
                .sample_at(p.x, p.y)
                .ok_or_else(|| fail("sample-corner-present", format!("missing ({r},{c})")))?;
            assert_premul_valid(sample, "corner-sample")?;
            let exp = p.color.to_premul_linear();
            if !premul_close(sample, exp, 1e-4) {
                return Err(fail(
                    "corner-color-match",
                    format!("({r},{c}) got {sample:?}, expected {exp:?}"),
                ));
            }
        }
    }
    check_cell_edge_smoothstep(grid)
}

fn check_cell_edge_smoothstep(grid: &MeshGrid) -> Result<(), CheckErr> {
    let cell = grid.cell(0, 0);
    for &u in &[0.25_f64, 0.5, 0.75] {
        let (x, y) = eval_bilinear(cell.corners_f64(), u, 0.0);
        let actual = grid
            .sample_at(x as f32, y as f32)
            .ok_or_else(|| fail("sample-edge-present", format!("missing edge u={u}")))?;
        let su = Channel(smoothstep(Channel(u as f32)));
        let exp = cell
            .p00
            .color
            .to_premul_linear()
            .lerp(cell.p10.color.to_premul_linear(), su);
        if !premul_close(actual, exp, 1e-4) {
            return Err(fail(
                "edge-smoothstep-match",
                format!("u={u} got {actual:?}, expected {exp:?}"),
            ));
        }
    }
    Ok(())
}

struct RasterCheck<'a> {
    grid: &'a MeshGrid,
    pixels: &'a [u8],
    opts: RasterOptions,
    tol: u8,
}

fn check_raster_matches_sample(
    grid: &MeshGrid,
    pixels: &[u8],
    opts: RasterOptions,
) -> Result<(), CheckErr> {
    let check = RasterCheck {
        grid,
        pixels,
        opts,
        tol: if opts.dither { 2 } else { 1 },
    };
    for py in 0..opts.height {
        for px in 0..opts.width {
            check_single_pixel(&check, PixelCoord::new(px, py))?;
        }
    }
    Ok(())
}

fn check_single_pixel(check: &RasterCheck<'_>, coord: PixelCoord) -> Result<(), CheckErr> {
    let x = (coord.x as f32 + 0.5) / check.opts.width as f32;
    let y = (coord.y as f32 + 0.5) / check.opts.height as f32;
    let sample = check
        .grid
        .sample_at(x, y)
        .ok_or_else(|| fail("sample-pixel-present", format!("{coord:?}")))?;
    assert_premul_valid(sample, "pixel-sample")?;
    let exp = sample
        .scale_opacity(Opacity(check.opts.opacity))
        .to_srgba()
        .to_rgba8();
    let base = ((coord.y * check.opts.width + coord.x) * 4) as usize;
    let max_diff = (0..4)
        .map(|ch| check.pixels[base + ch].abs_diff(exp[ch]))
        .max()
        .unwrap_or(0);
    if max_diff > check.tol {
        return Err(fail(
            "raster-oracle-match",
            format!("{coord:?} max_diff={max_diff} > {}", check.tol),
        ));
    }
    Ok(())
}

fn check_invalid_raster_options(grid: &MeshGrid) -> Result<(), CheckErr> {
    let bad = [
        RasterOptions::new(0, 8),
        RasterOptions::new(8, 0),
        RasterOptions::new(MAX_RASTER_DIM + 1, 8),
        RasterOptions {
            width: 4,
            height: 4,
            opacity: f32::NAN,
            dither: false,
        },
        RasterOptions {
            width: 4,
            height: 4,
            opacity: 1.5,
            dither: false,
        },
    ];
    for opt in bad {
        if grid.rasterize_rgba8(opt).is_ok() {
            return Err(fail("invalid-raster-opts-rejected", format!("{opt:?}")));
        }
    }
    Ok(())
}

fn is_all_zero(c: PremulRgba) -> bool {
    c == PremulRgba::TRANSPARENT
}

fn check_zero_alpha_zero_rgb() -> Result<(), CheckErr> {
    let p_clear = Rgba::from_array([1.0, 0.5, 0.25, 0.0]).to_premul_linear();
    if !is_all_zero(p_clear) {
        return Err(fail("zero-alpha-zero-rgb", format!("{p_clear:?}")));
    }
    let clear = Rgba::from_array([1.0, 1.0, 1.0, 0.0]);
    let pts = vec![
        MeshPoint::new(0.0, 0.0, clear),
        MeshPoint::new(1.0, 0.0, clear),
        MeshPoint::new(0.0, 1.0, clear),
        MeshPoint::new(1.0, 1.0, clear),
    ];
    let grid = MeshGrid::new(2, 2, pts).map_err(|e| fail("clear-grid", format!("{e:?}")))?;
    let mid = grid
        .sample_at(0.5, 0.5)
        .ok_or_else(|| fail("clear-mid", "missing"))?;
    if !is_all_zero(mid) {
        return Err(fail("clear-grid-zero-rgb", format!("{mid:?}")));
    }
    Ok(())
}

pub fn check_group_alpha_and_inverse(seed: u64) -> Result<(), CheckErr> {
    check_isolated_group_50_percent()?;
    check_hex_scaled_alpha()?;
    check_dither_stability(seed)?;
    check_inverse_bilinear_roundtrip(seed)
}

fn check_isolated_group_50_percent() -> Result<(), CheckErr> {
    let red = Rgba::from_array([1.0, 0.0, 0.0, 1.0]).to_premul_linear();
    let blue = Rgba::from_array([0.0, 0.0, 1.0, 1.0]).to_premul_linear();
    let out = composite_isolated_group(PremulRgba::TRANSPARENT, &[red, blue], Opacity(0.5));
    if (out.a - 0.5).abs() > 1e-5 {
        return Err(fail(
            "isolated-group-50pct",
            format!("expected alpha 0.5, got {}", out.a),
        ));
    }
    Ok(())
}

fn check_hex_scaled_alpha() -> Result<(), CheckErr> {
    let c = parse_hex_color("#ffae9740").map_err(|e| fail("parse-hex", format!("{e:?}")))?;
    let scaled = c.to_premul_linear().scale_opacity(Opacity(0.35));
    let expected = (f32::from(0x40_u8) / 255.0) * 0.35;
    if (scaled.a - expected).abs() > 1e-4 {
        return Err(fail(
            "hex-scaled-alpha",
            format!("expected ~{expected:.5}, got {:.5}", scaled.a),
        ));
    }
    Ok(())
}

fn dither_is_valid(a: f32, b: f32) -> bool {
    let bound = 0.5 / 255.0 + 1e-6;
    a == b && a.is_finite() && a.abs() <= bound
}

fn check_dither_stability(seed: u64) -> Result<(), CheckErr> {
    let mut rng = Rng64::new(seed);
    let coord = PixelCoord::new(rng.range_usize(512) as u32, rng.range_usize(512) as u32);
    let a = deterministic_dither(coord);
    let b = deterministic_dither(coord);
    if !dither_is_valid(a, b) {
        return Err(fail("dither-stable-bounded", format!("a={a} b={b}")));
    }
    Ok(())
}

fn check_inverse_bilinear_roundtrip(seed: u64) -> Result<(), CheckErr> {
    let grid = build_valid_grid(GridSpec {
        dim: 3,
        seed,
        jitter_scale: 0.22,
    })?;
    let mut rng = Rng64::new(seed ^ 0xCAFE);
    for row in 0..2 {
        for col in 0..2 {
            let cell = grid.cell(row, col);
            let u = f64::from(rng.range_f32(0.05, 0.95));
            let v = f64::from(rng.range_f32(0.05, 0.95));
            let (px, py) = eval_bilinear(cell.corners_f64(), u, v);
            let (ru, rv) = inverse_bilinear(cell, px, py).ok_or_else(|| {
                fail(
                    "inverse-bilinear-found",
                    format!("cell ({row},{col}) uv=({u},{v})"),
                )
            })?;
            if (ru - u).abs() > 1e-5 || (rv - v).abs() > 1e-5 {
                return Err(fail(
                    "inverse-bilinear-accuracy",
                    format!("got ({ru},{rv}) vs ({u},{v})"),
                ));
            }
        }
    }
    Ok(())
}

pub fn assert_premul_valid(c: PremulRgba, ctx: &str) -> Result<(), CheckErr> {
    let finite = [c.r, c.g, c.b, c.a].into_iter().all(f32::is_finite);
    if !finite {
        return Err(fail("premul-finite", format!("{ctx}: {c:?}")));
    }
    let in_unit = [c.r, c.g, c.b, c.a]
        .into_iter()
        .all(|v| (-1e-5..=1.0 + 1e-5).contains(&v));
    if !in_unit {
        return Err(fail("premul-unit-range", format!("{ctx}: {c:?}")));
    }
    let max_rgb = c.r.max(c.g).max(c.b);
    if max_rgb > c.a + 1e-4 {
        return Err(fail("premul-rgb-le-alpha", format!("{ctx}: {c:?}")));
    }
    Ok(())
}

fn premul_close(a: PremulRgba, b: PremulRgba, tol: f32) -> bool {
    (a.r - b.r).abs() <= tol
        && (a.g - b.g).abs() <= tol
        && (a.b - b.b).abs() <= tol
        && (a.a - b.a).abs() <= tol
}
