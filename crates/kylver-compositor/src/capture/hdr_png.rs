// SPDX-License-Identifier: MIT

//! Dual HDR10 (16-bit PQ BT.2020 PNG 3 with `cICP`/`mDCV`/`cLLI`) and P99.9 outlier-immune
//! tone-mapped SDR companion PNG encoding.

use std::path::{Path, PathBuf};

use kylver_core::hdr::{
    BT2020_PRIMARIES, D65_WHITE, bt2020_to_rec709_matrix, bt2390_eetf_nits, encode_sdr_oetf_rgb,
    linear_to_pq, mul_mat3_vec3,
};
use kylver_gpu::{CaptureReadbackF16Result, CaptureReadbackResult, f16_to_f32};
use kylver_tokens::hdr::{ScreenshotColorMode, SdrEotfMode};

/// Number of logarithmic luminance histogram bins covering `1.0..=10_000.0` cd/m².
const HISTOGRAM_BINS: usize = 256;
/// Upper luminance bound encoded by ST 2084 PQ (cd/m²).
const PQ_MAX_NITS: f32 = 10_000.0;
/// BT.2020 relative luminance weights.
const BT2020_LUMA: [f32; 3] = [0.262_700_2, 0.677_998_1, 0.059_301_7];

/// Metadata driving dual HDR+SDR screenshot PNG encoding on a background worker thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct HdrScreenshotParams {
    pub(super) mode: ScreenshotColorMode,
    pub(super) sdr_white_nits: f32,
    pub(super) sdr_oetf: SdrEotfMode,
    pub(super) display_peak_nits: f32,
    pub(super) display_min_nits: f32,
}

/// Output paths and optional clipboard PNG bytes produced by [`encode_hdr_screenshot_pair`].
pub(super) struct EncodedHdrScreenshot {
    pub(super) path: PathBuf,
    pub(super) hdr_path: Option<PathBuf>,
    pub(super) clipboard_png: Option<Vec<u8>>,
}

/// Derives the `<stem>-hdr.<ext>` companion path, appending `-hdr` unconditionally so stems
/// already ending in `-hdr` never collide with the SDR path in `ScreenshotColorMode::Both`.
#[must_use]
pub(super) fn hdr_companion_path(save_path: &Path) -> PathBuf {
    let parent = save_path.parent().unwrap_or_else(|| Path::new(""));
    let stem = save_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("screenshot");
    let ext = save_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png");
    parent.join(format!("{stem}-hdr.{ext}"))
}

/// Encodes HDR (and/or SDR companion) PNG byte buffers and writes them to disk.
pub(super) fn encode_hdr_screenshot_pair(
    save_path: PathBuf,
    f16_frame: &CaptureReadbackF16Result,
    sdr_bypass_frame: Option<CaptureReadbackResult>,
    params: HdrScreenshotParams,
    copy_to_clipboard: bool,
) -> Result<EncodedHdrScreenshot, String> {
    let stats = analyze_f16_luminance(f16_frame, params.sdr_white_nits, params.display_peak_nits);
    let hdr_path = hdr_companion_path(&save_path);

    let want_hdr = matches!(
        params.mode,
        ScreenshotColorMode::Both | ScreenshotColorMode::HdrOnly
    );
    let want_sdr = matches!(
        params.mode,
        ScreenshotColorMode::Both | ScreenshotColorMode::SdrOnly
    );

    if want_hdr {
        let hdr_bytes = encode_hdr_pq16_png(f16_frame, params, stats)?;
        std::fs::write(&hdr_path, &hdr_bytes).map_err(|err| {
            format!(
                "failed to write HDR screenshot {}: {err}",
                hdr_path.display()
            )
        })?;
    }

    let clipboard_png = if want_sdr {
        let sdr_bytes =
            encode_sdr_companion_bytes(f16_frame, sdr_bypass_frame, params, stats.p99_9_peak_nits)?;
        std::fs::write(&save_path, &sdr_bytes)
            .map_err(|err| format!("failed to write screenshot {}: {err}", save_path.display()))?;
        copy_to_clipboard.then_some(sdr_bytes)
    } else {
        None
    };

    Ok(match params.mode {
        ScreenshotColorMode::Both => EncodedHdrScreenshot {
            path: save_path,
            hdr_path: Some(hdr_path),
            clipboard_png,
        },
        ScreenshotColorMode::SdrOnly => EncodedHdrScreenshot {
            path: save_path,
            hdr_path: None,
            clipboard_png,
        },
        ScreenshotColorMode::HdrOnly => EncodedHdrScreenshot {
            path: hdr_path,
            hdr_path: None,
            clipboard_png: None,
        },
    })
}

fn encode_sdr_companion_bytes(
    f16_frame: &CaptureReadbackF16Result,
    sdr_bypass_frame: Option<CaptureReadbackResult>,
    params: HdrScreenshotParams,
    p99_9_peak_nits: f32,
) -> Result<Vec<u8>, String> {
    if let Some(bypass) = sdr_bypass_frame {
        return encode_rgba8_png_with_oetf(
            bypass.rgba,
            bypass.width,
            bypass.height,
            SdrEotfMode::SrgbPiecewise,
        );
    }
    let sdr_rgba = tonemap_f16_to_sdr_rgba8(
        f16_frame,
        params.sdr_white_nits,
        p99_9_peak_nits,
        params.sdr_oetf,
    );
    encode_rgba8_png_with_oetf(sdr_rgba, f16_frame.width, f16_frame.height, params.sdr_oetf)
}

#[derive(Debug, Clone, Copy)]
struct FrameLuminanceStats {
    max_cll_nits: f32,
    max_fall_nits: f32,
    p99_9_peak_nits: f32,
}

fn unpremultiply_f16_rgba(px: &[u16; 4]) -> ([f32; 3], f32) {
    let raw_a = f16_to_f32(px[3]);
    let alpha = if raw_a.is_finite() {
        raw_a.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let r = safe_f16_nits(px[0]);
    let g = safe_f16_nits(px[1]);
    let b = safe_f16_nits(px[2]);
    if alpha <= 0.0 {
        ([0.0; 3], 0.0)
    } else if alpha < 1.0 {
        let inv = 1.0 / alpha.max(1e-5);
        (
            [
                (r * inv).min(PQ_MAX_NITS),
                (g * inv).min(PQ_MAX_NITS),
                (b * inv).min(PQ_MAX_NITS),
            ],
            alpha,
        )
    } else {
        ([r, g, b], 1.0)
    }
}

fn analyze_f16_luminance(
    frame: &CaptureReadbackF16Result,
    sdr_white_nits: f32,
    display_peak_nits: f32,
) -> FrameLuminanceStats {
    let base_white = sanitize_positive(sdr_white_nits, 203.0);
    let ceiling = sanitize_positive(display_peak_nits, 1000.0).max(base_white);
    let mut bins = [0_u64; HISTOGRAM_BINS];
    let mut total_pixels = 0_u64;
    let mut max_cll = 0.0_f32;
    let mut sum_max_rgb = 0.0_f64;
    let log_max = PQ_MAX_NITS.ln();

    for px in frame.rgba_f16.as_chunks::<4>().0 {
        let ([r, g, b], _alpha) = unpremultiply_f16_rgba(px);
        let max_rgb = r.max(g).max(b);
        max_cll = max_cll.max(max_rgb);
        // Per §2.6 #1: MaxFALL is computed as the mean of per-pixel max(R, G, B).
        sum_max_rgb += f64::from(max_rgb);
        let bin = if max_rgb <= 1.0 {
            0
        } else {
            let t = (max_rgb.ln() / log_max).clamp(0.0, 1.0);
            ((t * (HISTOGRAM_BINS - 1) as f32).round() as usize).min(HISTOGRAM_BINS - 1)
        };
        bins[bin] += 1;
        total_pixels += 1;
    }

    if total_pixels == 0 {
        return FrameLuminanceStats {
            max_cll_nits: base_white,
            max_fall_nits: base_white,
            p99_9_peak_nits: base_white,
        };
    }

    let target_rank = ((total_pixels.saturating_sub(1)) as f64 * 0.999).floor() as u64;
    let mut accum = 0_u64;
    let mut p99_bin = HISTOGRAM_BINS - 1;
    for (idx, &count) in bins.iter().enumerate() {
        accum += count;
        if accum > target_rank {
            p99_bin = idx;
            break;
        }
    }
    let bin_nits = (log_max * (p99_bin as f32) / (HISTOGRAM_BINS - 1) as f32).exp();
    let p99_9_peak_nits = bin_nits.max(base_white).min(ceiling);
    let max_fall_nits = (sum_max_rgb / total_pixels as f64) as f32;

    FrameLuminanceStats {
        max_cll_nits: max_cll.min(PQ_MAX_NITS),
        max_fall_nits: max_fall_nits.min(max_cll.max(0.0)),
        p99_9_peak_nits,
    }
}

/// Encodes linear optical BT.2020 `f16` pixels into a 16-bit RGBA ST 2084 PQ BT.2020 PNG 3
/// carrying `cICP` (`[9, 16, 0, 1]`), `mDCV` (BT.2020 primaries + display peak/min), and `cLLI`
/// (`MaxCLL`/`MaxFALL` in `0.0001 cd/m²` units per PNG 3 spec).
fn encode_hdr_pq16_png(
    frame: &CaptureReadbackF16Result,
    params: HdrScreenshotParams,
    stats: FrameLuminanceStats,
) -> Result<Vec<u8>, String> {
    let pixel_count = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .ok_or_else(|| "HDR PNG dimensions overflow".to_owned())?;
    let mut bytes = Vec::with_capacity(pixel_count * 8);
    for px in frame.rgba_f16.as_chunks::<4>().0 {
        let (rgb, alpha) = unpremultiply_f16_rgba(px);
        for nits in rgb {
            let pq = linear_to_pq(nits / PQ_MAX_NITS);
            let u16_val = (pq * 65_535.0).round().clamp(0.0, 65_535.0) as u16;
            bytes.extend_from_slice(&u16_val.to_be_bytes());
        }
        let a_u16 = (alpha * 65_535.0).round().clamp(0.0, 65_535.0) as u16;
        bytes.extend_from_slice(&a_u16.to_be_bytes());
    }

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Sixteen);
        let mut writer = encoder
            .write_header()
            .map_err(|err| format!("failed to write HDR PNG header: {err}"))?;
        // PNG 3 cICP: BT.2020 primaries (9), ST 2084 PQ (16), Identity matrix (0), Full range (1).
        writer
            .write_chunk(png::chunk::cICP, &[9, 16, 0, 1])
            .map_err(|err| format!("failed to write HDR PNG cICP chunk: {err}"))?;
        writer
            .write_chunk(
                png::chunk::mDCV,
                &build_mdcv_chunk(params.display_peak_nits, params.display_min_nits),
            )
            .map_err(|err| format!("failed to write HDR PNG mDCV chunk: {err}"))?;
        writer
            .write_chunk(
                png::chunk::cLLI,
                &build_clli_chunk(stats.max_cll_nits, stats.max_fall_nits),
            )
            .map_err(|err| format!("failed to write HDR PNG cLLI chunk: {err}"))?;
        writer
            .write_image_data(&bytes)
            .map_err(|err| format!("failed to write HDR PNG pixel data: {err}"))?;
    }
    Ok(out)
}

fn build_mdcv_chunk(display_peak_nits: f32, display_min_nits: f32) -> [u8; 24] {
    let scale_xy = |v: f32| (f64::from(v) * 50_000.0).round().clamp(0.0, 50_000.0) as u16;
    let peak = nits_to_png_u32(sanitize_positive(display_peak_nits, 1000.0));
    let min_lum = nits_to_png_u32(display_min_nits.max(0.0));
    let coords = [
        BT2020_PRIMARIES.red.x,
        BT2020_PRIMARIES.red.y,
        BT2020_PRIMARIES.green.x,
        BT2020_PRIMARIES.green.y,
        BT2020_PRIMARIES.blue.x,
        BT2020_PRIMARIES.blue.y,
        D65_WHITE.x,
        D65_WHITE.y,
    ];
    let mut chunk = [0_u8; 24];
    for (idx, val) in coords.into_iter().enumerate() {
        chunk[idx * 2..idx * 2 + 2].copy_from_slice(&scale_xy(val).to_be_bytes());
    }
    chunk[16..20].copy_from_slice(&peak.to_be_bytes());
    chunk[20..24].copy_from_slice(&min_lum.to_be_bytes());
    chunk
}

fn build_clli_chunk(max_cll_nits: f32, max_fall_nits: f32) -> [u8; 8] {
    let mut chunk = [0_u8; 8];
    chunk[0..4].copy_from_slice(&nits_to_png_u32(max_cll_nits).to_be_bytes());
    chunk[4..8].copy_from_slice(&nits_to_png_u32(max_fall_nits).to_be_bytes());
    chunk
}

fn nits_to_png_u32(nits: f32) -> u32 {
    if !nits.is_finite() || nits <= 0.0 {
        return 0;
    }
    (f64::from(nits) * 10_000.0)
        .round()
        .clamp(0.0, f64::from(u32::MAX)) as u32
}

/// Luminance-preserving BT.2020 -> Rec.709 gamut compression matching
/// `kylver-gpu/src/shaders/hdr_common.wgsl:131-154`.
fn bt2020_to_rec709_clamped(rgb_2020: [f32; 3], to_709: [[f32; 3]; 3]) -> [f32; 3] {
    let y = (rgb_2020[0] * BT2020_LUMA[0]
        + rgb_2020[1] * BT2020_LUMA[1]
        + rgb_2020[2] * BT2020_LUMA[2])
        .clamp(0.0, 1.0);
    let mut lin = mul_mat3_vec3(to_709, rgb_2020);
    let min_c = lin[0].min(lin[1]).min(lin[2]);
    if min_c < 0.0 && y > min_c + 1e-6 {
        let t = (y / (y - min_c)).clamp(0.0, 1.0);
        lin = [
            y + (lin[0] - y) * t,
            y + (lin[1] - y) * t,
            y + (lin[2] - y) * t,
        ];
    }
    let max_c = lin[0].max(lin[1]).max(lin[2]);
    if max_c > 1.0 {
        if y < 1.0 && max_c > y + 1e-6 {
            let t = ((1.0 - y) / (max_c - y)).clamp(0.0, 1.0);
            lin = [
                y + (lin[0] - y) * t,
                y + (lin[1] - y) * t,
                y + (lin[2] - y) * t,
            ];
        } else {
            lin = [lin[0] / max_c, lin[1] / max_c, lin[2] / max_c];
        }
    }
    [
        lin[0].clamp(0.0, 1.0),
        lin[1].clamp(0.0, 1.0),
        lin[2].clamp(0.0, 1.0),
    ]
}

/// Tone-maps linear optical BT.2020 `f16` pixels into 8-bit Rec.709 RGBA using P99.9-driven
/// BT.2390 EETF, luminance-preserving gamut compression, and inverse-matched `sdr_oetf`.
#[must_use]
pub(super) fn tonemap_f16_to_sdr_rgba8(
    frame: &CaptureReadbackF16Result,
    sdr_white_nits: f32,
    p99_9_peak_nits: f32,
    sdr_oetf: SdrEotfMode,
) -> Vec<u8> {
    let white = sanitize_positive(sdr_white_nits, 203.0);
    let src_max = sanitize_positive(p99_9_peak_nits, white).max(white);
    let to_709 = bt2020_to_rec709_matrix();
    let mut out = Vec::with_capacity((frame.width as usize) * (frame.height as usize) * 4);

    for px in frame.rgba_f16.as_chunks::<4>().0 {
        let (mut rgb, alpha) = unpremultiply_f16_rgba(px);
        if src_max > white + 1e-3 {
            let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
            if max_c > 1e-5 {
                let mapped = bt2390_eetf_nits(max_c, src_max, white);
                let gain = mapped / max_c;
                rgb[0] *= gain;
                rgb[1] *= gain;
                rgb[2] *= gain;
            }
        }
        let norm_2020 = [rgb[0] / white, rgb[1] / white, rgb[2] / white];
        let clamped = bt2020_to_rec709_clamped(norm_2020, to_709);
        let encoded = encode_sdr_oetf_rgb(clamped, sdr_oetf);
        out.push((encoded[0] * 255.0).round().clamp(0.0, 255.0) as u8);
        out.push((encoded[1] * 255.0).round().clamp(0.0, 255.0) as u8);
        out.push((encoded[2] * 255.0).round().clamp(0.0, 255.0) as u8);
        out.push((alpha * 255.0).round().clamp(0.0, 255.0) as u8);
    }
    out
}

pub(super) fn encode_rgba8_png(rgba: Vec<u8>, width: u32, height: u32) -> Result<Vec<u8>, String> {
    encode_rgba8_png_with_oetf(rgba, width, height, SdrEotfMode::SrgbPiecewise)
}

pub(super) fn encode_rgba8_png_with_oetf(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    oetf: SdrEotfMode,
) -> Result<Vec<u8>, String> {
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4));
    if expected_len != Some(rgba.len()) {
        return Err("screenshot buffer size mismatch".to_owned());
    }
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        apply_sdr_png_color_metadata(&mut encoder, oetf);
        let mut writer = encoder
            .write_header()
            .map_err(|err| format!("failed to write PNG screenshot header: {err}"))?;
        writer
            .write_image_data(&rgba)
            .map_err(|err| format!("failed to encode PNG screenshot: {err}"))?;
    }
    Ok(png_bytes)
}

fn apply_sdr_png_color_metadata(encoder: &mut png::Encoder<'_, &mut Vec<u8>>, oetf: SdrEotfMode) {
    match oetf {
        SdrEotfMode::SrgbPiecewise => {
            encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        }
        SdrEotfMode::Gamma22 => {
            encoder.set_source_gamma(png::ScaledFloat::from_scaled(45_455));
        }
        SdrEotfMode::Gamma24 | SdrEotfMode::Bt1886 { .. } => {
            encoder.set_source_gamma(png::ScaledFloat::from_scaled(41_667));
        }
        SdrEotfMode::Custom { gamma } => {
            let g = if gamma.is_finite() {
                gamma.clamp(1.0, 10.0)
            } else {
                2.2
            };
            let scaled = (100_000.0 / g).round().clamp(1.0, u32::MAX as f32) as u32;
            encoder.set_source_gamma(png::ScaledFloat::from_scaled(scaled));
        }
    }
}

fn safe_f16_nits(bits: u16) -> f32 {
    let v = f16_to_f32(bits);
    if v.is_finite() {
        v.clamp(0.0, PQ_MAX_NITS)
    } else {
        0.0
    }
}

fn sanitize_positive(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}
