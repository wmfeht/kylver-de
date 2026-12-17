// SPDX-License-Identifier: MIT

//! Bounded SVG and raster decoding for the scaled image pool.

use image::imageops::FilterType;
use std::path::Path;
use std::sync::Arc;

use super::{CachedPixels, LOG_TARGET, image_pool::MAX_DECODE_DIMENSION};

/// Upper bound on decoded source image file size (64 MiB — accommodates lossless 4K/5K/8K PNGs).
const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Upper bound on input image dimensions accepted by the decoder before downscaling (8K).
pub(super) const MAX_DECODE_SOURCE_DIMENSION: u32 = 8192;
/// Upper bound on memory allocated during a single image decode (256 MiB — accommodates 8K RGBA).
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz"))
}

fn looks_like_svg_bytes(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = trimmed
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |idx| &trimmed[idx..]);

    [b"<svg".as_slice(), b"<?xml", b"<!doctype", b"<!--"]
        .iter()
        .any(|prefix| {
            trimmed
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        })
}

struct DecodeTarget {
    max_w: u32,
    max_h: u32,
    requested_px: u32,
}

impl DecodeTarget {
    fn new((width, height): (u32, u32)) -> Self {
        let limit = |requested: u32| {
            if requested == 0 {
                MAX_DECODE_DIMENSION
            } else {
                requested.min(MAX_DECODE_DIMENSION)
            }
        };
        Self {
            max_w: limit(width),
            max_h: limit(height),
            requested_px: width.max(height).min(MAX_DECODE_DIMENSION),
        }
    }

    fn exceeded(&self, (w, h): (u32, u32)) -> bool {
        w > self.max_w || h > self.max_h
    }

    fn fit_px(&self, (w, h): (u32, u32)) -> u32 {
        let Self { max_w, max_h, .. } = *self;

        let scale = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
        ((f64::from(w.max(h)) * scale).floor() as u32).clamp(1, max_w.max(max_h))
    }

    fn decode_svg(&self, path: &Path, bytes: &[u8]) -> Option<CachedPixels> {
        let (mut w, mut h, mut rgba) = match rune::image::svg_rgba(bytes, self.requested_px) {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(target: LOG_TARGET, path = %path.display(), error = %err, "failed to rasterize SVG image");
                return None;
            }
        };
        if w == 0 || h == 0 {
            return None;
        }

        if self.exceeded((w, h)) {
            let fit_px = self.fit_px((w, h));

            let (rw, rh, rrgba) = match rune::image::svg_rgba(bytes, fit_px) {
                Ok(out) => out,
                Err(err) => {
                    tracing::warn!(target: LOG_TARGET,
                        path = %path.display(),
                        error = %err,
                        "failed to re-rasterize fitted SVG image"
                    );
                    return None;
                }
            };
            w = rw;
            h = rh;
            rgba = rrgba;
        }

        if rgba.len() != rgba_len((w, h))? {
            return None;
        }
        Some(CachedPixels::new(w, h, Arc::from(rgba)))
    }

    fn decode_raster(&self, path: &Path, bytes: &[u8]) -> Option<CachedPixels> {
        let mut reader = match image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
        {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(target: LOG_TARGET, path = %path.display(), error = %err, "failed to probe raster image format");
                return None;
            }
        };
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_DECODE_SOURCE_DIMENSION);
        limits.max_image_height = Some(MAX_DECODE_SOURCE_DIMENSION);
        limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
        reader.limits(limits);
        let dyn_img = match reader.decode() {
            Ok(img) => img,
            Err(err) => {
                tracing::debug!(target: LOG_TARGET, path = %path.display(), error = %err, "failed to decode raster image");
                return None;
            }
        };
        let (src_w, src_h) = (dyn_img.width(), dyn_img.height());
        if src_w == 0 || src_h == 0 {
            return None;
        }

        let resized = if self.exceeded((src_w, src_h)) {
            dyn_img.resize(self.max_w, self.max_h, FilterType::Lanczos3)
        } else {
            dyn_img
        };

        let rgba = resized.to_rgba8();
        let (w, h) = rgba.dimensions();
        Some(CachedPixels::new(w, h, Arc::from(rgba.into_raw())))
    }
}

fn rgba_len((w, h): (u32, u32)) -> Option<usize> {
    if w == 0 || h == 0 {
        return None;
    }
    usize::try_from(w)
        .ok()?
        .checked_mul(usize::try_from(h).ok()?)?
        .checked_mul(4)
}

fn read_image(path: &Path) -> Option<Vec<u8>> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(err) => {
            tracing::debug!(target: LOG_TARGET, path = %path.display(), error = %err, "image stat failed");
            return None;
        }
    };

    if !meta.is_file() || !(1..=MAX_IMAGE_FILE_BYTES).contains(&meta.len()) {
        tracing::warn!(target: LOG_TARGET,
            path = %path.display(),
            bytes = meta.len(),
            max_bytes = MAX_IMAGE_FILE_BYTES,
            "skipping image outside size limits"
        );
        return None;
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(target: LOG_TARGET, path = %path.display(), error = %err, "failed to read image file");
            return None;
        }
    };

    Some(bytes)
}

pub(super) fn decode_image_file(path: &Path, size: (u32, u32)) -> Option<CachedPixels> {
    let bytes = read_image(path)?;
    let target = DecodeTarget::new(size);

    if is_svg_path(path) {
        return target.decode_svg(path, &bytes);
    }
    if let Some(raster) = target.decode_raster(path, &bytes) {
        return Some(raster);
    }
    if looks_like_svg_bytes(&bytes) {
        return target.decode_svg(path, &bytes);
    }
    None
}
