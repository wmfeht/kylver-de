// SPDX-License-Identifier: MIT

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Cursor, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use image::{ImageFormat, ImageReader, Limits, RgbaImage};
use kylver_core::hdr::{
    ChromaticityXy, ColorPrimaries, DEFAULT_SDR_WHITE_NITS, Mat3, PQ_MAX_NITS,
    display_p3_to_bt2020_matrix, f32_to_f16_bits, identity_mat3, mul_mat3_vec3, pq_to_linear,
    primaries_to_bt2020_matrix, rec709_to_bt2020_matrix,
};
use kylver_tokens::{AvifColorMetadata, is_avif_header, parse_avif_color_metadata};

use crate::color_management::{SurfaceColorDescription, SurfacePrimaries, SurfaceTransferFunction};
pub use crate::wallpaper_exr::decode_exr;
pub use crate::wallpaper_hdr_resize::{
    HdrFitSpec, HdrSpanFitSpec, fit_hdr_to_output, fit_span_hdr_to_output,
};

pub(crate) const MAX_WALLPAPER_DIM: u32 = 16_384;
pub(crate) const MAX_WALLPAPER_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const MAX_HDR_PIXELS: u64 = MAX_WALLPAPER_ALLOC_BYTES / 8;

const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];
const PNG_MAGIC: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
const JPEG_MAGIC: [u8; 3] = [0xff, 0xd8, 0xff];

const TRANSFER_PQ: u8 = 16;
const TRANSFER_HLG: u8 = 18;

#[derive(Debug, Clone)]
pub struct HdrImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u16>,
    pub color_desc: SurfaceColorDescription,
}

#[derive(Debug, Clone)]
pub enum DecodedSource {
    Sdr(RgbaImage),
    Hdr(HdrImage),
}

pub fn decode_source_wallpaper(path: &Path) -> Result<DecodedSource, String> {
    let header = (ReadPrefixSpec {
        path,
        limit: 256 * 1024,
    })
    .read()?;
    if header.starts_with(&EXR_MAGIC) {
        return decode_exr(path).map(DecodedSource::Hdr);
    }
    if header.starts_with(&PNG_MAGIC) {
        return decode_png_source(path);
    }
    if header.starts_with(&JPEG_MAGIC) {
        return decode_jpeg_source(path);
    }
    if is_avif_header(&header) {
        return (AvifDecodeJob {
            path,
            header: &header,
        })
        .decode_or_fallback();
    }
    decode_sdr_from_path(path).map(DecodedSource::Sdr)
}

fn decode_png_source(path: &Path) -> Result<DecodedSource, String> {
    let bytes = (ReadBoundedSpec {
        path,
        max_bytes: MAX_WALLPAPER_ALLOC_BYTES,
    })
    .read()?;
    if let Some(hdr) = try_decode_hdr_png(&bytes, None)? {
        return Ok(DecodedSource::Hdr(hdr));
    }
    (SdrSourceBytes {
        bytes: &bytes,
        path,
        format: ImageFormat::Png,
    })
    .decode()
    .map(DecodedSource::Sdr)
}

fn decode_jpeg_source(path: &Path) -> Result<DecodedSource, String> {
    let bytes = (ReadBoundedSpec {
        path,
        max_bytes: MAX_WALLPAPER_ALLOC_BYTES,
    })
    .read()?;
    if let Some(hdr) = crate::wallpaper_ultrahdr::try_decode_ultrahdr_jpeg(&bytes)? {
        return Ok(DecodedSource::Hdr(hdr));
    }
    (SdrSourceBytes {
        bytes: &bytes,
        path,
        format: ImageFormat::Jpeg,
    })
    .decode()
    .map(DecodedSource::Sdr)
}

pub(crate) fn validate_hdr_dimensions(width: u32, height: u32) -> Result<usize, String> {
    if !(1..=MAX_WALLPAPER_DIM).contains(&width) || !(1..=MAX_WALLPAPER_DIM).contains(&height) {
        return Err(format!(
            "HDR image dimensions out of range: {width}x{height}"
        ));
    }
    let pixel_count = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| "HDR image pixel count overflow".to_owned())?;
    if pixel_count > MAX_HDR_PIXELS {
        return Err(format!(
            "HDR image {width}x{height} exceeds memory budget ({MAX_WALLPAPER_ALLOC_BYTES} bytes)"
        ));
    }
    usize::try_from(pixel_count).map_err(|_| "HDR image pixel count overflow".to_owned())
}

struct HdrColorBounds {
    max_cll_nits: f32,
    target_max_lum_nits: f32,
    target_min_lum_nits: f32,
}

impl HdrColorBounds {
    fn into_desc(self) -> SurfaceColorDescription {
        let peak =
            sanitize_f32_non_neg(self.max_cll_nits).clamp(DEFAULT_SDR_WHITE_NITS, PQ_MAX_NITS);
        let target_max = self.target_max_lum_nits.max(peak).min(PQ_MAX_NITS);
        SurfaceColorDescription {
            transfer: SurfaceTransferFunction::ExtLinear,
            primaries: SurfacePrimaries::Bt2020,
            max_cll_nits: Some(peak.round().clamp(1.0, PQ_MAX_NITS) as u32),
            target_max_lum_nits: target_max,
            target_min_lum_nits: self.target_min_lum_nits.max(0.0),
            max_lum_nits: 1.0,
            min_lum_nits: self.target_min_lum_nits.max(0.0),
            reference_lum_nits: 0.0,
            ..SurfaceColorDescription::default()
        }
    }
}

pub(crate) fn linear_bt2020_hdr_desc(
    max_cll_nits: f32,
    target_max_lum_nits: f32,
    target_min_lum_nits: f32,
) -> SurfaceColorDescription {
    HdrColorBounds {
        max_cll_nits,
        target_max_lum_nits,
        target_min_lum_nits,
    }
    .into_desc()
}

pub(crate) fn sanitize_f32_non_neg(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

pub(crate) fn pack_f16_rgba(rgb: [f32; 3], alpha: f32, out: &mut Vec<u16>) {
    out.push(f32_to_f16_bits(rgb[0].clamp(0.0, 65_504.0)));
    out.push(f32_to_f16_bits(rgb[1].clamp(0.0, 65_504.0)));
    out.push(f32_to_f16_bits(rgb[2].clamp(0.0, 65_504.0)));
    out.push(f32_to_f16_bits(alpha.clamp(0.0, 1.0)));
}

pub(crate) fn sdr_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_WALLPAPER_DIM);
    limits.max_image_height = Some(MAX_WALLPAPER_DIM);
    limits.max_alloc = Some(MAX_WALLPAPER_ALLOC_BYTES);
    limits
}

const MAX_SDR_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn open_regular_no_follow(path: &Path) -> Result<(File, u64), String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| format!("open {}: {err}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|err| format!("stat {}: {err}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "wallpaper {} must be a regular file",
            path.display()
        ));
    }
    Ok((file, meta.len()))
}

pub(crate) fn decode_sdr_from_path(path: &Path) -> Result<RgbaImage, String> {
    let (file, len) = open_regular_no_follow(path)?;
    if len > MAX_SDR_FILE_BYTES {
        return Err(format!(
            "wallpaper {} exceeds {} byte limit",
            path.display(),
            MAX_SDR_FILE_BYTES
        ));
    }
    let bounded = file.take(MAX_SDR_FILE_BYTES + 1);
    let mut reader = ImageReader::new(BufReader::new(bounded))
        .with_guessed_format()
        .map_err(|err| format!("sniff format {}: {err}", path.display()))?;
    reader.limits(sdr_limits());
    reader
        .decode()
        .map(image::DynamicImage::into_rgba8)
        .map_err(|err| format!("decode {}: {err}", path.display()))
}

struct SdrSourceBytes<'a> {
    bytes: &'a [u8],
    path: &'a Path,
    format: ImageFormat,
}

impl SdrSourceBytes<'_> {
    fn decode(&self) -> Result<RgbaImage, String> {
        let mut reader = ImageReader::with_format(Cursor::new(self.bytes), self.format);
        reader.limits(sdr_limits());
        reader
            .decode()
            .map(image::DynamicImage::into_rgba8)
            .map_err(|err| format!("decode {}: {err}", self.path.display()))
    }
}

struct ReadPrefixSpec<'a> {
    path: &'a Path,
    limit: usize,
}

impl ReadPrefixSpec<'_> {
    fn read(&self) -> Result<Vec<u8>, String> {
        let (mut file, _) = open_regular_no_follow(self.path)?;
        let mut buf = vec![0u8; self.limit];
        let mut total = 0;
        while total < self.limit {
            match file.read(&mut buf[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(format!("read {}: {err}", self.path.display())),
            }
        }
        buf.truncate(total);
        Ok(buf)
    }
}

struct ReadBoundedSpec<'a> {
    path: &'a Path,
    max_bytes: u64,
}

impl ReadBoundedSpec<'_> {
    fn read(&self) -> Result<Vec<u8>, String> {
        let (file, len) = open_regular_no_follow(self.path)?;
        if len > self.max_bytes {
            return Err(format!(
                "wallpaper {} exceeds {} byte limit",
                self.path.display(),
                self.max_bytes
            ));
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0).min(1024 * 1024));
        file.take(self.max_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| format!("read {}: {err}", self.path.display()))?;
        if bytes.len() as u64 > self.max_bytes {
            return Err(format!(
                "wallpaper {} exceeds {} byte limit",
                self.path.display(),
                self.max_bytes
            ));
        }
        Ok(bytes)
    }
}

fn primaries_matrix(primaries: SurfacePrimaries) -> Mat3 {
    match primaries {
        SurfacePrimaries::Rec709 => rec709_to_bt2020_matrix(),
        SurfacePrimaries::DisplayP3 => display_p3_to_bt2020_matrix(),
        SurfacePrimaries::Bt2020 => identity_mat3(),
        SurfacePrimaries::Custom([r, g, b, w]) => primaries_to_bt2020_matrix(ColorPrimaries {
            red: ChromaticityXy { x: r[0], y: r[1] },
            green: ChromaticityXy { x: g[0], y: g[1] },
            blue: ChromaticityXy { x: b[0], y: b[1] },
            white: ChromaticityXy { x: w[0], y: w[1] },
        }),
    }
}

#[derive(Clone, Copy)]
struct PngHdrMeta {
    transfer: u8,
    primaries: SurfacePrimaries,
    max_cll_nits: Option<u32>,
    target_max_lum_nits: f32,
    target_min_lum_nits: f32,
}

struct PngHdrPixels {
    pixels: Vec<u16>,
    max_nits: f32,
}

#[derive(Clone, Copy)]
struct PngFrameLayout {
    width: u32,
    height: u32,
    color_type: png::ColorType,
    sixteen_bit: bool,
    pixel_count: usize,
}

impl PngHdrMeta {
    fn from_info(info: &png::Info<'_>, fallback_avif: Option<AvifColorMetadata>) -> Option<Self> {
        let (primaries_code, transfer) = match info.coding_independent_code_points {
            Some(cicp) if matches!(cicp.transfer_function, TRANSFER_PQ | TRANSFER_HLG) => {
                (cicp.color_primaries, cicp.transfer_function)
            }
            _ => {
                let avif = fallback_avif.filter(|m| m.is_hdr())?;
                (avif.primaries as u8, avif.transfer as u8)
            }
        };
        let png_clli = info.content_light_level.and_then(|c| {
            (c.max_content_light_level > 0).then_some(c.max_content_light_level / 10_000)
        });
        let avif_clli = fallback_avif
            .and_then(|m| m.max_cll)
            .filter(|&v| v > 0)
            .map(u32::from);
        let png_mdcv = info.mastering_display_color_volume;
        let target_max_lum_nits = png_mdcv
            .map(|m| m.max_luminance as f32 / 10_000.0)
            .or_else(|| {
                fallback_avif
                    .and_then(|m| m.mdcv_max_lum)
                    .map(|v| v as f32 / 10_000.0)
            })
            .filter(|&v| v.is_finite() && v > 0.0)
            .unwrap_or(0.0);
        let target_min_lum_nits = png_mdcv
            .map(|m| m.min_luminance as f32 / 10_000.0)
            .or_else(|| {
                fallback_avif
                    .and_then(|m| m.mdcv_min_lum)
                    .map(|v| v as f32 / 10_000.0)
            })
            .filter(|&v| v.is_finite() && v >= 0.0)
            .unwrap_or(0.0);
        let primaries = match primaries_code {
            1 => SurfacePrimaries::Rec709,
            12 => SurfacePrimaries::DisplayP3,
            _ => SurfacePrimaries::Bt2020,
        };
        Some(Self {
            transfer,
            primaries,
            max_cll_nits: png_clli.or(avif_clli),
            target_max_lum_nits,
            target_min_lum_nits,
        })
    }

    fn convert_pixels(self, layout: PngFrameLayout, raw: &[u8]) -> PngHdrPixels {
        let mat = primaries_matrix(self.primaries);
        let mut pixels = Vec::with_capacity(layout.pixel_count * 4);
        let mut max_nits = 0.0_f32;
        for idx in 0..layout.pixel_count {
            let [r, g, b, a] = layout.read_pixel(raw, idx);
            if self.transfer == TRANSFER_PQ {
                let lin = [
                    pq_to_linear(r) * PQ_MAX_NITS,
                    pq_to_linear(g) * PQ_MAX_NITS,
                    pq_to_linear(b) * PQ_MAX_NITS,
                ];
                let bt2020 = mul_mat3_vec3(mat, lin).map(sanitize_f32_non_neg);
                max_nits = max_nits.max(bt2020[0].max(bt2020[1]).max(bt2020[2]));
                pack_f16_rgba(bt2020, a, &mut pixels);
            } else {
                pack_f16_rgba([r, g, b], a, &mut pixels);
            }
        }
        PngHdrPixels { pixels, max_nits }
    }

    fn color_desc(self, decoded: &PngHdrPixels) -> SurfaceColorDescription {
        if self.transfer == TRANSFER_PQ {
            let peak = self
                .max_cll_nits
                .map(|v| v as f32)
                .filter(|&v| v > 0.0)
                .unwrap_or(decoded.max_nits.max(DEFAULT_SDR_WHITE_NITS));
            return linear_bt2020_hdr_desc(
                peak,
                self.target_max_lum_nits,
                self.target_min_lum_nits,
            );
        }
        SurfaceColorDescription {
            transfer: SurfaceTransferFunction::Hlg,
            primaries: self.primaries,
            max_cll_nits: self.max_cll_nits,
            target_max_lum_nits: self.target_max_lum_nits,
            target_min_lum_nits: self.target_min_lum_nits,
            ..SurfaceColorDescription::default()
        }
    }
}

impl PngFrameLayout {
    fn channel(self, raw: &[u8], idx: usize) -> f32 {
        if self.sixteen_bit {
            let base = idx * 2;
            u16::from_be_bytes([raw[base], raw[base + 1]]) as f32 / 65_535.0
        } else {
            raw[idx] as f32 / 255.0
        }
    }

    fn read_pixel(self, raw: &[u8], pixel_idx: usize) -> [f32; 4] {
        match self.color_type {
            png::ColorType::Rgba => {
                let b = pixel_idx * 4;
                [
                    self.channel(raw, b),
                    self.channel(raw, b + 1),
                    self.channel(raw, b + 2),
                    self.channel(raw, b + 3),
                ]
            }
            png::ColorType::Rgb => {
                let b = pixel_idx * 3;
                [
                    self.channel(raw, b),
                    self.channel(raw, b + 1),
                    self.channel(raw, b + 2),
                    1.0,
                ]
            }
            png::ColorType::GrayscaleAlpha => {
                let b = pixel_idx * 2;
                let y = self.channel(raw, b);
                let a = self.channel(raw, b + 1);
                [y, y, y, a]
            }
            png::ColorType::Grayscale | png::ColorType::Indexed => {
                let y = self.channel(raw, pixel_idx);
                [y, y, y, 1.0]
            }
        }
    }
}

pub fn try_decode_hdr_png(
    bytes: &[u8],
    fallback_avif: Option<AvifColorMetadata>,
) -> Result<Option<HdrImage>, String> {
    let limits = png::Limits {
        bytes: usize::try_from(MAX_WALLPAPER_ALLOC_BYTES).unwrap_or(usize::MAX),
    };
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), limits);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|err| format!("read PNG header: {err}"))?;
    let Some(hdr_meta) = PngHdrMeta::from_info(reader.info(), fallback_avif) else {
        return Ok(None);
    };
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let pixel_count = validate_hdr_dimensions(width, height)?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output buffer overflow".to_owned())?;
    if buf_size as u64 > MAX_WALLPAPER_ALLOC_BYTES {
        return Err("PNG decoded buffer exceeds wallpaper memory limit".to_owned());
    }
    let mut raw = vec![0u8; buf_size];
    let frame = reader
        .next_frame(&mut raw)
        .map_err(|err| format!("decode PNG frame: {err}"))?;
    let layout = PngFrameLayout {
        width,
        height,
        color_type: frame.color_type,
        sixteen_bit: frame.bit_depth == png::BitDepth::Sixteen,
        pixel_count,
    };
    let decoded = hdr_meta.convert_pixels(layout, &raw[..frame.buffer_size()]);
    let color_desc = hdr_meta.color_desc(&decoded);
    Ok(Some(HdrImage {
        width: layout.width,
        height: layout.height,
        pixels: decoded.pixels,
        color_desc,
    }))
}

#[derive(Clone, Copy)]
enum AvifBitDepth {
    Bit8,
    Bit16,
}

impl AvifBitDepth {
    fn as_arg(self) -> &'static str {
        match self {
            Self::Bit8 => "8",
            Self::Bit16 => "16",
        }
    }
}

fn create_private_avif_tempdir() -> Result<tempfile::TempDir, String> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    tempfile::Builder::new()
        .prefix("kylver-avif-")
        .tempdir_in(base)
        .map_err(|err| format!("create temp dir for avifdec: {err}"))
}

fn classify_avifdec_status(
    status: std::io::Result<std::process::ExitStatus>,
    used_timeout: bool,
    path: &Path,
) -> Result<bool, String> {
    match status {
        Ok(st) if st.success() => Ok(true),
        Ok(st) if used_timeout && st.code() == Some(127) => Ok(false),
        Ok(st) => Err(format!("avifdec exited with {st} for {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("spawn avifdec for {}: {err}", path.display())),
    }
}

struct AvifDecodeJob<'a> {
    path: &'a Path,
    header: &'a [u8],
}

impl AvifDecodeJob<'_> {
    fn run_avifdec(&self, tmp_path: &Path, depth: AvifBitDepth) -> Result<bool, String> {
        let size_limit = MAX_HDR_PIXELS.to_string();
        let dim_limit = MAX_WALLPAPER_DIM.to_string();
        let args = [
            "--jobs",
            "4",
            "--depth",
            depth.as_arg(),
            "--png-compress",
            "0",
            "--dimension-limit",
            dim_limit.as_str(),
            "--size-limit",
            size_limit.as_str(),
            "--",
        ];
        let run_direct = || {
            Command::new("avifdec")
                .args(args)
                .arg(self.path)
                .arg(tmp_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        };
        let mut used_timeout = true;
        let status = Command::new("timeout")
            .args(["-k", "5", "30", "avifdec"])
            .args(args)
            .arg(self.path)
            .arg(tmp_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .or_else(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    used_timeout = false;
                    run_direct()
                } else {
                    Err(err)
                }
            });
        classify_avifdec_status(status, used_timeout, self.path)
    }

    fn decode_or_fallback(&self) -> Result<DecodedSource, String> {
        let meta = parse_avif_color_metadata(self.header);
        let is_hdr = meta.is_some_and(AvifColorMetadata::is_hdr);
        let depth = if is_hdr {
            AvifBitDepth::Bit16
        } else {
            AvifBitDepth::Bit8
        };
        let tmp_dir = create_private_avif_tempdir()?;
        let tmp_path = tmp_dir.path().join("frame.png");
        if !self.run_avifdec(&tmp_path, depth)? {
            return decode_sdr_from_path(self.path).map(DecodedSource::Sdr);
        }
        let png_bytes = (ReadBoundedSpec {
            path: &tmp_path,
            max_bytes: MAX_WALLPAPER_ALLOC_BYTES,
        })
        .read()?;
        if is_hdr && let Some(hdr) = try_decode_hdr_png(&png_bytes, meta)? {
            return Ok(DecodedSource::Hdr(hdr));
        }
        (SdrSourceBytes {
            bytes: &png_bytes,
            path: self.path,
            format: ImageFormat::Png,
        })
        .decode()
        .map(DecodedSource::Sdr)
    }
}

#[cfg(test)]
#[path = "wallpaper_hdr_tests.rs"]
mod tests;
