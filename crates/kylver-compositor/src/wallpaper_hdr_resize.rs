// SPDX-License-Identifier: MIT

use kylver_core::{
    compute_span_slice_from_crop,
    hdr::{
        ChromaticityXy, ColorPrimaries, DEFAULT_SDR_WHITE_NITS, DISPLAY_P3_PRIMARIES, Mat3,
        REC709_PRIMARIES, decode_sdr_eotf_rgb, f32_to_f16_bits, identity_mat3, invert_mat3,
        mul_mat3, mul_mat3_vec3, primaries_to_xyz_matrix, rec709_to_bt2020_matrix,
    },
    normalized_to_pixel_rect,
};
use kylver_gpu::f16_to_f32;
use kylver_tokens::{NormalizedRect, WallpaperFit, hdr::SdrEotfMode};

use crate::{
    color_management::{SurfacePrimaries, SurfaceTransferFunction},
    wallpaper_hdr::{HdrImage, sanitize_f32_non_neg},
};

const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_7;
const HLG_NOMINAL_PEAK_NITS: f32 = 1000.0;
const HLG_SYSTEM_GAMMA: f32 = 1.2;

#[derive(Clone, Copy)]
struct PixelRect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Clone, Copy)]
struct HdrOutputTarget {
    width: u32,
    height: u32,
    is_hlg: bool,
}

#[derive(Clone, Copy)]
struct ResampleSpan {
    src_crop: PixelRect,
    dst_rect: PixelRect,
}

#[derive(Clone, Copy)]
struct SampleBounds {
    sx0: f32,
    sy0: f32,
    sx1: f32,
    sy1: f32,
}

pub struct HdrFitSpec {
    pub fit: WallpaperFit,
    pub out_size: (u32, u32),
    pub bg_rgba: [u8; 4],
}

pub struct HdrSpanFitSpec {
    pub output_crop: NormalizedRect,
    pub bbox_size: (f64, f64),
    pub fit: WallpaperFit,
    pub out_size: (u32, u32),
    pub bg_rgba: [u8; 4],
}

fn hlg_inverse_oetf(e_in: f32) -> f32 {
    let e = e_in.clamp(0.0, 1.0);
    if e <= 0.5 {
        (e * e) / 3.0
    } else {
        (((e - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

fn hlg_oetf(l_in: f32) -> f32 {
    let l = l_in.clamp(0.0, 1.0);
    if l <= 1.0 / 12.0 {
        (3.0 * l).sqrt()
    } else {
        HLG_A * (12.0 * l - HLG_B).max(1e-6).ln() + HLG_C
    }
}

fn decode_hdr_pixel(src: &HdrImage, idx: usize, is_hlg: bool) -> [f32; 4] {
    let b = idx * 4;
    let r = sanitize_f32_non_neg(f16_to_f32(src.pixels[b]));
    let g = sanitize_f32_non_neg(f16_to_f32(src.pixels[b + 1]));
    let bl = sanitize_f32_non_neg(f16_to_f32(src.pixels[b + 2]));
    let a = f16_to_f32(src.pixels[b + 3]).clamp(0.0, 1.0);
    if is_hlg {
        [
            hlg_inverse_oetf(r),
            hlg_inverse_oetf(g),
            hlg_inverse_oetf(bl),
            a,
        ]
    } else {
        [r, g, bl, a]
    }
}

fn encode_resampled_pixel(px: [f32; 4], is_hlg: bool, out: &mut [u16]) {
    let rgb = if is_hlg {
        [hlg_oetf(px[0]), hlg_oetf(px[1]), hlg_oetf(px[2])]
    } else {
        [px[0], px[1], px[2]]
    };
    out[0] = f32_to_f16_bits(rgb[0].clamp(0.0, 65_504.0));
    out[1] = f32_to_f16_bits(rgb[1].clamp(0.0, 65_504.0));
    out[2] = f32_to_f16_bits(rgb[2].clamp(0.0, 65_504.0));
    out[3] = f32_to_f16_bits(px[3].clamp(0.0, 1.0));
}

fn rec709_to_primaries_matrix(primaries: SurfacePrimaries) -> Mat3 {
    let target = match primaries {
        SurfacePrimaries::Rec709 => return identity_mat3(),
        SurfacePrimaries::Bt2020 => return rec709_to_bt2020_matrix(),
        SurfacePrimaries::DisplayP3 => DISPLAY_P3_PRIMARIES,
        SurfacePrimaries::Custom([r, g, b, w]) => ColorPrimaries {
            red: ChromaticityXy { x: r[0], y: r[1] },
            green: ChromaticityXy { x: g[0], y: g[1] },
            blue: ChromaticityXy { x: b[0], y: b[1] },
            white: ChromaticityXy { x: w[0], y: w[1] },
        },
    };
    let rec709_to_xyz = primaries_to_xyz_matrix(REC709_PRIMARIES);
    let target_to_xyz = primaries_to_xyz_matrix(target);
    invert_mat3(target_to_xyz).map_or_else(identity_mat3, |xyz_to_target| {
        mul_mat3(xyz_to_target, rec709_to_xyz)
    })
}

fn hlg_luma_coeffs(primaries: SurfacePrimaries) -> [f32; 3] {
    match primaries {
        SurfacePrimaries::Rec709 => [0.2126, 0.7152, 0.0722],
        SurfacePrimaries::DisplayP3 => [0.228_974_6, 0.691_738_5, 0.079_286_9],
        SurfacePrimaries::Bt2020 => [0.2627, 0.6780, 0.0593],
        SurfacePrimaries::Custom([r, g, b, w]) => primaries_to_xyz_matrix(ColorPrimaries {
            red: ChromaticityXy { x: r[0], y: r[1] },
            green: ChromaticityXy { x: g[0], y: g[1] },
            blue: ChromaticityXy { x: b[0], y: b[1] },
            white: ChromaticityXy { x: w[0], y: w[1] },
        })[1],
    }
}

fn hlg_inverse_ootf(rgb_norm: [f32; 3], primaries: SurfacePrimaries) -> [f32; 3] {
    let scale = DEFAULT_SDR_WHITE_NITS / HLG_NOMINAL_PEAK_NITS;
    let display = rgb_norm.map(|c| sanitize_f32_non_neg(c * scale));
    let [lr, lg, lb] = hlg_luma_coeffs(primaries);
    let y_d = (lr * display[0] + lg * display[1] + lb * display[2]).clamp(0.0, 1.0);
    if y_d <= 0.0 {
        return [0.0; 3];
    }
    let gain = y_d.powf((1.0 - HLG_SYSTEM_GAMMA) / HLG_SYSTEM_GAMMA);
    display.map(|c| (c * gain).clamp(0.0, 1.0))
}

fn srgb_bg_to_hdr_fill(bg_rgba: [u8; 4], is_hlg: bool, primaries: SurfacePrimaries) -> [u16; 4] {
    let srgb = [
        bg_rgba[0] as f32 / 255.0,
        bg_rgba[1] as f32 / 255.0,
        bg_rgba[2] as f32 / 255.0,
    ];
    let lin = decode_sdr_eotf_rgb(srgb, SdrEotfMode::SrgbPiecewise);
    let rgb = if is_hlg {
        let in_primaries = mul_mat3_vec3(rec709_to_primaries_matrix(primaries), lin);
        hlg_inverse_ootf(in_primaries, primaries).map(hlg_oetf)
    } else {
        let bt2020 = mul_mat3_vec3(rec709_to_bt2020_matrix(), lin).map(sanitize_f32_non_neg);
        bt2020.map(|c| c * DEFAULT_SDR_WHITE_NITS)
    };
    [
        f32_to_f16_bits(rgb[0]),
        f32_to_f16_bits(rgb[1]),
        f32_to_f16_bits(rgb[2]),
        f32_to_f16_bits(bg_rgba[3] as f32 / 255.0),
    ]
}

impl ResampleSpan {
    fn bounds_for(self, dst_pos: (u32, u32)) -> SampleBounds {
        let (dx, dy) = dst_pos;
        let inv_w = 1.0 / self.dst_rect.w.max(1) as f32;
        let inv_h = 1.0 / self.dst_rect.h.max(1) as f32;
        let cw = self.src_crop.w as f32;
        let ch = self.src_crop.h as f32;
        SampleBounds {
            sx0: self.src_crop.x as f32 + (dx as f32) * cw * inv_w,
            sx1: self.src_crop.x as f32 + ((dx + 1) as f32) * cw * inv_w,
            sy0: self.src_crop.y as f32 + (dy as f32) * ch * inv_h,
            sy1: self.src_crop.y as f32 + ((dy + 1) as f32) * ch * inv_h,
        }
    }
}

struct Resampler<'a> {
    src: &'a HdrImage,
    is_hlg: bool,
}

impl Resampler<'_> {
    fn sample(&self, bounds: SampleBounds) -> [f32; 4] {
        if (bounds.sx1 - bounds.sx0) > 1.5 || (bounds.sy1 - bounds.sy0) > 1.5 {
            return self.area_average(bounds);
        }
        let u = (0.5 * (bounds.sx0 + bounds.sx1) - 0.5)
            .clamp(0.0, self.src.width.saturating_sub(1) as f32);
        let v = (0.5 * (bounds.sy0 + bounds.sy1) - 0.5)
            .clamp(0.0, self.src.height.saturating_sub(1) as f32);
        let x0 = u.floor() as u32;
        let y0 = v.floor() as u32;
        let x1 = (x0 + 1).min(self.src.width - 1);
        let y1 = (y0 + 1).min(self.src.height - 1);
        let (fx, fy) = (u - x0 as f32, v - y0 as f32);
        let w = self.src.width as usize;
        let p00 = decode_hdr_pixel(self.src, y0 as usize * w + x0 as usize, self.is_hlg);
        let p10 = decode_hdr_pixel(self.src, y0 as usize * w + x1 as usize, self.is_hlg);
        let p01 = decode_hdr_pixel(self.src, y1 as usize * w + x0 as usize, self.is_hlg);
        let p11 = decode_hdr_pixel(self.src, y1 as usize * w + x1 as usize, self.is_hlg);
        let mut out = [0.0_f32; 4];
        for i in 0..4 {
            let top = p00[i] + (p10[i] - p00[i]) * fx;
            let bot = p01[i] + (p11[i] - p01[i]) * fx;
            out[i] = top + (bot - top) * fy;
        }
        out
    }

    fn accumulate_row(&self, bounds: SampleBounds, (y, wy): (u32, f64), acc: &mut [f64; 4]) -> f64 {
        let x_start = bounds.sx0.floor().max(0.0) as u32;
        let x_end = (bounds.sx1.ceil().min(self.src.width as f32) as u32)
            .max(x_start + 1)
            .min(self.src.width);
        let w = self.src.width as usize;
        let mut row_w = 0.0_f64;
        for x in x_start..x_end {
            let wx =
                f64::from(((x + 1) as f32).min(bounds.sx1) - (x as f32).max(bounds.sx0)).max(0.0);
            let weight = wx * wy;
            if weight <= 0.0 {
                continue;
            }
            let px = decode_hdr_pixel(self.src, y as usize * w + x as usize, self.is_hlg);
            for i in 0..4 {
                acc[i] += f64::from(px[i]) * weight;
            }
            row_w += weight;
        }
        row_w
    }

    fn area_average(&self, bounds: SampleBounds) -> [f32; 4] {
        let y_start = bounds.sy0.floor().max(0.0) as u32;
        let y_end = (bounds.sy1.ceil().min(self.src.height as f32) as u32)
            .max(y_start + 1)
            .min(self.src.height);
        let mut acc = [0.0_f64; 4];
        let mut w_sum = 0.0_f64;
        for y in y_start..y_end {
            let wy =
                f64::from(((y + 1) as f32).min(bounds.sy1) - (y as f32).max(bounds.sy0)).max(0.0);
            if wy > 0.0 {
                w_sum += self.accumulate_row(bounds, (y, wy), &mut acc);
            }
        }
        if w_sum <= 0.0 {
            let sx = (bounds.sx0.round() as u32).min(self.src.width - 1) as usize;
            let sy = (bounds.sy0.round() as u32).min(self.src.height - 1) as usize;
            return decode_hdr_pixel(self.src, sy * self.src.width as usize + sx, self.is_hlg);
        }
        let inv = 1.0 / w_sum;
        [
            (acc[0] * inv) as f32,
            (acc[1] * inv) as f32,
            (acc[2] * inv) as f32,
            (acc[3] * inv) as f32,
        ]
    }
}

fn fill_hdr_canvas(target: HdrOutputTarget, fill: [u16; 4]) -> Vec<u16> {
    let mut dst = vec![0u16; (target.width as usize) * (target.height as usize) * 4];
    for px in dst.as_chunks_mut::<4>().0 {
        *px = fill;
    }
    dst
}

fn blit_resampled_region(
    src: &HdrImage,
    dst: &mut [u16],
    target: HdrOutputTarget,
    region: ResampleSpan,
) {
    let resampler = Resampler {
        src,
        is_hlg: target.is_hlg,
    };
    let copy_w = region
        .dst_rect
        .w
        .min(target.width.saturating_sub(region.dst_rect.x));
    let copy_h = region
        .dst_rect
        .h
        .min(target.height.saturating_sub(region.dst_rect.y));
    let dst_stride = target.width as usize * 4;
    for ry in 0..copy_h {
        let row_off = (region.dst_rect.y + ry) as usize * dst_stride;
        for rx in 0..copy_w {
            let px = resampler.sample(region.bounds_for((rx, ry)));
            let off = row_off + (region.dst_rect.x + rx) as usize * 4;
            encode_resampled_pixel(px, target.is_hlg, &mut dst[off..off + 4]);
        }
    }
}

fn centered_subrect(outer: u32, inner: u32) -> (u32, u32) {
    let size = inner.clamp(1, outer);
    ((outer - size) / 2, size)
}

fn aspect_span(src: (u32, u32), dst: (u32, u32), cover: bool) -> ResampleSpan {
    let sx = f64::from(dst.0) / f64::from(src.0);
    let sy = f64::from(dst.1) / f64::from(src.1);
    let scale = if cover { sx.max(sy) } else { sx.min(sy) };
    if cover {
        let (cx, cw) = centered_subrect(src.0, (f64::from(dst.0) / scale).round() as u32);
        let (cy, ch) = centered_subrect(src.1, (f64::from(dst.1) / scale).round() as u32);
        return ResampleSpan {
            src_crop: PixelRect {
                x: cx,
                y: cy,
                w: cw,
                h: ch,
            },
            dst_rect: PixelRect {
                x: 0,
                y: 0,
                w: dst.0,
                h: dst.1,
            },
        };
    }
    let (dx, dw) = centered_subrect(dst.0, (f64::from(src.0) * scale).round() as u32);
    let (dy, dh) = centered_subrect(dst.1, (f64::from(src.1) * scale).round() as u32);
    ResampleSpan {
        src_crop: PixelRect {
            x: 0,
            y: 0,
            w: src.0,
            h: src.1,
        },
        dst_rect: PixelRect {
            x: dx,
            y: dy,
            w: dw,
            h: dh,
        },
    }
}

fn center_span((sw, sh): (u32, u32), (out_w, out_h): (u32, u32)) -> ResampleSpan {
    let copy_w = sw.min(out_w);
    let copy_h = sh.min(out_h);
    ResampleSpan {
        src_crop: PixelRect {
            x: sw.saturating_sub(out_w) / 2,
            y: sh.saturating_sub(out_h) / 2,
            w: copy_w,
            h: copy_h,
        },
        dst_rect: PixelRect {
            x: out_w.saturating_sub(sw) / 2,
            y: out_h.saturating_sub(sh) / 2,
            w: copy_w,
            h: copy_h,
        },
    }
}

fn compute_fit_span(src: (u32, u32), dst: (u32, u32), fit: WallpaperFit) -> ResampleSpan {
    match fit {
        WallpaperFit::Stretch => ResampleSpan {
            src_crop: PixelRect {
                x: 0,
                y: 0,
                w: src.0,
                h: src.1,
            },
            dst_rect: PixelRect {
                x: 0,
                y: 0,
                w: dst.0,
                h: dst.1,
            },
        },
        WallpaperFit::Cover => aspect_span(src, dst, true),
        WallpaperFit::Contain => aspect_span(src, dst, false),
        WallpaperFit::Center => center_span(src, dst),
    }
}

fn is_exact_stretch(src: &HdrImage, fit: WallpaperFit, out_size: (u32, u32)) -> bool {
    fit == WallpaperFit::Stretch && (src.width, src.height) == out_size
}

#[must_use]
pub fn fit_hdr_to_output(src: &HdrImage, spec: HdrFitSpec) -> Vec<u16> {
    let target = HdrOutputTarget {
        width: spec.out_size.0.max(1),
        height: spec.out_size.1.max(1),
        is_hlg: src.color_desc.transfer == SurfaceTransferFunction::Hlg,
    };
    let fill = srgb_bg_to_hdr_fill(spec.bg_rgba, target.is_hlg, src.color_desc.primaries);
    let mut dst = fill_hdr_canvas(target, fill);
    if src.width == 0 || src.height == 0 {
        return dst;
    }
    if is_exact_stretch(src, spec.fit, (target.width, target.height)) {
        dst.copy_from_slice(&src.pixels);
        return dst;
    }
    let span = compute_fit_span(
        (src.width, src.height),
        (target.width, target.height),
        spec.fit,
    );
    blit_resampled_region(src, &mut dst, target, span);
    dst
}

#[must_use]
pub fn fit_span_hdr_to_output(src: &HdrImage, spec: HdrSpanFitSpec) -> Vec<u16> {
    let target = HdrOutputTarget {
        width: spec.out_size.0.max(1),
        height: spec.out_size.1.max(1),
        is_hlg: src.color_desc.transfer == SurfaceTransferFunction::Hlg,
    };
    let fill = srgb_bg_to_hdr_fill(spec.bg_rgba, target.is_hlg, src.color_desc.primaries);
    let Some(slice) = compute_span_slice_from_crop(
        spec.output_crop,
        spec.bbox_size,
        (src.width, src.height),
        spec.fit,
    ) else {
        return fill_hdr_canvas(target, fill);
    };
    let mut dst = fill_hdr_canvas(target, fill);
    let (sx, sy, sw, sh) = normalized_to_pixel_rect(slice.src_crop, src.width, src.height);
    let (dx, dy, dw, dh) = normalized_to_pixel_rect(slice.dst_rect, target.width, target.height);
    blit_resampled_region(
        src,
        &mut dst,
        target,
        ResampleSpan {
            src_crop: PixelRect {
                x: sx,
                y: sy,
                w: sw,
                h: sh,
            },
            dst_rect: PixelRect {
                x: dx,
                y: dy,
                w: dw,
                h: dh,
            },
        },
    );
    dst
}
