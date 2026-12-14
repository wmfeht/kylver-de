//! Declarative Luau [`ViewNode`] -> [`rune::El`] renderer built on [`KylverLook`],
//! [`kylver_kit::icons`], [`kylver_kit::panel_ui`], [`kylver_kit::scrollbar`], and
//! [`crate::bar::chrome`].
//!
//! All rendering is 100% GPU-free and supports both [`ComponentHost`] (panels, modals, HUDs,
//! standalone bars) and [`StatusBarState`] (right-zone bar extensions mounted inside `StatusBar`)
//! via the [`LuauHostTarget`] adapter trait.

use std::collections::{HashMap, VecDeque};
use std::f32::consts::TAU;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use image::imageops::FilterType;
use kylver_kit::fonts::active_nerd_font_family;
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    ActionTone, MenuRowSpec, PanelGlyph, PanelSliderSpec, PanelStyle, SegmentOption,
    clamp_font_scale, menu_row_styled, panel_action_button_styled, panel_hero_styled,
    panel_section_header_styled, panel_separator, panel_slider_styled_with_phase,
    resolve_panel_radius, resolve_pill_radius, scale_text_style, segmented_control_styled,
    toggle_switch_styled,
};
use kylver_luau::{
    ActionBinding, ActionRef, Align, BarSlotKind as LuauBarSlotKind, ButtonVariant, CanvasOp,
    CanvasPoint, ChoiceOption, EdgeInsets, EffectSequencePreset, EffectSequenceSpec,
    ExtensionManager, FontWeight, IconSource, ImageFit, Justify, LinearGradientSpec, NodeProps,
    NodeStyle, ScrollAxis, SliderTick, SpringSpec, SurfaceEffectsRole, TextAlign, TransitionSpec,
    ViewNode,
};
use kylver_shell_core::{
    BarEdge, ComponentHost, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, LogicalRect, ShellAction,
    ShellDispatcher, translate_bar_rect_to_monitor_with_bleed,
};
use rune::el::{PointerPress, ScrollSpec};
use rune::{
    Beat, Color, Cursor, Drag, Easing, Effect, El, Family, Key, KeyEvent, LineCap, LoopSpec, Phase,
    Pixels, Sequence, Shadow, Shape, Spring, SpringPair, SurfaceFit, TextStyle, Transition, Tx,
    Vec2, WheelEvent, canvas, col, el, row, spacer, text,
};
use serde_json::{Value, json};

use crate::bar::chrome::{
    BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind, bar_icon_button_el,
};
use crate::bar::status_bar::{StatusBarActionSink, StatusBarState};

/// Default maximum decoded images cached in a [`ScaledImagePool`].
pub const DEFAULT_IMAGE_POOL_CAPACITY: usize = 48;
/// Upper bound on decoded source image file size (64 MiB — accommodates lossless 4K/5K/8K PNGs).
const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Upper bound on requested/output decode width/height in pixels.
const MAX_DECODE_DIMENSION: u32 = 1024;
/// Upper bound on input image dimensions accepted by the decoder before downscaling (8K).
const MAX_DECODE_SOURCE_DIMENSION: u32 = 8192;
/// Upper bound on memory allocated during a single image decode (256 MiB — accommodates 8K RGBA).
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
/// Default pixel threshold per discrete wheel step in [`WheelAccumulator`].
///
/// A single standard Wayland mouse wheel detent delivers `15.0` logical pixels (`v120 = 120`),
/// so `12.0` ensures every single click emits one immediate step while keeping high-resolution
/// touchpads responsive without over-stepping.
pub const DEFAULT_WHEEL_STEP_PX: f32 = 12.0;

/// Host runtime state target capable of receiving [`ShellAction`]s from rendered [`ViewNode`]
/// callbacks.
///
/// Implemented for both [`ComponentHost`] (used by [`kylver_shell_core::ShellComponent`] surfaces)
/// and [`StatusBarState`] (used by [`crate::bar::StatusBar`] right-indicator hooks) so Luau
/// interactive widgets execute callbacks seamlessly in either host runtime.
pub trait LuauHostTarget: 'static {
    /// Emits a [`ShellAction`] to the shell event loop.
    fn emit_shell_action(&mut self, action: ShellAction);
}

impl LuauHostTarget for ComponentHost {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.dispatch(action);
    }
}

impl LuauHostTarget for StatusBarState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        StatusBarActionSink::emit_action(self, action);
    }
}

/// Sink receiving declarative [`ActionRef`] invocations triggered by user interactions on rendered
/// [`ViewNode`] elements.
pub trait LuauActionSink: Send + Sync + 'static {
    /// Dispatches `action_id` with `payload` for `ext_id`.
    fn dispatch_action(&self, ext_id: &str, action_id: &str, payload: Value);
}

/// No-op [`LuauActionSink`] for previews, snapshots, and static rendering.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopActionSink;

impl LuauActionSink for NoopActionSink {
    fn dispatch_action(&self, _ext_id: &str, _action_id: &str, _payload: Value) {}
}

/// Production [`LuauActionSink`] forwarding interactions into [`ExtensionManager::dispatch_action`]
/// and queuing [`ShellAction::RequestRedraw`] on [`ShellDispatcher`].
pub struct ExtensionActionSink {
    extensions: Arc<Mutex<ExtensionManager>>,
    dispatcher: ShellDispatcher,
}

impl std::fmt::Debug for ExtensionActionSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionActionSink")
            .finish_non_exhaustive()
    }
}

impl ExtensionActionSink {
    /// Creates a new [`ExtensionActionSink`] targeting `extensions` and `dispatcher`.
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>, dispatcher: ShellDispatcher) -> Self {
        Self {
            extensions,
            dispatcher,
        }
    }
}

impl LuauActionSink for ExtensionActionSink {
    fn dispatch_action(&self, ext_id: &str, action_id: &str, payload: Value) {
        let dispatched = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.dispatch_action(ext_id, action_id, payload)
            })) {
                Ok(Ok(())) => true,
                Ok(Err(err)) => {
                    tracing::warn!(
                        extension = ext_id,
                        action = action_id,
                        error = %err,
                        "Luau extension action handler failed"
                    );
                    false
                }
                Err(panic_payload) => {
                    let msg = panic_payload_message(panic_payload.as_ref());
                    tracing::error!(
                        extension = ext_id,
                        action = action_id,
                        panic = %msg,
                        "isolated panic inside Luau extension action handler"
                    );
                    false
                }
            }
        };
        if dispatched {
            self.dispatcher.dispatch(ShellAction::RequestRedraw);
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

#[inline]
const fn finite_or(val: f32, fallback: f32) -> f32 {
    if val.is_finite() { val } else { fallback }
}

#[inline]
fn finite_non_neg(val: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val.max(0.0)
    } else {
        fallback.max(0.0)
    }
}

#[inline]
fn finite_clamped(val: f32, fallback: f32, lo: f32, hi: f32) -> f32 {
    if val.is_finite() {
        val.clamp(lo, hi)
    } else {
        fallback.clamp(lo, hi)
    }
}

#[inline]
const fn finite_f64_or(val: f64, fallback: f64) -> f64 {
    if val.is_finite() { val } else { fallback }
}

#[inline]
fn finite_f64_clamped(val: f64, fallback: f64, lo: f64, hi: f64) -> f64 {
    if val.is_finite() {
        val.clamp(lo, hi)
    } else {
        fallback.clamp(lo, hi)
    }
}

/// Accumulates smooth touchpad/wheel pixel deltas into discrete integer ticks for Luau
/// `on_wheel` handlers.
#[derive(Clone, Debug)]
pub struct WheelAccumulator {
    accum_x: f32,
    accum_y: f32,
    step_px: f32,
}

impl Default for WheelAccumulator {
    fn default() -> Self {
        Self::new(DEFAULT_WHEEL_STEP_PX)
    }
}

impl WheelAccumulator {
    /// Creates a new [`WheelAccumulator`] emitting one step per `step_px` logical pixels.
    #[must_use]
    pub fn new(step_px: f32) -> Self {
        Self {
            accum_x: 0.0,
            accum_y: 0.0,
            step_px: if step_px.is_finite() && step_px > 0.5 {
                step_px
            } else {
                DEFAULT_WHEEL_STEP_PX
            },
        }
    }

    /// Feeds `(dx, dy)` pixel deltas and returns `(steps_x, steps_y)` discrete ticks.
    pub fn accumulate(&mut self, dx: f32, dy: f32) -> (i32, i32) {
        if dx.is_finite() {
            self.accum_x += dx;
        }
        if dy.is_finite() {
            self.accum_y += dy;
        }
        let sx = (self.accum_x / self.step_px).trunc() as i32;
        let sy = (self.accum_y / self.step_px).trunc() as i32;
        self.accum_x -= sx as f32 * self.step_px;
        self.accum_y -= sy as f32 * self.step_px;
        (sx, sy)
    }

    /// Resets any fractional remainder back to zero.
    pub const fn reset(&mut self) {
        self.accum_x = 0.0;
        self.accum_y = 0.0;
    }
}

/// Decoded RGBA8 pixel buffer cached in [`ScaledImagePool`].
#[derive(Clone, Debug)]
pub struct CachedPixels {
    /// Pixel buffer width.
    pub width: u32,
    /// Pixel buffer height.
    pub height: u32,
    /// Raw RGBA8 bytes (`width * height * 4`).
    pub rgba: Arc<[u8]>,
    /// Stable Rune [`Pixels`] handle sharing `rgba` with zero per-frame copy or atlas churn.
    pixels: Pixels,
}

impl CachedPixels {
    /// Constructs a [`CachedPixels`] backed by a shared zero-copy Rune [`Pixels`] handle.
    #[must_use]
    pub fn new(width: u32, height: u32, rgba: Arc<[u8]>) -> Self {
        let pixels = Pixels::from_shared(width, height, Arc::clone(&rgba));
        Self {
            width,
            height,
            rgba,
            pixels,
        }
    }

    /// Returns a cheap clone of the cached Rune [`Pixels`] handle populated with this RGBA8 image.
    ///
    /// Keeping a stable [`Pixels`] identity across frames lets Rune's `ImageAtlas` keep the
    /// uploaded slot resident without copying or re-uploading pixels on every animation frame.
    #[must_use]
    pub fn to_rune_pixels(&self) -> Pixels {
        self.pixels.clone()
    }
}

/// Cache lookup state returned by [`ScaledImagePool::get_or_load`].
#[derive(Clone, Debug)]
pub enum ScaledImageStatus {
    /// Decoded RGBA8 buffer ready for rendering.
    Ready(CachedPixels),
    /// Image path could not be read or decoded.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ImageCacheKey {
    source: String,
    decode_w: u32,
    decode_h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

#[derive(Clone, Debug)]
struct PoolEntry {
    status: ScaledImageStatus,
    stamp: Option<FileStamp>,
    synthetic: bool,
}

struct ImagePoolInner {
    capacity: usize,
    entries: HashMap<ImageCacheKey, PoolEntry>,
    order: VecDeque<ImageCacheKey>,
}

/// Bounded LRU image cache decoding local raster (PNG, JPEG, WebP, BMP, GIF, ICO) and vector
/// (SVG, SVGZ) assets on demand, scaling them to the requested logical decode dimensions and
/// automatically invalidating entries when the underlying file changes on disk.
pub struct ScaledImagePool {
    inner: Mutex<ImagePoolInner>,
}

impl std::fmt::Debug for ScaledImagePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScaledImagePool")
            .field("len", &self.len())
            .finish()
    }
}

impl Default for ScaledImagePool {
    fn default() -> Self {
        Self::new(DEFAULT_IMAGE_POOL_CAPACITY)
    }
}

impl ScaledImagePool {
    /// Creates a bounded [`ScaledImagePool`] holding at most `capacity` entries (`>= 1`).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(ImagePoolInner {
                capacity: capacity.max(1),
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    /// Returns the number of currently cached entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when the pool has no cached entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Evicts all decoded image buffers (e.g. when a panel or modal closes).
    pub fn clear(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.clear();
        inner.order.clear();
    }

    /// Inserts a pre-built [`CachedPixels`] buffer under `(source, decode_w, decode_h)`.
    pub fn insert_ready(
        &self,
        source: impl Into<String>,
        decode_w: u32,
        decode_h: u32,
        data: CachedPixels,
    ) {
        let key = ImageCacheKey {
            source: source.into(),
            decode_w,
            decode_h,
        };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.insert(
            key,
            PoolEntry {
                status: ScaledImageStatus::Ready(data),
                stamp: None,
                synthetic: true,
            },
        );
    }

    /// Looks up or synchronously decodes and caches a local raster or SVG/SVGZ image path.
    ///
    /// Disk-backed entries are validated against the live filesystem stamp (`len`, `mtime`, and on
    /// Unix `ino`/`ctime`) so in-place icon updates (e.g. dynamic system tray badges) invalidate
    /// stale pixels while unchanged files retain their exact [`Pixels`] handle with zero atlas
    /// re-upload.
    #[must_use]
    pub fn get_or_load(
        &self,
        source: &str,
        decode_w: Option<f32>,
        decode_h: Option<f32>,
    ) -> ScaledImageStatus {
        let Some(normalized_path) = normalize_image_source_path(source) else {
            return ScaledImageStatus::Failed;
        };
        let target_w = decode_w
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0, |v| (v.ceil() as u32).min(MAX_DECODE_DIMENSION));
        let target_h = decode_h
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(0, |v| (v.ceil() as u32).min(MAX_DECODE_DIMENSION));

        let key = ImageCacheKey {
            source: normalized_path.clone(),
            decode_w: target_w,
            decode_h: target_h,
        };

        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(status) = inner.touch_and_get_synthetic(&key) {
                return status;
            }
        }

        let path = Path::new(&normalized_path);
        let live_stamp = read_file_stamp(path);

        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(status) = inner.touch_and_get_if_fresh(&key, live_stamp) {
                return status;
            }
        }

        let decoded = if live_stamp.is_some() {
            decode_image_file(path, target_w, target_h)
                .map_or(ScaledImageStatus::Failed, ScaledImageStatus::Ready)
        } else {
            ScaledImageStatus::Failed
        };

        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.insert(
            key,
            PoolEntry {
                status: decoded.clone(),
                stamp: live_stamp,
                synthetic: false,
            },
        );
        decoded
    }
}

impl ImagePoolInner {
    fn touch(&mut self, key: &ImageCacheKey) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            let _ = self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn touch_and_get_synthetic(&mut self, key: &ImageCacheKey) -> Option<ScaledImageStatus> {
        let entry = self.entries.get(key)?;
        if !entry.synthetic {
            return None;
        }
        let status = entry.status.clone();
        self.touch(key);
        Some(status)
    }

    fn touch_and_get_if_fresh(
        &mut self,
        key: &ImageCacheKey,
        live_stamp: Option<FileStamp>,
    ) -> Option<ScaledImageStatus> {
        let entry = self.entries.get(key)?;
        if entry.synthetic || entry.stamp != live_stamp {
            return None;
        }
        let status = entry.status.clone();
        self.touch(key);
        Some(status)
    }

    fn insert(&mut self, key: ImageCacheKey, entry: PoolEntry) {
        if let Some(pos) = self.order.iter().position(|k| k == &key) {
            let _ = self.order.remove(pos);
        }
        self.entries.insert(key.clone(), entry);
        self.order.push_back(key);
        while self.entries.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                let _ = self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            ino: meta.ino(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

fn percent_decode_uri_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(decoded) = u8::from_str_radix(hex_str, 16)
        {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn normalize_image_source_path(source: &str) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let is_file_uri = trimmed
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"file://"));
    if is_file_uri {
        let rest = &trimmed[7..];
        let path_part = if let Some(after_host) = rest.strip_prefix("localhost/") {
            format!("/{after_host}")
        } else {
            rest.to_owned()
        };
        let decoded = percent_decode_uri_path(&path_part);
        if decoded.trim().is_empty() || decoded.contains('\0') {
            return None;
        }
        return Some(decoded);
    }
    Some(trimmed.to_owned())
}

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
    let starts_ci = |prefix: &[u8]| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    starts_ci(b"<svg") || starts_ci(b"<?xml") || starts_ci(b"<!doctype") || starts_ci(b"<!--")
}

fn decode_svg_bytes(
    path: &Path,
    bytes: &[u8],
    target_w: u32,
    target_h: u32,
) -> Option<CachedPixels> {
    let max_w = if target_w > 0 {
        target_w.min(MAX_DECODE_DIMENSION)
    } else {
        MAX_DECODE_DIMENSION
    };
    let max_h = if target_h > 0 {
        target_h.min(MAX_DECODE_DIMENSION)
    } else {
        MAX_DECODE_DIMENSION
    };
    let requested_px = if target_w > 0 || target_h > 0 {
        target_w.max(target_h).min(MAX_DECODE_DIMENSION)
    } else {
        0
    };
    let (mut w, mut h, mut rgba) = match rune::image::svg_rgba(bytes, requested_px) {
        Ok(out) => out,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to rasterize SVG image");
            return None;
        }
    };
    if w == 0 || h == 0 {
        return None;
    }
    if w > max_w || h > max_h {
        let scale = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
        let fit_px = ((f64::from(w.max(h)) * scale).floor() as u32).clamp(1, max_w.max(max_h));
        let (rw, rh, rrgba) = match rune::image::svg_rgba(bytes, fit_px) {
            Ok(out) => out,
            Err(err) => {
                tracing::warn!(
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
    let expected_len = usize::try_from(w)
        .ok()?
        .checked_mul(usize::try_from(h).ok()?)?
        .checked_mul(4)?;
    if w == 0 || h == 0 || rgba.len() != expected_len {
        return None;
    }
    Some(CachedPixels::new(w, h, Arc::from(rgba)))
}

fn decode_raster_bytes(
    path: &Path,
    bytes: &[u8],
    target_w: u32,
    target_h: u32,
) -> Option<CachedPixels> {
    let mut reader = match image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
    {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to probe raster image format");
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
            tracing::debug!(path = %path.display(), error = %err, "failed to decode raster image");
            return None;
        }
    };
    let (src_w, src_h) = (dyn_img.width(), dyn_img.height());
    if src_w == 0 || src_h == 0 {
        return None;
    }
    let max_w = if target_w > 0 {
        target_w.min(MAX_DECODE_DIMENSION)
    } else {
        MAX_DECODE_DIMENSION
    };
    let max_h = if target_h > 0 {
        target_h.min(MAX_DECODE_DIMENSION)
    } else {
        MAX_DECODE_DIMENSION
    };
    let resized = if src_w > max_w || src_h > max_h {
        dyn_img.resize(max_w, max_h, FilterType::Lanczos3)
    } else {
        dyn_img
    };
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(CachedPixels::new(w, h, Arc::from(rgba.into_raw())))
}

fn decode_image_file(path: &Path, target_w: u32, target_h: u32) -> Option<CachedPixels> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(err) => {
            tracing::debug!(path = %path.display(), error = %err, "image stat failed");
            return None;
        }
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_FILE_BYTES {
        tracing::warn!(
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
            tracing::warn!(path = %path.display(), error = %err, "failed to read image file");
            return None;
        }
    };
    if is_svg_path(path) {
        return decode_svg_bytes(path, &bytes, target_w, target_h);
    }
    if let Some(raster) = decode_raster_bytes(path, &bytes, target_w, target_h) {
        return Some(raster);
    }
    if looks_like_svg_bytes(&bytes) {
        return decode_svg_bytes(path, &bytes, target_w, target_h);
    }
    None
}

/// Creates a shared bounded [`ScaledImagePool`] with `capacity`.
#[must_use]
pub fn create_image_cache(capacity: usize) -> Arc<ScaledImagePool> {
    Arc::new(ScaledImagePool::new(capacity))
}

/// Creates a shared [`ScaledImagePool`] with [`DEFAULT_IMAGE_POOL_CAPACITY`].
#[must_use]
pub fn default_image_cache() -> Arc<ScaledImagePool> {
    create_image_cache(DEFAULT_IMAGE_POOL_CAPACITY)
}

/// Shared contextual styling and dispatch parameters passed into [`render_view_node`].
pub struct RenderViewCtx<'a> {
    /// Active [`KylverLook`] derived from semantic theme tokens.
    pub look: &'a KylverLook,
    /// Status bar metrics for [`ViewNode::BarIconButton`] sizing.
    pub bar_metrics: BarMetrics,
    /// Active status bar edge orientation.
    pub bar_edge: BarEdge,
    /// Effective status bar thickness in logical pixels (height for horizontal bars, width for
    /// vertical bars).
    pub bar_thickness: f32,
    /// Active floating bar `(margin_x, margin_y)` insets when floating bar mode is enabled.
    pub floating_margins: Option<(f32, f32)>,
    /// Logical `(width, height)` of the host output in Wayland points.
    pub output_size: (f32, f32),
    /// Outward bar shadow/glow bleed expansion in logical pixels.
    pub bleed_px: f32,
    /// Optional connector name of the monitor hosting this surface (e.g. `"DP-1"`).
    pub monitor_name: Option<String>,
    /// Optional Wayland `wl_output` registry global ID hosting this surface.
    pub monitor_global_id: Option<u32>,
    /// Panel corner radius & font scaling parameters.
    pub panel_style: PanelStyle,
    /// `true` when rendering inside a status bar surface.
    pub is_bar: bool,
    /// `true` when rendering inside an anchored popup/panel/modal surface (tooltips place below
    /// and flip above near the bottom monitor edge).
    pub is_panel: bool,
    /// Top-left `(x, y)` origin of a panel surface in output-local logical coordinates.
    pub panel_origin: (f32, f32),
    /// Owning Luau extension identifier.
    pub ext_id: String,
    /// Action sink invoked when interactive controls fire.
    pub action_sink: Arc<dyn LuauActionSink>,
    /// Optional bounded raster image cache.
    pub image_pool: Option<Arc<ScaledImagePool>>,
    /// Optional bounded LRU cache of raw panel-local tooltip anchor rectangles persisting across
    /// frame rebuilds.
    pub tooltip_anchors: Option<Arc<TooltipAnchorCache>>,
    /// Suppresses springs/loops when `true`.
    pub reduce_motion: bool,
    /// Stable prefix prepended to generated element keys.
    pub key_prefix: String,
}

/// Default maximum number of panel-local widget rectangles retained in a [`TooltipAnchorCache`]
/// before evicting the least-recently-touched entry.
pub const DEFAULT_TOOLTIP_ANCHOR_CAPACITY: usize = 512;

#[derive(Debug)]
struct TooltipAnchorCacheInner {
    capacity: usize,
    tick: u64,
    entries: HashMap<String, (LogicalRect, u64)>,
}

/// Bounded LRU cache storing raw panel-local [`LogicalRect`]s for tooltip-bearing Luau widgets so
/// hover tooltips survive Rune view rebuilds and immediately reflect dynamic bar-edge, floating,
/// monitor-resize, or panel-origin changes without waiting for `El::on_layout` to re-fire.
#[derive(Debug)]
pub struct TooltipAnchorCache {
    inner: Mutex<TooltipAnchorCacheInner>,
}

impl Default for TooltipAnchorCache {
    fn default() -> Self {
        Self::new(DEFAULT_TOOLTIP_ANCHOR_CAPACITY)
    }
}

impl TooltipAnchorCache {
    /// Creates a new bounded [`TooltipAnchorCache`] holding at most `capacity` entries (`>= 1`).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(TooltipAnchorCacheInner {
                capacity: capacity.max(1),
                tick: 0,
                entries: HashMap::new(),
            }),
        }
    }

    /// Looks up the cached panel-local rectangle for `key` and refreshes its recency stamp so
    /// actively mounted widgets are never evicted under capacity pressure.
    #[must_use]
    pub fn get_and_touch(&self, key: &str) -> Option<LogicalRect> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.tick = inner.tick.wrapping_add(1);
        let stamp = inner.tick;
        let entry = inner.entries.get_mut(key)?;
        entry.1 = stamp;
        Some(entry.0)
    }

    /// Looks up the cached panel-local rectangle for `key` without modifying recency stamps.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<LogicalRect> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(key)
            .map(|(rect, _)| *rect)
    }

    /// Stores or updates the raw panel-local `rect` for `key`, evicting only the single
    /// least-recently-touched entry when inserting a new key at capacity.
    pub fn insert(&self, key: String, rect: LogicalRect) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.tick = inner.tick.wrapping_add(1);
        let stamp = inner.tick;
        if let Some(existing) = inner.entries.get_mut(&key) {
            *existing = (rect, stamp);
            return;
        }
        if inner.entries.len() >= inner.capacity
            && let Some(oldest_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
        {
            let _ = inner.entries.remove(&oldest_key);
        }
        inner.entries.insert(key, (rect, stamp));
    }

    /// Removes all cached panel-local anchor entries.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .clear();
    }

    /// Returns the number of cached entries currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when the cache holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Debug)]
struct WidgetAnchorTransform {
    bar_edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    output_size: (f32, f32),
    bleed_px: f32,
    is_bar: bool,
    is_panel: bool,
    panel_origin: (f32, f32),
    monitor_name: Option<String>,
    monitor_global_id: Option<u32>,
}

fn sanitize_local_rect(rect: [f32; 4]) -> Option<LogicalRect> {
    if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return None;
    }
    Some(LogicalRect::from_array(rect))
}

impl WidgetAnchorTransform {
    fn translate_local_logical_rect(&self, local: LogicalRect) -> LogicalRect {
        if self.is_bar && !self.is_panel {
            translate_bar_rect_to_monitor_with_bleed(
                local,
                self.bar_edge,
                self.bar_thickness,
                self.floating_margins,
                self.output_size,
                self.bleed_px,
            )
        } else {
            let ox = finite_or(self.panel_origin.0, 0.0);
            let oy = finite_or(self.panel_origin.1, 0.0);
            LogicalRect {
                x: local.x + ox,
                y: local.y + oy,
                width: local.width,
                height: local.height,
            }
        }
    }

    fn cache_key(&self, owner_key: &str) -> String {
        let mon = self.monitor_name.as_deref().unwrap_or("primary");
        let gid = self.monitor_global_id.unwrap_or(0);
        format!("{mon}:{gid}:{}:{owner_key}", self.is_panel)
    }
}

fn fallback_tooltip_anchors() -> Arc<TooltipAnchorCache> {
    static CACHE: std::sync::OnceLock<Arc<TooltipAnchorCache>> = std::sync::OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| Arc::new(TooltipAnchorCache::default())))
}

impl<'a> RenderViewCtx<'a> {
    /// Creates a panel/modal/HUD rendering context for `ext_id`.
    #[must_use]
    pub fn panel(
        look: &'a KylverLook,
        ext_id: impl Into<String>,
        action_sink: Arc<dyn LuauActionSink>,
    ) -> Self {
        let id = ext_id.into();
        let bar_metrics = BarMetrics::from_look(look);
        Self {
            look,
            bar_thickness: bar_metrics.bar_thickness(BarEdge::Top),
            bar_metrics,
            bar_edge: BarEdge::Top,
            floating_margins: None,
            output_size: (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            bleed_px: 0.0,
            monitor_name: None,
            monitor_global_id: None,
            panel_style: PanelStyle::from_look(look),
            is_bar: false,
            is_panel: true,
            panel_origin: (0.0, 0.0),
            key_prefix: format!("luau:{id}"),
            ext_id: id,
            action_sink,
            image_pool: None,
            tooltip_anchors: None,
            reduce_motion: !look.animations,
        }
    }

    /// Creates a status bar rendering context for `ext_id`.
    #[must_use]
    pub fn bar(
        look: &'a KylverLook,
        bar_edge: BarEdge,
        bar_metrics: BarMetrics,
        ext_id: impl Into<String>,
        action_sink: Arc<dyn LuauActionSink>,
    ) -> Self {
        let id = ext_id.into();
        Self {
            look,
            bar_thickness: bar_metrics.bar_thickness(bar_edge),
            bar_metrics,
            bar_edge,
            floating_margins: None,
            output_size: (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            bleed_px: 0.0,
            monitor_name: None,
            monitor_global_id: None,
            panel_style: PanelStyle::from_look(look),
            is_bar: true,
            is_panel: false,
            panel_origin: (0.0, 0.0),
            key_prefix: format!("luau-bar:{id}"),
            ext_id: id,
            action_sink,
            image_pool: None,
            tooltip_anchors: None,
            reduce_motion: !look.animations,
        }
    }

    /// Attaches a bounded [`ScaledImagePool`] for [`ViewNode::Image`] rendering.
    #[must_use]
    pub fn with_image_pool(mut self, pool: Arc<ScaledImagePool>) -> Self {
        self.image_pool = Some(pool);
        self
    }

    /// Overrides the [`PanelStyle`] (corner radius and font scale).
    #[must_use]
    pub fn with_panel_style(mut self, style: PanelStyle) -> Self {
        self.panel_style = style;
        self
    }

    /// Overrides the reduced-motion flag.
    #[must_use]
    pub const fn with_reduce_motion(mut self, reduce: bool) -> Self {
        self.reduce_motion = reduce;
        self
    }

    /// Attaches the host output's connector name and optional Wayland `wl_output` global ID.
    #[must_use]
    pub fn with_monitor(mut self, name: Option<String>, global_id: Option<u32>) -> Self {
        self.monitor_name = name;
        self.monitor_global_id = global_id;
        self
    }

    /// Configures bar surface geometry used to translate bar-local widget rectangles into
    /// output-local logical coordinates.
    #[must_use]
    pub const fn with_bar_geometry(
        mut self,
        bar_thickness: f32,
        floating_margins: Option<(f32, f32)>,
        output_size: (f32, f32),
        bleed_px: f32,
    ) -> Self {
        self.bar_thickness = bar_thickness;
        self.floating_margins = floating_margins;
        self.output_size = output_size;
        self.bleed_px = bleed_px;
        self
    }

    /// Configures panel/modal surface origin and output dimensions used to translate panel-local
    /// widget rectangles into output-local logical coordinates.
    #[must_use]
    pub const fn with_panel_surface(
        mut self,
        is_panel: bool,
        panel_origin: (f32, f32),
        output_size: (f32, f32),
    ) -> Self {
        self.is_panel = is_panel;
        self.panel_origin = panel_origin;
        self.output_size = output_size;
        self
    }

    /// Attaches a shared bounded LRU [`TooltipAnchorCache`] persisting raw panel-local widget
    /// rectangles across frame rebuilds.
    #[must_use]
    pub fn with_tooltip_anchors(mut self, anchors: Arc<TooltipAnchorCache>) -> Self {
        self.tooltip_anchors = Some(anchors);
        self
    }

    fn anchor_transform(&self) -> WidgetAnchorTransform {
        WidgetAnchorTransform {
            bar_edge: self.bar_edge,
            bar_thickness: self.bar_thickness,
            floating_margins: self.floating_margins,
            output_size: self.output_size,
            bleed_px: self.bleed_px,
            is_bar: self.is_bar,
            is_panel: self.is_panel,
            panel_origin: self.panel_origin,
            monitor_name: self.monitor_name.clone(),
            monitor_global_id: self.monitor_global_id,
        }
    }
}

/// Lowers a declarative [`ViewNode`] tree into a [`rune::El`] targeting [`ComponentHost`].
#[must_use]
pub fn render_view_node(node: &ViewNode, ctx: &RenderViewCtx<'_>) -> El {
    render_view_node_for::<ComponentHost>(node, ctx)
}

/// Lowers a declarative [`ViewNode`] tree into a [`rune::El`] targeting any [`LuauHostTarget`]
/// runtime state `S` (such as [`ComponentHost`] or [`StatusBarState`]).
///
/// Any unexpected panic while lowering a malformed [`ViewNode`] tree is isolated so an extension
/// cannot crash the host shell process.
#[must_use]
pub fn render_view_node_for<S: LuauHostTarget>(node: &ViewNode, ctx: &RenderViewCtx<'_>) -> El {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        render_node_inner::<S>(node, ctx, "root")
    })) {
        Ok(rendered) => rendered,
        Err(panic_payload) => {
            let msg = panic_payload_message(panic_payload.as_ref());
            tracing::error!(
                extension = %ctx.ext_id,
                panic = %msg,
                "isolated panic while lowering Luau ViewNode tree"
            );
            el().key(format!("{}:render-panic", ctx.key_prefix))
                .px(6.0)
                .py(2.0)
                .radius(ctx.look.round(4.0))
                .fill(ctx.look.kit.c.danger.bg)
                .child(
                    text("!")
                        .font(ctx.look.kit.ty.small_medium)
                        .color(ctx.look.text_danger),
                )
        }
    }
}

fn render_node_inner<S: LuauHostTarget>(
    node: &ViewNode,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let font_scale = clamp_font_scale(ctx.panel_style.font_scale);

    match node {
        ViewNode::Row { props, children } => {
            let mut container = row();
            for (idx, child) in children.iter().enumerate() {
                let child_path = format!("{path}.r{idx}");
                container = container.child(render_node_inner::<S>(child, ctx, &child_path));
            }
            apply_props::<S>(container, props, ctx, path)
        }
        ViewNode::Col { props, children } => {
            let mut container = col();
            for (idx, child) in children.iter().enumerate() {
                let child_path = format!("{path}.c{idx}");
                container = container.child(render_node_inner::<S>(child, ctx, &child_path));
            }
            apply_props::<S>(container, props, ctx, path)
        }
        ViewNode::Stack { props, children } => {
            let mut container = el();
            for (idx, child) in children.iter().enumerate() {
                let child_path = format!("{path}.s{idx}");
                let mut child_el = render_node_inner::<S>(child, ctx, &child_path);
                let style = &node_props(child).style;
                if style.x.is_some() || style.y.is_some() {
                    let x = style.x.map_or(0.0, |v| finite_or(v, 0.0));
                    let y = style.y.map_or(0.0, |v| finite_or(v, 0.0));
                    child_el = child_el.absolute(x, y);
                }
                container = container.child(child_el);
            }
            apply_props::<S>(container, props, ctx, path)
        }
        ViewNode::Spacer { props, flex } => {
            let weight = if flex.is_finite() && *flex >= 0.0 {
                *flex
            } else {
                1.0
            };
            let node_el = spacer().grow(weight);
            apply_props::<S>(node_el, props, ctx, path)
        }
        ViewNode::Scroll {
            props,
            axis,
            children,
        } => {
            let mut inner = match axis {
                ScrollAxis::Horizontal => row().scroll_x(),
                ScrollAxis::Vertical => col().scroll(ScrollSpec::default()),
                ScrollAxis::Both => col().scroll_xy(),
            }
            .min_h(0.0)
            .min_w(0.0);
            if let Some(gap) = props.style.gap {
                inner = inner.gap(finite_non_neg(gap, 0.0));
            }
            for (idx, child) in children.iter().enumerate() {
                let child_path = format!("{path}.sc{idx}");
                inner = inner.child(render_node_inner::<S>(child, ctx, &child_path));
            }
            apply_props::<S>(inner, props, ctx, path)
        }
        ViewNode::Grid {
            props,
            columns,
            row_gap,
            col_gap,
            children,
        } => {
            let cols = (*columns).max(1) as usize;
            let r_gap = finite_non_neg(row_gap.or(props.style.gap).unwrap_or(6.0), 6.0);
            let c_gap = finite_non_neg(col_gap.or(props.style.gap).unwrap_or(6.0), 6.0);
            let mut grid_col = col().gap(r_gap);
            for (row_idx, chunk) in children.chunks(cols).enumerate() {
                let mut grid_row = row().w_full().gap(c_gap);
                for (col_idx, child) in chunk.iter().enumerate() {
                    let child_path = format!("{path}.g{row_idx}_{col_idx}");
                    let cell = el().grow(1.0).min_w(0.0).child(render_node_inner::<S>(
                        child,
                        ctx,
                        &child_path,
                    ));
                    grid_row = grid_row.child(cell);
                }
                for _ in chunk.len()..cols {
                    grid_row = grid_row.child(el().grow(1.0).min_w(0.0));
                }
                grid_col = grid_col.child(grid_row);
            }
            apply_props::<S>(grid_col, props, ctx, path)
        }
        ViewNode::Box { props, children } => {
            let mut container = col();
            for (idx, child) in children.iter().enumerate() {
                let child_path = format!("{path}.b{idx}");
                container = container.child(render_node_inner::<S>(child, ctx, &child_path));
            }
            apply_props::<S>(container, props, ctx, path)
        }
        ViewNode::BarIconButton {
            props,
            glyph,
            svg,
            font_family,
            slot,
            active,
            opacity,
            color,
            label,
        } => render_bar_icon_button::<S>(
            props,
            glyph.as_deref(),
            svg.as_deref(),
            font_family.as_deref(),
            *slot,
            *active,
            *opacity,
            color.as_deref(),
            label.as_deref(),
            ctx,
            path,
        ),
        ViewNode::Text {
            props,
            text: s,
            align,
        } => {
            let text_el = build_styled_text(s, &props.style, *align, look, font_scale);
            let mut wrapper = el().child(text_el);
            if props.style.flex.is_some() {
                wrapper = wrapper.min_w(0.0);
            }
            apply_props::<S>(wrapper, props, ctx, path)
        }
        ViewNode::Icon {
            props,
            source,
            size,
            font_family,
            color,
        } => {
            let icon_size = finite_clamped(
                size.or(props.style.font_size).unwrap_or(16.0),
                16.0,
                6.0,
                256.0,
            );
            let tint = color
                .as_deref()
                .or(props.style.color.as_deref())
                .map_or(look.text_base, |tok| resolve_color(tok, look));
            let inner = render_icon_source(source, icon_size, font_family.as_deref(), tint, look);
            apply_props::<S>(inner, props, ctx, path)
        }
        ViewNode::Marquee {
            props,
            text: content,
            max_width,
            speed_px_per_sec,
            paused,
            gap,
        } => {
            let text_el =
                build_styled_text(content, &props.style, TextAlign::Left, look, font_scale);
            let mut container = el().clip_rounded(0.0);
            if let Some(mw) = max_width.filter(|v| v.is_finite() && *v > 0.0) {
                container = container.max_w(mw);
            }
            if !*paused && !ctx.reduce_motion && content.chars().count() > 16 {
                let speed = speed_px_per_sec
                    .filter(|v| v.is_finite() && *v > 1.0)
                    .unwrap_or(32.0);
                let safe_gap = finite_non_neg(gap.unwrap_or(24.0), 24.0);
                let dist = (content.chars().count() as f32 * 7.0) + safe_gap;
                let loop_spec = build_marquee_loop_spec(dist, speed);
                container = container.child(text_el.looping(loop_spec));
            } else {
                container = container.child(text_el);
            }
            apply_props::<S>(container, props, ctx, path)
        }
        ViewNode::Image {
            props,
            source,
            width,
            height,
            symbolic_tint,
            fit,
            decode_width,
            decode_height,
            placeholder_bg,
            anchor: _,
        } => render_image_node::<S>(
            props,
            source,
            *width,
            *height,
            *symbolic_tint,
            *fit,
            *decode_width,
            *decode_height,
            placeholder_bg.as_deref(),
            ctx,
            path,
        ),
        ViewNode::Dot {
            props,
            diameter,
            fill,
            border_color,
            border_width,
        } => {
            let d = if diameter.is_finite() && *diameter > 0.0 {
                *diameter
            } else {
                8.0
            };
            let fill_color = fill
                .as_deref()
                .or(props.style.bg.as_deref())
                .map_or(look.accent, |tok| resolve_color(tok, look));
            let mut dot = el().size(d, d).radius(d * 0.5).fill(fill_color);
            if let Some(bc) = border_color.as_deref() {
                dot = dot.border(
                    finite_clamped(border_width.unwrap_or(1.0), 1.0, 0.5, 64.0),
                    resolve_color(bc, look),
                );
            }
            apply_props::<S>(dot, props, ctx, path)
        }
        ViewNode::Button {
            props,
            label,
            icon,
            variant,
            disabled,
            active,
        } => render_button_node::<S>(
            props,
            label,
            icon.as_deref(),
            *variant,
            *disabled,
            *active,
            ctx,
            path,
        ),
        ViewNode::Toggle {
            props,
            label,
            description,
            checked,
            disabled,
            on_change,
        } => render_toggle_node::<S>(
            props,
            label,
            description.as_deref(),
            *checked,
            *disabled,
            on_change.as_ref(),
            ctx,
            path,
        ),
        ViewNode::Slider {
            props,
            label,
            min,
            max,
            step,
            value,
            unit,
            ticks,
            disabled,
            on_change,
            on_commit,
        } => render_slider_node::<S>(
            props,
            label.as_deref(),
            *min,
            *max,
            *step,
            *value,
            unit.as_deref(),
            ticks,
            *disabled,
            on_change.as_ref(),
            on_commit.as_ref(),
            ctx,
            path,
        ),
        ViewNode::Dropdown {
            props,
            label,
            selected,
            options,
            placeholder,
            disabled,
            on_change,
        } => render_dropdown_node::<S>(
            props,
            label.as_deref(),
            selected.as_deref(),
            options,
            placeholder.as_deref(),
            *disabled,
            on_change.as_ref(),
            ctx,
            path,
        ),
        ViewNode::Segmented {
            props,
            selected,
            options,
            disabled,
            on_change,
        } => render_segmented_node::<S>(
            props,
            selected.as_deref(),
            options,
            *disabled,
            on_change.as_ref(),
            ctx,
            path,
        ),
        ViewNode::TextField {
            props,
            value,
            placeholder,
            secret,
            autofocus: _,
            disabled,
            on_change,
            on_submit,
        } => render_text_field_node::<S>(
            props,
            value,
            placeholder.as_deref(),
            *secret,
            *disabled,
            on_change.as_ref(),
            on_submit.as_ref(),
            ctx,
            path,
        ),
        ViewNode::NumberField {
            props,
            label,
            value,
            min,
            max,
            step,
            unit,
            disabled,
            on_change,
            on_commit,
        } => render_number_field_node::<S>(
            props,
            label.as_deref(),
            *value,
            *min,
            *max,
            *step,
            unit.as_deref(),
            *disabled,
            on_change.as_ref(),
            on_commit.as_ref(),
            ctx,
            path,
        ),
        ViewNode::Progress {
            props,
            fraction,
            tick,
            pulsing,
            height,
            color,
            track_color,
        } => render_progress_node::<S>(
            props,
            *fraction,
            *tick,
            *pulsing,
            *height,
            color.as_deref(),
            track_color.as_deref(),
            ctx,
            path,
        ),
        ViewNode::PanelHero {
            props,
            icon,
            icon_font_family: _,
            icon_size: _,
            title,
            subtitle,
            trailing,
        } => {
            let key = make_key(ctx, props.events.key.as_deref(), path);
            let glyph_owned = icon.as_deref();
            let panel_glyph = glyph_owned
                .map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
            let trailing_el = trailing
                .as_deref()
                .map(|t| render_node_inner::<S>(t, ctx, &format!("{path}.trailing")));
            let hero = panel_hero_styled(
                &key,
                panel_glyph,
                title,
                subtitle.as_deref(),
                trailing_el,
                look,
                ctx.panel_style,
            );
            apply_props::<S>(hero, props, ctx, path)
        }
        ViewNode::SectionHeader {
            props,
            title,
            trailing,
        } => {
            let key = make_key(ctx, props.events.key.as_deref(), path);
            let trailing_el = trailing
                .as_deref()
                .map(|t| render_node_inner::<S>(t, ctx, &format!("{path}.trailing")));
            let header =
                panel_section_header_styled(&key, title, trailing_el, look, ctx.panel_style);
            apply_props::<S>(header, props, ctx, path)
        }
        ViewNode::Separator { props, vertical } => {
            let sep = if *vertical {
                el().w(1.0).h_full().fill(look.border_subtle)
            } else {
                panel_separator(look)
            };
            apply_props::<S>(sep, props, ctx, path)
        }
        ViewNode::MenuRow {
            props,
            label,
            subtitle,
            icon,
            trailing_text,
            checked,
            has_submenu,
            disabled,
            danger,
        } => render_menu_row_node::<S>(
            props,
            label,
            subtitle.as_deref(),
            icon.as_deref(),
            trailing_text.as_deref(),
            *checked,
            *has_submenu,
            *disabled,
            *danger,
            ctx,
            path,
        ),
        ViewNode::Canvas {
            props,
            width,
            height,
            ops,
        } => render_canvas_node::<S>(props, *width, *height, ops, ctx, path),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::BarIconButton fields cleanly"
)]
fn render_bar_icon_button<S: LuauHostTarget>(
    props: &NodeProps,
    glyph: Option<&str>,
    svg: Option<&str>,
    _font_family: Option<&str>,
    slot: LuauBarSlotKind,
    active: bool,
    opacity: Option<f32>,
    color: Option<&str>,
    label: Option<&str>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let chrome_slot = match slot {
        LuauBarSlotKind::Icon => BarSlotKind::Icon,
        LuauBarSlotKind::Status => BarSlotKind::Status,
    };

    if let Some(lbl) = label
        && !lbl.is_empty()
    {
        let fg = color
            .map(|tok| resolve_color(tok, look))
            .unwrap_or(if active {
                look.text_accent
            } else {
                look.text_base
            });
        let bg = if active {
            look.fill.highlight
        } else {
            Color::TRANSPARENT
        };
        let mut pill = row()
            .key(&key)
            .role("button")
            .label(lbl)
            .items_center()
            .gap(5.0)
            .px(7.0)
            .h(ctx.bar_metrics.bar_thickness(ctx.bar_edge))
            .radius(look.round(6.0))
            .fill(bg)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .cursor(Cursor::Pointer);
        if let Some(svg_id) = svg
            && let Some(name) = resolve_named_icon(svg_id)
        {
            pill = pill.child(icon_el(name, 14.0, fg));
        } else if let Some(g) = glyph {
            if let Some(name) = resolve_named_icon(g) {
                pill = pill.child(icon_el(name, 14.0, fg));
            } else {
                pill = pill.child(
                    text(g)
                        .font(
                            TextStyle::new(13.0, 400.0)
                                .family(Family::Named(active_nerd_font_family())),
                        )
                        .color(fg),
                );
            }
        }
        pill = pill.child(
            text(lbl)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(fg),
        );
        if let Some(op) = opacity.filter(|v| v.is_finite()) {
            pill = pill.opacity(op.clamp(0.0, 1.0));
        }
        return apply_props::<S>(pill, props, ctx, path);
    }

    let bar_glyph = if let Some(svg_id) = svg {
        resolve_named_icon(svg_id).map_or(BarGlyph::NerdFont(svg_id), BarGlyph::Lucide)
    } else if let Some(g) = glyph {
        resolve_named_icon(g).map_or(BarGlyph::NerdFont(g), BarGlyph::Lucide)
    } else {
        BarGlyph::Lucide(IconName::Info)
    };

    let mut btn = bar_icon_button_el(
        BarIconButtonSpec {
            key: &key,
            a11y_label: props.events.tooltip.as_deref().unwrap_or(&key),
            glyph: bar_glyph,
            slot: chrome_slot,
            bar_edge: ctx.bar_edge,
            active,
            icon_color: color.map(|tok| resolve_color(tok, look)),
            accent_color: None,
            metrics: ctx.bar_metrics,
        },
        look,
    );
    if let Some(op) = opacity.filter(|v| v.is_finite()) {
        btn = btn.opacity(op.clamp(0.0, 1.0));
    }
    btn = apply_props::<S>(btn, props, ctx, path);
    btn
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::Image fields cleanly"
)]
fn render_image_node<S: LuauHostTarget>(
    props: &NodeProps,
    source: &str,
    width: Option<f32>,
    height: Option<f32>,
    symbolic_tint: bool,
    fit: ImageFit,
    decode_width: Option<f32>,
    decode_height: Option<f32>,
    placeholder_bg: Option<&str>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let w = finite_clamped(
        width.or(props.style.width).unwrap_or(32.0),
        32.0,
        1.0,
        4096.0,
    );
    let h = finite_clamped(height.or(props.style.height).unwrap_or(w), w, 1.0, 4096.0);
    let surface_fit = match fit {
        ImageFit::Cover | ImageFit::Fill => SurfaceFit::Fill,
        ImageFit::Contain | ImageFit::None => SurfaceFit::Fit,
    };

    if let Some(named) = resolve_named_icon(source) {
        let tint = if symbolic_tint {
            props
                .style
                .color
                .as_deref()
                .map_or(look.text_base, |tok| resolve_color(tok, look))
        } else {
            look.text_base
        };
        let node = el()
            .size(w, h)
            .center()
            .child(icon_el(named, w.min(h), tint));
        return apply_props::<S>(node, props, ctx, path);
    }

    let pool_status = ctx.image_pool.as_ref().map(|pool| {
        pool.get_or_load(
            source,
            decode_width.or(Some(w * 2.0)),
            decode_height.or(Some(h * 2.0)),
        )
    });

    if let Some(ScaledImageStatus::Ready(cached)) = pool_status {
        let px = cached.to_rune_pixels();
        let mut img_el = el().size(w, h).pixels_fit(&px, surface_fit);
        if symbolic_tint {
            let tint = props
                .style
                .color
                .as_deref()
                .map_or(look.text_base, |tok| resolve_color(tok, look));
            img_el = img_el.pixels_tint(tint);
        }
        if fit == ImageFit::Cover {
            let r = resolve_panel_radius(
                props.style.radius.unwrap_or(0.0),
                ctx.panel_style.corner_radius,
            );
            img_el = img_el.clip_rounded(r);
        }
        return apply_props::<S>(img_el, props, ctx, path);
    }

    if placeholder_bg.is_none() && w <= 32.0 && h <= 32.0 && fit == ImageFit::Contain {
        let tint = props
            .style
            .color
            .as_deref()
            .map_or(look.text_muted, |tok| resolve_color(tok, look));
        let fallback_icon = el().size(w, h).center().child(icon_el(
            IconName::Info,
            (w.min(h) * 0.85).max(10.0),
            tint,
        ));
        return apply_props::<S>(fallback_icon, props, ctx, path);
    }

    let fallback_bg = placeholder_bg
        .map(|tok| resolve_color(tok, look))
        .unwrap_or(look.fill.muted);
    let placeholder = el().size(w, h).fill(fallback_bg).radius(look.round(6.0));
    apply_props::<S>(placeholder, props, ctx, path)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::Button fields cleanly"
)]
fn render_button_node<S: LuauHostTarget>(
    props: &NodeProps,
    label: &str,
    icon: Option<&str>,
    variant: ButtonVariant,
    disabled: bool,
    active: bool,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let glyph =
        icon.map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
    let on_press_ref = props.events.on_press.clone();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();

    let mut btn = match variant {
        ButtonVariant::Ghost => {
            let fg = if disabled {
                look.kit.c.text_faint
            } else if active {
                look.text_accent
            } else {
                look.text_base
            };
            let mut ghost = row()
                .key(&key)
                .role("button")
                .label(label)
                .h(30.0)
                .px(8.0)
                .gap(6.0)
                .items_center()
                .radius(resolve_panel_radius(
                    look.round(6.0),
                    ctx.panel_style.corner_radius,
                ))
                .hover_fill(look.kit.c.hover)
                .press_fill(look.kit.c.pressed)
                .cursor(if disabled {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                });
            if active {
                ghost = ghost.fill(look.fill.highlight);
            }
            if let Some(g) = icon {
                ghost = ghost.child(render_inline_glyph(g, 14.0, fg));
            }
            if !label.is_empty() {
                ghost = ghost.child(
                    text(label)
                        .font(scale_text_style(
                            look.kit.ty.ui_compact,
                            ctx.panel_style.font_scale,
                        ))
                        .color(fg),
                );
            }
            if !disabled && let Some(action) = on_press_ref {
                ghost = ghost.on_press(move |_s: &mut S| {
                    sink.dispatch_action(
                        &ext_id,
                        &action.handler,
                        action.payload.clone().unwrap_or(Value::Null),
                    );
                });
            }
            ghost
        }
        ButtonVariant::Pill => {
            let fg = if disabled {
                look.kit.c.text_faint
            } else if active {
                look.text_accent
            } else {
                look.text_base
            };
            let bg = if active {
                look.fill.highlight
            } else {
                look.fill.muted
            };
            let mut pill = row()
                .key(&key)
                .role("button")
                .label(label)
                .h(26.0)
                .px(10.0)
                .gap(6.0)
                .items_center()
                .justify_center()
                .radius(resolve_pill_radius(13.0, ctx.panel_style.corner_radius))
                .fill(bg)
                .hover_fill(look.kit.c.hover)
                .press_fill(look.kit.c.pressed)
                .border(1.0, look.border_subtle)
                .cursor(if disabled {
                    Cursor::Default
                } else {
                    Cursor::Pointer
                });
            if let Some(g) = icon {
                pill = pill.child(render_inline_glyph(g, 13.0, fg));
            }
            if !label.is_empty() {
                pill = pill.child(
                    text(label)
                        .font(scale_text_style(
                            look.kit.ty.small_medium,
                            ctx.panel_style.font_scale,
                        ))
                        .color(fg),
                );
            }
            if !disabled && let Some(action) = on_press_ref {
                pill = pill.on_press(move |_s: &mut S| {
                    sink.dispatch_action(
                        &ext_id,
                        &action.handler,
                        action.payload.clone().unwrap_or(Value::Null),
                    );
                });
            }
            pill
        }
        ButtonVariant::Default | ButtonVariant::Primary | ButtonVariant::Danger => {
            let tone = match variant {
                ButtonVariant::Primary => ActionTone::Accent,
                ButtonVariant::Danger => ActionTone::Danger,
                _ if active => ActionTone::Accent,
                _ => ActionTone::Neutral,
            };
            panel_action_button_styled::<S>(
                &key,
                label,
                glyph,
                tone,
                look,
                ctx.panel_style,
                move |_s: &mut S| {
                    if !disabled && let Some(action) = &on_press_ref {
                        sink.dispatch_action(
                            &ext_id,
                            &action.handler,
                            action.payload.clone().unwrap_or(Value::Null),
                        );
                    }
                },
            )
        }
    };

    if disabled {
        btn = btn.opacity(0.5);
    }
    apply_style_and_tooltip::<S>(btn, props, ctx, &key)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::Toggle fields cleanly"
)]
fn render_toggle_node<S: LuauHostTarget>(
    props: &NodeProps,
    label: &str,
    description: Option<&str>,
    checked: bool,
    disabled: bool,
    on_change: Option<&ActionRef>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let action_ref = on_change.or(props.events.on_press.as_ref()).cloned();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();
    let next_val = !checked;

    let mut sw = toggle_switch_styled::<S>(
        &key,
        label,
        checked,
        look,
        ctx.panel_style,
        move |_s: &mut S| {
            if !disabled && let Some(action) = &action_ref {
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({ "checked": next_val, "value": next_val }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
        },
    );
    if disabled {
        sw = sw.opacity(0.5);
    }

    let wrapped = if let Some(desc) = description
        && !desc.is_empty()
    {
        col().w_full().gap(2.0).child(sw).child(
            text(desc)
                .font(scale_text_style(
                    look.kit.ty.small,
                    ctx.panel_style.font_scale,
                ))
                .color(look.text_muted)
                .px(8.0),
        )
    } else {
        sw
    };

    apply_style_and_tooltip::<S>(wrapped, props, ctx, &key)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::Slider fields cleanly"
)]
fn render_slider_node<S: LuauHostTarget>(
    props: &NodeProps,
    label: Option<&str>,
    min: f64,
    max: f64,
    step: Option<f64>,
    value: f64,
    unit: Option<&str>,
    ticks: &[SliderTick],
    disabled: bool,
    on_change: Option<&ActionRef>,
    on_commit: Option<&ActionRef>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let lo = if min.is_finite() { min } else { 0.0 };
    let hi = if max.is_finite() && max > lo {
        max
    } else {
        lo + 1.0
    };
    let span = hi - lo;
    let clamped_val = finite_f64_clamped(value, lo, lo, hi);
    let norm = finite_clamped(((clamped_val - lo) / span) as f32, 0.0, 0.0, 1.0);
    let show_header = label.is_some_and(|l| !l.is_empty()) || unit.is_some_and(|u| !u.is_empty());
    let val_label = format_slider_value(clamped_val, unit);
    let track_width = finite_clamped(props.style.width.unwrap_or(220.0), 220.0, 80.0, 2000.0);

    let change_ref = on_change.cloned();
    let commit_ref = on_commit.cloned();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();

    let mut slider_el = panel_slider_styled_with_phase::<S>(
        PanelSliderSpec {
            key: &key,
            label: label.unwrap_or(""),
            value: norm,
            value_label: show_header.then_some(val_label.as_str()),
            track_width,
            ticks: ticks.len(),
        },
        look,
        ctx.panel_style,
        move |_s: &mut S, frac: f32, phase: Phase, _tx: &mut Tx| {
            if disabled {
                return;
            }
            let safe_frac = finite_clamped(frac, 0.0, 0.0, 1.0);
            let raw = lo + f64::from(safe_frac) * span;
            let snapped = snap_slider_value(raw, lo, hi, step);
            let event_val = json!({
                "value": snapped,
                "fraction": safe_frac,
                "phase": match phase {
                    Phase::Down => "down",
                    Phase::Move => "move",
                    Phase::Up => "up",
                },
            });
            if let Some(action) = &change_ref {
                let payload = merge_event_payload(action.payload.as_ref(), event_val.clone());
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
            if phase == Phase::Up
                && let Some(action) = &commit_ref
            {
                let payload = merge_event_payload(action.payload.as_ref(), event_val);
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
        },
    );
    if disabled {
        slider_el = slider_el.opacity(0.5);
    }
    apply_style_and_tooltip::<S>(slider_el, props, ctx, &key)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::Dropdown fields cleanly"
)]
fn render_dropdown_node<S: LuauHostTarget>(
    props: &NodeProps,
    label: Option<&str>,
    selected: Option<&str>,
    options: &[ChoiceOption],
    placeholder: Option<&str>,
    disabled: bool,
    on_change: Option<&ActionRef>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let selected_idx = selected.and_then(|sel| options.iter().position(|o| o.value == sel));
    let current_text = selected_idx
        .and_then(|idx| options.get(idx))
        .map(|o| o.label.as_str())
        .or(placeholder)
        .unwrap_or("Select…");

    let action_ref = on_change.cloned();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();
    let next_option = if options.is_empty() {
        None
    } else {
        let next_idx = selected_idx.map_or(0, |i| (i + 1) % options.len());
        options
            .get(next_idx)
            .map(|o| (o.value.clone(), o.label.clone()))
    };

    let mut trigger = row()
        .key(&key)
        .role("combobox")
        .label(label.unwrap_or(current_text))
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(resolve_panel_radius(
            look.round(6.0),
            ctx.panel_style.corner_radius,
        ))
        .fill(look.fill.muted)
        .hover_fill(look.kit.c.hover)
        .press_fill(look.kit.c.pressed)
        .border(1.0, look.border_base)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(
            text(current_text)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(if selected_idx.is_some() {
                    look.text_base
                } else {
                    look.text_muted
                })
                .truncate(),
        )
        .child(spacer())
        .child(icon_el(IconName::ChevronDown, 14.0, look.text_muted));

    if !disabled && let (Some(action), Some((val, lbl))) = (action_ref, next_option) {
        trigger = trigger.on_press(move |_s: &mut S| {
            let payload = merge_event_payload(
                action.payload.as_ref(),
                json!({ "value": val, "label": lbl }),
            );
            sink.dispatch_action(&ext_id, &action.handler, payload);
        });
    }

    let mut container = col().w_full().gap(4.0);
    if let Some(lbl) = label
        && !lbl.is_empty()
    {
        container = container.child(
            text(lbl)
                .font(scale_text_style(
                    look.kit.ty.small_medium,
                    ctx.panel_style.font_scale,
                ))
                .color(look.text_muted),
        );
    }
    container = container.child(trigger);
    if disabled {
        container = container.opacity(0.5);
    }
    apply_style_and_tooltip::<S>(container, props, ctx, &key)
}

fn render_segmented_node<S: LuauHostTarget>(
    props: &NodeProps,
    selected: Option<&str>,
    options: &[ChoiceOption],
    disabled: bool,
    on_change: Option<&ActionRef>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let selected_idx = selected
        .and_then(|sel| options.iter().position(|o| o.value == sel))
        .unwrap_or(0);
    let seg_opts: Vec<SegmentOption<'_>> = options
        .iter()
        .map(|o| SegmentOption {
            id: o.value.as_str(),
            label: o.label.as_str(),
        })
        .collect();
    let option_values: Vec<(String, bool)> = options
        .iter()
        .map(|o| (o.value.clone(), o.disabled))
        .collect();
    let action_ref = on_change.cloned();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();

    let mut seg = segmented_control_styled::<S>(
        &key,
        &seg_opts,
        selected_idx,
        look,
        ctx.panel_style,
        move |_s: &mut S, idx: usize| {
            if disabled {
                return;
            }
            if let Some((val, item_disabled)) = option_values.get(idx)
                && !item_disabled
                && let Some(action) = &action_ref
            {
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({ "value": val, "index": idx }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
        },
    );
    if disabled {
        seg = seg.opacity(0.5);
    }
    apply_style_and_tooltip::<S>(seg, props, ctx, &key)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::TextField fields cleanly"
)]
fn render_text_field_node<S: LuauHostTarget>(
    props: &NodeProps,
    value: &str,
    placeholder: Option<&str>,
    secret: bool,
    disabled: bool,
    on_change: Option<&ActionRef>,
    on_submit: Option<&ActionRef>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let display = if value.is_empty() {
        placeholder.unwrap_or("").to_owned()
    } else if secret {
        "•".repeat(value.chars().count().min(256))
    } else {
        value.to_owned()
    };
    let is_placeholder = value.is_empty();
    let mut field = row()
        .key(&key)
        .role("textbox")
        .w_full()
        .h(32.0)
        .px(10.0)
        .items_center()
        .radius(resolve_panel_radius(
            look.round(6.0),
            ctx.panel_style.corner_radius,
        ))
        .fill(look.bg_raised)
        .border(1.0, look.border_base)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Text
        })
        .child(
            text(&display)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(if is_placeholder {
                    look.text_muted
                } else {
                    look.text_strong
                })
                .truncate(),
        );

    if !disabled && (on_change.is_some() || on_submit.is_some()) {
        let change_ref = on_change.cloned();
        let submit_ref = on_submit.cloned();
        let current = value.to_owned();
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        field = field.on_key(move |_s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Enter {
                if let Some(action) = &submit_ref {
                    let payload =
                        merge_event_payload(action.payload.as_ref(), json!({ "value": current }));
                    sink.dispatch_action(&ext_id, &action.handler, payload);
                    return true;
                }
            } else if let Some(action) = &change_ref {
                let mut next = current.clone();
                if ev.key == Key::Backspace {
                    next.pop();
                } else if let Key::Text(ch) = &ev.key
                    && !ch.is_empty()
                {
                    next.push_str(ch);
                } else {
                    return false;
                }
                let payload =
                    merge_event_payload(action.payload.as_ref(), json!({ "value": next }));
                sink.dispatch_action(&ext_id, &action.handler, payload);
                return true;
            }
            false
        });
    }

    if disabled {
        field = field.opacity(0.5);
    }
    apply_style_and_tooltip::<S>(field, props, ctx, &key)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::NumberField fields cleanly"
)]
fn render_number_field_node<S: LuauHostTarget>(
    props: &NodeProps,
    label: Option<&str>,
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
    unit: Option<&str>,
    disabled: bool,
    on_change: Option<&ActionRef>,
    on_commit: Option<&ActionRef>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let delta = step.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(1.0);
    let safe_min = min.filter(|v| v.is_finite());
    let safe_max = max.filter(|v| v.is_finite());
    let safe_value = finite_f64_or(value, safe_min.unwrap_or(0.0));
    let clamp_bound = |v: f64| -> f64 {
        let v = safe_min.map_or(v, |lo| v.max(lo));
        safe_max.map_or(v, |hi| v.min(hi))
    };
    let clamped_value = clamp_bound(safe_value);
    let dec_val = clamp_bound(clamped_value - delta);
    let inc_val = clamp_bound(clamped_value + delta);
    let action_ref = on_change.or(on_commit).cloned();
    let sink_dec = Arc::clone(&ctx.action_sink);
    let sink_inc = Arc::clone(&ctx.action_sink);
    let ext_dec = ctx.ext_id.clone();
    let ext_inc = ctx.ext_id.clone();
    let action_dec = action_ref.clone();
    let action_inc = action_ref;

    let display = format_slider_value(clamped_value, unit);
    let mut dec_btn = el()
        .key(format!("{key}-dec"))
        .size(26.0, 26.0)
        .center()
        .radius(look.round(5.0))
        .fill(look.fill.muted)
        .hover_fill(look.kit.c.hover)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(text("−").font(look.kit.ty.ui_compact).color(look.text_base));
    if !disabled && let Some(action) = action_dec {
        dec_btn = dec_btn.on_press(move |_s: &mut S| {
            let payload = merge_event_payload(action.payload.as_ref(), json!({ "value": dec_val }));
            sink_dec.dispatch_action(&ext_dec, &action.handler, payload);
        });
    }

    let mut inc_btn = el()
        .key(format!("{key}-inc"))
        .size(26.0, 26.0)
        .center()
        .radius(look.round(5.0))
        .fill(look.fill.muted)
        .hover_fill(look.kit.c.hover)
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .child(text("+").font(look.kit.ty.ui_compact).color(look.text_base));
    if !disabled && let Some(action) = action_inc {
        inc_btn = inc_btn.on_press(move |_s: &mut S| {
            let payload = merge_event_payload(action.payload.as_ref(), json!({ "value": inc_val }));
            sink_inc.dispatch_action(&ext_inc, &action.handler, payload);
        });
    }

    let mut bar = row().key(&key).w_full().items_center().gap(6.0);
    if let Some(lbl) = label
        && !lbl.is_empty()
    {
        bar = bar
            .child(
                text(lbl)
                    .font(scale_text_style(
                        look.kit.ty.ui_compact,
                        ctx.panel_style.font_scale,
                    ))
                    .color(look.text_base),
            )
            .child(spacer());
    }
    bar = bar
        .child(dec_btn)
        .child(
            text(&display)
                .font(scale_text_style(
                    look.kit.ty.mono,
                    ctx.panel_style.font_scale,
                ))
                .color(look.text_strong),
        )
        .child(inc_btn);
    if disabled {
        bar = bar.opacity(0.5);
    }
    apply_style_and_tooltip::<S>(bar, props, ctx, &key)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::Progress fields cleanly"
)]
fn render_progress_node<S: LuauHostTarget>(
    props: &NodeProps,
    fraction: f32,
    tick: Option<f32>,
    pulsing: bool,
    height: Option<f32>,
    color: Option<&str>,
    track_color: Option<&str>,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let clamped = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let h = finite_clamped(height.or(props.style.height).unwrap_or(6.0), 6.0, 2.0, 32.0);
    let radius = resolve_pill_radius(h * 0.5, ctx.panel_style.corner_radius);
    let fill = color
        .map(|tok| resolve_color(tok, look))
        .unwrap_or(look.accent);
    let track = track_color
        .map(|tok| resolve_color(tok, look))
        .unwrap_or(look.fill.muted);

    let mut fill_row = row().w_full().min_w(0.0).h(h).clip_rounded(radius);
    if clamped > 0.0 {
        let mut fill_bar = el().grow(clamped).min_w(0.0).h(h).radius(radius).fill(fill);
        if pulsing && !ctx.reduce_motion {
            fill_bar = fill_bar.looping(LoopSpec::opacity(1.2, 0.0, 0.45, 1.0));
        }
        fill_row = fill_row.child(fill_bar);
    }
    if clamped < 1.0 {
        fill_row = fill_row.child(el().grow(1.0 - clamped).min_w(0.0).h(h));
    }

    let mut container = el()
        .role("progressbar")
        .range_value(f64::from(clamped), 0.0, 1.0)
        .w_full()
        .min_w(0.0)
        .h(h)
        .radius(radius)
        .fill(track)
        .child(fill_row);

    if let Some(t) = tick.filter(|v| v.is_finite()) {
        let pos = t.clamp(0.0, 1.0);
        let mut tick_overlay = row().absolute(0.0, -2.0).w_full().h(h + 4.0).items_center();
        if pos > 0.0 {
            tick_overlay = tick_overlay.child(el().grow(pos));
        }
        tick_overlay = tick_overlay.child(
            el().w(2.0)
                .h(h + 4.0)
                .radius(resolve_pill_radius(1.0, ctx.panel_style.corner_radius))
                .fill(look.text_strong),
        );
        if pos < 1.0 {
            tick_overlay = tick_overlay.child(el().grow(1.0 - pos));
        }
        container = container.child(tick_overlay);
    }
    apply_props::<S>(container, props, ctx, path)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors ViewNode::MenuRow fields cleanly"
)]
fn render_menu_row_node<S: LuauHostTarget>(
    props: &NodeProps,
    label: &str,
    subtitle: Option<&str>,
    icon: Option<&str>,
    trailing_text: Option<&str>,
    checked: bool,
    has_submenu: bool,
    disabled: bool,
    danger: bool,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let key = make_key(ctx, props.events.key.as_deref(), path);
    let action_ref = props.events.on_press.clone();
    let sink = Arc::clone(&ctx.action_sink);
    let ext_id = ctx.ext_id.clone();

    let trailing_owned = match (trailing_text, has_submenu) {
        (Some(t), true) => Some(format!("{t} ›")),
        (Some(t), false) => Some(t.to_owned()),
        (None, true) => Some("›".to_owned()),
        (None, false) => None,
    };

    if subtitle.is_some() || danger {
        let fg = if disabled {
            look.kit.c.text_faint
        } else if danger {
            look.text_danger
        } else if checked {
            look.text_accent
        } else {
            look.text_base
        };
        let mut item = row()
            .key(&key)
            .role("menuitem")
            .label(label)
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .items_center()
            .radius(resolve_panel_radius(
                look.round(6.0),
                ctx.panel_style.corner_radius,
            ))
            .hover_fill(if danger {
                look.kit.c.danger.bg
            } else {
                look.kit.c.hover
            })
            .press_fill(look.kit.c.pressed)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            });
        if checked {
            item = item.fill(look.fill.highlight);
        }
        if let Some(g) = icon {
            item = item.child(render_inline_glyph(g, 15.0, fg));
        }
        let mut texts = col().grow(1.0).min_w(0.0).gap(1.0).child(
            text(label)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(fg)
                .truncate(),
        );
        if let Some(sub) = subtitle
            && !sub.is_empty()
        {
            texts = texts.child(
                text(sub)
                    .font(scale_text_style(
                        look.kit.ty.small,
                        ctx.panel_style.font_scale,
                    ))
                    .color(look.text_muted)
                    .truncate(),
            );
        }
        item = item.child(texts);
        if let Some(tr) = trailing_owned {
            item = item.child(
                text(&tr)
                    .font(scale_text_style(
                        look.kit.ty.small,
                        ctx.panel_style.font_scale,
                    ))
                    .color(look.text_muted),
            );
        }
        if !disabled && let Some(action) = action_ref {
            item = item.on_press(move |_s: &mut S| {
                sink.dispatch_action(
                    &ext_id,
                    &action.handler,
                    action.payload.clone().unwrap_or(Value::Null),
                );
            });
        }
        return apply_style_and_tooltip::<S>(item, props, ctx, &key);
    }

    let glyph =
        icon.map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
    let row_el = menu_row_styled::<S>(
        MenuRowSpec {
            key: &key,
            label,
            trailing: trailing_owned.as_deref(),
            glyph,
            selected: checked,
            disabled,
        },
        look,
        ctx.panel_style,
        move |_s: &mut S| {
            if !disabled && let Some(action) = &action_ref {
                sink.dispatch_action(
                    &ext_id,
                    &action.handler,
                    action.payload.clone().unwrap_or(Value::Null),
                );
            }
        },
    );
    apply_style_and_tooltip::<S>(row_el, props, ctx, &key)
}

/// Partitioned layer element produced from a [`ViewNode::Canvas`] op list.
#[derive(Debug)]
pub enum CanvasLayer<'a> {
    /// Contiguous slice of vector drawing operations lowered into a single [`rune::Shape`].
    Vector(&'a [CanvasOp]),
    /// Positioned text overlay op.
    Text(&'a CanvasOp),
    /// Positioned RGBA8 pixel buffer op.
    Pixels(&'a CanvasOp),
}

/// Partitions a slice of [`CanvasOp`]s into contiguous vector runs, text ops, and pixel blits
/// preserving painter's order.
#[must_use]
pub fn partition_canvas_layers(ops: &[CanvasOp]) -> Vec<CanvasLayer<'_>> {
    let mut layers = Vec::new();
    let mut run_start: Option<usize> = None;

    for (idx, op) in ops.iter().enumerate() {
        match op {
            CanvasOp::Text { .. } => {
                if let Some(start) = run_start.take() {
                    layers.push(CanvasLayer::Vector(&ops[start..idx]));
                }
                layers.push(CanvasLayer::Text(op));
            }
            CanvasOp::Pixels { .. } => {
                if let Some(start) = run_start.take() {
                    layers.push(CanvasLayer::Vector(&ops[start..idx]));
                }
                layers.push(CanvasLayer::Pixels(op));
            }
            _ => {
                if run_start.is_none() {
                    run_start = Some(idx);
                }
            }
        }
    }
    if let Some(start) = run_start {
        layers.push(CanvasLayer::Vector(&ops[start..]));
    }
    layers
}

/// Builds a [`rune::Shape`] sized to `(width, height)` from a slice of vector [`CanvasOp`]s.
#[must_use]
pub fn build_canvas_shape(width: f32, height: f32, ops: &[CanvasOp], look: &KylverLook) -> Shape {
    let w = if width.is_finite() {
        width.max(1.0)
    } else {
        1.0
    };
    let h = if height.is_finite() {
        height.max(1.0)
    } else {
        1.0
    };
    let mut shape = Shape::new().view_box(w, h);
    for op in ops {
        match op {
            CanvasOp::Rect {
                x,
                y,
                width: rw,
                height: rh,
                fill,
                stroke,
                stroke_width,
                radius,
            } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !rw.is_finite()
                    || !rh.is_finite()
                    || *rw <= 0.0
                    || *rh <= 0.0
                {
                    continue;
                }
                let r = finite_non_neg(radius.unwrap_or(0.0), 0.0);
                if let Some(fill_tok) = fill {
                    let c = resolve_color(fill_tok, look);
                    shape = if r > 0.0 {
                        shape.rounded_rect([*x, *y, *rw, *rh], r, c)
                    } else {
                        shape.rect([*x, *y, *rw, *rh], c)
                    };
                }
                if let Some(stroke_tok) = stroke {
                    let c = resolve_color(stroke_tok, look);
                    let sw = finite_clamped(stroke_width.unwrap_or(1.0), 1.0, 0.5, 64.0);
                    let pts = vec![
                        [*x, *y],
                        [*x + *rw, *y],
                        [*x + *rw, *y + *rh],
                        [*x, *y + *rh],
                    ];
                    shape = shape.stroke_with(pts, true, sw, LineCap::Butt, c);
                }
            }
            CanvasOp::Circle {
                cx,
                cy,
                radius,
                fill,
                stroke,
                stroke_width,
            } => {
                let pts = sample_arc_points(*cx, *cy, *radius, 0.0, TAU);
                if pts.len() < 3 {
                    continue;
                }
                if let Some(fill_tok) = fill {
                    shape = shape.fill(pts.clone(), resolve_color(fill_tok, look));
                }
                if let Some(stroke_tok) = stroke {
                    let sw = finite_clamped(stroke_width.unwrap_or(1.0), 1.0, 0.5, 64.0);
                    shape = shape.stroke_with(
                        pts,
                        true,
                        sw,
                        LineCap::Round,
                        resolve_color(stroke_tok, look),
                    );
                }
            }
            CanvasOp::Arc {
                cx,
                cy,
                radius,
                start_angle,
                end_angle,
                fill,
                stroke,
                stroke_width,
            } => {
                let pts = sample_arc_points(*cx, *cy, *radius, *start_angle, *end_angle);
                if pts.len() < 2 {
                    continue;
                }
                if let Some(fill_tok) = fill {
                    let mut wedge = Vec::with_capacity(pts.len() + 1);
                    wedge.push([*cx, *cy]);
                    wedge.extend_from_slice(&pts);
                    shape = shape.fill(wedge, resolve_color(fill_tok, look));
                }
                if let Some(stroke_tok) = stroke {
                    let sw = finite_clamped(stroke_width.unwrap_or(1.0), 1.0, 0.5, 64.0);
                    shape = shape.stroke_with(
                        pts,
                        false,
                        sw,
                        LineCap::Round,
                        resolve_color(stroke_tok, look),
                    );
                }
            }
            CanvasOp::Line {
                x1,
                y1,
                x2,
                y2,
                stroke,
                stroke_width,
            } => {
                if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
                    continue;
                }
                let sw = finite_clamped(stroke_width.unwrap_or(1.5), 1.5, 0.5, 64.0);
                shape = shape.line(
                    [*x1, *y1],
                    [*x2, *y2],
                    sw,
                    LineCap::Round,
                    resolve_color(stroke, look),
                );
            }
            CanvasOp::Polyline {
                points,
                stroke,
                stroke_width,
                closed,
            } => {
                let pts = canvas_points_to_arr(points);
                if pts.len() >= 2 {
                    let sw = finite_clamped(stroke_width.unwrap_or(1.5), 1.5, 0.5, 64.0);
                    shape = shape.stroke_with(
                        pts,
                        *closed,
                        sw,
                        LineCap::Round,
                        resolve_color(stroke, look),
                    );
                }
            }
            CanvasOp::Polygon {
                points,
                fill,
                stroke,
                stroke_width,
            } => {
                let pts = canvas_points_to_arr(points);
                if pts.len() >= 3 {
                    if let Some(fill_tok) = fill {
                        shape = shape.fill(pts.clone(), resolve_color(fill_tok, look));
                    }
                    if let Some(stroke_tok) = stroke {
                        let sw = finite_clamped(stroke_width.unwrap_or(1.5), 1.5, 0.5, 64.0);
                        shape = shape.stroke_with(
                            pts,
                            true,
                            sw,
                            LineCap::Round,
                            resolve_color(stroke_tok, look),
                        );
                    }
                }
            }
            CanvasOp::Text { .. } | CanvasOp::Pixels { .. } => {}
        }
    }
    shape
}

fn sample_arc_points(cx: f32, cy: f32, r: f32, start: f32, end: f32) -> Vec<[f32; 2]> {
    if !cx.is_finite()
        || !cy.is_finite()
        || !r.is_finite()
        || r <= 0.0
        || !start.is_finite()
        || !end.is_finite()
    {
        return Vec::new();
    }
    let sweep = end - start;
    let segments = ((sweep.abs() / std::f32::consts::FRAC_PI_4).ceil() as usize).clamp(4, 64);
    let mut pts = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let angle = start + sweep * t;
        pts.push([cx + r * angle.cos(), cy + r * angle.sin()]);
    }
    pts
}

fn canvas_points_to_arr(points: &[CanvasPoint]) -> Vec<[f32; 2]> {
    points
        .iter()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .map(|p| [p.x, p.y])
        .collect()
}

fn render_canvas_node<S: LuauHostTarget>(
    props: &NodeProps,
    width: f32,
    height: f32,
    ops: &[CanvasOp],
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let look = ctx.look;
    let w = finite_clamped(width, 1.0, 1.0, 4096.0);
    let h = finite_clamped(height, 1.0, 1.0, 4096.0);
    let mut root = el().size(w, h).clip_rounded(0.0);

    for layer in partition_canvas_layers(ops) {
        match layer {
            CanvasLayer::Vector(vec_ops) => {
                let shape = build_canvas_shape(w, h, vec_ops, look);
                root = root.child(canvas(shape).absolute(0.0, 0.0).size(w, h));
            }
            CanvasLayer::Text(CanvasOp::Text {
                x,
                y,
                text: content,
                color,
                font_size,
                font_family,
                align: _,
            }) => {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                let fg = color
                    .as_deref()
                    .map_or(look.text_base, |tok| resolve_color(tok, look));
                let size = finite_clamped(font_size.unwrap_or(12.0), 12.0, 6.0, 128.0);
                let mut style = TextStyle::new(size, 400.0);
                if let Some(fam) = font_family.as_deref() {
                    style = style.family(resolve_rune_family(Some(fam), look));
                }
                root = root.child(
                    el().absolute(*x, *y)
                        .child(text(content).font(style).color(fg)),
                );
            }
            CanvasLayer::Pixels(CanvasOp::Pixels {
                x,
                y,
                width: pw,
                height: ph,
                draw_width,
                draw_height,
                rgba,
            }) => {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                let expected = (*pw as usize)
                    .saturating_mul(*ph as usize)
                    .saturating_mul(4);
                if *pw > 0 && *ph > 0 && rgba.len() == expected {
                    let pixels = Pixels::new();
                    pixels.set(*pw, *ph, rgba.clone());
                    let dw =
                        finite_clamped(draw_width.unwrap_or(*pw as f32), *pw as f32, 1.0, 4096.0);
                    let dh =
                        finite_clamped(draw_height.unwrap_or(*ph as f32), *ph as f32, 1.0, 4096.0);
                    root = root.child(
                        el().absolute(*x, *y)
                            .size(dw, dh)
                            .pixels_fit(&pixels, SurfaceFit::Fill),
                    );
                }
            }
            _ => {}
        }
    }

    apply_props::<S>(root, props, ctx, path)
}

fn apply_props<S: LuauHostTarget>(
    mut node_el: El,
    props: &NodeProps,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let key = make_key(ctx, props.events.key.as_deref(), path);
    node_el = node_el.key(&key);
    node_el = apply_style_only(node_el, &props.style, ctx);
    node_el = apply_events::<S>(node_el, &props.events, ctx, &key);
    node_el
}

fn apply_style_and_tooltip<S: LuauHostTarget>(
    mut node_el: El,
    props: &NodeProps,
    ctx: &RenderViewCtx<'_>,
    node_owner_key: &str,
) -> El {
    node_el = apply_style_only(node_el, &props.style, ctx);
    attach_hover_and_tooltip::<S>(node_el, &props.events, ctx, node_owner_key)
}

fn apply_style_only(mut node_el: El, style: &NodeStyle, ctx: &RenderViewCtx<'_>) -> El {
    let look = ctx.look;

    if let Some(w) = style.width.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.w(w);
    }
    if let Some(h) = style.height.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.h(h);
    }
    if let Some(v) = style.min_width.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.min_w(v);
    }
    if let Some(v) = style.max_width.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.max_w(v);
    }
    if let Some(v) = style.min_height.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.min_h(v);
    }
    if let Some(v) = style.max_height.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.max_h(v);
    }
    if let Some(f) = style.flex.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.grow(f);
    }
    if let Some(EdgeInsets {
        top,
        right,
        bottom,
        left,
    }) = style.padding
    {
        node_el = node_el
            .pt(finite_non_neg(top, 0.0))
            .pr(finite_non_neg(right, 0.0))
            .pb(finite_non_neg(bottom, 0.0))
            .pl(finite_non_neg(left, 0.0));
    }
    if let Some(EdgeInsets {
        top,
        right,
        bottom,
        left,
    }) = style.margin
    {
        node_el = node_el
            .mt(finite_or(top, 0.0))
            .mr(finite_or(right, 0.0))
            .mb(finite_or(bottom, 0.0))
            .ml(finite_or(left, 0.0));
    }
    if let Some(gap) = style.gap.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.gap(gap);
    }
    if let Some(align) = style.align {
        node_el = match align {
            Align::Start => node_el.items_start(),
            Align::Center => node_el.items_center(),
            Align::End => node_el.items_end(),
            Align::Stretch => node_el.items_stretch(),
        };
    }
    if let Some(justify) = style.justify {
        node_el = match justify {
            Justify::Start => node_el.justify_start(),
            Justify::Center => node_el.justify_center(),
            Justify::End => node_el.justify_end(),
            Justify::SpaceBetween => node_el.justify_between(),
            Justify::SpaceAround => node_el.justify_around(),
            Justify::SpaceEvenly => node_el.justify_evenly(),
        };
    }
    let effective_r =
        resolve_panel_radius(style.radius.unwrap_or(0.0), ctx.panel_style.corner_radius);
    if let Some(r) = style.radius.filter(|v| v.is_finite() && *v >= 0.0) {
        node_el = node_el.radius(resolve_panel_radius(r, ctx.panel_style.corner_radius));
    }
    if style.clip {
        node_el = node_el.clip_rounded(effective_r);
    }
    if let Some(op) = style.opacity.filter(|v| v.is_finite()) {
        node_el = node_el.opacity(op.clamp(0.0, 1.0));
    }
    if let Some(bg) = style.bg.as_deref() {
        node_el = node_el.fill(resolve_color(bg, look));
    }
    if let Some(grad) = style.gradient.as_ref() {
        node_el = apply_gradient(node_el, grad, look);
    }
    if let Some(bc) = style.border_color.as_deref() {
        let bw = finite_clamped(style.border_width.unwrap_or(1.0), 1.0, 0.5, 64.0);
        node_el = node_el.border(bw, resolve_color(bc, look));
    }
    if let Some(hbg) = style.hover_bg.as_deref() {
        node_el = node_el.hover_fill(resolve_color(hbg, look));
    }
    if let Some(hbc) = style.hover_border.as_deref() {
        node_el = node_el.hover_border(resolve_color(hbc, look));
    }
    if let Some(z) = style.z_index {
        let clamped = z.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        node_el = node_el.paint_order(clamped);
    }
    if style.translate_x.is_some() || style.translate_y.is_some() {
        node_el = node_el.offset(
            finite_or(style.translate_x.unwrap_or(0.0), 0.0),
            finite_or(style.translate_y.unwrap_or(0.0), 0.0),
        );
    }
    if let Some(sc) = style.scale.filter(|v| v.is_finite() && *v > 0.0) {
        node_el = node_el.scale(sc);
    }
    if let Some(deg) = style.rotate_deg.filter(|v| v.is_finite()) {
        node_el = node_el.rotate(deg.to_radians());
    }
    if let Some([ox, oy]) = style.origin {
        node_el = node_el.origin(finite_or(ox, 0.5), finite_or(oy, 0.5));
    }
    if let Some(ps) = style.press_scale.filter(|v| v.is_finite() && *v > 0.0) {
        node_el = node_el.press_scale(ps);
    }
    if look.transparency.enabled
        && look.transparency.frosted_glass
        && let Some(blur) = style.backdrop_blur.filter(|v| v.is_finite() && *v > 0.0)
    {
        node_el = node_el.backdrop_blur(blur);
    }
    if let Some(shadows) = style.shadow.as_ref() {
        for s in shadows {
            node_el = node_el.box_shadow(Shadow {
                x: finite_or(s.x, 0.0),
                y: finite_or(s.y, 0.0),
                blur: finite_non_neg(s.blur, 0.0),
                spread: finite_or(s.spread, 0.0),
                color: resolve_color(&s.color, look),
                inset: s.inset,
            });
        }
    }
    if let Some(role) = style.surface_effects
        && matches!(role, SurfaceEffectsRole::Panel | SurfaceEffectsRole::Card)
    {
        if let Some(dec) = look.active_panel_decoration() {
            if look.effects.panel_border
                && let Some(border) = dec.border
            {
                node_el = border.apply_to(node_el);
            }
            node_el = dec.apply_effects_to(node_el);
        } else {
            node_el = look.effects.apply_to(node_el);
        }
    }
    if !ctx.reduce_motion {
        if let Some(spring) = style.motion.as_ref() {
            node_el = node_el.motion(resolve_spring_spec(spring, false));
        }
        if let Some(tr) = style.transition.as_ref() {
            node_el = apply_transition(node_el, tr);
        }
        if let Some(lo) = style.loop_opacity {
            let period = finite_clamped(lo.period, 1.0, 0.1, 3600.0);
            node_el = node_el.looping(LoopSpec::opacity(
                f64::from(period),
                0.0,
                finite_clamped(lo.low, 0.4, 0.0, 1.0),
                finite_clamped(lo.high, 1.0, 0.0, 1.0),
            ));
        }
        if let Some(lr) = style.loop_rotate {
            let period = finite_clamped(lr.period, 1.0, 0.1, 3600.0);
            node_el = node_el.looping(LoopSpec::rotation(f64::from(period)));
        }
        if let Some(seq) = style.effect_sequence {
            node_el = apply_effect_sequence(node_el, seq);
        }
    }
    node_el
}

fn apply_gradient(node_el: El, spec: &LinearGradientSpec, look: &KylverLook) -> El {
    let stops: Vec<(f32, Color)> = spec
        .stops
        .iter()
        .map(|s| {
            (
                finite_clamped(s.pos, 0.0, 0.0, 1.0),
                resolve_color(&s.color, look),
            )
        })
        .collect();
    if stops.len() < 2 {
        return node_el;
    }
    node_el.linear_gradient(finite_or(spec.angle_deg, 0.0).to_radians(), &stops)
}

fn apply_transition(node_el: El, spec: &TransitionSpec) -> El {
    let mut eff = Effect::IDENTITY;
    if let Some(op) = spec.opacity.filter(|v| v.is_finite()) {
        eff.opacity = op.clamp(0.0, 1.0);
    }
    if let Some(sc) = spec.scale.filter(|v| v.is_finite()) {
        eff.scale = sc.clamp(0.01, 10.0);
    }
    if spec.offset_x.is_some() || spec.offset_y.is_some() {
        eff.offset = Vec2::new(
            finite_or(spec.offset_x.unwrap_or(0.0), 0.0),
            finite_or(spec.offset_y.unwrap_or(0.0), 0.0),
        );
    }
    if let Some(blur) = spec.blur.filter(|v| v.is_finite()) {
        eff.blur = blur.max(0.0);
    }
    let enter = spec
        .enter_spring
        .as_ref()
        .map(|s| resolve_spring_spec(s, false))
        .unwrap_or_else(|| Spring::new(0.3, 0.0));
    let exit = spec
        .exit_spring
        .as_ref()
        .map(|s| resolve_spring_spec(s, false))
        .unwrap_or_else(|| Spring::new(0.24, 0.0));
    let tr = Transition {
        insertion: eff,
        removal: eff,
        pop_layout: true,
        springs: SpringPair::new(enter, exit),
    };
    node_el.transition(tr)
}

const SHAKE_BEATS: [Beat; 4] = [
    Beat::new(0.0).translate(-6.0, 0.0),
    Beat::new(0.05).translate(6.0, 0.0).easing(Easing::LINEAR),
    Beat::new(0.10).translate(-3.6, 0.0).easing(Easing::LINEAR),
    Beat::new(0.15).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const JITTER_BEATS: [Beat; 3] = [
    Beat::new(0.0).translate(-2.4, -1.8),
    Beat::new(0.04).translate(2.4, 1.8).easing(Easing::LINEAR),
    Beat::new(0.08).translate(0.0, 0.0).easing(Easing::EASE_OUT),
];

const POPUP_BEATS: [Beat; 2] = [
    Beat::new(0.0).scale(1.06),
    Beat::new(0.12).scale(1.0).easing(Easing::EASE_OUT),
];

fn apply_effect_sequence(node_el: El, spec: EffectSequenceSpec) -> El {
    let seq = match spec.preset {
        EffectSequencePreset::None => return node_el,
        EffectSequencePreset::Shake => Sequence::new(&SHAKE_BEATS),
        EffectSequencePreset::Jitter => Sequence::new(&JITTER_BEATS),
        EffectSequencePreset::PopUp => Sequence::new(&POPUP_BEATS),
    };
    node_el.sequence(seq)
}

fn apply_events<S: LuauHostTarget>(
    mut node_el: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
    node_owner_key: &str,
) -> El {
    if events.hit_region {
        node_el = node_el.hit();
    }
    let has_pointer_action = events.on_press.is_some()
        || events.on_secondary_press.is_some()
        || events.on_middle_press.is_some()
        || events.on_double_press.is_some();
    if has_pointer_action {
        node_el = node_el.cursor(Cursor::Pointer);
    }

    if let Some(action) = events.on_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_press(move |_s: &mut S| {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        });
    }

    if let Some(action) = events.on_secondary_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el =
            node_el.on_secondary_press(move |_s: &mut S, press: PointerPress, _tx: &mut Tx| {
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({ "x": press.x, "y": press.y }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            });
    }

    if let Some(action) = events.on_middle_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_middle_press(move |_s: &mut S, _tx: &mut Tx| {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        });
    }

    if let Some(action) = events.on_double_press.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_double_press(move |_s: &mut S| {
            sink.dispatch_action(
                &ext_id,
                &action.handler,
                action.payload.clone().unwrap_or(Value::Null),
            );
        });
    }

    if let Some(action) = events.on_wheel.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        let acc = Arc::new(Mutex::new(WheelAccumulator::default()));
        node_el = node_el.on_wheel(move |_s: &mut S, ev: WheelEvent, _tx: &mut Tx| -> bool {
            let dx = finite_or(ev.dx, 0.0);
            let dy = finite_or(ev.dy, 0.0);
            let (sx, sy) = acc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .accumulate(dx, dy);
            if sx != 0 || sy != 0 {
                let direction = if sy > 0 {
                    "up"
                } else if sy < 0 {
                    "down"
                } else if sx > 0 {
                    "right"
                } else {
                    "left"
                };
                let payload = merge_event_payload(
                    action.payload.as_ref(),
                    json!({
                        "dx": dx,
                        "dy": dy,
                        "delta_x": dx,
                        "delta_y": dy,
                        "steps_x": sx,
                        "steps_y": sy,
                        "step_x": sx,
                        "step_y": sy,
                        "direction": direction,
                    }),
                );
                sink.dispatch_action(&ext_id, &action.handler, payload);
            }
            true
        });
    }

    node_el = attach_hover_and_tooltip::<S>(node_el, events, ctx, node_owner_key);

    if let Some(action) = events.on_drag.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_drag(move |_s: &mut S, drag: &mut Drag, _tx: &mut Tx| {
            let phase = match drag.phase {
                Phase::Down => "down",
                Phase::Move => "move",
                Phase::Up => "up",
            };
            let payload = merge_event_payload(
                action.payload.as_ref(),
                json!({
                    "x": finite_or(drag.x, 0.0),
                    "y": finite_or(drag.y, 0.0),
                    "w": finite_or(drag.w, 0.0),
                    "h": finite_or(drag.h, 0.0),
                    "dx": finite_or(drag.dx, 0.0),
                    "dy": finite_or(drag.dy, 0.0),
                    "phase": phase,
                    "cancelled": drag.cancelled(),
                }),
            );
            sink.dispatch_action(&ext_id, &action.handler, payload);
        });
    }

    if let Some(action) = events.on_key.clone() {
        let sink = Arc::clone(&ctx.action_sink);
        let ext_id = ctx.ext_id.clone();
        node_el = node_el.on_key(move |_s: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            let payload = merge_event_payload(action.payload.as_ref(), key_event_to_json(ev));
            sink.dispatch_action(&ext_id, &action.handler, payload);
            true
        });
    }

    node_el
}

fn attach_hover_and_tooltip<S: LuauHostTarget>(
    mut node_el: El,
    events: &ActionBinding,
    ctx: &RenderViewCtx<'_>,
    node_owner_key: &str,
) -> El {
    let tooltip = events
        .tooltip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let hover_action = events.on_hover_change.clone();

    if tooltip.is_none() && hover_action.is_none() {
        return node_el;
    }

    let transform = ctx.anchor_transform();
    let cache_key = transform.cache_key(node_owner_key);
    let active_cache = tooltip.as_ref().map(|_| {
        ctx.tooltip_anchors
            .clone()
            .unwrap_or_else(fallback_tooltip_anchors)
    });
    let anchor_cell: Option<Arc<Mutex<Option<LogicalRect>>>> = if let Some(cache) = &active_cache {
        let initial_local = cache.get_and_touch(&cache_key);
        let cell = Arc::new(Mutex::new(initial_local));
        let cell_for_layout = Arc::clone(&cell);
        let cache_for_layout = Arc::clone(cache);
        let cache_key_for_layout = cache_key.clone();
        node_el = node_el.on_layout(move |_s: &mut S, rect: [f32; 4]| {
            if let Some(local) = sanitize_local_rect(rect) {
                *cell_for_layout
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(local);
                cache_for_layout.insert(cache_key_for_layout.clone(), local);
            }
        });
        Some(cell)
    } else {
        None
    };

    let owner_key = node_owner_key.to_owned();
    let monitor_name = transform.monitor_name.clone();
    let monitor_global_id = transform.monitor_global_id;
    let is_panel = transform.is_panel;
    let transform_for_hover = transform;
    let cache_for_hover = active_cache;
    let sink = hover_action.as_ref().map(|_| Arc::clone(&ctx.action_sink));
    let ext_id = ctx.ext_id.clone();

    node_el.on_hover_change(move |s: &mut S, hovered: bool, _tx: &mut Tx| {
        if let Some(tip) = &tooltip {
            if hovered {
                let local_rect = anchor_cell
                    .as_ref()
                    .and_then(|cell| {
                        *cell
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                    })
                    .or_else(|| {
                        cache_for_hover
                            .as_ref()
                            .and_then(|cache| cache.get(&cache_key))
                    });
                let captured_rect =
                    local_rect.map(|local| transform_for_hover.translate_local_logical_rect(local));
                s.emit_shell_action(ShellAction::ShowTooltip {
                    owner: owner_key.clone(),
                    text: tip.clone(),
                    anchor_rect: captured_rect,
                    monitor_name: monitor_name.clone(),
                    monitor_global_id,
                    is_panel,
                });
            } else {
                s.emit_shell_action(ShellAction::HideTooltip {
                    owner: Some(owner_key.clone()),
                });
            }
        }
        if let (Some(action), Some(action_sink)) = (&hover_action, &sink) {
            let payload =
                merge_event_payload(action.payload.as_ref(), json!({ "hovered": hovered }));
            action_sink.dispatch_action(&ext_id, &action.handler, payload);
        }
    })
}

fn build_styled_text(
    content: &str,
    style: &NodeStyle,
    align: TextAlign,
    look: &KylverLook,
    font_scale: f32,
) -> El {
    let base_size = style
        .font_size
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(12.0)
        * font_scale;
    let family = resolve_rune_family(style.font_family.as_deref(), look);
    let weight = style.font_weight.map_or(400.0, map_font_weight);
    let mut ts = TextStyle::new(base_size.clamp(6.0, 200.0), weight).family(family);
    if style.italic {
        ts.italic = true;
    }
    let color = style
        .color
        .as_deref()
        .map_or(look.text_base, |tok| resolve_color(tok, look));

    let mut t = text(content).font(ts).color(color);
    if style.ellipsize {
        t = t.truncate();
    } else if style.wrap {
        t = t.wrap();
    }
    match align {
        TextAlign::Left => t,
        TextAlign::Center => t.center(),
        TextAlign::Right => t.items_end(),
    }
}

fn render_icon_source(
    source: &IconSource,
    size: f32,
    font_family: Option<&str>,
    color: Color,
    look: &KylverLook,
) -> El {
    match source {
        IconSource::Named(name) => {
            if let Some(icon_name) = resolve_named_icon(name) {
                icon_el(icon_name, size, color)
            } else {
                icon_el(IconName::Info, size, color)
            }
        }
        IconSource::Svg(svg_or_name) => {
            if let Some(icon_name) = resolve_named_icon(svg_or_name) {
                icon_el(icon_name, size, color)
            } else {
                icon_el(IconName::Info, size, color)
            }
        }
        IconSource::Glyph(glyph) => {
            if let Some(icon_name) = resolve_named_icon(glyph) {
                icon_el(icon_name, size, color)
            } else {
                let family = font_family.map_or_else(
                    || Family::Named(active_nerd_font_family()),
                    |f| resolve_rune_family(Some(f), look),
                );
                text(glyph)
                    .font(TextStyle::new(size, 400.0).family(family))
                    .color(color)
            }
        }
    }
}

fn render_inline_glyph(raw: &str, size: f32, color: Color) -> El {
    if let Some(name) = resolve_named_icon(raw) {
        icon_el(name, size, color)
    } else {
        text(raw)
            .font(TextStyle::new(size, 400.0).family(Family::Named(active_nerd_font_family())))
            .color(color)
    }
}

const fn map_font_weight(weight: FontWeight) -> f32 {
    match weight {
        FontWeight::Thin => 100.0,
        FontWeight::Light => 300.0,
        FontWeight::Normal => 400.0,
        FontWeight::Medium => 500.0,
        FontWeight::SemiBold => 600.0,
        FontWeight::Bold => 700.0,
        FontWeight::ExtraBold => 800.0,
    }
}

fn node_props(node: &ViewNode) -> &NodeProps {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    }
}

fn make_key(ctx: &RenderViewCtx<'_>, explicit: Option<&str>, path: &str) -> String {
    match explicit.filter(|k| !k.trim().is_empty()) {
        Some(k) => format!("{}:{k}", ctx.key_prefix),
        None => format!("{}:{path}", ctx.key_prefix),
    }
}

fn format_slider_value(value: f64, unit: Option<&str>) -> String {
    let num = if (value - value.round()).abs() < 0.005 {
        format!("{}", value.round() as i64)
    } else {
        format!("{value:.1}")
    };
    match unit {
        Some(u) if !u.is_empty() => format!("{num}{u}"),
        _ => num,
    }
}

/// Resolves a semantic color token (e.g. `"accent"`, `"bar.bg"`, `"text.muted"`) or `#rrggbb[aa]`
/// hex string into a linear-light [`rune::Color`].
#[must_use]
pub fn resolve_color(token: &str, look: &KylverLook) -> Color {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return look.text_base;
    }
    if trimmed.starts_with('#')
        && let Some(parsed) = parse_hex_color(trimmed)
    {
        return parsed;
    }

    let c = &look.kit.c;
    match trimmed.to_ascii_lowercase().as_str() {
        "transparent" | "none" => Color::TRANSPARENT,
        "white" => Color::WHITE,
        "black" => Color::BLACK,
        "bg" | "bg.base" | "surface.base" => c.bg_base,
        "surface.opaque" => look.transparency.opaque(look.bg_base),
        "surface.deep" | "bg.deep" => Color {
            r: (look.bg_base.r * 0.72).clamp(0.0, 1.0),
            g: (look.bg_base.g * 0.72).clamp(0.0, 1.0),
            b: (look.bg_base.b * 0.72).clamp(0.0, 1.0),
            a: c.bg_base.a,
        },
        "bg.raised" | "surface.raised" => c.surface_raised,
        "bar.bg" | "surface.bar" => look.bg_bar,
        "bar.fg" | "popup.fg" => look.text_strong,
        "bg.elevated" | "surface.elevated" | "card.bg" => c.layer_02,
        "popup.bg" | "panel.bg" | "surface.overlay" | "overlay.bg" => {
            look.transparency.panel_fill(look.bg_overlay)
        }
        "scrim" | "surface.scrim" => look.bg_scrim,
        "muted.bg" | "fill.muted" => look.fill.muted,
        "highlight" | "fill.highlight" => look.fill.highlight,
        "hover" | "bg.hover" => c.hover,
        "pressed" | "bg.pressed" => c.pressed,
        "accent" | "surface.accent" | "bg.accent" => look.accent,
        "accent.bg" | "accent.subtle" | "accent.muted" => look.kit.alpha(look.accent, 0.16),
        "accent.fg" | "text.accent" => look.text_accent,
        "border" | "border.base" | "popup.border" => look.border_base,
        "border.subtle" | "border.muted" => look.border_subtle,
        "border.strong" => c.border_strong,
        "border.accent" => look.border_accent,
        "border.danger" => look.border_danger,
        "text" | "text.base" | "fg" | "foreground" => look.text_base,
        "text.strong" | "text.primary" => look.text_strong,
        "text.muted" | "text.secondary" | "muted" => look.text_muted,
        "text.weak" | "text.subtle" => c.text_weak,
        "text.faint" | "text.disabled" => c.text_faint,
        "text.inverse" => c.text_inverse,
        "danger" | "error" | "text.danger" | "status.danger" | "red" => look.text_danger,
        "danger.bg" | "status.danger.bg" => look.kit.alpha(look.text_danger, 0.18),
        "warning" | "warn" | "text.warning" | "status.warning" | "urgent" | "yellow" => {
            look.text_warning
        }
        "warning.bg" | "status.warning.bg" | "urgent.bg" => look.kit.alpha(look.text_warning, 0.18),
        "success" | "ok" | "text.success" | "status.success" | "green" => look.text_success,
        "success.bg" | "status.success.bg" => look.kit.alpha(look.text_success, 0.18),
        _ => look.text_base,
    }
}

/// Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa` hex strings into a [`rune::Color`].
#[must_use]
pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.is_ascii() {
        return None;
    }
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            (r, g, b, 255)
        }
        4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
            (r, g, b, a)
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            (r, g, b, 255)
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            (r, g, b, a)
        }
        _ => return None,
    };
    Some(Color {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    })
}

/// Resolves a named icon string (canonical [`IconName`] IDs plus common Lucide/shell aliases) to
/// a bundled [`IconName`].
#[must_use]
pub fn resolve_named_icon(name: &str) -> Option<IconName> {
    if let Some(exact) = IconName::from_id(name) {
        return Some(exact);
    }
    let normalized = name.trim().to_ascii_lowercase().replace('_', "-");
    match normalized.as_str() {
        "audio" | "speaker" | "volume" | "volume-2" | "volume-high" => Some(IconName::Volume),
        "volume-1" => Some(IconName::VolumeLow),
        "volume-x" | "mute" | "muted" => Some(IconName::VolumeMute),
        "mic" | "microphone" => Some(IconName::Mic),
        "mic-off" => Some(IconName::MicOff),
        "network" => Some(IconName::Network),
        "wifi" => Some(IconName::Wifi),
        "wifi-off" | "offline" => Some(IconName::WifiOff),
        "ethernet" | "wired" => Some(IconName::Ethernet),
        "bluetooth" => Some(IconName::Bluetooth),
        "bluetooth-off" => Some(IconName::BluetoothOff),
        "battery" | "battery-full" => Some(IconName::Battery),
        "battery-low" => Some(IconName::BatteryLow),
        "battery-charging" => Some(IconName::BatteryCharging),
        "notifications" | "notification" => Some(IconName::Bell),
        "dnd" | "do-not-disturb" => Some(IconName::BellOff),
        "close" | "x" | "dismiss" => Some(IconName::Close),
        "check" | "done" => Some(IconName::Check),
        "plus" | "add" => Some(IconName::Plus),
        "trash" | "delete" => Some(IconName::Trash),
        "play" => Some(IconName::Play),
        "pause" => Some(IconName::Pause),
        "next" | "skip-forward" => Some(IconName::SkipForward),
        "previous" | "prev" | "skip-back" => Some(IconName::SkipBack),
        "power" | "shutdown" => Some(IconName::Power),
        "lock" => Some(IconName::Lock),
        "clipboard" => Some(IconName::Clipboard),
        "copy" => Some(IconName::Copy),
        "moon" | "dark" => Some(IconName::Moon),
        "refresh" | "reload" => Some(IconName::Refresh),
        "alert-triangle" | "warn" => Some(IconName::Warning),
        _ => None,
    }
}

/// Upper bound on distinct custom font-family names interned by [`resolve_font_family`].
const MAX_INTERNED_FONT_FAMILIES: usize = 128;

fn intern_font_family(name: &str, fallback: &'static str) -> &'static str {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return fallback;
    }
    if trimmed.eq_ignore_ascii_case(kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY) {
        return kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY;
    }
    if trimmed.eq_ignore_ascii_case(kylver_kit::fonts::DEFAULT_MONO_FONT_FAMILY) {
        return kylver_kit::fonts::DEFAULT_MONO_FONT_FAMILY;
    }
    let nerd = active_nerd_font_family();
    if trimmed.eq_ignore_ascii_case(nerd) {
        return nerd;
    }
    static CACHE: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&interned) = guard.get(trimmed) {
        return interned;
    }
    if guard.len() >= MAX_INTERNED_FONT_FAMILIES {
        return fallback;
    }
    let leaked: &'static str = Box::leak(trimmed.to_owned().into_boxed_str());
    guard.insert(trimmed.to_owned(), leaked);
    leaked
}

/// Resolves an optional font family hint (`"mono"`, `"sans"`, `"nerd"`, or explicit family name)
/// into a static family string suitable for [`rune::Family::Named`], inheriting the user's
/// configured [`kylver_kit::look::Families`] from `look`.
#[must_use]
pub fn resolve_font_family(hint: Option<&str>, look: &KylverLook) -> &'static str {
    let trimmed = hint.map(str::trim).filter(|s| !s.is_empty());
    match trimmed.map(str::to_ascii_lowercase).as_deref() {
        None | Some("sans" | "sans-serif" | "ui" | "default" | "body") => intern_font_family(
            &look.families.sans,
            kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY,
        ),
        Some("mono" | "monospace" | "code") => intern_font_family(
            &look.families.mono,
            kylver_kit::fonts::DEFAULT_MONO_FONT_FAMILY,
        ),
        Some("nerd" | "icon" | "icons") => active_nerd_font_family(),
        Some(_) => {
            let explicit = trimmed.unwrap_or_default();
            let fallback = intern_font_family(
                &look.families.sans,
                kylver_kit::fonts::DEFAULT_UI_FONT_FAMILY,
            );
            intern_font_family(explicit, fallback)
        }
    }
}

/// Resolves an optional font family hint into a [`rune::Family`], using [`Family::Sans`] and
/// [`Family::Mono`] for semantic UI/mono text so Rune's runtime family stacks (configured from
/// `look.families` plus Nerd Font PUA fallback) apply and live-update seamlessly.
#[must_use]
fn resolve_rune_family(hint: Option<&str>, look: &KylverLook) -> Family {
    let trimmed = hint.map(str::trim).filter(|s| !s.is_empty());
    match trimmed.map(str::to_ascii_lowercase).as_deref() {
        None | Some("sans" | "sans-serif" | "ui" | "default" | "body") => Family::Sans,
        Some("mono" | "monospace" | "code") => Family::Mono,
        Some("nerd" | "icon" | "icons") => Family::Named(active_nerd_font_family()),
        Some(_) => Family::Named(resolve_font_family(trimmed, look)),
    }
}

/// Resolves a declarative [`SpringSpec`] into a [`rune::Spring`], collapsing to [`Spring::NONE`]
/// when `reduce_motion` is `true`.
#[must_use]
pub fn resolve_spring_spec(spec: &SpringSpec, reduce_motion: bool) -> Spring {
    if reduce_motion {
        return Spring::NONE;
    }
    match spec {
        SpringSpec::Preset(name) => match name.trim().to_ascii_lowercase().as_str() {
            "none" => Spring::NONE,
            "instant" => Spring::new(0.1, 0.0),
            "snap" => Spring::new(0.25, 0.0),
            "settle" => Spring::new(0.3, 0.0),
            "reflow" => Spring::new(0.4, 0.0),
            "glide" => Spring::new(0.32, 0.0),
            "morph" => Spring::new(0.3, 0.16),
            "pop" => Spring::new(0.25, 0.15),
            "drift" => Spring::new(0.85, 0.0),
            _ => Spring::new(0.3, 0.0),
        },
        SpringSpec::Custom { duration, bounce } => {
            if !duration.is_finite() || *duration <= 0.0 {
                return Spring::NONE;
            }
            let safe_bounce = if bounce.is_finite() {
                bounce.clamp(-0.999, 0.999)
            } else {
                0.0
            };
            Spring::new(duration.clamp(0.01, 5.0), safe_bounce)
        }
    }
}

/// Builds a marquee horizontal scroll [`LoopSpec`] for `distance_px` at `speed_px_per_sec`.
#[must_use]
pub fn build_marquee_loop_spec(distance_px: f32, speed_px_per_sec: f32) -> LoopSpec {
    let dist = finite_non_neg(distance_px, 16.0).max(16.0);
    let speed = finite_non_neg(speed_px_per_sec, 32.0).max(4.0);
    let period = f64::from((dist / speed).clamp(1.0, 60.0));
    LoopSpec::slide(period, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR)
}

/// Snaps `value` to `[min, max]` and optional `step` increment.
#[must_use]
pub fn snap_slider_value(value: f64, min: f64, max: f64, step: Option<f64>) -> f64 {
    let lo = finite_f64_or(min, 0.0);
    let hi = if max.is_finite() && max >= lo {
        max
    } else {
        lo
    };
    let clamped = finite_f64_clamped(value, lo, lo, hi);
    if let Some(st) = step.filter(|s| s.is_finite() && *s > 0.0) {
        let steps = ((clamped - lo) / st).round();
        (lo + steps * st).clamp(lo, hi)
    } else {
        clamped
    }
}

/// Merges a static [`ActionRef::payload`] with dynamic runtime event fields (runtime keys override
/// colliding keys when both are JSON objects).
#[must_use]
pub fn merge_event_payload(base: Option<&Value>, event: Value) -> Value {
    match (base, event) {
        (Some(Value::Object(base_map)), Value::Object(ev_map)) => {
            let mut merged = base_map.clone();
            for (k, v) in ev_map {
                merged.insert(k, v);
            }
            Value::Object(merged)
        }
        (_, ev) => ev,
    }
}

/// Converts a [`rune::KeyEvent`] into a human-readable key name string for Luau key handlers.
#[must_use]
pub fn describe_key(ev: &KeyEvent) -> String {
    match &ev.key {
        Key::Escape => "Escape".to_owned(),
        Key::Enter => "Enter".to_owned(),
        Key::Tab => "Tab".to_owned(),
        Key::Backspace => "Backspace".to_owned(),
        Key::Delete => "Delete".to_owned(),
        Key::Up => "ArrowUp".to_owned(),
        Key::Down => "ArrowDown".to_owned(),
        Key::Left => "ArrowLeft".to_owned(),
        Key::Right => "ArrowRight".to_owned(),
        Key::Home => "Home".to_owned(),
        Key::End => "End".to_owned(),
        Key::PageUp => "PageUp".to_owned(),
        Key::PageDown => "PageDown".to_owned(),
        Key::Text(s) if s == " " => "Space".to_owned(),
        Key::Text(s) => s.clone(),
        other => format!("{other:?}"),
    }
}

/// Serializes a [`rune::KeyEvent`] into the JSON payload expected by Luau `on_key` / `on_modal_key`.
#[must_use]
pub fn key_event_to_json(ev: &KeyEvent) -> Value {
    key_event_to_json_with_repeat(ev, false)
}

/// Serializes a [`rune::KeyEvent`] plus explicit `repeat` flag into JSON.
#[must_use]
pub fn key_event_to_json_with_repeat(ev: &KeyEvent, repeat: bool) -> Value {
    let text_val = match &ev.key {
        Key::Text(s) => Some(s.as_str()),
        _ => None,
    };
    json!({
        "key": describe_key(ev),
        "text": text_val,
        "shift": ev.mods.shift,
        "ctrl": ev.mods.ctrl,
        "alt": ev.mods.alt,
        "super": ev.mods.cmd,
        "repeat": repeat,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use kylver_luau::{
        ActionBinding, ActionRef, ButtonVariant, CanvasOp, CanvasPoint, ChoiceOption, EdgeInsets,
        IconSource, NodeProps, NodeStyle, ScrollAxis, ViewNode,
    };
    use kylver_shell_core::CpuPanelRuntime;
    use rune::{FontSmoothing, PointerButton};
    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<(String, String, Value)>>,
    }

    impl LuauActionSink for RecordingSink {
        fn dispatch_action(&self, ext_id: &str, action_id: &str, payload: Value) {
            self.events.lock().expect("recording lock").push((
                ext_id.to_owned(),
                action_id.to_owned(),
                payload,
            ));
        }
    }

    #[derive(Default)]
    struct TestRuntimeState {
        tree: Option<ViewNode>,
        sink: Arc<RecordingSink>,
        actions: Vec<ShellAction>,
    }

    impl LuauHostTarget for TestRuntimeState {
        fn emit_shell_action(&mut self, action: ShellAction) {
            self.actions.push(action);
        }
    }

    #[test]
    fn resolves_hex_and_semantic_colors_and_named_icons() {
        let look = KylverLook::default();
        assert!(parse_hex_color("#ff0088").is_some());
        assert!(parse_hex_color("#f08").is_some());
        assert!(parse_hex_color("#ff0088cc").is_some());
        assert!(parse_hex_color("not-hex").is_none());
        // Multi-byte UTF-8 inputs of byte lengths 3, 4, 6, and 8 must return None without panicking.
        for non_ascii in ["#€", "#éa", "#😀", "#ééé", "#😀😀", "#€€"] {
            assert!(
                parse_hex_color(non_ascii).is_none(),
                "non-ASCII hex input {non_ascii:?} must be rejected safely"
            );
        }

        assert_eq!(resolve_color("accent", &look), look.accent);
        assert_eq!(resolve_color("bar.bg", &look), look.bg_bar);
        assert_eq!(resolve_color("text.muted", &look), look.text_muted);

        assert_eq!(resolve_named_icon("volume-2"), Some(IconName::Volume));
        assert_eq!(resolve_named_icon("wifi"), Some(IconName::Wifi));
        assert_eq!(resolve_named_icon("bell-off"), Some(IconName::BellOff));
    }

    #[test]
    fn scaled_image_pool_enforces_lru_eviction() {
        let pool = ScaledImagePool::new(2);
        let img = CachedPixels::new(2, 2, Arc::from(vec![255u8; 16]));
        pool.insert_ready("a.png", 16, 16, img.clone());
        pool.insert_ready("b.png", 16, 16, img.clone());
        assert_eq!(pool.len(), 2);
        let _ = pool.get_or_load("a.png", Some(16.0), Some(16.0));
        pool.insert_ready("c.png", 16, 16, img);
        assert_eq!(pool.len(), 2);
        pool.clear();
        assert!(pool.is_empty());
    }

    #[test]
    fn renders_all_major_view_nodes_and_fires_action_callbacks_in_cpu_runtime() {
        let sink = Arc::new(RecordingSink::default());
        let tree = ViewNode::Col {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(360.0),
                    padding: Some(EdgeInsets::all(10.0)),
                    gap: Some(6.0),
                    bg: Some("popup.bg".to_owned()),
                    ..NodeStyle::default()
                },
                events: ActionBinding::default(),
            },
            children: vec![
                ViewNode::PanelHero {
                    props: NodeProps::default(),
                    icon: Some("volume-2".to_owned()),
                    icon_font_family: None,
                    icon_size: None,
                    title: "Audio Control".to_owned(),
                    subtitle: Some("PipeWire".to_owned()),
                    trailing: None,
                },
                ViewNode::SectionHeader {
                    props: NodeProps::default(),
                    title: "Controls".to_owned(),
                    trailing: None,
                },
                ViewNode::Row {
                    props: NodeProps {
                        style: NodeStyle {
                            gap: Some(6.0),
                            ..NodeStyle::default()
                        },
                        events: ActionBinding::default(),
                    },
                    children: vec![
                        ViewNode::Button {
                            props: NodeProps {
                                style: NodeStyle {
                                    width: Some(120.0),
                                    height: Some(32.0),
                                    ..NodeStyle::default()
                                },
                                events: ActionBinding {
                                    key: Some("mute-btn".to_owned()),
                                    on_press: Some(ActionRef::with_payload(
                                        "toggle_mute",
                                        json!({ "sink": 1 }),
                                    )),
                                    ..ActionBinding::default()
                                },
                            },
                            label: "Mute".to_owned(),
                            icon: Some("volume-x".to_owned()),
                            variant: ButtonVariant::Primary,
                            disabled: false,
                            active: false,
                        },
                        ViewNode::Icon {
                            props: NodeProps::default(),
                            source: IconSource::Named("wifi".to_owned()),
                            size: Some(16.0),
                            font_family: None,
                            color: Some("accent".to_owned()),
                        },
                        ViewNode::Dot {
                            props: NodeProps::default(),
                            diameter: 8.0,
                            fill: Some("success".to_owned()),
                            border_color: None,
                            border_width: None,
                        },
                    ],
                },
                ViewNode::Toggle {
                    props: NodeProps::default(),
                    label: "Do Not Disturb".to_owned(),
                    description: Some("Silence alerts".to_owned()),
                    checked: false,
                    disabled: false,
                    on_change: Some(ActionRef::new("set_dnd")),
                },
                ViewNode::Slider {
                    props: NodeProps::default(),
                    label: Some("Volume".to_owned()),
                    min: 0.0,
                    max: 100.0,
                    step: Some(5.0),
                    value: 65.0,
                    unit: Some("%".to_owned()),
                    ticks: Vec::new(),
                    disabled: false,
                    on_change: Some(ActionRef::new("set_volume")),
                    on_commit: None,
                },
                ViewNode::Progress {
                    props: NodeProps::default(),
                    fraction: 0.65,
                    tick: Some(0.8),
                    pulsing: false,
                    height: Some(6.0),
                    color: Some("accent".to_owned()),
                    track_color: None,
                },
                ViewNode::Segmented {
                    props: NodeProps::default(),
                    selected: Some("balanced".to_owned()),
                    options: vec![
                        ChoiceOption {
                            value: "saver".to_owned(),
                            label: "Saver".to_owned(),
                            icon: None,
                            disabled: false,
                        },
                        ChoiceOption {
                            value: "balanced".to_owned(),
                            label: "Balanced".to_owned(),
                            icon: None,
                            disabled: false,
                        },
                    ],
                    disabled: false,
                    on_change: Some(ActionRef::new("set_profile")),
                },
                ViewNode::Separator {
                    props: NodeProps::default(),
                    vertical: false,
                },
                ViewNode::Scroll {
                    props: NodeProps {
                        style: NodeStyle {
                            height: Some(60.0),
                            ..NodeStyle::default()
                        },
                        events: ActionBinding::default(),
                    },
                    axis: ScrollAxis::Vertical,
                    children: vec![ViewNode::MenuRow {
                        props: NodeProps::default(),
                        label: "Built-in Audio".to_owned(),
                        subtitle: Some("Analog Stereo".to_owned()),
                        icon: Some("audio".to_owned()),
                        trailing_text: Some("Default".to_owned()),
                        checked: true,
                        has_submenu: false,
                        disabled: false,
                        danger: false,
                    }],
                },
                ViewNode::Canvas {
                    props: NodeProps::default(),
                    width: 120.0,
                    height: 36.0,
                    ops: vec![
                        CanvasOp::Rect {
                            x: 0.0,
                            y: 0.0,
                            width: 120.0,
                            height: 36.0,
                            fill: Some("bg.raised".to_owned()),
                            stroke: Some("border".to_owned()),
                            stroke_width: Some(1.0),
                            radius: Some(4.0),
                        },
                        CanvasOp::Polyline {
                            points: vec![
                                CanvasPoint { x: 4.0, y: 28.0 },
                                CanvasPoint { x: 40.0, y: 12.0 },
                                CanvasPoint { x: 112.0, y: 20.0 },
                            ],
                            stroke: "accent".to_owned(),
                            stroke_width: Some(2.0),
                            closed: false,
                        },
                        CanvasOp::Text {
                            x: 8.0,
                            y: 8.0,
                            text: "65%".to_owned(),
                            color: Some("text.strong".to_owned()),
                            font_size: Some(11.0),
                            font_family: Some("mono".to_owned()),
                            align: TextAlign::Left,
                        },
                    ],
                },
            ],
        };

        let state = TestRuntimeState {
            tree: Some(tree),
            sink: Arc::clone(&sink),
            actions: Vec::new(),
        };

        let mut rt = CpuPanelRuntime::new(
            "test-luau-view",
            state,
            |s: &TestRuntimeState, _cx| {
                let look = KylverLook::default();
                let ctx = RenderViewCtx::panel(
                    &look,
                    "audio",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                );
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TestRuntimeState>(node, &ctx)
                })
            },
            (380.0, 520.0),
            1.0,
        )
        .expect("create cpu panel runtime");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
        let _ = rt
            .step_frame(0.0, Default::default())
            .expect("initial frame");
        assert!(
            !rt.instances().is_empty(),
            "rendered ViewNode tree must emit Rune instances"
        );

        // Standalone button click test at deterministic top-left coordinates.
        let click_sink = Arc::new(RecordingSink::default());
        let click_state = TestRuntimeState {
            tree: Some(ViewNode::Button {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(140.0),
                        height: Some(36.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("mute-btn".to_owned()),
                        on_press: Some(ActionRef::with_payload(
                            "toggle_mute",
                            json!({ "sink": 1 }),
                        )),
                        ..ActionBinding::default()
                    },
                },
                label: "Mute".to_owned(),
                icon: Some("volume-x".to_owned()),
                variant: ButtonVariant::Primary,
                disabled: false,
                active: false,
            }),
            sink: Arc::clone(&click_sink),
            actions: Vec::new(),
        };
        let mut click_rt = CpuPanelRuntime::new(
            "test-luau-click",
            click_state,
            |s: &TestRuntimeState, _cx| {
                let look = KylverLook::default();
                let ctx = RenderViewCtx::panel(
                    &look,
                    "audio",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                );
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TestRuntimeState>(node, &ctx)
                })
            },
            (200.0, 60.0),
            1.0,
        )
        .expect("create click runtime");
        let _ = click_rt
            .step_frame(0.0, Default::default())
            .expect("initial click layout");
        click_rt.pointer_move(40.0, 18.0);
        click_rt.pointer_button(40.0, 18.0, PointerButton::Primary, true);
        click_rt.pointer_button(40.0, 18.0, PointerButton::Primary, false);
        let _ = click_rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("frame after click");

        let recorded = click_sink.events.lock().expect("recorded lock");
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "audio");
        assert_eq!(recorded[0].1, "toggle_mute");
        assert_eq!(recorded[0].2, json!({ "sink": 1 }));
    }

    #[test]
    fn scaled_image_pool_clamps_dimensions_and_enforces_decode_limits() {
        let tmp = tempfile::TempDir::new().expect("tempdir");

        // 1280x64 PNG exceeds MAX_DECODE_DIMENSION (1024) and must be clamped even when
        // target_w/target_h are None.
        let wide_path = tmp.path().join("wide.png");
        let wide = image::RgbaImage::from_pixel(1280, 64, image::Rgba([40, 120, 220, 255]));
        wide.save(&wide_path).expect("save wide png");

        let pool = ScaledImagePool::new(4);
        let wide_str = wide_path.to_string_lossy().into_owned();
        match pool.get_or_load(&wide_str, None, None) {
            ScaledImageStatus::Ready(px) => {
                assert!(
                    px.width <= MAX_DECODE_DIMENSION,
                    "uncapped decode must clamp width to {MAX_DECODE_DIMENSION}, got {}",
                    px.width
                );
                assert!(px.height <= MAX_DECODE_DIMENSION);
                assert_eq!(px.rgba.len(), (px.width * px.height * 4) as usize);
            }
            ScaledImageStatus::Failed => panic!("expected wide png to decode cleanly"),
        }

        // Explicit smaller target scales down further.
        match pool.get_or_load(&wide_str, Some(128.0), Some(64.0)) {
            ScaledImageStatus::Ready(px) => {
                assert!(px.width <= 128);
                assert!(px.height <= 64);
            }
            ScaledImageStatus::Failed => panic!("expected explicit target resize to succeed"),
        }

        // Image exceeding MAX_DECODE_SOURCE_DIMENSION (4096) must be rejected by image::Limits.
        let huge_path = tmp.path().join("huge.png");
        let huge = image::RgbaImage::from_pixel(
            MAX_DECODE_SOURCE_DIMENSION + 16,
            4,
            image::Rgba([0, 0, 0, 255]),
        );
        huge.save(&huge_path).expect("save huge png");
        let huge_status = pool.get_or_load(&huge_path.to_string_lossy(), None, None);
        assert!(
            matches!(huge_status, ScaledImageStatus::Failed),
            "decoder limits must reject oversized source dimensions"
        );
    }

    #[test]
    fn wheel_event_emits_single_detent_steps_and_slider_commits_on_release() {
        // 1. Single Wayland mouse wheel click (`dy = +15.0` up, `dy = -15.0` down) must emit 1 step.
        let wheel_sink = Arc::new(RecordingSink::default());
        let wheel_state = TestRuntimeState {
            tree: Some(ViewNode::Box {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(120.0),
                        height: Some(40.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("wheel-target".to_owned()),
                        on_wheel: Some(ActionRef::new("wheel_volume")),
                        ..ActionBinding::default()
                    },
                },
                children: Vec::new(),
            }),
            sink: Arc::clone(&wheel_sink),
            actions: Vec::new(),
        };
        let mut wheel_rt = CpuPanelRuntime::new(
            "test-wheel",
            wheel_state,
            |s: &TestRuntimeState, _cx| {
                let look = KylverLook::default();
                let ctx = RenderViewCtx::panel(
                    &look,
                    "audio",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                );
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TestRuntimeState>(node, &ctx)
                })
            },
            (160.0, 60.0),
            1.0,
        )
        .expect("wheel runtime");
        let _ = wheel_rt
            .step_frame(0.0, Default::default())
            .expect("layout");
        wheel_rt.pointer_move(40.0, 20.0);
        wheel_rt.pointer_scroll(40.0, 20.0, 0.0, 15.0);
        let _ = wheel_rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("after up wheel");
        wheel_rt.pointer_scroll(40.0, 20.0, 0.0, -15.0);
        let _ = wheel_rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("after down wheel");

        let events = wheel_sink.events.lock().expect("wheel events");
        assert_eq!(events.len(), 2, "expected 2 wheel actions, got {events:?}");
        assert_eq!(events[0].2["steps_y"], json!(1));
        assert_eq!(events[0].2["step_y"], json!(1));
        assert_eq!(events[0].2["direction"], json!("up"));
        assert_eq!(events[1].2["steps_y"], json!(-1));
        assert_eq!(events[1].2["step_y"], json!(-1));
        assert_eq!(events[1].2["direction"], json!("down"));

        // 2. Slider dragging left -> right increases values and emits `on_commit` on release.
        let slider_sink = Arc::new(RecordingSink::default());
        let slider_state = TestRuntimeState {
            tree: Some(ViewNode::Slider {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(200.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("vol-slider".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                label: None,
                min: 0.0,
                max: 100.0,
                step: Some(1.0),
                value: 50.0,
                unit: None,
                ticks: Vec::new(),
                disabled: false,
                on_change: Some(ActionRef::new("change")),
                on_commit: Some(ActionRef::new("commit")),
            }),
            sink: Arc::clone(&slider_sink),
            actions: Vec::new(),
        };
        let mut slider_rt = CpuPanelRuntime::new(
            "test-slider",
            slider_state,
            |s: &TestRuntimeState, _cx| {
                let look = KylverLook::default();
                let ctx = RenderViewCtx::panel(
                    &look,
                    "audio",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                );
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TestRuntimeState>(node, &ctx)
                })
            },
            (220.0, 60.0),
            1.0,
        )
        .expect("slider runtime");
        let _ = slider_rt
            .step_frame(0.0, Default::default())
            .expect("slider layout");

        // Click at left (x=40 -> ~20%), drag right to (x=160 -> ~80%), release.
        // Track sits below the slider header row (~14px) + 4px gap, centered near y=28.
        slider_rt.pointer_move(40.0, 28.0);
        slider_rt.pointer_button(40.0, 28.0, PointerButton::Primary, true);
        let _ = slider_rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("slider down");
        slider_rt.pointer_move(160.0, 28.0);
        let _ = slider_rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("slider move");
        slider_rt.pointer_button(160.0, 28.0, PointerButton::Primary, false);
        let _ = slider_rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("slider up");

        let s_events = slider_sink.events.lock().expect("slider events");
        let changes: Vec<f64> = s_events
            .iter()
            .filter(|(_, act, _)| act == "change")
            .filter_map(|(_, _, p)| p["value"].as_f64())
            .collect();
        let commits: Vec<f64> = s_events
            .iter()
            .filter(|(_, act, _)| act == "commit")
            .filter_map(|(_, _, p)| p["value"].as_f64())
            .collect();
        assert!(
            changes.len() >= 2,
            "expected multiple on_change events, got {s_events:?}"
        );
        assert!(
            changes.first().expect("first") < changes.last().expect("last"),
            "dragging slider left->right must increase value, got {changes:?}"
        );
        assert_eq!(
            commits.len(),
            1,
            "expected exactly one on_commit on release, got {s_events:?}"
        );
        assert!(
            (commits[0] - 80.0).abs() <= 2.0,
            "expected commit value near 80, got {}",
            commits[0]
        );
    }

    #[test]
    fn non_finite_floats_in_view_node_render_without_panicking() {
        use kylver_luau::{
            BoxShadowSpec, LinearGradientSpec, LinearGradientStop, LoopOpacitySpec, LoopRotateSpec,
            SpringSpec, TransitionSpec,
        };

        let sink = Arc::new(RecordingSink::default());
        let hostile_tree = ViewNode::Col {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(f32::NAN),
                    height: Some(f32::INFINITY),
                    padding: Some(EdgeInsets {
                        top: f32::NAN,
                        right: f32::INFINITY,
                        bottom: f32::NEG_INFINITY,
                        left: -10.0,
                    }),
                    margin: Some(EdgeInsets {
                        top: f32::NAN,
                        right: f32::INFINITY,
                        bottom: f32::NEG_INFINITY,
                        left: f32::NAN,
                    }),
                    gap: Some(f32::NAN),
                    border_color: Some("border".to_owned()),
                    border_width: Some(f32::NAN),
                    translate_x: Some(f32::NAN),
                    translate_y: Some(f32::INFINITY),
                    origin: Some([f32::NAN, f32::NEG_INFINITY]),
                    gradient: Some(LinearGradientSpec {
                        angle_deg: f32::NAN,
                        stops: vec![
                            LinearGradientStop {
                                pos: f32::NAN,
                                color: "accent".to_owned(),
                            },
                            LinearGradientStop {
                                pos: f32::INFINITY,
                                color: "bg.base".to_owned(),
                            },
                        ],
                    }),
                    shadow: Some(vec![BoxShadowSpec {
                        x: f32::NAN,
                        y: f32::INFINITY,
                        blur: f32::NAN,
                        spread: f32::NEG_INFINITY,
                        color: "black".to_owned(),
                        inset: false,
                    }]),
                    motion: Some(SpringSpec::Custom {
                        duration: f32::NAN,
                        bounce: f32::INFINITY,
                    }),
                    transition: Some(TransitionSpec {
                        opacity: Some(f32::NAN),
                        scale: Some(f32::INFINITY),
                        offset_x: Some(f32::NAN),
                        offset_y: Some(f32::NEG_INFINITY),
                        blur: Some(f32::NAN),
                        enter_spring: None,
                        exit_spring: None,
                        enter_in_instant: false,
                    }),
                    loop_opacity: Some(LoopOpacitySpec {
                        period: f32::NAN,
                        low: f32::NAN,
                        high: f32::INFINITY,
                        fps: None,
                    }),
                    loop_rotate: Some(LoopRotateSpec {
                        period: f32::NAN,
                        fps: None,
                    }),
                    ..NodeStyle::default()
                },
                events: ActionBinding::default(),
            },
            children: vec![
                ViewNode::Slider {
                    props: NodeProps {
                        style: NodeStyle {
                            width: Some(f32::NAN),
                            ..NodeStyle::default()
                        },
                        events: ActionBinding::default(),
                    },
                    label: Some("NaN Slider".to_owned()),
                    min: f64::NAN,
                    max: f64::INFINITY,
                    step: Some(f64::NAN),
                    value: f64::NAN,
                    unit: Some("%".to_owned()),
                    ticks: Vec::new(),
                    disabled: false,
                    on_change: None,
                    on_commit: None,
                },
                ViewNode::Progress {
                    props: NodeProps::default(),
                    fraction: f32::NAN,
                    tick: Some(f32::INFINITY),
                    pulsing: true,
                    height: Some(f32::NAN),
                    color: None,
                    track_color: None,
                },
                ViewNode::NumberField {
                    props: NodeProps::default(),
                    label: Some("NaN Number".to_owned()),
                    value: f64::NAN,
                    min: Some(f64::NAN),
                    max: Some(f64::INFINITY),
                    step: Some(f64::NAN),
                    unit: None,
                    disabled: false,
                    on_change: None,
                    on_commit: None,
                },
                ViewNode::Canvas {
                    props: NodeProps::default(),
                    width: f32::NAN,
                    height: f32::INFINITY,
                    ops: vec![
                        CanvasOp::Rect {
                            x: f32::NAN,
                            y: 0.0,
                            width: 10.0,
                            height: 10.0,
                            fill: Some("accent".to_owned()),
                            stroke: Some("border".to_owned()),
                            stroke_width: Some(f32::NAN),
                            radius: Some(f32::NAN),
                        },
                        CanvasOp::Line {
                            x1: f32::NAN,
                            y1: 0.0,
                            x2: 10.0,
                            y2: f32::INFINITY,
                            stroke: "accent".to_owned(),
                            stroke_width: Some(f32::NAN),
                        },
                        CanvasOp::Text {
                            x: f32::NAN,
                            y: f32::INFINITY,
                            text: "bad".to_owned(),
                            color: None,
                            font_size: Some(f32::NAN),
                            font_family: None,
                            align: TextAlign::Left,
                        },
                    ],
                },
            ],
        };

        let state = TestRuntimeState {
            tree: Some(hostile_tree),
            sink: Arc::clone(&sink),
            actions: Vec::new(),
        };
        let mut rt = CpuPanelRuntime::new(
            "test-nan-safety",
            state,
            |s: &TestRuntimeState, _cx| {
                let look = KylverLook::default();
                let ctx = RenderViewCtx::panel(
                    &look,
                    "hostile",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                );
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TestRuntimeState>(node, &ctx)
                })
            },
            (320.0, 240.0),
            1.0,
        )
        .expect("create nan safety runtime");
        let _ = rt
            .step_frame(0.0, Default::default())
            .expect("hostile NaN/Inf ViewNode tree must step without panicking");
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("second frame must also step without panicking");
    }

    #[test]
    fn multi_button_luau_bar_extension_captures_distinct_per_icon_tooltip_anchors() {
        struct TrayTooltipTestState {
            tree: Option<ViewNode>,
            sink: Arc<RecordingSink>,
            tooltip_anchors: Arc<TooltipAnchorCache>,
            actions: Vec<ShellAction>,
        }

        impl LuauHostTarget for TrayTooltipTestState {
            fn emit_shell_action(&mut self, action: ShellAction) {
                self.actions.push(action);
            }
        }

        let sink = Arc::new(RecordingSink::default());
        let tooltip_anchors = Arc::new(TooltipAnchorCache::default());

        let make_tray_btn = |key: &str, tip: &str| ViewNode::BarIconButton {
            props: NodeProps {
                style: NodeStyle::default(),
                events: ActionBinding {
                    key: Some(key.to_owned()),
                    tooltip: Some(tip.to_owned()),
                    ..ActionBinding::default()
                },
            },
            glyph: Some("bell".to_owned()),
            svg: None,
            font_family: None,
            slot: LuauBarSlotKind::Icon,
            active: false,
            opacity: None,
            color: None,
            label: None,
        };

        let tray_row = ViewNode::Row {
            props: NodeProps {
                style: NodeStyle {
                    gap: Some(4.0),
                    ..NodeStyle::default()
                },
                events: ActionBinding::default(),
            },
            children: vec![
                make_tray_btn("tray-discord", "Discord"),
                make_tray_btn("tray-slack", "Slack"),
                make_tray_btn("tray-obs", "OBS Studio"),
            ],
        };

        let state = TrayTooltipTestState {
            tree: Some(tray_row),
            sink: Arc::clone(&sink),
            tooltip_anchors: Arc::clone(&tooltip_anchors),
            actions: Vec::new(),
        };
        let mut rt = CpuPanelRuntime::new(
            "test-tray-tooltips",
            state,
            |s: &TrayTooltipTestState, _cx| {
                let look = KylverLook::default();
                let metrics = BarMetrics::from_look(&look);
                let ctx = RenderViewCtx::bar(
                    &look,
                    BarEdge::Top,
                    metrics,
                    "kylver.tray",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                )
                .with_monitor(Some("DP-1".to_owned()), Some(11))
                .with_bar_geometry(30.0, Some((16.0, 8.0)), (1920.0, 1080.0), 0.0)
                .with_tooltip_anchors(Arc::clone(&s.tooltip_anchors));
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TrayTooltipTestState>(node, &ctx)
                })
            },
            (1888.0, 30.0),
            1.0,
        )
        .expect("create tray tooltip runtime");

        // Settle layout + on_layout callbacks across two frames.
        let _ = rt.step_frame(0.0, Default::default()).expect("frame 1");
        rt.mark_dirty();
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("frame 2");

        // Icon slot width is ~28px with 4px gap -> centers at ~14, ~46, ~78.
        let mut captured = Vec::new();
        for (px, expected_tip) in [(14.0, "Discord"), (46.0, "Slack"), (78.0, "OBS Studio")] {
            rt.runtime_mut().state.actions.clear();
            rt.pointer_move(px, 15.0);
            let _ = rt
                .step_frame(1.0 / 60.0, Default::default())
                .expect("hover frame");

            let show = rt
                .runtime()
                .state
                .actions
                .iter()
                .find_map(|action| match action {
                    ShellAction::ShowTooltip {
                        owner,
                        text,
                        anchor_rect,
                        monitor_name,
                        monitor_global_id,
                        is_panel,
                    } => Some((
                        owner.clone(),
                        text.clone(),
                        *anchor_rect,
                        monitor_name.clone(),
                        *monitor_global_id,
                        *is_panel,
                    )),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("expected ShowTooltip for `{expected_tip}` at x={px}"));

            assert_eq!(show.1, expected_tip);
            assert_eq!(show.3.as_deref(), Some("DP-1"));
            assert_eq!(show.4, Some(11));
            assert!(!show.5);

            let rect = show.2.expect("captured anchor_rect must be Some");
            assert!(
                rect.width > 10.0 && rect.height > 10.0,
                "captured rect must not be dummy [0,0,1,1]: {rect:?}"
            );
            // Floating margin_x=16, margin_y=8 shifts bar origin to (16, 8).
            assert!(
                rect.x >= 16.0 && (rect.y - 8.0).abs() < 1.0,
                "bar rect must be translated by floating margins: {rect:?}"
            );
            captured.push((show.0, rect));
        }

        // All 3 icons must have distinct owner keys and strictly increasing x coordinates.
        assert_ne!(captured[0].0, captured[1].0);
        assert_ne!(captured[1].0, captured[2].0);
        assert!(captured[0].1.x < captured[1].1.x);
        assert!(captured[1].1.x < captured[2].1.x);

        // Pointer leave emits HideTooltip for the last hovered icon owner.
        rt.runtime_mut().state.actions.clear();
        rt.pointer_leave();
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("leave frame");
        assert!(
            rt.runtime()
                .state
                .actions
                .contains(&ShellAction::HideTooltip {
                    owner: Some(captured[2].0.clone()),
                })
        );
    }

    #[test]
    fn luau_panel_button_captures_panel_origin_translated_tooltip_anchor() {
        let sink = Arc::new(RecordingSink::default());
        let btn_node = ViewNode::Button {
            props: NodeProps {
                style: NodeStyle {
                    width: Some(120.0),
                    height: Some(32.0),
                    ..NodeStyle::default()
                },
                events: ActionBinding {
                    key: Some("power-lock".to_owned()),
                    tooltip: Some("Lock Screen".to_owned()),
                    ..ActionBinding::default()
                },
            },
            label: "Lock".to_owned(),
            icon: None,
            variant: ButtonVariant::Default,
            disabled: false,
            active: false,
        };

        let state = TestRuntimeState {
            tree: Some(btn_node),
            sink: Arc::clone(&sink),
            actions: Vec::new(),
        };
        let mut rt = CpuPanelRuntime::new(
            "test-panel-tooltip",
            state,
            |s: &TestRuntimeState, _cx| {
                let look = KylverLook::default();
                let ctx = RenderViewCtx::panel(
                    &look,
                    "kylver.power",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                )
                .with_monitor(Some("eDP-1".to_owned()), Some(3))
                .with_panel_surface(true, (1000.0, 42.0), (1440.0, 900.0));
                s.tree.as_ref().map_or_else(el, |node| {
                    render_view_node_for::<TestRuntimeState>(node, &ctx)
                })
            },
            (320.0, 200.0),
            1.0,
        )
        .expect("create panel tooltip runtime");

        let _ = rt.step_frame(0.0, Default::default()).expect("frame 1");
        rt.mark_dirty();
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("frame 2");

        rt.pointer_move(40.0, 16.0);
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("hover frame");

        let found = rt
            .runtime()
            .state
            .actions
            .iter()
            .find_map(|action| match action {
                ShellAction::ShowTooltip {
                    owner,
                    text,
                    anchor_rect,
                    monitor_name,
                    monitor_global_id,
                    is_panel,
                } => Some((
                    owner.clone(),
                    text.clone(),
                    *anchor_rect,
                    monitor_name.clone(),
                    *monitor_global_id,
                    *is_panel,
                )),
                _ => None,
            })
            .expect("expected ShowTooltip for panel button");

        assert_eq!(found.0, "luau:kylver.power:power-lock");
        assert_eq!(found.1, "Lock Screen");
        assert_eq!(found.3.as_deref(), Some("eDP-1"));
        assert_eq!(found.4, Some(3));
        assert!(found.5, "panel control tooltip must set is_panel = true");
        let rect = found.2.expect("panel button must capture anchor_rect");
        assert!(
            rect.x >= 1000.0 && rect.y >= 42.0 && rect.width >= 100.0 && rect.height >= 24.0,
            "panel tooltip anchor must include panel_origin offset: {rect:?}"
        );
    }

    #[test]
    fn luau_bar_tooltip_retranslates_immediately_on_bar_edge_change_without_relayout() {
        struct DynamicEdgeState {
            tree: ViewNode,
            sink: Arc<RecordingSink>,
            tooltip_anchors: Arc<TooltipAnchorCache>,
            bar_edge: BarEdge,
            floating_margins: Option<(f32, f32)>,
            actions: Vec<ShellAction>,
        }

        impl LuauHostTarget for DynamicEdgeState {
            fn emit_shell_action(&mut self, action: ShellAction) {
                self.actions.push(action);
            }
        }

        let btn = ViewNode::BarIconButton {
            props: NodeProps {
                style: NodeStyle::default(),
                events: ActionBinding {
                    key: Some("net-btn".to_owned()),
                    tooltip: Some("Wi-Fi Connected".to_owned()),
                    ..ActionBinding::default()
                },
            },
            glyph: Some("wifi".to_owned()),
            svg: None,
            font_family: None,
            slot: LuauBarSlotKind::Icon,
            active: false,
            opacity: None,
            color: None,
            label: None,
        };

        let state = DynamicEdgeState {
            tree: btn,
            sink: Arc::new(RecordingSink::default()),
            tooltip_anchors: Arc::new(TooltipAnchorCache::default()),
            bar_edge: BarEdge::Top,
            floating_margins: None,
            actions: Vec::new(),
        };

        let mut rt = CpuPanelRuntime::new(
            "test-dynamic-edge-tooltip",
            state,
            |s: &DynamicEdgeState, _cx| {
                let look = KylverLook::default();
                let metrics = BarMetrics::from_look(&look);
                let ctx = RenderViewCtx::bar(
                    &look,
                    s.bar_edge,
                    metrics,
                    "kylver.network",
                    Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
                )
                .with_monitor(Some("DP-1".to_owned()), Some(9))
                .with_bar_geometry(30.0, s.floating_margins, (1440.0, 900.0), 0.0)
                .with_tooltip_anchors(Arc::clone(&s.tooltip_anchors));
                render_view_node_for::<DynamicEdgeState>(&s.tree, &ctx)
            },
            (1440.0, 30.0),
            1.0,
        )
        .expect("create dynamic edge tooltip runtime");

        // Frame 1 & 2 lay out the widget at panel-local (0, 0) on BarEdge::Top.
        let _ = rt.step_frame(0.0, Default::default()).expect("frame 1");
        rt.mark_dirty();
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("frame 2");

        // Hover while on Top edge: anchor_rect.y must be ~0.0.
        rt.pointer_move(14.0, 15.0);
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("top hover");
        let top_rect = rt
            .runtime()
            .state
            .actions
            .iter()
            .find_map(|a| match a {
                ShellAction::ShowTooltip { anchor_rect, .. } => *anchor_rect,
                _ => None,
            })
            .expect("top edge ShowTooltip must include anchor_rect");
        assert!(
            top_rect.y.abs() < 1.0,
            "top bar tooltip anchor must sit near y=0: {top_rect:?}"
        );

        // Leave, then switch BarEdge::Top -> BarEdge::Bottom + floating margins without moving the
        // widget's panel-local rect (so Rune does NOT re-fire on_layout).
        rt.pointer_leave();
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("leave");
        let _ = rt.update_state(|s, _tx| {
            s.actions.clear();
            s.bar_edge = BarEdge::Bottom;
            s.floating_margins = Some((12.0, 8.0));
            true
        });
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("rebuild after edge switch");

        // Hover again at the exact same panel-local coordinates: anchor_rect must immediately
        // reflect Bottom edge (y = 900 - 30 - 8 = 862) and floating x offset (12).
        rt.pointer_move(14.0, 15.0);
        let _ = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("bottom hover");
        let bottom_rect = rt
            .runtime()
            .state
            .actions
            .iter()
            .find_map(|a| match a {
                ShellAction::ShowTooltip { anchor_rect, .. } => *anchor_rect,
                _ => None,
            })
            .expect("bottom edge ShowTooltip must include anchor_rect");
        assert!(
            (bottom_rect.x - 12.0).abs() < 1.0 && (bottom_rect.y - 862.0).abs() < 1.0,
            "bottom floating bar tooltip anchor must re-translate dynamically without relayout: {bottom_rect:?}"
        );
    }

    #[test]
    fn tooltip_anchor_cache_lru_preserves_active_widgets_under_capacity_pressure() {
        let cache = TooltipAnchorCache::new(3);
        let rect = |x: f32| LogicalRect {
            x,
            y: 0.0,
            width: 28.0,
            height: 30.0,
        };

        cache.insert("mounted-a".to_owned(), rect(10.0));
        cache.insert("stale-b".to_owned(), rect(40.0));
        cache.insert("mounted-c".to_owned(), rect(70.0));
        assert_eq!(cache.len(), 3);

        // Simulate view rebuild touching actively mounted widgets `mounted-a` and `mounted-c`
        // while `stale-b` is unmounted and untouched.
        assert_eq!(cache.get_and_touch("mounted-a"), Some(rect(10.0)));
        assert_eq!(cache.get_and_touch("mounted-c"), Some(rect(70.0)));

        // Inserting a new entry at capacity must evict ONLY the oldest untouched key (`stale-b`),
        // never clearing actively mounted entries.
        cache.insert("new-d".to_owned(), rect(100.0));
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get("stale-b"), None);
        assert_eq!(cache.get("mounted-a"), Some(rect(10.0)));
        assert_eq!(cache.get("mounted-c"), Some(rect(70.0)));
        assert_eq!(cache.get("new-d"), Some(rect(100.0)));
    }

    fn gzip_stored_bytes(payload: &[u8]) -> Vec<u8> {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in payload {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        crc = !crc;
        let len = u16::try_from(payload.len()).expect("test payload fits single stored block");
        let mut out = Vec::with_capacity(10 + 5 + payload.len() + 8);
        // RFC 1952 gzip header (ID1, ID2, CM=8, FLG=0, MTIME=0, XFL=0, OS=255).
        out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff]);
        // Single final stored DEFLATE block.
        out.push(0x01);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(payload);
        // CRC32 + ISIZE trailer.
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out
    }

    #[test]
    fn scaled_image_pool_decodes_svg_svgz_ico_and_invalidates_on_file_update() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let pool = ScaledImagePool::new(8);

        // 1. Standard third-party .svg icon decodes to non-empty colored RGBA8 pixels.
        let svg_path = tmp.path().join("discord.svg");
        let blue_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#3366ff"/></svg>"##;
        std::fs::write(&svg_path, blue_svg).expect("write svg");
        let svg_str = svg_path.to_string_lossy().into_owned();
        let first_px = match pool.get_or_load(&svg_str, Some(36.0), Some(36.0)) {
            ScaledImageStatus::Ready(px) => px,
            ScaledImageStatus::Failed => panic!("expected .svg icon to decode cleanly"),
        };
        assert_eq!((first_px.width, first_px.height), (36, 36));
        let center_idx = ((18 * first_px.width + 18) * 4) as usize;
        assert_eq!(
            &first_px.rgba[center_idx..center_idx + 4],
            &[0x33, 0x66, 0xff, 0xff],
            "rasterized SVG center pixel must match fill color"
        );

        // Repeated lookup without disk changes must reuse the exact same Arc buffer / Pixels handle.
        let cached_px = match pool.get_or_load(&svg_str, Some(36.0), Some(36.0)) {
            ScaledImageStatus::Ready(px) => px,
            ScaledImageStatus::Failed => panic!("expected cached .svg hit"),
        };
        assert!(
            Arc::ptr_eq(&first_px.rgba, &cached_px.rgba),
            "unchanged file must reuse the exact cached RGBA allocation"
        );

        // 2. Dynamic in-place update of the same path (e.g. unread badge) must invalidate cache.
        let red_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#ee2233"/><circle cx="20" cy="4" r="3" fill="#ffffff"/></svg>"##;
        std::fs::write(&svg_path, red_svg).expect("overwrite svg");
        let updated_px = match pool.get_or_load(&svg_str, Some(36.0), Some(36.0)) {
            ScaledImageStatus::Ready(px) => px,
            ScaledImageStatus::Failed => panic!("expected updated .svg to reload cleanly"),
        };
        assert!(
            !Arc::ptr_eq(&first_px.rgba, &updated_px.rgba),
            "modified file must decode fresh pixels instead of returning stale cache"
        );
        assert_eq!(
            &updated_px.rgba[center_idx..center_idx + 4],
            &[0xee, 0x22, 0x33, 0xff],
            "reloaded SVG must reflect updated fill color"
        );

        // 3. Gzipped .svgz icon decodes cleanly via Rune's sandboxed SVGZ path.
        let svgz_path = tmp.path().join("breeze-tray.svgz");
        let green_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 16"><rect width="32" height="16" fill="#22aa44"/></svg>"##;
        std::fs::write(&svgz_path, gzip_stored_bytes(green_svg)).expect("write svgz");
        match pool.get_or_load(&svgz_path.to_string_lossy(), Some(40.0), Some(16.0)) {
            ScaledImageStatus::Ready(px) => {
                assert!(px.width <= 40 && px.height <= 16);
                let mid = (((px.height / 2) * px.width + (px.width / 2)) * 4) as usize;
                assert_eq!(&px.rgba[mid..mid + 4], &[0x22, 0xaa, 0x44, 0xff]);
            }
            ScaledImageStatus::Failed => panic!("expected .svgz icon to decode cleanly"),
        }

        // 4. .ico file decodes cleanly via enabled image::ico feature.
        let ico_path = tmp.path().join("wine-app.ico");
        let ico_img = image::RgbaImage::from_pixel(16, 16, image::Rgba([0xAA, 0x55, 0x11, 0xFF]));
        ico_img
            .save_with_format(&ico_path, image::ImageFormat::Ico)
            .expect("save ico");
        match pool.get_or_load(&ico_path.to_string_lossy(), Some(32.0), Some(32.0)) {
            ScaledImageStatus::Ready(px) => {
                assert_eq!((px.width, px.height), (16, 16));
                assert_eq!(&px.rgba[0..4], &[0xAA, 0x55, 0x11, 0xFF]);
            }
            ScaledImageStatus::Failed => panic!("expected .ico icon to decode cleanly"),
        }

        // 5. Missing file initially caches Failed, then loads immediately once created.
        let delayed_path = tmp.path().join("delayed.png");
        let delayed_str = delayed_path.to_string_lossy().into_owned();
        assert!(matches!(
            pool.get_or_load(&delayed_str, Some(32.0), Some(32.0)),
            ScaledImageStatus::Failed
        ));
        let delayed_img = image::RgbaImage::from_pixel(8, 8, image::Rgba([0x10, 0x90, 0xE0, 0xFF]));
        delayed_img.save(&delayed_path).expect("create delayed png");
        match pool.get_or_load(&delayed_str, Some(32.0), Some(32.0)) {
            ScaledImageStatus::Ready(px) => {
                assert_eq!((px.width, px.height), (8, 8));
                assert_eq!(&px.rgba[0..4], &[0x10, 0x90, 0xE0, 0xFF]);
            }
            ScaledImageStatus::Failed => panic!("newly created file must invalidate Failed entry"),
        }

        // 6. Malformed SVG fails gracefully without panicking.
        let bad_svg = tmp.path().join("broken.svg");
        std::fs::write(&bad_svg, b"<svg><unclosed").expect("write broken svg");
        assert!(matches!(
            pool.get_or_load(&bad_svg.to_string_lossy(), Some(32.0), Some(32.0)),
            ScaledImageStatus::Failed
        ));
    }

    #[test]
    fn cpu_panel_runtime_renders_svg_and_pixmap_tray_icons_into_image_atlas() {
        use kylver_protocol::shm_ring::{ImageAtlasDelta, ShmRingReader};
        use kylver_services::tray::cache_pixmap_png;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let svg_path = tmp.path().join("third-party-app.svg");
        std::fs::write(
            &svg_path,
            br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#2288ee"/></svg>"##,
        )
        .expect("write svg");

        // Synthesize an SNI IconPixmap cached PNG with opaque magenta ARGB32 (A=FF, R=E0, G=30, B=C0).
        let argb: Vec<u8> = [0xFFu8, 0xE0, 0x30, 0xC0].repeat(16 * 16);
        let pixmap_png = cache_pixmap_png(tmp.path(), 16, 16, &argb).expect("cache SNI pixmap PNG");

        struct TrayRenderState {
            pool: Arc<ScaledImagePool>,
            svg_source: String,
            pixmap_source: String,
            tick: u32,
        }

        impl LuauHostTarget for TrayRenderState {
            fn emit_shell_action(&mut self, _action: ShellAction) {}
        }

        fn render_tray_state(s: &TrayRenderState, _cx: &mut rune::Cx<TrayRenderState>) -> El {
            let look = KylverLook::default();
            let ctx = RenderViewCtx::panel(&look, "kylver.tray", Arc::new(NoopActionSink))
                .with_image_pool(Arc::clone(&s.pool));
            let tree = ViewNode::Row {
                props: NodeProps {
                    style: NodeStyle {
                        gap: Some(4.0),
                        align: Some(Align::Center),
                        ..NodeStyle::default()
                    },
                    ..NodeProps::default()
                },
                children: vec![
                    ViewNode::Image {
                        props: NodeProps::default(),
                        source: s.svg_source.clone(),
                        width: Some(18.0),
                        height: Some(18.0),
                        symbolic_tint: false,
                        fit: ImageFit::Contain,
                        decode_width: None,
                        decode_height: None,
                        placeholder_bg: None,
                        anchor: None,
                    },
                    ViewNode::Image {
                        props: NodeProps::default(),
                        source: s.pixmap_source.clone(),
                        width: Some(18.0),
                        height: Some(18.0),
                        symbolic_tint: false,
                        fit: ImageFit::Contain,
                        decode_width: None,
                        decode_height: None,
                        placeholder_bg: None,
                        anchor: None,
                    },
                ],
            };
            render_view_node_for::<TrayRenderState>(&tree, &ctx)
        }

        let state = TrayRenderState {
            pool: create_image_cache(8),
            svg_source: svg_path.to_string_lossy().into_owned(),
            pixmap_source: pixmap_png.to_string_lossy().into_owned(),
            tick: 0,
        };

        let mut rt =
            CpuPanelRuntime::new("tray-svg-e2e", state, render_tray_state, (120.0, 32.0), 1.0)
                .expect("create tray runtime");

        let meta1 = rt
            .step_frame(0.0, Default::default())
            .expect("step 1")
            .expect("commit 1");
        assert!(
            rt.ring_layout().image_region_bytes() > 0,
            "SVG + IconPixmap tray icons must emit KIND_IMAGE and upgrade ring to v2 image atlas"
        );

        let reader = ShmRingReader::from_fd(
            rt.try_clone_ring_fd().expect("clone ring fd"),
            rt.ring_layout().total_byte_size(),
        )
        .expect("open v2 shm reader");
        let delta1 = reader
            .read_slot_image_delta(meta1.slot_idx as usize)
            .expect("read delta 1")
            .expect("image delta present");
        assert!(
            !delta1.updates.is_empty(),
            "first frame must upload rasterized SVG and IconPixmap pixels to ImageAtlas"
        );
        // Verify the uploaded atlas RGBA bytes contain both the SVG blue (#2288ee) and
        // IconPixmap magenta (#e030c0) pixels — proving real icons rendered instead of placeholders.
        let has_pixel = |delta: &ImageAtlasDelta, target: [u8; 4]| {
            delta.updates.iter().any(|u| {
                u.rgba.as_chunks::<4>().0.iter().any(|px| {
                    px[0].abs_diff(target[0]) <= 2
                        && px[1].abs_diff(target[1]) <= 2
                        && px[2].abs_diff(target[2]) <= 2
                        && px[3] >= 250
                })
            })
        };
        assert!(
            has_pixel(&delta1, [0x22, 0x88, 0xee, 0xff]),
            "ImageAtlas must contain rasterized SVG blue pixels"
        );
        assert!(
            has_pixel(&delta1, [0xe0, 0x30, 0xc0, 0xff]),
            "ImageAtlas must contain SNI IconPixmap magenta pixels"
        );

        // Steady frame with unchanged files must emit zero dirty image atlas updates.
        rt.update_state(|s, _tx| {
            s.tick += 1;
            true
        });
        let meta2 = rt
            .step_frame(1.0 / 60.0, Default::default())
            .expect("step 2")
            .expect("commit 2");
        let delta2 = reader
            .read_slot_image_delta(meta2.slot_idx as usize)
            .expect("read delta 2")
            .expect("header present");
        assert!(
            delta2.updates.is_empty(),
            "unchanged SVG/PNG tray icons must not churn ImageAtlas"
        );

        // Overwriting the SVG file on disk (e.g. dynamic unread badge) must upload new pixels.
        std::fs::write(
            &svg_path,
            br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#11dd55"/><circle cx="18" cy="6" r="4" fill="#ff3322"/></svg>"##,
        )
        .expect("overwrite svg with green badge");
        rt.update_state(|s, _tx| {
            s.tick += 1;
            true
        });
        let meta3 = rt
            .step_frame(2.0 / 60.0, Default::default())
            .expect("step 3")
            .expect("commit 3");
        let delta3 = reader
            .read_slot_image_delta(meta3.slot_idx as usize)
            .expect("read delta 3")
            .expect("header present");
        assert!(
            has_pixel(&delta3, [0x11, 0xdd, 0x55, 0xff]),
            "overwritten SVG tray icon must upload updated green pixels to ImageAtlas"
        );
    }

    #[test]
    fn resolve_font_family_inherits_look_sans_mono_explicit_and_keeps_nerd_icons() {
        let mut tokens = kylver_tokens::SemanticTokens::dark_default();
        tokens.typography.sans = "IBM Plex Sans".to_owned();
        tokens.typography.mono = "Fira Code".to_owned();
        let look = KylverLook::from_tokens(&tokens);

        // Default and sans hints inherit `look.families.sans`.
        assert_eq!(resolve_font_family(None, &look), "IBM Plex Sans");
        assert_eq!(resolve_font_family(Some(""), &look), "IBM Plex Sans");
        assert_eq!(resolve_font_family(Some("sans"), &look), "IBM Plex Sans");
        assert_eq!(resolve_font_family(Some("UI"), &look), "IBM Plex Sans");

        // Mono hints inherit `look.families.mono`.
        assert_eq!(resolve_font_family(Some("mono"), &look), "Fira Code");
        assert_eq!(resolve_font_family(Some("Monospace"), &look), "Fira Code");

        // Icon / nerd hints stay pinned to the active Nerd Font family.
        let nerd = active_nerd_font_family();
        assert_eq!(resolve_font_family(Some("nerd"), &look), nerd);
        assert_eq!(resolve_font_family(Some("icon"), &look), nerd);
        assert_eq!(resolve_font_family(Some("icons"), &look), nerd);

        // Explicit custom family names resolve directly; control chars fall back cleanly.
        assert_eq!(
            resolve_font_family(Some("Source Sans 3"), &look),
            "Source Sans 3"
        );
        assert_eq!(
            resolve_font_family(Some("bad\nfont"), &look),
            "IBM Plex Sans"
        );

        // Semantic Rune families map sans/mono to runtime stacks while keeping nerd icons pinned.
        assert_eq!(resolve_rune_family(None, &look), Family::Sans);
        assert_eq!(resolve_rune_family(Some("sans"), &look), Family::Sans);
        assert_eq!(resolve_rune_family(Some("mono"), &look), Family::Mono);
        assert_eq!(
            resolve_rune_family(Some("nerd"), &look),
            Family::Named(nerd)
        );
        assert_eq!(
            resolve_rune_family(Some("Source Sans 3"), &look),
            Family::Named("Source Sans 3")
        );
    }

    #[test]
    fn resolve_color_inherits_transparency_and_default_text_scales_once() {
        // 1. Disabled transparency -> opaque surface fills (`a == 1.0`).
        let mut opaque_tokens = kylver_tokens::SemanticTokens::dark_default();
        opaque_tokens.transparency.surface_opacity = 1.0;
        opaque_tokens.transparency.raised_opacity = 1.0;
        opaque_tokens.transparency.frosted_glass = false;
        let opaque_look = KylverLook::from_tokens(&opaque_tokens);
        assert!((resolve_color("popup.bg", &opaque_look).a - 1.0).abs() < 1e-4);
        assert!((resolve_color("surface.overlay", &opaque_look).a - 1.0).abs() < 1e-4);
        assert!((resolve_color("surface.base", &opaque_look).a - 1.0).abs() < 1e-4);
        assert!((resolve_color("surface.raised", &opaque_look).a - 1.0).abs() < 1e-4);
        assert!((resolve_color("surface.opaque", &opaque_look).a - 1.0).abs() < 1e-4);
        assert_eq!(
            resolve_color("popup.fg", &opaque_look),
            opaque_look.text_strong
        );

        // 2. Translucent theme -> overlay, base, raised, and elevated tokens reflect opacity,
        //    while `surface.opaque` remains strictly opaque (`1.0`).
        let mut glass_tokens = kylver_tokens::SemanticTokens::dark_default();
        glass_tokens.transparency.surface_opacity = 0.45;
        glass_tokens.transparency.raised_opacity = 0.60;
        glass_tokens.transparency.frosted_glass = true;
        glass_tokens.typography.base_size = 18.0; // font_scale = 1.5
        let glass_look = KylverLook::from_tokens(&glass_tokens);
        assert!(
            resolve_color("popup.bg", &glass_look).a < 0.50,
            "popup.bg must inherit overlay_opacity, got {}",
            resolve_color("popup.bg", &glass_look).a
        );
        assert!(
            (resolve_color("surface.base", &glass_look).a - 0.45).abs() < 0.02,
            "surface.base must track surface_opacity, got {}",
            resolve_color("surface.base", &glass_look).a
        );
        assert!(
            (resolve_color("surface.raised", &glass_look).a - 0.60).abs() < 0.02,
            "surface.raised must track raised_opacity, got {}",
            resolve_color("surface.raised", &glass_look).a
        );
        assert!(
            (resolve_color("surface.elevated", &glass_look).a - 0.60).abs() < 0.02,
            "surface.elevated must track raised_opacity, got {}",
            resolve_color("surface.elevated", &glass_look).a
        );
        assert!(
            (resolve_color("surface.opaque", &glass_look).a - 1.0).abs() < 1e-4,
            "surface.opaque must remain fully opaque"
        );

        // 3. Default text without explicit `font_size` scales once with `font_scale` (18pt, not 27pt).
        struct FontScaleState {
            look: KylverLook,
            node: ViewNode,
        }
        impl LuauHostTarget for FontScaleState {
            fn emit_shell_action(&mut self, _action: ShellAction) {}
        }
        fn render_font_scale_state(s: &FontScaleState, _cx: &mut rune::Cx<FontScaleState>) -> El {
            let ctx = RenderViewCtx::panel(&s.look, "test.font-scale", Arc::new(NoopActionSink));
            render_view_node_for::<FontScaleState>(&s.node, &ctx)
        }
        let text_node = ViewNode::Text {
            props: NodeProps::default(),
            text: "Sample".to_owned(),
            align: TextAlign::Left,
        };
        let render_to_height = |look: &KylverLook| -> f32 {
            let mut rt = rune::Runtime::new(
                FontScaleState {
                    look: look.clone(),
                    node: text_node.clone(),
                },
                render_font_scale_state,
                (200.0, 100.0),
                rune::Env::new(true, 1.0),
            );
            rt.set_font_smoothing(rune::FontSmoothing::Off);
            let _ = rt.frame(0.0);
            rt.instances
                .iter()
                .filter(|i| i.params[1] == rune::render::KIND_GLYPH)
                .map(|i| i.rect[3])
                .fold(0.0_f32, f32::max)
        };
        let h_12 = render_to_height(&opaque_look);
        let h_18 = render_to_height(&glass_look);
        assert!(
            h_18 > h_12 * 1.25 && h_18 < h_12 * 1.85,
            "18pt base_size must scale ~1.5x (not double-scaled 2.25x): h_12={h_12}, h_18={h_18}"
        );
    }
}
