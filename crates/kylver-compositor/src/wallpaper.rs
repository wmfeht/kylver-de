// SPDX-License-Identifier: MIT

//! Compositor-native async still-image wallpaper decoder and crossfade state machine.
//!
//! Decodes PNG, JPEG, WebP, BMP, and GIF wallpapers off the compositor thread with strict
//! [`image::Limits`] and exposes decoded RGBA8 frame layers with a 320 ms ease-out crossfade
//! transition for Layer 0 compositing in the Stage B Vulkan/`wgpu` scene pipeline.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use image::{RgbaImage, imageops::FilterType};
use kylver_core::{compute_span_slice_from_crop, normalized_to_pixel_rect};
use kylver_tokens::{NormalizedRect, WallpaperFit};
use tracing::warn;

use crate::color_management::SurfaceColorDescription;
use crate::wallpaper_hdr::{
    DecodedSource, HdrFitSpec, HdrSpanFitSpec, decode_sdr_from_path, decode_source_wallpaper,
    fit_hdr_to_output, fit_span_hdr_to_output,
};

/// Duration of the ease-out crossfade between wallpaper switches.
pub const WALLPAPER_CROSSFADE_DURATION: Duration = Duration::from_millis(320);

/// Maximum output buffer edge length for decoded wallpaper surfaces.
const MAX_OUTPUT_EDGE: u32 = 7680;

pub struct WallpaperSpanJob {
    pub spec: WallpaperSpanSpec,
    pub shared_cell: Option<Arc<OnceLock<Option<Arc<DecodedSource>>>>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallpaperSpanSpec {
    pub output_crop: NormalizedRect,
    pub bbox_size: (f64, f64),
}

impl WallpaperSpanSpec {
    #[must_use]
    fn key(self) -> SpanKey {
        let crop = self.output_crop.clamped();
        SpanKey {
            x: crop.x.to_bits(),
            y: crop.y.to_bits(),
            w: crop.width.to_bits(),
            h: crop.height.to_bits(),
            bw: self.bbox_size.0.max(1.0).to_bits(),
            bh: self.bbox_size.1.max(1.0).to_bits(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SpanKey {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    bw: u64,
    bh: u64,
}

#[derive(Default)]
struct SharedSpanEntry {
    path: PathBuf,
    generation: u64,
    decoded: Arc<OnceLock<Option<Arc<DecodedSource>>>>,
}

#[derive(Default)]
pub struct SharedSpanImage {
    entry: Mutex<Option<SharedSpanEntry>>,
}

impl SharedSpanImage {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prepare(
        &self,
        path: &Path,
        span_generation: u64,
    ) -> Arc<OnceLock<Option<Arc<DecodedSource>>>> {
        let mut guard = self
            .entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.as_ref()
            && existing.path == path
            && existing.generation == span_generation
        {
            return Arc::clone(&existing.decoded);
        }
        let decoded = Arc::new(OnceLock::new());
        *guard = Some(SharedSpanEntry {
            path: path.to_path_buf(),
            generation: span_generation,
            decoded: Arc::clone(&decoded),
        });
        decoded
    }

    pub fn release(&self) -> bool {
        let mut guard = self
            .entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.take().is_some()
    }

    #[must_use]
    pub fn has_cached_image(&self) -> bool {
        let guard = self
            .entry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .and_then(|entry| entry.decoded.get())
            .is_some_and(Option::is_some)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WallpaperRequest {
    path: PathBuf,
    output: WallpaperOutput,
    span_key: Option<SpanKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallpaperOutput {
    width: u32,
    height: u32,
    fit: WallpaperFit,
    bg_rgba: [u8; 4],
}

struct WorkerGuard(Arc<AtomicUsize>);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone)]
pub enum WallpaperPixelData {
    Rgba8(Vec<u8>),
    Rgba16Float {
        pixels: Vec<u16>,
        color_desc: SurfaceColorDescription,
    },
}

impl WallpaperPixelData {
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Rgba8(bytes) => bytes.len(),
            Self::Rgba16Float { pixels, .. } => pixels.len() * size_of::<u16>(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Rgba8(bytes) => bytes.is_empty(),
            Self::Rgba16Float { pixels, .. } => pixels.is_empty(),
        }
    }

    #[must_use]
    pub fn as_borrowed(&self) -> WallpaperPixels<'_> {
        match self {
            Self::Rgba8(bytes) => WallpaperPixels::Rgba8(bytes.as_slice()),
            Self::Rgba16Float { pixels, color_desc } => WallpaperPixels::Rgba16Float {
                pixels: pixels.as_slice(),
                color_desc: *color_desc,
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum WallpaperPixels<'a> {
    Rgba8(&'a [u8]),
    Rgba16Float {
        pixels: &'a [u16],
        color_desc: SurfaceColorDescription,
    },
}

struct DecodedWallpaper {
    width: u32,
    height: u32,
    pixels: WallpaperPixelData,
}

struct WallpaperDecodeResult {
    generation: u64,
    decoded: Option<DecodedWallpaper>,
}

struct WallpaperLayer {
    generation: u64,
    width: u32,
    height: u32,
    pixels: WallpaperPixelData,
}

/// Borrowed wallpaper layer ready for Layer 0 compositing in back-to-front order.
#[derive(Debug, Clone, Copy)]
pub struct WallpaperLayerDraw<'a> {
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: WallpaperPixels<'a>,
    pub alpha: f32,
}

/// Manages off-thread wallpaper decoding, GPU buffer caching, and smooth crossfades.
pub struct WallpaperRenderer {
    requested: Option<WallpaperRequest>,
    generation: Arc<AtomicU64>,
    in_flight_generation: Option<u64>,
    active_workers: Arc<AtomicUsize>,
    tx: Sender<WallpaperDecodeResult>,
    rx: Receiver<WallpaperDecodeResult>,
    current: Option<WallpaperLayer>,
    previous: Option<WallpaperLayer>,
    crossfade_start: Option<Instant>,
}

impl Default for WallpaperRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl WallpaperRenderer {
    /// Creates an idle [`WallpaperRenderer`] with no active wallpaper.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            requested: None,
            generation: Arc::new(AtomicU64::new(0)),
            in_flight_generation: None,
            active_workers: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
            current: None,
            previous: None,
            crossfade_start: None,
        }
    }

    /// Synchronizes desired wallpaper settings (`path`, `fit`, output size, and fallback backdrop
    /// color), draining any completed background decode and dispatching a new off-thread decode
    /// when the request changed.
    ///
    /// Returns `true` if a new frame was committed or an animation step requires a redraw.
    pub fn sync(
        &mut self,
        path: Option<&str>,
        fit: WallpaperFit,
        output_width: u32,
        output_height: u32,
        bg_rgba: [u8; 4],
    ) -> bool {
        self.sync_with_span(path, fit, output_width, output_height, bg_rgba, None)
    }

    pub fn sync_with_span(
        &mut self,
        path: Option<&str>,
        fit: WallpaperFit,
        output_width: u32,
        output_height: u32,
        bg_rgba: [u8; 4],
        span: Option<WallpaperSpanJob>,
    ) -> bool {
        let output = WallpaperOutput {
            width: output_width.clamp(1, MAX_OUTPUT_EDGE),
            height: output_height.clamp(1, MAX_OUTPUT_EDGE),
            fit,
            bg_rgba,
        };
        let desired_path = path.map(str::trim).filter(|s| !s.is_empty()).map(Path::new);
        let mut dirty = self.update_request(desired_path, output, span);
        dirty |= self.drain_decodes();
        dirty |= self.finish_crossfade();
        dirty
    }

    fn update_request(
        &mut self,
        desired_path: Option<&Path>,
        output: WallpaperOutput,
        span: Option<WallpaperSpanJob>,
    ) -> bool {
        let span_key = span.as_ref().map(|job| job.spec.key());
        let unchanged = match (&self.requested, desired_path) {
            (None, None) => true,
            (Some(req), Some(p)) => {
                req.output == output && req.path.as_path() == p && req.span_key == span_key
            }
            _ => false,
        };
        if unchanged {
            return false;
        }

        let next_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Some(path) = desired_path {
            let req = WallpaperRequest {
                path: path.to_path_buf(),
                output,
                span_key,
            };
            self.requested = Some(req.clone());
            self.in_flight_generation = self
                .spawn_decode_job(req, next_gen, span)
                .then_some(next_gen);
            return false;
        }

        self.requested = None;
        self.in_flight_generation = None;
        let Some(prev) = self.current.take() else {
            return false;
        };
        self.previous = Some(prev);
        self.crossfade_start = Some(Instant::now());
        true
    }

    fn drain_decodes(&mut self) -> bool {
        let mut dirty = false;
        let latest_gen = self.generation.load(Ordering::Acquire);
        while let Ok(result) = self.rx.try_recv() {
            if result.generation != latest_gen {
                continue;
            }
            self.in_flight_generation = None;
            let Some(decoded) = result.decoded else {
                continue;
            };
            let new_layer = WallpaperLayer {
                generation: result.generation,
                width: decoded.width.max(1),
                height: decoded.height.max(1),
                pixels: decoded.pixels,
            };
            // With no old layer, fade in from the theme backdrop.
            self.previous = self.current.replace(new_layer);
            self.crossfade_start = Some(Instant::now());
            dirty = true;
        }
        dirty
    }

    fn finish_crossfade(&mut self) -> bool {
        if let Some(start) = self.crossfade_start
            && start.elapsed() >= WALLPAPER_CROSSFADE_DURATION
        {
            self.previous = None;
            self.crossfade_start = None;
            return true;
        }
        false
    }

    /// Returns `true` while a background decode or crossfade transition is in flight.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        self.in_flight_generation.is_some() || self.crossfade_start.is_some()
    }

    /// Returns `true` if a decode/crossfade animation is active or any background decode worker
    /// thread is still running and might post a result to drain.
    #[must_use]
    pub fn has_pending_work(&self) -> bool {
        self.is_animating() || self.active_workers.load(Ordering::Acquire) > 0
    }

    #[must_use]
    pub fn cpu_buffer_bytes(&self) -> usize {
        self.current.as_ref().map_or(0, |l| l.pixels.byte_len())
            + self.previous.as_ref().map_or(0, |l| l.pixels.byte_len())
    }

    #[must_use]
    pub fn current_generation(&self) -> Option<u64> {
        self.current.as_ref().map(|layer| layer.generation)
    }

    #[must_use]
    pub fn active_hdr_peak_nits(&self) -> Option<f32> {
        let peak_of = |layer: &WallpaperLayer| match &layer.pixels {
            WallpaperPixelData::Rgba8(_) => None,
            WallpaperPixelData::Rgba16Float { color_desc, .. } => {
                color_desc.max_cll_nits.map(|c| c as f32).or_else(|| {
                    (color_desc.target_max_lum_nits.is_finite()
                        && color_desc.target_max_lum_nits > 0.0)
                        .then_some(color_desc.target_max_lum_nits)
                })
            }
        };
        let cur = self.current.as_ref().and_then(peak_of);
        let prev = self.previous.as_ref().and_then(peak_of);
        match (cur, prev) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// Returns the generation of the previous layer during an active crossfade, if any.
    #[must_use]
    pub fn previous_generation(&self) -> Option<u64> {
        self.previous.as_ref().map(|layer| layer.generation)
    }

    /// Returns the eased crossfade progress in `[0.0, 1.0]` (`1.0` when settled).
    #[must_use]
    pub fn crossfade_progress(&self) -> f32 {
        self.crossfade_start.map_or(1.0_f32, |start| {
            let frac = (start.elapsed().as_secs_f32() / WALLPAPER_CROSSFADE_DURATION.as_secs_f32())
                .clamp(0.0, 1.0);
            ease_out_cubic(frac)
        })
    }

    /// Returns the compositing opacity of the previous layer during an active crossfade.
    #[must_use]
    pub fn previous_alpha(&self) -> f32 {
        if self.previous.is_none() {
            return 0.0;
        }
        previous_alpha_for(self.current.is_some(), self.crossfade_progress())
    }

    /// Returns the generation of the settled current wallpaper layer when no crossfade or decode
    /// is active.
    #[must_use]
    pub fn settled_generation(&self) -> Option<u64> {
        if self.is_animating() || self.previous.is_some() {
            return None;
        }
        self.current.as_ref().map(|layer| layer.generation)
    }

    pub fn release_cpu_buffers(&mut self) -> usize {
        if self.is_animating() || self.previous.is_some() {
            return 0;
        }
        let Some(cur) = self.current.as_mut() else {
            return 0;
        };
        if cur.pixels.is_empty() {
            return 0;
        }
        let freed = cur.pixels.byte_len();
        cur.pixels = WallpaperPixelData::Rgba8(Vec::new());
        freed
    }

    #[cfg(test)]
    pub(crate) fn set_crossfade_elapsed_for_test(&mut self, elapsed: Duration) {
        self.crossfade_start = Some(Instant::now() - elapsed);
    }

    #[cfg(test)]
    pub(crate) fn has_in_flight_decode_for_test(&self) -> bool {
        self.in_flight_generation.is_some()
    }

    pub fn invalidate_for_gpu_reset(&mut self) {
        let missing_cpu = self
            .current
            .as_ref()
            .is_some_and(|layer| layer.pixels.is_empty())
            || self
                .previous
                .as_ref()
                .is_some_and(|layer| layer.pixels.is_empty());
        if missing_cpu {
            self.requested = None;
            self.in_flight_generation = None;
            self.current = None;
            self.previous = None;
            self.crossfade_start = None;
        }
    }

    /// Returns active decoded wallpaper layers in **back-to-front** compositing order (previous
    /// layer first during a crossfade, followed by the current layer) ready for Layer 0 upload in
    /// the Stage B `wgpu` scene compositor.
    #[must_use]
    pub fn active_layers(&self) -> Vec<WallpaperLayerDraw<'_>> {
        let mut out = Vec::with_capacity(2);
        let t = self.crossfade_progress();

        if let Some(prev) = &self.previous
            && !prev.pixels.is_empty()
        {
            let prev_alpha = previous_alpha_for(self.current.is_some(), t);
            if prev_alpha > 0.005 {
                out.push(WallpaperLayerDraw {
                    generation: prev.generation,
                    width: prev.width,
                    height: prev.height,
                    pixels: prev.pixels.as_borrowed(),
                    alpha: prev_alpha,
                });
            }
        }

        if let Some(cur) = &self.current
            && !cur.pixels.is_empty()
            && t > 0.005
        {
            out.push(WallpaperLayerDraw {
                generation: cur.generation,
                width: cur.width,
                height: cur.height,
                pixels: cur.pixels.as_borrowed(),
                alpha: t,
            });
        }

        out
    }

    fn spawn_decode_job(
        &self,
        req: WallpaperRequest,
        job_gen: u64,
        span: Option<WallpaperSpanJob>,
    ) -> bool {
        let latest_gen = Arc::clone(&self.generation);
        let active_workers = Arc::clone(&self.active_workers);
        let tx = self.tx.clone();
        let path_for_err = req.path.clone();
        active_workers.fetch_add(1, Ordering::AcqRel);
        let guard = WorkerGuard(active_workers);
        match thread::Builder::new()
            .name("kylver-wallpaper-decode".to_owned())
            .spawn(move || {
                let _guard = guard;
                if latest_gen.load(Ordering::Acquire) != job_gen {
                    return;
                }
                let result = match span {
                    Some(job) => {
                        let shared_src = match job.shared_cell {
                            Some(cell) => cell
                                .get_or_init(|| {
                                    decode_source_wallpaper(&req.path).ok().map(Arc::new)
                                })
                                .clone(),
                            None => decode_source_wallpaper(&req.path).ok().map(Arc::new),
                        };
                        match shared_src {
                            Some(src) => Ok(fit_span_source_to_output(&src, job.spec, req.output)),
                            None => Err(format!("decode {}", req.path.display())),
                        }
                    }
                    None => decode_and_fit_wallpaper_pixels(&req.path, req.output),
                };
                let decoded = match result {
                    Ok(pixels) => Some(DecodedWallpaper {
                        width: req.output.width,
                        height: req.output.height,
                        pixels,
                    }),
                    Err(err) => {
                        warn!(
                            path = %req.path.display(),
                            error = %err,
                            "failed to decode wallpaper image"
                        );
                        None
                    }
                };
                if latest_gen.load(Ordering::Acquire) == job_gen {
                    let _ = tx.send(WallpaperDecodeResult {
                        generation: job_gen,
                        decoded,
                    });
                }
            }) {
            Ok(_) => true,
            Err(err) => {
                warn!(
                    path = %path_for_err.display(),
                    error = %err,
                    "failed to spawn wallpaper decode thread"
                );
                false
            }
        }
    }
}

pub fn decode_source_rgba(path: &Path) -> Result<RgbaImage, String> {
    decode_sdr_from_path(path)
}

fn decode_and_fit_wallpaper_pixels(
    path: &Path,
    output: WallpaperOutput,
) -> Result<WallpaperPixelData, String> {
    let clamped = WallpaperOutput {
        width: output.width.clamp(1, MAX_OUTPUT_EDGE),
        height: output.height.clamp(1, MAX_OUTPUT_EDGE),
        ..output
    };
    let src = decode_source_wallpaper(path)?;
    Ok(fit_source_to_output(&src, clamped))
}

fn fit_source_to_output(src: &DecodedSource, output: WallpaperOutput) -> WallpaperPixelData {
    match src {
        DecodedSource::Sdr(img) => WallpaperPixelData::Rgba8(fit_rgba_to_output(
            img,
            output.fit,
            output.width,
            output.height,
            output.bg_rgba,
        )),
        DecodedSource::Hdr(hdr) => WallpaperPixelData::Rgba16Float {
            pixels: fit_hdr_to_output(
                hdr,
                HdrFitSpec {
                    fit: output.fit,
                    out_size: (output.width, output.height),
                    bg_rgba: output.bg_rgba,
                },
            ),
            color_desc: hdr.color_desc,
        },
    }
}

fn fit_span_source_to_output(
    src: &DecodedSource,
    span: WallpaperSpanSpec,
    output: WallpaperOutput,
) -> WallpaperPixelData {
    match src {
        DecodedSource::Sdr(img) => WallpaperPixelData::Rgba8(fit_span_rgba_to_output(
            img,
            span,
            output.fit,
            output.width,
            output.height,
            output.bg_rgba,
        )),
        DecodedSource::Hdr(hdr) => WallpaperPixelData::Rgba16Float {
            pixels: fit_span_hdr_to_output(
                hdr,
                HdrSpanFitSpec {
                    output_crop: span.output_crop,
                    bbox_size: span.bbox_size,
                    fit: output.fit,
                    out_size: (output.width, output.height),
                    bg_rgba: output.bg_rgba,
                },
            ),
            color_desc: hdr.color_desc,
        },
    }
}

pub fn decode_and_fit_wallpaper(
    path: &Path,
    fit: WallpaperFit,
    out_w: u32,
    out_h: u32,
    bg_rgba: [u8; 4],
) -> Result<Vec<u8>, String> {
    let out_w = out_w.clamp(1, MAX_OUTPUT_EDGE);
    let out_h = out_h.clamp(1, MAX_OUTPUT_EDGE);
    let src = decode_source_rgba(path)?;
    Ok(fit_rgba_to_output(&src, fit, out_w, out_h, bg_rgba))
}

#[must_use]
pub fn fit_span_rgba_to_output(
    src: &RgbaImage,
    span: WallpaperSpanSpec,
    fit: WallpaperFit,
    out_w: u32,
    out_h: u32,
    bg_rgba: [u8; 4],
) -> Vec<u8> {
    let output = WallpaperOutput {
        width: out_w.clamp(1, MAX_OUTPUT_EDGE),
        height: out_h.clamp(1, MAX_OUTPUT_EDGE),
        fit,
        bg_rgba,
    };
    let (out_w, out_h) = (output.width, output.height);
    let Some(slice) = compute_span_slice_from_crop(
        span.output_crop,
        span.bbox_size,
        (src.width(), src.height()),
        fit,
    ) else {
        return output.solid_rgba();
    };
    let (sx, sy, sw, sh) = normalized_to_pixel_rect(slice.src_crop, src.width(), src.height());
    let cropped = image::imageops::crop_imm(src, sx, sy, sw, sh);
    let (dx, dy, dw, dh) = normalized_to_pixel_rect(slice.dst_rect, out_w, out_h);
    let filter = if sw > dw.saturating_mul(2) || sh > dh.saturating_mul(2) {
        FilterType::Triangle
    } else {
        FilterType::CatmullRom
    };
    let resized = if sw == dw && sh == dh {
        cropped.to_image()
    } else {
        image::imageops::resize(&*cropped, dw, dh, filter)
    };
    if dx == 0 && dy == 0 && dw == out_w && dh == out_h {
        return resized.into_raw();
    }
    output.blit_at(&resized, dx, dy)
}

/// Pure RGBA8 scaling/cropping helper implementing [`WallpaperFit`] into exact `(out_w, out_h)`.
#[must_use]
pub fn fit_rgba_to_output(
    src: &RgbaImage,
    fit: WallpaperFit,
    out_w: u32,
    out_h: u32,
    bg_rgba: [u8; 4],
) -> Vec<u8> {
    let output = WallpaperOutput {
        width: out_w.max(1),
        height: out_h.max(1),
        fit,
        bg_rgba,
    };
    let (out_w, out_h) = (output.width, output.height);
    let sw = src.width();
    let sh = src.height();
    if sw == 0 || sh == 0 {
        return output.solid_rgba();
    }

    let filter = if sw > out_w.saturating_mul(2) || sh > out_h.saturating_mul(2) {
        FilterType::Triangle
    } else {
        FilterType::CatmullRom
    };

    let resize = |width, height| {
        if width == sw && height == sh {
            src.clone()
        } else {
            image::imageops::resize(src, width, height, filter)
        }
    };
    match fit {
        WallpaperFit::Stretch => resize(out_w, out_h).into_raw(),
        WallpaperFit::Cover => {
            let scale_x = f64::from(out_w) / f64::from(sw);
            let scale_y = f64::from(out_h) / f64::from(sh);
            let scale = scale_x.max(scale_y);
            let scaled_w = ((f64::from(sw) * scale).round() as u32).max(out_w);
            let scaled_h = ((f64::from(sh) * scale).round() as u32).max(out_h);
            let resized = resize(scaled_w, scaled_h);
            let crop_x = (scaled_w.saturating_sub(out_w)) / 2;
            let crop_y = (scaled_h.saturating_sub(out_h)) / 2;
            let mut dst = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
            let src_raw = resized.as_raw();
            let src_stride = (scaled_w as usize) * 4;
            let dst_stride = (out_w as usize) * 4;
            let x_off = (crop_x as usize) * 4;
            for y in 0..(out_h as usize) {
                let sy = (crop_y as usize) + y;
                let s_start = sy * src_stride + x_off;
                let d_start = y * dst_stride;
                dst[d_start..d_start + dst_stride]
                    .copy_from_slice(&src_raw[s_start..s_start + dst_stride]);
            }
            dst
        }
        WallpaperFit::Contain => {
            let scale_x = f64::from(out_w) / f64::from(sw);
            let scale_y = f64::from(out_h) / f64::from(sh);
            let scale = scale_x.min(scale_y);
            let scaled_w = ((f64::from(sw) * scale).round() as u32).clamp(1, out_w);
            let scaled_h = ((f64::from(sh) * scale).round() as u32).clamp(1, out_h);
            let resized = resize(scaled_w, scaled_h);
            output.blit_centered(&resized)
        }
        WallpaperFit::Center => output.blit_centered(src),
    }
}

impl WallpaperOutput {
    fn solid_rgba(self) -> Vec<u8> {
        let mut dst = vec![0u8; (self.width as usize) * (self.height as usize) * 4];
        for px in dst.as_chunks_mut::<4>().0 {
            *px = self.bg_rgba;
        }
        dst
    }

    fn blit_at(self, src: &RgbaImage, dst_x: u32, dst_y: u32) -> Vec<u8> {
        let mut dst = self.solid_rgba();
        let (out_w, out_h) = (self.width, self.height);
        let sw = src.width();
        let sh = src.height();
        let copy_w = sw.min(out_w.saturating_sub(dst_x)) as usize;
        let copy_h = sh.min(out_h.saturating_sub(dst_y)) as usize;
        let src_raw = src.as_raw();
        let src_stride = (sw as usize) * 4;
        let dst_stride = (out_w as usize) * 4;
        let row_bytes = copy_w * 4;
        let dx = (dst_x as usize) * 4;
        for row in 0..copy_h {
            let s_start = row * src_stride;
            let d_start = (dst_y as usize + row) * dst_stride + dx;
            dst[d_start..d_start + row_bytes]
                .copy_from_slice(&src_raw[s_start..s_start + row_bytes]);
        }
        dst
    }

    fn blit_centered(self, src: &RgbaImage) -> Vec<u8> {
        let mut dst = self.solid_rgba();
        let (out_w, out_h) = (self.width, self.height);

        let sw = src.width();
        let sh = src.height();
        let copy_w = sw.min(out_w) as usize;
        let copy_h = sh.min(out_h) as usize;
        let src_x = (sw.saturating_sub(out_w) / 2) as usize;
        let src_y = (sh.saturating_sub(out_h) / 2) as usize;
        let dst_x = (out_w.saturating_sub(sw) / 2) as usize;
        let dst_y = (out_h.saturating_sub(sh) / 2) as usize;

        let src_raw = src.as_raw();
        let src_stride = (sw as usize) * 4;
        let dst_stride = (out_w as usize) * 4;
        let row_bytes = copy_w * 4;

        for row in 0..copy_h {
            let s_start = (src_y + row) * src_stride + src_x * 4;
            let d_start = (dst_y + row) * dst_stride + dst_x * 4;
            dst[d_start..d_start + row_bytes]
                .copy_from_slice(&src_raw[s_start..s_start + row_bytes]);
        }
        dst
    }
}

fn previous_alpha_for(has_current: bool, t: f32) -> f32 {
    if has_current {
        1.0
    } else {
        (1.0 - t).clamp(0.0, 1.0)
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_modes_produce_exact_output_dimensions() {
        let mut src = RgbaImage::new(200, 100);
        for px in src.pixels_mut() {
            *px = image::Rgba([0x7f, 0xbb, 0xb3, 0xff]);
        }
        let bg = [0x2d, 0x35, 0x3b, 0xff];

        for fit in [
            WallpaperFit::Cover,
            WallpaperFit::Contain,
            WallpaperFit::Stretch,
            WallpaperFit::Center,
        ] {
            let out = fit_rgba_to_output(&src, fit, 100, 100, bg);
            assert_eq!(out.len(), 100 * 100 * 4);
        }

        // Contain on 2:1 source into 1:1 output must letterbox top/bottom rows with `bg`.
        let contain = fit_rgba_to_output(&src, WallpaperFit::Contain, 100, 100, bg);
        assert_eq!(&contain[0..4], &bg);
        let center_offset = (50 * 100 + 50) * 4;
        assert_eq!(
            &contain[center_offset..center_offset + 4],
            &[0x7f, 0xbb, 0xb3, 0xff]
        );
    }

    #[test]
    fn zero_dimension_source_returns_fallback_fill_without_panicking() {
        let bg = [0x2d, 0x35, 0x3b, 0xff];
        let fits = [
            WallpaperFit::Cover,
            WallpaperFit::Contain,
            WallpaperFit::Stretch,
            WallpaperFit::Center,
        ];
        let src_dims = [(0, 0), (0, 4), (4, 0)];
        let out_dims = [(0, 0), (1, 1), (4, 3)];

        for (src_w, src_h) in src_dims {
            let src = RgbaImage::new(src_w, src_h);
            for (out_w, out_h) in out_dims {
                let expected_len = (out_w.max(1) as usize) * (out_h.max(1) as usize) * 4;
                for fit in fits {
                    let out = fit_rgba_to_output(&src, fit, out_w, out_h, bg);
                    assert_eq!(
                        out.len(),
                        expected_len,
                        "unexpected output length for fit={fit:?}, src={src_w}x{src_h}, out={out_w}x{out_h}"
                    );
                    assert!(
                        out.as_chunks::<4>().0.iter().all(|px| *px == bg),
                        "expected solid bg_rgba fill for fit={fit:?}, src={src_w}x{src_h}, out={out_w}x{out_h}"
                    );
                }
            }
        }
    }

    #[test]
    fn failed_wallpaper_decode_clears_in_flight_animation_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_path = dir.path().join("does-not-exist.png");
        let corrupt_path = dir.path().join("corrupt.png");
        std::fs::write(&corrupt_path, b"not a valid png file").expect("write corrupt file");

        let mut renderer = WallpaperRenderer::new();
        for path in [missing_path, corrupt_path] {
            let path_str = path.to_string_lossy().into_owned();
            let _ = renderer.sync(Some(&path_str), WallpaperFit::Cover, 64, 64, [0, 0, 0, 255]);
            let deadline = Instant::now() + Duration::from_secs(2);
            while renderer.is_animating() && Instant::now() < deadline {
                let _ = renderer.sync(Some(&path_str), WallpaperFit::Cover, 64, 64, [0, 0, 0, 255]);
                thread::sleep(Duration::from_millis(5));
            }
            assert!(
                !renderer.is_animating(),
                "is_animating must clear after failed wallpaper decode for {}",
                path.display()
            );
            assert!(renderer.active_layers().is_empty());
        }
    }

    #[test]
    fn sync_steady_state_is_noop_and_detects_each_parameter_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let img_a = dir.path().join("wall_a.png");
        let img_b = dir.path().join("wall_b.png");
        let mut rgba_a = RgbaImage::new(4, 4);
        for px in rgba_a.pixels_mut() {
            *px = image::Rgba([0x10, 0x20, 0x30, 0xff]);
        }
        rgba_a.save(&img_a).expect("save wall_a.png");
        let mut rgba_b = RgbaImage::new(4, 4);
        for px in rgba_b.pixels_mut() {
            *px = image::Rgba([0xaa, 0xbb, 0xcc, 0xff]);
        }
        rgba_b.save(&img_b).expect("save wall_b.png");

        let path_a = img_a.to_string_lossy().into_owned();
        let path_a_padded = format!("  {path_a}  ");
        let path_b = img_b.to_string_lossy().into_owned();
        let bg1 = [0x11, 0x22, 0x33, 0xff];
        let bg2 = [0x44, 0x55, 0x66, 0xff];

        let mut renderer = WallpaperRenderer::new();

        // Repeated None / empty-string syncs are steady-state no-ops (generation stays 0).
        assert!(!renderer.sync(None, WallpaperFit::Cover, 32, 32, bg1));
        assert!(!renderer.sync(Some("   "), WallpaperFit::Cover, 32, 32, bg1));
        assert_eq!(renderer.generation.load(Ordering::Acquire), 0);
        assert!(!renderer.has_pending_work());

        // Initial wallpaper triggers generation 1 and completes decode.
        let _ = renderer.sync(Some(&path_a), WallpaperFit::Cover, 32, 32, bg1);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while renderer.in_flight_generation.is_some() && Instant::now() < deadline {
            let _ = renderer.sync(Some(&path_a), WallpaperFit::Cover, 32, 32, bg1);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(renderer.in_flight_generation.is_none());
        renderer.crossfade_start = Some(Instant::now() - Duration::from_millis(16));
        assert_eq!(renderer.active_layers().len(), 1);

        // Steady-state calls with identical parameters (including trimmed whitespace) MUST NOT bump
        // generation or respawn decode jobs.
        for _ in 0..10 {
            let _ = renderer.sync(Some(&path_a), WallpaperFit::Cover, 32, 32, bg1);
            let _ = renderer.sync(Some(&path_a_padded), WallpaperFit::Cover, 32, 32, bg1);
        }
        assert_eq!(renderer.generation.load(Ordering::Acquire), 1);

        // Changing fit triggers a new generation.
        let _ = renderer.sync(Some(&path_a), WallpaperFit::Contain, 32, 32, bg1);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 2);

        // Changing output dimensions triggers a new generation.
        let _ = renderer.sync(Some(&path_a), WallpaperFit::Contain, 64, 32, bg1);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 3);

        // Changing backdrop color triggers a new generation.
        let _ = renderer.sync(Some(&path_a), WallpaperFit::Contain, 64, 32, bg2);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 4);

        // Changing path triggers a new generation.
        let _ = renderer.sync(Some(&path_b), WallpaperFit::Contain, 64, 32, bg2);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 5);

        // Clearing wallpaper triggers generation 6 and starts fade-out from current layer.
        assert!(renderer.sync(None, WallpaperFit::Contain, 64, 32, bg2));
        assert_eq!(renderer.generation.load(Ordering::Acquire), 6);
        // Subsequent None sync does NOT bump generation again.
        let _ = renderer.sync(None, WallpaperFit::Contain, 64, 32, bg2);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 6);
    }

    #[test]
    fn release_cpu_buffers_frees_settled_rgba_and_resets_for_gpu_lost() {
        let dir = tempfile::tempdir().expect("tempdir");
        let img = dir.path().join("wall.png");
        let mut rgba = RgbaImage::new(8, 8);
        for px in rgba.pixels_mut() {
            *px = image::Rgba([0x33, 0x66, 0x99, 0xff]);
        }
        rgba.save(&img).expect("save wall.png");
        let path = img.to_string_lossy().into_owned();
        let bg = [0, 0, 0, 255];

        let mut renderer = WallpaperRenderer::new();
        let _ = renderer.sync(Some(&path), WallpaperFit::Cover, 32, 32, bg);
        let deadline = Instant::now() + Duration::from_secs(2);
        while renderer.in_flight_generation.is_some() && Instant::now() < deadline {
            let _ = renderer.sync(Some(&path), WallpaperFit::Cover, 32, 32, bg);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(renderer.cpu_buffer_bytes() > 0);
        // Must NOT release while crossfade animation is still active.
        assert_eq!(renderer.release_cpu_buffers(), 0);
        assert_eq!(renderer.settled_generation(), None);

        // Force crossfade completion and verify release frees 100% of CPU RGBA bytes.
        renderer.crossfade_start = Some(Instant::now() - WALLPAPER_CROSSFADE_DURATION);
        assert!(renderer.finish_crossfade());
        let expected_gen = renderer.settled_generation().expect("settled gen");
        let expected_bytes = 32 * 32 * 4;
        assert_eq!(renderer.cpu_buffer_bytes(), expected_bytes);
        assert_eq!(renderer.release_cpu_buffers(), expected_bytes);
        assert_eq!(renderer.cpu_buffer_bytes(), 0);
        assert_eq!(renderer.settled_generation(), Some(expected_gen));
        assert!(renderer.active_layers().is_empty());
        assert_eq!(renderer.release_cpu_buffers(), 0);

        // Steady-state sync must NOT re-decode after CPU release.
        let _ = renderer.sync(Some(&path), WallpaperFit::Cover, 32, 32, bg);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 1);

        // GPU reset clears missing-CPU layer so the next sync re-decodes cleanly from disk.
        renderer.invalidate_for_gpu_reset();
        assert_eq!(renderer.settled_generation(), None);
        let _ = renderer.sync(Some(&path), WallpaperFit::Cover, 32, 32, bg);
        assert_eq!(renderer.generation.load(Ordering::Acquire), 2);
    }

    #[test]
    fn span_crop_splits_wide_image_accurately_and_shared_cache_decodes_once_then_releases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wide_path = dir.path().join("wide.png");
        let img = RgbaImage::from_fn(200, 100, |x, _| {
            if x < 100 {
                image::Rgba([220, 40, 40, 255])
            } else {
                image::Rgba([40, 80, 230, 255])
            }
        });
        img.save(&wide_path).expect("save wide.png");

        let left_span = WallpaperSpanSpec {
            output_crop: NormalizedRect::new(0.0, 0.0, 0.5, 1.0),
            bbox_size: (200.0, 100.0),
        };
        let right_span = WallpaperSpanSpec {
            output_crop: NormalizedRect::new(0.5, 0.0, 0.5, 1.0),
            bbox_size: (200.0, 100.0),
        };
        let bg = [10, 10, 10, 255];

        let left_px = fit_span_rgba_to_output(&img, left_span, WallpaperFit::Cover, 32, 32, bg);
        let right_px = fit_span_rgba_to_output(&img, right_span, WallpaperFit::Cover, 32, 32, bg);
        assert!(left_px[0] > 180 && left_px[2] < 80, "left half must be red");
        assert!(
            right_px[2] > 180 && right_px[0] < 80,
            "right half must be blue"
        );

        let shared = SharedSpanImage::new();
        let cell_a = shared.prepare(&wide_path, 7);
        let cell_b = shared.prepare(&wide_path, 7);
        assert!(Arc::ptr_eq(&cell_a, &cell_b));

        let decodes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let d_a = Arc::clone(&decodes);
        let d_b = Arc::clone(&decodes);
        let p_a = wide_path.clone();
        let p_b = wide_path.clone();
        let t_a = thread::spawn(move || {
            cell_a.get_or_init(|| {
                d_a.fetch_add(1, Ordering::AcqRel);
                decode_source_wallpaper(&p_a).ok().map(Arc::new)
            });
        });
        let t_b = thread::spawn(move || {
            cell_b.get_or_init(|| {
                d_b.fetch_add(1, Ordering::AcqRel);
                decode_source_wallpaper(&p_b).ok().map(Arc::new)
            });
        });
        t_a.join().expect("join a");
        t_b.join().expect("join b");
        assert_eq!(decodes.load(Ordering::Acquire), 1);
        assert!(shared.has_cached_image());
        assert!(shared.release());
        assert!(!shared.has_cached_image());
    }
}
