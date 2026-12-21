// SPDX-License-Identifier: MIT

//! Bounded wallpaper and avatar decoding, scaling and blur.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{GenericImageView, ImageReader, Limits as ImageLimits};
use kylver_tokens::{
    NormalizedRect, SemanticTokens, WallpaperFit, compute_span_slice_from_crop,
    normalized_to_pixel_rect,
};
use rune::Pixels;

use super::{LockOutputWallpaper, is_valid_lock_configure_dimensions};

/// Maximum wallpaper file size accepted on disk (64 MiB) to guard against image bombs.
pub const MAX_WALLPAPER_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum wallpaper image width or height accepted during decode (16384 px).
pub const MAX_WALLPAPER_DIM: u32 = 16_384;

/// Maximum allocation budget for decoding a wallpaper image (256 MiB).
pub const MAX_WALLPAPER_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

/// Maximum width in pixels of a pre-blurred lock-screen wallpaper uploaded to Rune's `ImageAtlas`
/// (`<= 480×270` = `<= 518 KiB` RGBA8; GPU scales to native output size via `SurfaceFit::Fill`).
pub const MAX_BLURRED_WALLPAPER_WIDTH: u32 = 480;

/// Maximum height in pixels of a pre-blurred lock-screen wallpaper uploaded to Rune's `ImageAtlas`.
pub const MAX_BLURRED_WALLPAPER_HEIGHT: u32 = 270;

/// Maximum width in pixels of an unblurred (`blur_wallpaper = false`) lock-screen wallpaper
/// uploaded to Rune's `ImageAtlas` so 4K/8K outputs never overflow double-buffered ring budgets.
pub const MAX_UNBLURRED_WALLPAPER_WIDTH: u32 = 1920;

/// Maximum height in pixels of an unblurred (`blur_wallpaper = false`) lock-screen wallpaper
/// uploaded to Rune's `ImageAtlas`.
pub const MAX_UNBLURRED_WALLPAPER_HEIGHT: u32 = 1080;

/// Maximum cached scaled/blurred wallpaper resolutions kept in memory per renderer.
pub(super) const MAX_WALLPAPER_CACHE_ENTRIES: usize = 8;

/// Maximum avatar image file size accepted on disk (8 MiB).
pub const MAX_AVATAR_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Maximum avatar image dimension accepted during decode (4096 px).
pub const MAX_AVATAR_DIM: u32 = 4_096;

/// Maximum allocation budget for decoding an avatar image (64 MiB).
pub const MAX_AVATAR_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Decoded RGBA8 pixel buffer shared between [`WallpaperBackdrop`], user avatars, and Rune UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImageBuffer {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Straight RGBA8 pixel bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

impl RgbaImageBuffer {
    /// Converts this RGBA8 image into a [`rune::Pixels`] handle.
    #[must_use]
    pub fn to_rune_pixels(&self) -> Pixels {
        let px = Pixels::new();
        if self.has_valid_pixels() {
            px.set(self.width, self.height, self.rgba.clone());
        }
        px
    }

    pub(super) fn has_valid_pixels(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.rgba.len()
                == (self.width as usize)
                    .saturating_mul(self.height as usize)
                    .saturating_mul(4)
    }
}

/// Returns `true` if `path` has a known video container extension that must be skipped by the
/// still-image wallpaper loader.
#[must_use]
pub fn is_video_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v" | "ogv"
            )
        })
}

/// Pre-blurred or bounded cover-cropped wallpaper RGBA8 cache keyed by `(width, height, blur)`.
///
/// Enforces strict image-bomb limits ([`MAX_WALLPAPER_FILE_BYTES`], [`MAX_WALLPAPER_DIM`],
/// [`MAX_WALLPAPER_DECODE_ALLOC`]), skips video files, keeps blurred wallpapers at compact blur
/// resolution (`<= 480×270`, `< 1 MiB`) so GPU/Rune scales them for free via `SurfaceFit::Fill`,
/// and gracefully degrades to `None` so the lock screen falls back cleanly to a theme gradient.
pub(super) fn surface_base_rgba(tokens: &SemanticTokens) -> [u8; 4] {
    let bg = tokens.surface.base;
    [
        (bg.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (bg.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (bg.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        255,
    ]
}

const DEFAULT_BG_RGBA: [u8; 4] = [0, 0, 0, 255];

#[derive(Default)]
pub struct WallpaperBackdrop {
    source_path: Option<PathBuf>,
    decoded: Option<Arc<image::DynamicImage>>,
    bg_rgba: Option<[u8; 4]>,
    scaled_cache: HashMap<(u32, u32, bool), Arc<RgbaImageBuffer>>,
    cache_order: VecDeque<(u32, u32, bool)>,
}

impl WallpaperBackdrop {
    /// Creates an empty backdrop (always uses theme gradient fallback).
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads and caches a still wallpaper image from `path` with strict file-size, dimension, and
    /// decode allocation limits (gracefully degrades to theme gradient on any error or limit).
    #[must_use]
    pub fn from_path(path: Option<PathBuf>) -> Self {
        let Some(p) = path else {
            return Self::empty();
        };
        if !WALLPAPER_LIMITS.accepts_file(&p) || is_video_extension(&p) {
            return Self::empty();
        }
        let decoded = WALLPAPER_LIMITS.decode(&p).map(Arc::new);
        Self {
            source_path: Some(p),
            decoded,
            bg_rgba: None,
            scaled_cache: HashMap::new(),
            cache_order: VecDeque::new(),
        }
    }

    pub fn from_decoded(
        source_path: Option<PathBuf>,
        decoded: Option<Arc<image::DynamicImage>>,
    ) -> Self {
        Self {
            source_path,
            decoded,
            bg_rgba: None,
            scaled_cache: HashMap::new(),
            cache_order: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn with_bg_rgba(mut self, bg_rgba: [u8; 4]) -> Self {
        self.bg_rgba = Some([bg_rgba[0], bg_rgba[1], bg_rgba[2], 255]);
        self
    }

    fn effective_bg_rgba(&self) -> [u8; 4] {
        self.bg_rgba.unwrap_or(DEFAULT_BG_RGBA)
    }

    /// Returns `true` if a wallpaper image was successfully decoded within safety limits.
    #[must_use]
    pub const fn is_loaded(&self) -> bool {
        self.decoded.is_some()
    }

    /// Returns the number of cached scaled wallpaper resolutions currently retained.
    #[must_use]
    pub fn cached_resolution_count(&self) -> usize {
        self.scaled_cache.len()
    }

    /// Returns the loaded source path, if any.
    #[must_use]
    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    /// Returns a blurred, cover-cropped [`RgbaImageBuffer`] prepared for output `(width, height)`
    /// at compact blur resolution (`<= 480×270`, `< 1 MiB` RGBA8).
    pub fn get_or_prepare(&mut self, width: u32, height: u32) -> Option<Arc<RgbaImageBuffer>> {
        self.get_or_prepare_for_mode(width, height, true)
    }

    /// Returns a cover-cropped [`RgbaImageBuffer`] prepared for output `(width, height)`.
    ///
    /// - When `blur == true`, keeps the image at compact blur resolution
    ///   (`<= MAX_BLURRED_WALLPAPER_WIDTH × MAX_BLURRED_WALLPAPER_HEIGHT`, `< 1 MiB`) so Rune's
    ///   `ImageAtlas` never allocates multi-megabyte 4K buffers and the GPU upscales smoothly via
    ///   `SurfaceFit::Fill`.
    /// - When `blur == false`, bounds the image to
    ///   `<= MAX_UNBLURRED_WALLPAPER_WIDTH × MAX_UNBLURRED_WALLPAPER_HEIGHT` preserving aspect
    ///   ratio so 4K/8K displays stay well within double-buffered ring budgets.
    pub fn get_or_prepare_for_mode(
        &mut self,
        width: u32,
        height: u32,
        blur: bool,
    ) -> Option<Arc<RgbaImageBuffer>> {
        self.get_or_prepare_with_spec(width, height, blur, WallpaperFit::Cover, None, None)
    }

    pub fn get_or_prepare_with_spec(
        &mut self,
        width: u32,
        height: u32,
        blur: bool,
        fit: WallpaperFit,
        span_crop: Option<NormalizedRect>,
        span_bbox_size: Option<(f64, f64)>,
    ) -> Option<Arc<RgbaImageBuffer>> {
        let bg_rgba = self.effective_bg_rgba();
        let target = WallpaperTarget::new(width, height, bg_rgba)?;
        let use_fast_key = fit == WallpaperFit::Cover && span_crop.is_none();
        let key = (width, height, blur);
        if use_fast_key && let Some(existing) = self.scaled_cache.get(&key) {
            touch_lru(&mut self.cache_order, &key);
            return Some(Arc::clone(existing));
        }
        let img = self.decoded.as_ref()?;
        let prepared = Arc::new(target.prepare(img, blur, fit, span_crop, span_bbox_size)?);
        if use_fast_key {
            insert_lru(
                &mut self.scaled_cache,
                &mut self.cache_order,
                key,
                Arc::clone(&prepared),
                MAX_WALLPAPER_CACHE_ENTRIES,
            );
        }
        Some(prepared)
    }
}

fn touch_lru<K: PartialEq + Clone>(order: &mut VecDeque<K>, key: &K) {
    if let Some(pos) = order.iter().position(|k| k == key) {
        order.remove(pos);
    }
    order.push_back(key.clone());
}

fn insert_lru<K: Eq + std::hash::Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    order: &mut VecDeque<K>,
    key: K,
    value: V,
    limit: usize,
) {
    match map.entry(key) {
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            touch_lru(order, entry.key());
            entry.insert(value);
        }
        std::collections::hash_map::Entry::Vacant(entry) => {
            order.push_back(entry.key().clone());
            entry.insert(value);
            while map.len() > limit {
                if let Some(oldest) = order.pop_front() {
                    map.remove(&oldest);
                } else {
                    break;
                }
            }
        }
    }
}

#[derive(Default)]
pub struct LockWallpaperCache {
    decoded_by_path: HashMap<PathBuf, Option<Arc<image::DynamicImage>>>,
    specs: HashMap<String, LockOutputWallpaper>,
    bg_rgba: Option<[u8; 4]>,
    prepared: HashMap<(String, u32, u32, bool), Arc<RgbaImageBuffer>>,
    prepared_order: VecDeque<(String, u32, u32, bool)>,
}

impl LockWallpaperCache {
    #[must_use]
    pub fn from_output_map(specs: HashMap<String, LockOutputWallpaper>) -> Self {
        Self {
            decoded_by_path: HashMap::new(),
            specs,
            bg_rgba: None,
            prepared: HashMap::new(),
            prepared_order: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn with_bg_rgba(mut self, bg_rgba: [u8; 4]) -> Self {
        self.bg_rgba = Some([bg_rgba[0], bg_rgba[1], bg_rgba[2], 255]);
        self
    }

    #[must_use]
    pub fn has_output(&self, output_name: &str) -> bool {
        self.specs.contains_key(output_name)
    }

    #[must_use]
    pub fn decoded_source_count(&self) -> usize {
        self.decoded_by_path.len()
    }

    #[must_use]
    pub fn cached_prepared_count(&self) -> usize {
        self.prepared.len()
    }

    pub fn prepare_for_output(
        &mut self,
        output_name: &str,
        width: u32,
        height: u32,
        blur: bool,
    ) -> Option<Arc<RgbaImageBuffer>> {
        let spec = self.specs.get(output_name)?.clone();
        let bg_rgba = self.bg_rgba.unwrap_or(DEFAULT_BG_RGBA);
        let target = WallpaperTarget::new(width, height, bg_rgba)?;
        let cache_key = (output_name.to_owned(), width, height, blur);
        if let Some(existing) = self.prepared.get(&cache_key) {
            touch_lru(&mut self.prepared_order, &cache_key);
            return Some(Arc::clone(existing));
        }
        let canon = std::fs::canonicalize(&spec.path).unwrap_or_else(|_| spec.path.clone());
        let decoded = self
            .decoded_by_path
            .entry(canon.clone())
            .or_insert_with(|| {
                if !WALLPAPER_LIMITS.accepts_file(&canon) || is_video_extension(&canon) {
                    return None;
                }
                WALLPAPER_LIMITS.decode(&canon).map(Arc::new)
            })
            .as_ref()?;
        let prepared = Arc::new(target.prepare(
            decoded,
            blur,
            spec.fit,
            spec.span_crop,
            spec.span_bbox_size,
        )?);
        insert_lru(
            &mut self.prepared,
            &mut self.prepared_order,
            cache_key,
            Arc::clone(&prepared),
            MAX_WALLPAPER_CACHE_ENTRIES,
        );
        Some(prepared)
    }
}

struct DecodeBudget {
    max_bytes: u64,
    max_dim: u32,
    max_alloc: u64,
}

const WALLPAPER_LIMITS: DecodeBudget = DecodeBudget {
    max_bytes: MAX_WALLPAPER_FILE_BYTES,
    max_dim: MAX_WALLPAPER_DIM,
    max_alloc: MAX_WALLPAPER_DECODE_ALLOC,
};
const AVATAR_LIMITS: DecodeBudget = DecodeBudget {
    max_bytes: MAX_AVATAR_FILE_BYTES,
    max_dim: MAX_AVATAR_DIM,
    max_alloc: MAX_AVATAR_DECODE_ALLOC,
};

impl DecodeBudget {
    fn accepts_file(&self, path: &Path) -> bool {
        std::fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && (1..=self.max_bytes).contains(&meta.len()))
    }

    fn decode(&self, path: &Path) -> Option<image::DynamicImage> {
        let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
        let mut limits = ImageLimits::default();
        limits.max_image_width = Some(self.max_dim);
        limits.max_image_height = Some(self.max_dim);
        limits.max_alloc = Some(self.max_alloc);
        reader.limits(limits);
        let img = reader.decode().ok()?;
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        if w > self.max_dim || h > self.max_dim {
            return None;
        }
        Some(img)
    }
}

struct WallpaperTarget {
    width: u32,
    height: u32,
    bg_rgba: [u8; 4],
}

impl WallpaperTarget {
    fn new(width: u32, height: u32, bg_rgba: [u8; 4]) -> Option<Self> {
        is_valid_lock_configure_dimensions(width, height).then_some(Self {
            width,
            height,
            bg_rgba,
        })
    }

    fn fit_within_bounds_preserving_aspect(
        &self,
        desired_scale: f64,
        (max_w, max_h): (u32, u32),
    ) -> (u32, u32) {
        let (target_w, target_h) = (self.width, self.height);
        let max_scale = (f64::from(max_w) / f64::from(target_w))
            .min(f64::from(max_h) / f64::from(target_h))
            .min(1.0);
        let scale = desired_scale.min(max_scale);
        let w = ((f64::from(target_w) * scale).round() as u32).clamp(1, max_w.min(target_w));
        let h = ((f64::from(target_h) * scale).round() as u32).clamp(1, max_h.min(target_h));
        (w, h)
    }

    fn prepare(
        &self,
        img: &image::DynamicImage,
        blur: bool,
        fit: WallpaperFit,
        span_crop: Option<NormalizedRect>,
        span_bbox_size: Option<(f64, f64)>,
    ) -> Option<RgbaImageBuffer> {
        let (src_w, src_h) = img.dimensions();
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let slice = match span_crop {
            Some(crop) => match span_bbox_size {
                Some(bbox) => compute_span_slice_from_crop(crop, bbox, (src_w, src_h), fit)?,
                None => kylver_tokens::SpanSlice {
                    src_crop: crop.clamped(),
                    dst_rect: NormalizedRect::new(0.0, 0.0, 1.0, 1.0),
                },
            },
            None => compute_span_slice_from_crop(
                NormalizedRect::new(0.0, 0.0, 1.0, 1.0),
                (f64::from(self.width), f64::from(self.height)),
                (src_w, src_h),
                fit,
            )?,
        };
        Some(self.render_slice(img, slice, blur))
    }

    fn render_slice(
        &self,
        img: &image::DynamicImage,
        slice: kylver_tokens::SpanSlice,
        blur: bool,
    ) -> RgbaImageBuffer {
        let (buf_w, buf_h) = if blur {
            let min_scale = (64.0 / f64::from(self.width)).min(1.0);
            self.fit_within_bounds_preserving_aspect(
                0.25_f64.max(min_scale),
                (MAX_BLURRED_WALLPAPER_WIDTH, MAX_BLURRED_WALLPAPER_HEIGHT),
            )
        } else {
            self.fit_within_bounds_preserving_aspect(
                1.0,
                (
                    MAX_UNBLURRED_WALLPAPER_WIDTH,
                    MAX_UNBLURRED_WALLPAPER_HEIGHT,
                ),
            )
        };
        let (src_w, src_h) = img.dimensions();
        let (sx, sy, sw, sh) = normalized_to_pixel_rect(slice.src_crop, src_w, src_h);
        let (dx, dy, dw, dh) = normalized_to_pixel_rect(slice.dst_rect, buf_w, buf_h);
        let cropped = image::imageops::crop_imm(img, sx, sy, sw, sh);
        let resized =
            image::imageops::resize(&*cropped, dw, dh, image::imageops::FilterType::Triangle);
        let mut canvas = if dx == 0 && dy == 0 && dw == buf_w && dh == buf_h {
            resized
        } else {
            let mut bg = image::RgbaImage::from_pixel(buf_w, buf_h, image::Rgba(self.bg_rgba));
            image::imageops::replace(&mut bg, &resized, i64::from(dx), i64::from(dy));
            bg
        };
        if blur {
            box_blur_rgba(&mut canvas, 4);
            box_blur_rgba(&mut canvas, 4);
            box_blur_rgba(&mut canvas, 3);
        }
        let mut rgba = canvas.into_raw();
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        RgbaImageBuffer {
            width: buf_w,
            height: buf_h,
            rgba,
        }
    }
}

fn box_blur_rgba(img: &mut image::RgbaImage, radius: usize) {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w == 0 || h == 0 {
        return;
    }
    if radius == 0 {
        return;
    }
    let mut temp = vec![0u8; w * h * 4];
    let src = img.as_raw();

    // Average horizontally into a temporary buffer, then vertically back into the image.
    for (row, out) in src.chunks_exact(w * 4).zip(temp.chunks_exact_mut(w * 4)) {
        blur_line(row, out, 4, radius);
    }
    let dst: &mut [u8] = img.as_mut();
    for x in 0..w {
        blur_line(&temp[x * 4..], &mut dst[x * 4..], w * 4, radius);
    }
}

fn blur_line(src: &[u8], dst: &mut [u8], stride: usize, radius: usize) {
    let len = src.len().div_ceil(stride);
    let window = (radius * 2 + 1) as u32;
    for pos in 0..len {
        let mut sum = [0u32; 3];
        for delta in -(radius as isize)..=(radius as isize) {
            let sample = (pos as isize + delta).clamp(0, (len - 1) as isize) as usize;
            let idx = sample * stride;
            sum[0] += u32::from(src[idx]);
            sum[1] += u32::from(src[idx + 1]);
            sum[2] += u32::from(src[idx + 2]);
        }
        let out = pos * stride;
        dst[out] = (sum[0] / window) as u8;
        dst[out + 1] = (sum[1] / window) as u8;
        dst[out + 2] = (sum[2] / window) as u8;
        dst[out + 3] = 255;
    }
}

/// Decodes and center-crops a user avatar image (e.g. `~/.face` or AccountsService icon) into a
/// square `target_px × target_px` [`RgbaImageBuffer`] with strict size/dimension bounds.
#[must_use]
pub fn load_bounded_avatar(path: &Path, target_px: u32) -> Option<Arc<RgbaImageBuffer>> {
    if !(1..=512).contains(&target_px) || is_video_extension(path) {
        return None;
    }
    if !AVATAR_LIMITS.accepts_file(path) {
        return None;
    }
    let img = AVATAR_LIMITS.decode(path)?;
    let (w, h) = img.dimensions();
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let resized = cropped
        .resize_exact(target_px, target_px, image::imageops::FilterType::Triangle)
        .to_rgba8();
    Some(Arc::new(RgbaImageBuffer {
        width: target_px,
        height: target_px,
        rgba: resized.into_raw(),
    }))
}
