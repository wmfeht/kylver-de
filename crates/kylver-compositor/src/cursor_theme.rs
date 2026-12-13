//! System XCursor theme loader and per-[`CursorIcon`] sprite cache (100% safe Rust, zero
//! external cursor-parsing dependencies).
//!
//! Resolves the user's XCursor theme (`$XCURSOR_THEME`, falling back through `default` / `Adwaita`
//! / `breeze` / `breeze-dark` and `index.theme` `Inherits=` chains) at `$XCURSOR_SIZE` (default
//! `24` logical pixels so Wayland and XWayland cursors stay identically sized on HiDPI outputs),
//! with built-in crisp fallback sprites for common shapes when no system icon theme is installed.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use kylver_gpu::OutputTransform;
use kylver_tokens::{CursorConfig, MAX_CURSOR_SIZE, MIN_CURSOR_SIZE};
use smithay::input::pointer::CursorIcon;

use crate::ssd_input::SsdCursorIcon;

/// Default logical cursor size in pixels when `XCURSOR_SIZE` is unset (matches standard desktop
/// `24px` XCursor nominal size and prevents `libXcursor` from inflating to `height / 48` on 4K).
pub const DEFAULT_CURSOR_SIZE: u32 = kylver_tokens::DEFAULT_CURSOR_SIZE;

/// Minimum supported fractional scale numerator in 1/120th units (`0.5x`).
const MIN_SCALE_120: u32 = 60;

/// Maximum supported fractional scale numerator in 1/120th units (`4.0x`).
const MAX_SCALE_120: u32 = 480;

/// Hard safety ceiling on parsed XCursor image dimensions to reject malformed files.
const MAX_XCURSOR_IMAGE_DIM: u32 = 256;

/// Maximum `index.theme` inheritance depth to guard against cyclic theme definitions.
const MAX_THEME_INHERIT_DEPTH: usize = 8;

/// XCursor TOC chunk type for 32-bit premultiplied ARGB image frames (`XCURSOR_IMAGE_TYPE`).
const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;

/// Built-in default pointer fallback width.
pub const FALLBACK_CURSOR_WIDTH: i32 = 16;

/// Built-in default pointer fallback height.
pub const FALLBACK_CURSOR_HEIGHT: i32 = 22;

/// Computes the physical target cursor pixel size for a logical `base_size` on an output with
/// fractional scale `scale_120` (in 1/120th units), clamped to `16..=256`.
#[must_use]
pub fn scaled_cursor_size_px(base_size: u32, scale_120: u32) -> u32 {
    ((f64::from(base_size) * f64::from(scale_120)) / 120.0)
        .round()
        .clamp(f64::from(MIN_CURSOR_SIZE), f64::from(MAX_XCURSOR_IMAGE_DIM)) as u32
}

/// Resolved cursor sprite ready for both KMS hardware cursor upload (premultiplied LE ARGB8888 /
/// BGRA bytes) and `StageBSceneHost` software cursor compositing (premultiplied RGBA8 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorSprite {
    /// Physical pixel width (`>= 1`).
    pub width: u32,
    /// Physical pixel height (`>= 1`).
    pub height: u32,
    /// Horizontal hotspot offset from the top-left corner in physical pixels.
    pub hotspot_x: i32,
    /// Vertical hotspot offset from the top-left corner in physical pixels.
    pub hotspot_y: i32,
    /// Logical width in compositor coordinate space (`>= 1`).
    pub logical_width: u32,
    /// Logical height in compositor coordinate space (`>= 1`).
    pub logical_height: u32,
    /// Horizontal hotspot offset from the top-left corner in logical pixels.
    pub logical_hotspot_x: i32,
    /// Vertical hotspot offset from the top-left corner in logical pixels.
    pub logical_hotspot_y: i32,
    /// Effective pixel density scale of this sprite buffer in 1/120th units (`120` = `1.0x`,
    /// `180` = `1.5x`, `240` = `2.0x`), matching `width / logical_width`.
    pub scale_120: u32,
    /// Premultiplied `RGBA8` pixels (`[R, G, B, A]` per pixel) for `wgpu` `ShmTextureCache`.
    pub rgba8_premul: Vec<u8>,
    /// Premultiplied little-endian `ARGB8888` pixels (`[B, G, R, A]` per pixel) for DRM KMS
    /// cursor dumb buffers and X11 `X11Wm::set_cursor`.
    pub argb8888_premul: Vec<u8>,
}

impl CursorSprite {
    fn from_argb8888_premul(
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        argb8888_premul: Vec<u8>,
    ) -> Self {
        let mut rgba8_premul = Vec::with_capacity(argb8888_premul.len());
        for px in argb8888_premul.as_chunks::<4>().0 {
            // LE ARGB8888 is `[B, G, R, A]` -> premultiplied RGBA8 is `[R, G, B, A]`.
            rgba8_premul.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        Self {
            width,
            height,
            hotspot_x,
            hotspot_y,
            logical_width: width.max(1),
            logical_height: height.max(1),
            logical_hotspot_x: hotspot_x,
            logical_hotspot_y: hotspot_y,
            scale_120: 120,
            rgba8_premul,
            argb8888_premul,
        }
    }

    fn from_straight_rgba8(
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        straight_rgba: &[u8],
    ) -> Self {
        let mut rgba8_premul = Vec::with_capacity(straight_rgba.len());
        let mut argb8888_premul = Vec::with_capacity(straight_rgba.len());
        for px in straight_rgba.as_chunks::<4>().0 {
            let a = px[3];
            let pr = ((u16::from(px[0]) * u16::from(a) + 127) / 255) as u8;
            let pg = ((u16::from(px[1]) * u16::from(a) + 127) / 255) as u8;
            let pb = ((u16::from(px[2]) * u16::from(a) + 127) / 255) as u8;
            rgba8_premul.extend_from_slice(&[pr, pg, pb, a]);
            argb8888_premul.extend_from_slice(&[pb, pg, pr, a]);
        }
        Self {
            width,
            height,
            hotspot_x,
            hotspot_y,
            logical_width: width.max(1),
            logical_height: height.max(1),
            logical_hotspot_x: hotspot_x,
            logical_hotspot_y: hotspot_y,
            scale_120: 120,
            rgba8_premul,
            argb8888_premul,
        }
    }

    /// Annotates this sprite with explicit logical dimensions and hotspots derived from its
    /// physical pixel extents and fractional scale `scale_120` (clamped to `60..=480`).
    #[must_use]
    pub fn with_scale_120(mut self, scale_120: u32) -> Self {
        let clamped_scale = scale_120.clamp(MIN_SCALE_120, MAX_SCALE_120);
        let scale = f64::from(clamped_scale) / 120.0;
        let logical_width = (f64::from(self.width.max(1)) / scale).round().max(1.0) as u32;
        let logical_height = (f64::from(self.height.max(1)) / scale).round().max(1.0) as u32;
        let max_lhx = i32::try_from(logical_width).unwrap_or(1).saturating_sub(1);
        let max_lhy = i32::try_from(logical_height).unwrap_or(1).saturating_sub(1);
        self.logical_width = logical_width;
        self.logical_height = logical_height;
        self.logical_hotspot_x = (f64::from(self.hotspot_x) / scale)
            .round()
            .clamp(0.0, f64::from(max_lhx)) as i32;
        self.logical_hotspot_y = (f64::from(self.hotspot_y) / scale)
            .round()
            .clamp(0.0, f64::from(max_lhy)) as i32;
        self.scale_120 = clamped_scale;
        self
    }

    /// Crisp nearest-neighbor integer upscaling (`1x..=4x`) that duplicates each pixel into an
    /// exact `factor × factor` block while preserving logical dimensions and scaling physical
    /// hotspots proportionally.
    #[must_use]
    pub fn scaled_nearest_integer(&self, factor: u32) -> Self {
        let src_w = self.width.max(1);
        let src_h = self.height.max(1);
        let max_factor = (MAX_XCURSOR_IMAGE_DIM / src_w)
            .min(MAX_XCURSOR_IMAGE_DIM / src_h)
            .max(1);
        let eff_factor = factor.clamp(1, 4).min(max_factor);
        if eff_factor == 1 {
            return self.clone();
        }

        let dst_w = src_w.saturating_mul(eff_factor);
        let dst_h = src_h.saturating_mul(eff_factor);
        let dst_len = (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(4);
        let mut rgba8_premul = vec![0_u8; dst_len];
        let mut argb8888_premul = vec![0_u8; dst_len];

        for sy in 0..src_h {
            for sx in 0..src_w {
                let src_idx = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
                let src_rgba = self.rgba8_premul.get(src_idx..src_idx + 4);
                let src_argb = self.argb8888_premul.get(src_idx..src_idx + 4);
                let base_dx = sx * eff_factor;
                let base_dy = sy * eff_factor;
                for oy in 0..eff_factor {
                    let dy = base_dy + oy;
                    for ox in 0..eff_factor {
                        let dx = base_dx + ox;
                        let dst_idx = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                        if let (Some(src), Some(dst)) =
                            (src_rgba, rgba8_premul.get_mut(dst_idx..dst_idx + 4))
                        {
                            dst.copy_from_slice(src);
                        }
                        if let (Some(src), Some(dst)) =
                            (src_argb, argb8888_premul.get_mut(dst_idx..dst_idx + 4))
                        {
                            dst.copy_from_slice(src);
                        }
                    }
                }
            }
        }

        let max_hx = i32::try_from(dst_w).unwrap_or(1).saturating_sub(1);
        let max_hy = i32::try_from(dst_h).unwrap_or(1).saturating_sub(1);
        let factor_i32 = i32::try_from(eff_factor).unwrap_or(1);
        let hotspot_x = self.hotspot_x.saturating_mul(factor_i32).clamp(0, max_hx);
        let hotspot_y = self.hotspot_y.saturating_mul(factor_i32).clamp(0, max_hy);

        Self {
            width: dst_w,
            height: dst_h,
            hotspot_x,
            hotspot_y,
            logical_width: self.logical_width.max(1),
            logical_height: self.logical_height.max(1),
            logical_hotspot_x: self.logical_hotspot_x,
            logical_hotspot_y: self.logical_hotspot_y,
            scale_120: self
                .scale_120
                .saturating_mul(eff_factor)
                .clamp(MIN_SCALE_120, MAX_SCALE_120),
            rgba8_premul,
            argb8888_premul,
        }
    }

    /// Bilinearly resamples this sprite (in premultiplied alpha space so transparent edges never
    /// bleed dark fringes) to `(target_width, target_height)` (clamped to `1..=256`) and scales
    /// `(hotspot_x, hotspot_y)` proportionally.
    #[must_use]
    pub fn scaled_bilinear(&self, target_width: u32, target_height: u32) -> Self {
        let src_w = self.width.max(1);
        let src_h = self.height.max(1);
        let dst_w = target_width.clamp(1, MAX_XCURSOR_IMAGE_DIM);
        let dst_h = target_height.clamp(1, MAX_XCURSOR_IMAGE_DIM);
        if dst_w == self.width && dst_h == self.height {
            return self.clone();
        }

        let dst_len = (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(4);
        let mut rgba8_premul = Vec::with_capacity(dst_len);
        let mut argb8888_premul = Vec::with_capacity(dst_len);

        let max_sx = f64::from(src_w - 1);
        let max_sy = f64::from(src_h - 1);
        let sample = |x: u32, y: u32| -> [f64; 4] {
            let idx = ((y as usize) * (src_w as usize) + (x as usize)) * 4;
            match self.rgba8_premul.get(idx..idx + 4) {
                Some(px) => [
                    f64::from(px[0]),
                    f64::from(px[1]),
                    f64::from(px[2]),
                    f64::from(px[3]),
                ],
                None => [0.0; 4],
            }
        };

        for dy in 0..dst_h {
            let sy = ((f64::from(dy) + 0.5) * f64::from(src_h) / f64::from(dst_h) - 0.5)
                .clamp(0.0, max_sy);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(src_h - 1);
            let fy = sy - f64::from(y0);
            let inv_fy = 1.0 - fy;

            for dx in 0..dst_w {
                let sx = ((f64::from(dx) + 0.5) * f64::from(src_w) / f64::from(dst_w) - 0.5)
                    .clamp(0.0, max_sx);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let fx = sx - f64::from(x0);
                let inv_fx = 1.0 - fx;

                let p00 = sample(x0, y0);
                let p10 = sample(x1, y0);
                let p01 = sample(x0, y1);
                let p11 = sample(x1, y1);

                let mut ch = [0_u8; 4];
                for c in 0..4 {
                    let top = p00[c] * inv_fx + p10[c] * fx;
                    let bot = p01[c] * inv_fx + p11[c] * fx;
                    ch[c] = (top * inv_fy + bot * fy).round().clamp(0.0, 255.0) as u8;
                }
                // Preserve premultiplied alpha invariant after rounding.
                let a = ch[3];
                let r = ch[0].min(a);
                let g = ch[1].min(a);
                let b = ch[2].min(a);
                rgba8_premul.extend_from_slice(&[r, g, b, a]);
                argb8888_premul.extend_from_slice(&[b, g, r, a]);
            }
        }

        let scale_x = f64::from(dst_w) / f64::from(src_w);
        let scale_y = f64::from(dst_h) / f64::from(src_h);
        let max_hx = i32::try_from(dst_w).unwrap_or(1).saturating_sub(1);
        let max_hy = i32::try_from(dst_h).unwrap_or(1).saturating_sub(1);
        let hotspot_x = (f64::from(self.hotspot_x) * scale_x)
            .round()
            .clamp(0.0, f64::from(max_hx)) as i32;
        let hotspot_y = (f64::from(self.hotspot_y) * scale_y)
            .round()
            .clamp(0.0, f64::from(max_hy)) as i32;

        Self {
            width: dst_w,
            height: dst_h,
            hotspot_x,
            hotspot_y,
            logical_width: dst_w,
            logical_height: dst_h,
            logical_hotspot_x: hotspot_x,
            logical_hotspot_y: hotspot_y,
            scale_120: 120,
            rgba8_premul,
            argb8888_premul,
        }
    }

    /// Rotates and/or flips this cursor sprite and remaps its physical and logical hotspots
    /// according to the Wayland counter-clockwise [`OutputTransform`] convention, for KMS hardware
    /// cursor planes that lack native rotation support.
    #[must_use]
    pub fn transformed(&self, transform: OutputTransform) -> Self {
        if transform == OutputTransform::Normal {
            return self.clone();
        }
        let w = self.width.max(1);
        let h = self.height.max(1);
        let (dst_w, dst_h) = if transform.swaps_axes() {
            (h, w)
        } else {
            (w, h)
        };

        let dst_len = (dst_w as usize)
            .saturating_mul(dst_h as usize)
            .saturating_mul(4);
        let mut rgba8_premul = vec![0_u8; dst_len];
        let mut argb8888_premul = vec![0_u8; dst_len];

        for sy in 0..h {
            for sx in 0..w {
                let (dx, dy) = map_pixel_coord(sx, sy, w, h, transform);
                let src_idx = ((sy as usize) * (w as usize) + (sx as usize)) * 4;
                let dst_idx = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
                if let (Some(src_rgba), Some(dst_rgba)) = (
                    self.rgba8_premul.get(src_idx..src_idx + 4),
                    rgba8_premul.get_mut(dst_idx..dst_idx + 4),
                ) {
                    dst_rgba.copy_from_slice(src_rgba);
                }
                if let (Some(src_argb), Some(dst_argb)) = (
                    self.argb8888_premul.get(src_idx..src_idx + 4),
                    argb8888_premul.get_mut(dst_idx..dst_idx + 4),
                ) {
                    dst_argb.copy_from_slice(src_argb);
                }
            }
        }

        let clamped_hx = u32::try_from(
            self.hotspot_x
                .clamp(0, i32::try_from(w).unwrap_or(1).saturating_sub(1)),
        )
        .unwrap_or(0);
        let clamped_hy = u32::try_from(
            self.hotspot_y
                .clamp(0, i32::try_from(h).unwrap_or(1).saturating_sub(1)),
        )
        .unwrap_or(0);
        let (new_hx, new_hy) = map_pixel_coord(clamped_hx, clamped_hy, w, h, transform);

        let lw = self.logical_width.max(1);
        let lh = self.logical_height.max(1);
        let (dst_lw, dst_lh) = if transform.swaps_axes() {
            (lh, lw)
        } else {
            (lw, lh)
        };
        let clamped_lhx = u32::try_from(
            self.logical_hotspot_x
                .clamp(0, i32::try_from(lw).unwrap_or(1).saturating_sub(1)),
        )
        .unwrap_or(0);
        let clamped_lhy = u32::try_from(
            self.logical_hotspot_y
                .clamp(0, i32::try_from(lh).unwrap_or(1).saturating_sub(1)),
        )
        .unwrap_or(0);
        let (new_lhx, new_lhy) = map_pixel_coord(clamped_lhx, clamped_lhy, lw, lh, transform);

        Self {
            width: dst_w,
            height: dst_h,
            hotspot_x: i32::try_from(new_hx).unwrap_or(0),
            hotspot_y: i32::try_from(new_hy).unwrap_or(0),
            logical_width: dst_lw,
            logical_height: dst_lh,
            logical_hotspot_x: i32::try_from(new_lhx).unwrap_or(0),
            logical_hotspot_y: i32::try_from(new_lhy).unwrap_or(0),
            scale_120: self.scale_120,
            rgba8_premul,
            argb8888_premul,
        }
    }
}

/// Maps logical pixel coordinate `(x, y)` inside a `(w, h)` sprite into physical buffer
/// coordinates under Wayland counter-clockwise [`OutputTransform`].
const fn map_pixel_coord(x: u32, y: u32, w: u32, h: u32, transform: OutputTransform) -> (u32, u32) {
    match transform {
        OutputTransform::Normal => (x, y),
        OutputTransform::Rotate90 => (y, w - 1 - x),
        OutputTransform::Rotate180 => (w - 1 - x, h - 1 - y),
        OutputTransform::Rotate270 => (h - 1 - y, x),
        OutputTransform::Flipped => (w - 1 - x, y),
        OutputTransform::Flipped90 => (y, x),
        OutputTransform::Flipped180 => (x, h - 1 - y),
        OutputTransform::Flipped270 => (h - 1 - y, w - 1 - x),
    }
}

fn normalize_theme_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns the effective cursor nominal size from `$XCURSOR_SIZE` (clamped to `16..=64`),
/// defaulting to [`DEFAULT_CURSOR_SIZE`] (`24`).
#[must_use]
pub fn effective_cursor_size() -> u32 {
    std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .map_or(DEFAULT_CURSOR_SIZE, |s| {
            s.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE)
        })
}

/// Returns the effective XCursor theme name from `$XCURSOR_THEME`, falling back to `"default"`.
#[must_use]
pub fn effective_cursor_theme_name() -> String {
    std::env::var("XCURSOR_THEME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_owned())
}

/// Resolves the effective `(theme_name, logical_size)` cursor configuration from explicit
/// `input.toml` `[cursor]` settings with deterministic `$XCURSOR_THEME` / `$XCURSOR_SIZE`
/// environment fallbacks and `16..=64` size clamping.
///
/// Precedence:
/// 1. Non-empty `cfg.theme` / explicit `cfg.size` from `input.toml`
/// 2. Non-empty `env_theme` / valid numeric `env_size` from the environment
/// 3. Built-in defaults (`"default"`, [`DEFAULT_CURSOR_SIZE`] = `24`)
#[must_use]
pub fn effective_cursor_config_with_env(
    cfg: &CursorConfig,
    env_theme: Option<&str>,
    env_size: Option<&str>,
) -> (String, u32) {
    let theme = cfg
        .theme
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| env_theme.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("default")
        .to_owned();

    let size = cfg
        .size
        .or_else(|| env_size.and_then(|raw| raw.trim().parse::<u32>().ok()))
        .map_or(DEFAULT_CURSOR_SIZE, |s| {
            s.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE)
        });

    (theme, size)
}

/// Resolves the effective `(theme_name, logical_size)` cursor configuration from explicit
/// `input.toml` `[cursor]` settings, falling back to `$XCURSOR_THEME` / `$XCURSOR_SIZE`
/// environment variables and finally `"default"` / [`DEFAULT_CURSOR_SIZE`] (`24`), with size
/// clamped to `16..=64`.
#[must_use]
pub fn effective_cursor_config(cfg: &CursorConfig) -> (String, u32) {
    let env_theme = std::env::var("XCURSOR_THEME").ok();
    let env_size = std::env::var("XCURSOR_SIZE").ok();
    effective_cursor_config_with_env(cfg, env_theme.as_deref(), env_size.as_deref())
}

/// Maps an [`SsdCursorIcon`] (window titlebar / border hover) to its Wayland [`CursorIcon`].
#[must_use]
pub const fn ssd_cursor_to_cursor_icon(icon: SsdCursorIcon) -> CursorIcon {
    match icon {
        SsdCursorIcon::Default => CursorIcon::Default,
        SsdCursorIcon::Grab => CursorIcon::Grab,
        SsdCursorIcon::Pointer => CursorIcon::Pointer,
        SsdCursorIcon::ResizeN => CursorIcon::NResize,
        SsdCursorIcon::ResizeS => CursorIcon::SResize,
        SsdCursorIcon::ResizeE => CursorIcon::EResize,
        SsdCursorIcon::ResizeW => CursorIcon::WResize,
        SsdCursorIcon::ResizeNE => CursorIcon::NeResize,
        SsdCursorIcon::ResizeNW => CursorIcon::NwResize,
        SsdCursorIcon::ResizeSE => CursorIcon::SeResize,
        SsdCursorIcon::ResizeSW => CursorIcon::SwResize,
    }
}

/// Lazy in-memory cache resolving Wayland [`CursorIcon`]s to scale-aware system XCursor
/// [`CursorSprite`]s with built-in crisp vector/pixel fallbacks and live hot-reload support.
#[derive(Debug)]
pub struct CursorThemeCache {
    theme_name: String,
    base_size: u32,
    search_dirs: Vec<PathBuf>,
    theme_chain: Vec<String>,
    sprites: HashMap<(CursorIcon, u32), CursorSprite>,
    generation: u64,
}

impl Default for CursorThemeCache {
    fn default() -> Self {
        Self::from_env()
    }
}

impl CursorThemeCache {
    /// Creates a new [`CursorThemeCache`] configured from `$XCURSOR_THEME` and `$XCURSOR_SIZE`.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(
            effective_cursor_theme_name(),
            effective_cursor_size(),
            default_icon_search_dirs(),
        )
    }

    /// Creates a [`CursorThemeCache`] with explicit theme name, nominal logical pixel size, and
    /// icon search directories (deterministic for tests).
    #[must_use]
    pub fn new(theme_name: String, base_size: u32, search_dirs: Vec<PathBuf>) -> Self {
        let normalized_theme = normalize_theme_name(&theme_name);
        let clamped_size = base_size.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE);
        let theme_chain = resolve_theme_chain(&normalized_theme, &search_dirs);
        Self {
            theme_name: normalized_theme,
            base_size: clamped_size,
            search_dirs,
            theme_chain,
            sprites: HashMap::new(),
            generation: 0,
        }
    }

    /// Returns the monotonically increasing reload generation counter (starts at `0` and
    /// increments every time [`Self::reload`] updates the active theme or logical size).
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the resolved nominal logical cursor size in pixels (`base_size`).
    #[must_use]
    pub const fn target_size(&self) -> u32 {
        self.base_size
    }

    /// Returns the configured base logical cursor size in pixels (at `1.0x` scale).
    #[must_use]
    pub const fn base_size(&self) -> u32 {
        self.base_size
    }

    /// Returns the configured theme name.
    #[must_use]
    pub fn theme_name(&self) -> &str {
        &self.theme_name
    }

    /// Reloads the cache for a new `(theme_name, target_size)` pair (`target_size` clamped to
    /// `16..=64` and empty/whitespace `theme_name` normalized to `"default"`).
    ///
    /// Returns `false` if `(normalized_theme, clamped_size)` matches the active configuration;
    /// otherwise updates the theme chain, clears all cached sprites, bumps [`Self::generation`],
    /// and returns `true`.
    pub fn reload(&mut self, theme_name: String, target_size: u32) -> bool {
        let normalized_theme = normalize_theme_name(&theme_name);
        let clamped_size = target_size.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE);
        if self.theme_name == normalized_theme && self.base_size == clamped_size {
            return false;
        }
        self.theme_name = normalized_theme;
        self.base_size = clamped_size;
        self.theme_chain = resolve_theme_chain(&self.theme_name, &self.search_dirs);
        self.sprites.clear();
        self.generation = self.generation.saturating_add(1);
        true
    }

    /// Looks up (or lazily loads and caches) the `1.0x` [`CursorSprite`] for `icon`.
    pub fn get(&mut self, icon: CursorIcon) -> &CursorSprite {
        self.get_for_scale(icon, 120)
    }

    /// Looks up (or lazily loads and caches) the [`CursorSprite`] for `icon` at fractional output
    /// scale `scale_120` (in 1/120th units, clamped to `60..=480`, e.g. `120` = `1.0x`,
    /// `150` = `1.25x`, `180` = `1.5x`, `240` = `2.0x`).
    ///
    /// - For system XCursor themes, picks the closest native XCursor frame at
    ///   `physical_nominal_px = ((target_size * clamped_scale_120) / 120.0).round()` (and only
    ///   bilinearly resamples when the theme lacks an exact native frame for that physical size).
    /// - For built-in fallback ASCII sprites, applies crisp nearest-neighbor integer upscaling
    ///   (`((clamped_scale_120 + 119) / 120).clamp(1, 4)`) with proportionally scaled hotspots.
    ///
    /// Cache entries are keyed by `(icon, clamped_scale_120)` so distinct output scales never
    /// collide on logical vs. physical metadata.
    pub fn get_for_scale(&mut self, icon: CursorIcon, scale_120: u32) -> &CursorSprite {
        let clamped_scale_120 = scale_120.clamp(MIN_SCALE_120, MAX_SCALE_120);
        let key = (icon, clamped_scale_120);
        if !self.sprites.contains_key(&key) {
            let sprite = self
                .load_from_system_themes(icon, clamped_scale_120)
                .unwrap_or_else(|| fallback_sprite_for_scale(icon, clamped_scale_120));
            self.sprites.insert(key, sprite);
        }
        self.sprites
            .entry(key)
            .or_insert_with(|| fallback_sprite_for_scale(icon, clamped_scale_120))
    }

    /// Alias for [`Self::get_for_scale`] preserved for existing DRM and XWayland callers.
    pub fn get_scaled(&mut self, icon: CursorIcon, scale_120: u32) -> &CursorSprite {
        self.get_for_scale(icon, scale_120)
    }

    fn load_from_system_themes(
        &self,
        icon: CursorIcon,
        clamped_scale_120: u32,
    ) -> Option<CursorSprite> {
        let target_px = scaled_cursor_size_px(self.base_size, clamped_scale_120);
        let mut names: Vec<&str> = Vec::with_capacity(1 + icon.alt_names().len());
        names.push(icon.name());
        names.extend_from_slice(icon.alt_names());

        for theme in &self.theme_chain {
            for dir in &self.search_dirs {
                let cursors_dir = dir.join(theme).join("cursors");
                if !cursors_dir.is_dir() {
                    continue;
                }
                for name in &names {
                    let path = cursors_dir.join(name);
                    if let Ok(bytes) = fs::read(&path)
                        && let Some((sprite, nominal_size)) =
                            parse_xcursor_best_frame_with_nominal(&bytes, target_px)
                    {
                        let sized = if nominal_size == target_px {
                            sprite
                        } else {
                            let ref_nominal = if nominal_size > 0 {
                                nominal_size
                            } else {
                                sprite.width.max(sprite.height).max(1)
                            };
                            let ratio = f64::from(target_px) / f64::from(ref_nominal);
                            let dst_w = (f64::from(sprite.width) * ratio)
                                .round()
                                .clamp(1.0, f64::from(MAX_XCURSOR_IMAGE_DIM))
                                as u32;
                            let dst_h = (f64::from(sprite.height) * ratio)
                                .round()
                                .clamp(1.0, f64::from(MAX_XCURSOR_IMAGE_DIM))
                                as u32;
                            sprite.scaled_bilinear(dst_w, dst_h)
                        };
                        return Some(sized.with_scale_120(clamped_scale_120));
                    }
                }
            }
        }
        None
    }
}

fn fallback_sprite_for_scale(icon: CursorIcon, clamped_scale_120: u32) -> CursorSprite {
    let fallback = fallback_cursor_sprite(icon);
    let factor = clamped_scale_120
        .max(MIN_SCALE_120)
        .div_ceil(120)
        .clamp(1, 4);
    fallback.scaled_nearest_integer(factor)
}

fn default_icon_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home = PathBuf::from(home);
        dirs.push(home.join(".icons"));
        dirs.push(home.join(".local/share/icons"));
    }
    if let Some(xdg_data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(xdg_data_home).join("icons");
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    if let Some(xdg_data_dirs) = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        for base in std::env::split_paths(&xdg_data_dirs) {
            let p = base.join("icons");
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for standard in ["/usr/local/share/icons", "/usr/share/icons"] {
        let p = PathBuf::from(standard);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

fn resolve_theme_chain(primary: &str, search_dirs: &[PathBuf]) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = Vec::new();
    queue.push(primary.to_owned());
    for fallback in ["default", "Adwaita", "breeze", "breeze-dark"] {
        if fallback != primary {
            queue.push(fallback.to_owned());
        }
    }

    let mut idx = 0;
    while idx < queue.len() && chain.len() < MAX_THEME_INHERIT_DEPTH * 2 {
        let name = queue[idx].clone();
        idx += 1;
        if name.is_empty() || !visited.insert(name.clone()) {
            continue;
        }
        chain.push(name.clone());

        for dir in search_dirs {
            let index_path = dir.join(&name).join("index.theme");
            if let Some(inherits) = read_theme_inherits(&index_path) {
                for parent in inherits {
                    if !visited.contains(&parent) {
                        queue.insert(idx, parent);
                    }
                }
                break;
            }
        }
    }
    chain
}

fn read_theme_inherits(path: &Path) -> Option<Vec<String>> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Inherits=") {
            let parents: Vec<String> = rest
                .split([',', ';'])
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !parents.is_empty() {
                return Some(parents);
            }
        }
    }
    None
}

/// Parses an XCursor binary file (`"Xcur"`) and returns the first image frame whose nominal size
/// is closest to `target_size` (preferring sizes `<= target_size` on exact distance ties).
#[must_use]
pub fn parse_xcursor_best_frame(data: &[u8], target_size: u32) -> Option<CursorSprite> {
    parse_xcursor_best_frame_with_nominal(data, target_size).map(|(sprite, _)| sprite)
}

fn parse_xcursor_best_frame_with_nominal(
    data: &[u8],
    target_size: u32,
) -> Option<(CursorSprite, u32)> {
    if data.len() < 16 || &data[0..4] != b"Xcur" {
        return None;
    }
    let header_len = usize::try_from(read_u32_le(data, 4)?).ok()?;
    let ntoc = usize::try_from(read_u32_le(data, 12)?).ok()?;
    if header_len < 16 || header_len > data.len() {
        return None;
    }
    let toc_bytes = ntoc.checked_mul(12)?;
    if header_len.checked_add(toc_bytes)? > data.len() {
        return None;
    }

    // Pick the best matching nominal size among all image TOC entries.
    let mut best_pos: Option<(u32, u32, usize)> = None; // (distance, nominal_size, pos)
    for i in 0..ntoc {
        let off = header_len + i * 12;
        let chunk_type = read_u32_le(data, off)?;
        if chunk_type != XCURSOR_IMAGE_TYPE {
            continue;
        }
        let nominal_size = read_u32_le(data, off + 4)?;
        let pos = usize::try_from(read_u32_le(data, off + 8)?).ok()?;
        let dist = nominal_size.abs_diff(target_size);
        let better = match best_pos {
            None => true,
            Some((best_dist, best_nom, _)) => {
                dist < best_dist || (dist == best_dist && nominal_size < best_nom)
            }
        };
        if better {
            best_pos = Some((dist, nominal_size, pos));
        }
    }

    let (_, best_nominal, pos) = best_pos?;
    // Image chunk header is 9 × u32 (36 bytes):
    // header_len, type, subtype, version, width, height, xhot, yhot, delay.
    if pos.checked_add(36)? > data.len() {
        return None;
    }
    let chunk_header = usize::try_from(read_u32_le(data, pos)?).ok()?;
    let chunk_type = read_u32_le(data, pos + 4)?;
    if chunk_header < 36 || chunk_type != XCURSOR_IMAGE_TYPE {
        return None;
    }
    let width = read_u32_le(data, pos + 16)?;
    let height = read_u32_le(data, pos + 20)?;
    let xhot = i32::try_from(read_u32_le(data, pos + 24)?).ok()?;
    let yhot = i32::try_from(read_u32_le(data, pos + 28)?).ok()?;
    if width == 0 || height == 0 || width > MAX_XCURSOR_IMAGE_DIM || height > MAX_XCURSOR_IMAGE_DIM
    {
        return None;
    }

    let pixel_bytes = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    let pixel_start = pos.checked_add(chunk_header)?;
    let pixel_end = pixel_start.checked_add(pixel_bytes)?;
    if pixel_end > data.len() {
        return None;
    }

    let clamped_xhot = xhot.clamp(0, i32::try_from(width).unwrap_or(1) - 1);
    let clamped_yhot = yhot.clamp(0, i32::try_from(height).unwrap_or(1) - 1);
    Some((
        CursorSprite::from_argb8888_premul(
            width,
            height,
            clamped_xhot,
            clamped_yhot,
            data[pixel_start..pixel_end].to_vec(),
        ),
        best_nominal,
    ))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Generates a crisp built-in fallback [`CursorSprite`] for `icon` when no system XCursor theme
/// file is available.
#[must_use]
pub fn fallback_cursor_sprite(icon: CursorIcon) -> CursorSprite {
    match icon {
        CursorIcon::Pointer => rasterize_ascii_sprite(
            &[
                ".....XX.........",
                "....X..X........",
                "....X..X........",
                "....X..X........",
                "....X..XXX......",
                "....X..X..XXX...",
                "..XXX..X..X..XX.",
                ".X..X..X..X..X.X",
                ".X..X........X.X",
                "..X.X..........X",
                "..X............X",
                "...X...........X",
                "...X..........X.",
                "....X.........X.",
                "....X........X..",
                ".....X.......X..",
                ".....XXXXXXXX...",
                "................",
            ],
            5,
            1,
        ),
        CursorIcon::Text | CursorIcon::VerticalText => rasterize_ascii_sprite(
            &[
                "...XXXX.XXXX....",
                "...X...X...X....",
                "....XXX.XXX.....",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "....XXX.XXX.....",
                "...X...X...X....",
                "...XXXX.XXXX....",
            ],
            7,
            9,
        ),
        CursorIcon::Grab | CursorIcon::Grabbing | CursorIcon::Move | CursorIcon::AllScroll => {
            rasterize_ascii_sprite(
                &[
                    ".......XX.......",
                    "......X..X......",
                    ".....X....X.....",
                    "....XXX..XXX....",
                    "......X..X......",
                    "..XX..X..X..XX..",
                    ".X..XXX..XXX..X.",
                    "X..............X",
                    "X..............X",
                    ".X..XXX..XXX..X.",
                    "..XX..X..X..XX..",
                    "......X..X......",
                    "....XXX..XXX....",
                    ".....X....X.....",
                    "......X..X......",
                    ".......XX.......",
                ],
                7,
                7,
            )
        }
        CursorIcon::EResize
        | CursorIcon::WResize
        | CursorIcon::EwResize
        | CursorIcon::ColResize => rasterize_ascii_sprite(
            &[
                "................",
                "................",
                "................",
                "................",
                "....XX....XX....",
                "...X.X....X.X...",
                "..X..XXXXXX..X..",
                ".X............X.",
                "X..............X",
                ".X............X.",
                "..X..XXXXXX..X..",
                "...X.X....X.X...",
                "....XX....XX....",
                "................",
                "................",
                "................",
            ],
            7,
            8,
        ),
        CursorIcon::NResize
        | CursorIcon::SResize
        | CursorIcon::NsResize
        | CursorIcon::RowResize => rasterize_ascii_sprite(
            &[
                ".......XX.......",
                "......X..X......",
                ".....X....X.....",
                "....X......X....",
                "...XXX....XXX...",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                "...XXX....XXX...",
                "....X......X....",
                ".....X....X.....",
                "......X..X......",
                ".......XX.......",
            ],
            7,
            7,
        ),
        CursorIcon::Crosshair | CursorIcon::Cell => rasterize_ascii_sprite(
            &[
                "......XXX.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "XXXXXXX.XXXXXXX.",
                "X.............X.",
                "XXXXXXX.XXXXXXX.",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......XXX.......",
                "................",
            ],
            7,
            7,
        ),
        _ => {
            let rgba = crate::backend::scene::default_cursor_rgba();
            CursorSprite::from_straight_rgba8(
                u32::try_from(FALLBACK_CURSOR_WIDTH).unwrap_or(16),
                u32::try_from(FALLBACK_CURSOR_HEIGHT).unwrap_or(22),
                0,
                0,
                &rgba,
            )
        }
    }
}

fn rasterize_ascii_sprite(pattern: &[&str], hotspot_x: i32, hotspot_y: i32) -> CursorSprite {
    let h = pattern.len();
    let w = pattern.first().map_or(1, |row| row.len());
    let mut straight = vec![0_u8; w * h * 4];
    for (y, row) in pattern.iter().enumerate() {
        let bytes = row.as_bytes();
        let first_x = bytes.iter().position(|&b| b == b'X');
        let last_x = bytes.iter().rposition(|&b| b == b'X');
        for (x, &ch) in bytes.iter().enumerate() {
            let idx = (y * w + x) * 4;
            if ch == b'X' {
                straight[idx] = 11;
                straight[idx + 1] = 14;
                straight[idx + 2] = 20;
                straight[idx + 3] = 255;
            } else if let (Some(lo), Some(hi)) = (first_x, last_x)
                && x > lo
                && x < hi
            {
                let left_walls = bytes[..x].iter().filter(|&&b| b == b'X').count();
                if left_walls % 2 == 1 {
                    straight[idx] = 244;
                    straight[idx + 1] = 247;
                    straight[idx + 2] = 252;
                    straight[idx + 3] = 255;
                }
            }
        }
    }
    CursorSprite::from_straight_rgba8(
        u32::try_from(w).unwrap_or(16),
        u32::try_from(h).unwrap_or(16),
        hotspot_x,
        hotspot_y,
        &straight,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SyntheticFrame {
        nominal: u32,
        w: u32,
        h: u32,
        xhot: u32,
        yhot: u32,
        bgra: [u8; 4],
    }

    fn build_synthetic_xcursor(frames: &[SyntheticFrame]) -> Vec<u8> {
        let header_len: u32 = 16;
        let ntoc = u32::try_from(frames.len()).expect("frame count fits u32");
        let mut out = Vec::new();
        out.extend_from_slice(b"Xcur");
        out.extend_from_slice(&header_len.to_le_bytes());
        out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        out.extend_from_slice(&ntoc.to_le_bytes());

        let toc_start = out.len();
        out.resize(toc_start + frames.len() * 12, 0);

        for (i, frame) in frames.iter().enumerate() {
            let pos = u32::try_from(out.len()).expect("pos fits u32");
            let toc_off = toc_start + i * 12;
            out[toc_off..toc_off + 4].copy_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
            out[toc_off + 4..toc_off + 8].copy_from_slice(&frame.nominal.to_le_bytes());
            out[toc_off + 8..toc_off + 12].copy_from_slice(&pos.to_le_bytes());

            out.extend_from_slice(&36_u32.to_le_bytes());
            out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
            out.extend_from_slice(&frame.nominal.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
            out.extend_from_slice(&frame.w.to_le_bytes());
            out.extend_from_slice(&frame.h.to_le_bytes());
            out.extend_from_slice(&frame.xhot.to_le_bytes());
            out.extend_from_slice(&frame.yhot.to_le_bytes());
            out.extend_from_slice(&50_u32.to_le_bytes());
            for _ in 0..(frame.w * frame.h) {
                out.extend_from_slice(&frame.bgra);
            }
        }
        out
    }

    #[test]
    fn parse_xcursor_selects_closest_nominal_size_and_swizzles_bgra_to_rgba() {
        let data = build_synthetic_xcursor(&[
            SyntheticFrame {
                nominal: 24,
                w: 24,
                h: 24,
                xhot: 7,
                yhot: 5,
                bgra: [0x10, 0x20, 0x30, 0xff],
            },
            SyntheticFrame {
                nominal: 48,
                w: 48,
                h: 48,
                xhot: 14,
                yhot: 10,
                bgra: [0x40, 0x50, 0x60, 0xff],
            },
        ]);
        let sprite = parse_xcursor_best_frame(&data, 24).expect("parse 24px frame");
        assert_eq!((sprite.width, sprite.height), (24, 24));
        assert_eq!((sprite.hotspot_x, sprite.hotspot_y), (7, 5));
        assert_eq!(&sprite.argb8888_premul[0..4], &[0x10, 0x20, 0x30, 0xff]);
        assert_eq!(&sprite.rgba8_premul[0..4], &[0x30, 0x20, 0x10, 0xff]);
    }

    #[test]
    fn parse_xcursor_rejects_corrupt_and_oversized_headers() {
        assert!(parse_xcursor_best_frame(b"not-xcur", 24).is_none());
        let huge = build_synthetic_xcursor(&[SyntheticFrame {
            nominal: 24,
            w: 512,
            h: 512,
            xhot: 0,
            yhot: 0,
            bgra: [0, 0, 0, 255],
        }]);
        assert!(parse_xcursor_best_frame(&huge, 24).is_none());
    }

    #[test]
    fn cursor_theme_cache_returns_distinct_sprites_for_default_and_pointer() {
        let mut cache = CursorThemeCache::new("nonexistent-theme".to_owned(), 24, Vec::new());
        let def = cache.get(CursorIcon::Default).clone();
        let ptr = cache.get(CursorIcon::Pointer).clone();
        assert_ne!(
            def.rgba8_premul, ptr.rgba8_premul,
            "Pointer (hand) fallback sprite must differ from Default arrow"
        );
        assert_eq!((ptr.hotspot_x, ptr.hotspot_y), (5, 1));
    }

    #[test]
    fn cursor_theme_cache_follows_index_theme_inherits() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let default_dir = tmp.path().join("default");
        fs::create_dir_all(&default_dir).expect("mkdir default");
        fs::write(
            default_dir.join("index.theme"),
            "[Icon Theme]\nInherits=MyTheme\n",
        )
        .expect("write index.theme");
        let cursors_dir = tmp.path().join("MyTheme/cursors");
        fs::create_dir_all(&cursors_dir).expect("mkdir cursors");
        let bytes = build_synthetic_xcursor(&[SyntheticFrame {
            nominal: 24,
            w: 24,
            h: 24,
            xhot: 7,
            yhot: 5,
            bgra: [1, 2, 3, 255],
        }]);
        fs::write(cursors_dir.join("pointer"), bytes).expect("write pointer cursor");

        let mut cache =
            CursorThemeCache::new("default".to_owned(), 24, vec![tmp.path().to_path_buf()]);
        let sprite = cache.get(CursorIcon::Pointer);
        assert_eq!((sprite.width, sprite.height), (24, 24));
        assert_eq!((sprite.hotspot_x, sprite.hotspot_y), (7, 5));
        assert_eq!(&sprite.rgba8_premul[0..4], &[3, 2, 1, 255]);
    }

    #[test]
    fn scaled_cursor_size_px_rounds_and_clamps_correctly() {
        assert_eq!(scaled_cursor_size_px(24, 120), 24);
        assert_eq!(scaled_cursor_size_px(24, 150), 30);
        assert_eq!(scaled_cursor_size_px(24, 180), 36);
        assert_eq!(scaled_cursor_size_px(24, 240), 48);
        assert_eq!(scaled_cursor_size_px(24, 360), 72);
        assert_eq!(scaled_cursor_size_px(24, 60), 16); // clamped to min 16
        assert_eq!(scaled_cursor_size_px(64, 600), 256); // clamped to max 256
    }

    #[test]
    fn get_scaled_bilinear_upscales_missing_theme_size_and_scales_hotspot() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cursors_dir = tmp.path().join("Only24/cursors");
        fs::create_dir_all(&cursors_dir).expect("mkdir cursors");
        let bytes = build_synthetic_xcursor(&[SyntheticFrame {
            nominal: 24,
            w: 24,
            h: 24,
            xhot: 7,
            yhot: 5,
            bgra: [0x10, 0x20, 0x30, 0xff],
        }]);
        fs::write(cursors_dir.join("default"), bytes).expect("write default cursor");

        let mut cache =
            CursorThemeCache::new("Only24".to_owned(), 24, vec![tmp.path().to_path_buf()]);

        // 1.0x hits exact 24px frame without scaling.
        let s1 = cache.get_scaled(CursorIcon::Default, 120).clone();
        assert_eq!((s1.width, s1.height), (24, 24));
        assert_eq!((s1.hotspot_x, s1.hotspot_y), (7, 5));

        // 1.5x (180/120 -> 36px) bilinearly scales the 24px frame and hotspot (7*1.5=10.5->11, 5*1.5=7.5->8).
        let s15 = cache.get_scaled(CursorIcon::Default, 180).clone();
        assert_eq!((s15.width, s15.height), (36, 36));
        assert_eq!((s15.hotspot_x, s15.hotspot_y), (11, 8));
        assert_eq!(s15.rgba8_premul.len(), 36 * 36 * 4);
        assert_eq!(s15.argb8888_premul.len(), 36 * 36 * 4);
        assert_eq!(&s15.rgba8_premul[0..4], &[0x30, 0x20, 0x10, 0xff]);
        assert_eq!(&s15.argb8888_premul[0..4], &[0x10, 0x20, 0x30, 0xff]);

        // 2.0x (240/120 -> 48px) doubles dimensions and hotspot exactly.
        let s2 = cache.get_scaled(CursorIcon::Default, 240).clone();
        assert_eq!((s2.width, s2.height), (48, 48));
        assert_eq!((s2.hotspot_x, s2.hotspot_y), (14, 10));
    }

    #[test]
    fn get_scaled_upscales_fallback_sprites_proportionally() {
        let mut cache = CursorThemeCache::new("missing-theme".to_owned(), 24, Vec::new());

        let ptr_1x = cache.get_scaled(CursorIcon::Pointer, 120).clone();
        assert_eq!((ptr_1x.width, ptr_1x.height), (16, 18));
        assert_eq!((ptr_1x.hotspot_x, ptr_1x.hotspot_y), (5, 1));

        let ptr_2x = cache.get_scaled(CursorIcon::Pointer, 240).clone();
        assert_eq!((ptr_2x.width, ptr_2x.height), (32, 36));
        assert_eq!((ptr_2x.hotspot_x, ptr_2x.hotspot_y), (10, 2));

        let def_2x = cache.get_scaled(CursorIcon::Default, 240).clone();
        assert_eq!((def_2x.width, def_2x.height), (32, 44));
        assert_eq!((def_2x.hotspot_x, def_2x.hotspot_y), (0, 0));
    }

    #[test]
    fn scaled_bilinear_interpolates_premultiplied_alpha_without_bleed() {
        // 2x1 sprite: left pixel opaque white (255,255,255,255), right pixel transparent (0,0,0,0).
        let straight = [255_u8, 255, 255, 255, 0, 0, 0, 0];
        let sprite = CursorSprite::from_straight_rgba8(2, 1, 1, 0, &straight);
        let scaled = sprite.scaled_bilinear(4, 2);
        assert_eq!((scaled.width, scaled.height), (4, 2));
        // Every pixel must maintain premultiplied invariant (r, g, b <= a) and RGBA/ARGB consistency.
        for (rgba, argb) in scaled
            .rgba8_premul
            .as_chunks::<4>()
            .0
            .iter()
            .zip(scaled.argb8888_premul.as_chunks::<4>().0.iter())
        {
            assert!(rgba[0] <= rgba[3] && rgba[1] <= rgba[3] && rgba[2] <= rgba[3]);
            assert_eq!([rgba[2], rgba[1], rgba[0], rgba[3]], *argb);
        }
        // Leftmost pixel stays opaque white, rightmost pixel stays fully transparent.
        assert_eq!(&scaled.rgba8_premul[0..4], &[255, 255, 255, 255]);
        assert_eq!(&scaled.rgba8_premul[12..16], &[0, 0, 0, 0]);
        // Interior pixels have smooth intermediate alpha > 0 and < 255.
        let mid_alpha = scaled.rgba8_premul[7];
        assert!(mid_alpha > 0 && mid_alpha < 255);
    }

    #[test]
    fn cursor_sprite_transformed_covers_all_eight_wayland_ccw_transforms() {
        // Build an asymmetric 4x3 sprite where every pixel `(x, y)` encodes `(x, y)` uniquely
        // in RGBA = [x*50, y*70, x*10 + y*20, 255], with asymmetric hotspot `(1, 0)`.
        let w = 4_u32;
        let h = 3_u32;
        let mut straight = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                straight.extend_from_slice(&[
                    u8::try_from(x * 50).expect("r fits u8"),
                    u8::try_from(y * 70).expect("g fits u8"),
                    u8::try_from(x * 10 + y * 20).expect("b fits u8"),
                    255,
                ]);
            }
        }
        let sprite = CursorSprite::from_straight_rgba8(w, h, 1, 0, &straight);
        let pixel_at = |s: &CursorSprite, x: u32, y: u32| -> [u8; 4] {
            let idx = ((y as usize) * (s.width as usize) + (x as usize)) * 4;
            [
                s.rgba8_premul[idx],
                s.rgba8_premul[idx + 1],
                s.rgba8_premul[idx + 2],
                s.rgba8_premul[idx + 3],
            ]
        };
        let hotspot_pixel = pixel_at(&sprite, 1, 0);

        // Expected dimensions and remapped hotspot for `(hx=1, hy=0)` on `(w=4, h=3)`:
        // - Normal:     (4, 3), (1, 0)
        // - Rotate90:   (3, 4), (y=0, w-1-x=2)       = (0, 2)
        // - Rotate180:  (4, 3), (w-1-x=2, h-1-y=2)   = (2, 2)
        // - Rotate270:  (3, 4), (h-1-y=2, x=1)       = (2, 1)
        // - Flipped:    (4, 3), (w-1-x=2, y=0)       = (2, 0)
        // - Flipped90:  (3, 4), (y=0, x=1)           = (0, 1)
        // - Flipped180: (4, 3), (x=1, h-1-y=2)       = (1, 2)
        // - Flipped270: (3, 4), (h-1-y=2, w-1-x=2)   = (2, 2)
        let cases = [
            (OutputTransform::Normal, (4, 3), (1, 0)),
            (OutputTransform::Rotate90, (3, 4), (0, 2)),
            (OutputTransform::Rotate180, (4, 3), (2, 2)),
            (OutputTransform::Rotate270, (3, 4), (2, 1)),
            (OutputTransform::Flipped, (4, 3), (2, 0)),
            (OutputTransform::Flipped90, (3, 4), (0, 1)),
            (OutputTransform::Flipped180, (4, 3), (1, 2)),
            (OutputTransform::Flipped270, (3, 4), (2, 2)),
        ];

        for (transform, expected_size, expected_hotspot) in cases {
            let t = sprite.transformed(transform);
            assert_eq!(
                (t.width, t.height),
                expected_size,
                "dimensions mismatch for {transform:?}"
            );
            assert_eq!(
                (t.hotspot_x, t.hotspot_y),
                expected_hotspot,
                "hotspot mismatch for {transform:?}"
            );
            // The pixel located at the remapped hotspot MUST equal the original hotspot pixel.
            let remapped_px = pixel_at(
                &t,
                u32::try_from(t.hotspot_x).expect("non-negative hx"),
                u32::try_from(t.hotspot_y).expect("non-negative hy"),
            );
            assert_eq!(
                remapped_px, hotspot_pixel,
                "hotspot pixel content drifted under {transform:?}"
            );
            // Verify RGBA8 <-> ARGB8888 consistency on every pixel.
            for (rgba, argb) in t
                .rgba8_premul
                .as_chunks::<4>()
                .0
                .iter()
                .zip(t.argb8888_premul.as_chunks::<4>().0.iter())
            {
                assert_eq!([rgba[2], rgba[1], rgba[0], rgba[3]], *argb);
            }
        }

        // Dihedral group identities (validating full pixel matrix + hotspot algebra):
        let r90 = sprite.transformed(OutputTransform::Rotate90);
        let r180 = sprite.transformed(OutputTransform::Rotate180);
        let r270 = sprite.transformed(OutputTransform::Rotate270);
        assert_eq!(r90.transformed(OutputTransform::Rotate90), r180);
        assert_eq!(r180.transformed(OutputTransform::Rotate90), r270);
        assert_eq!(r270.transformed(OutputTransform::Rotate90), sprite);
        assert_eq!(r90.transformed(OutputTransform::Rotate270), sprite);
        assert_eq!(r180.transformed(OutputTransform::Rotate180), sprite);

        let flipped = sprite.transformed(OutputTransform::Flipped);
        assert_eq!(
            flipped.transformed(OutputTransform::Rotate90),
            sprite.transformed(OutputTransform::Flipped90)
        );
        assert_eq!(
            flipped.transformed(OutputTransform::Rotate180),
            sprite.transformed(OutputTransform::Flipped180)
        );
        assert_eq!(
            flipped.transformed(OutputTransform::Rotate270),
            sprite.transformed(OutputTransform::Flipped270)
        );
        for flip in [
            OutputTransform::Flipped,
            OutputTransform::Flipped90,
            OutputTransform::Flipped180,
            OutputTransform::Flipped270,
        ] {
            assert_eq!(
                sprite.transformed(flip).transformed(flip),
                sprite,
                "{flip:?} must be an involution"
            );
        }
    }

    #[test]
    fn get_for_scale_picks_native_hidpi_frames_from_multisize_xcursor() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cursors_dir = tmp.path().join("MultiScale/cursors");
        fs::create_dir_all(&cursors_dir).expect("mkdir cursors");
        let bytes = build_synthetic_xcursor(&[
            SyntheticFrame {
                nominal: 24,
                w: 24,
                h: 24,
                xhot: 7,
                yhot: 5,
                bgra: [0x11, 0x22, 0x33, 0xff],
            },
            SyntheticFrame {
                nominal: 36,
                w: 36,
                h: 36,
                xhot: 11,
                yhot: 8,
                bgra: [0x44, 0x55, 0x66, 0xff],
            },
            SyntheticFrame {
                nominal: 48,
                w: 48,
                h: 48,
                xhot: 14,
                yhot: 10,
                bgra: [0x77, 0x88, 0x99, 0xff],
            },
        ]);
        fs::write(cursors_dir.join("default"), bytes).expect("write multisize default");

        let mut cache =
            CursorThemeCache::new("MultiScale".to_owned(), 24, vec![tmp.path().to_path_buf()]);

        let s1 = cache.get_for_scale(CursorIcon::Default, 120).clone();
        assert_eq!((s1.width, s1.height), (24, 24));
        assert_eq!((s1.hotspot_x, s1.hotspot_y), (7, 5));
        assert_eq!((s1.logical_width, s1.logical_height), (24, 24));
        assert_eq!((s1.logical_hotspot_x, s1.logical_hotspot_y), (7, 5));
        assert_eq!(s1.scale_120, 120);
        assert_eq!(&s1.argb8888_premul[0..4], &[0x11, 0x22, 0x33, 0xff]);

        let s15 = cache.get_for_scale(CursorIcon::Default, 180).clone();
        assert_eq!((s15.width, s15.height), (36, 36));
        assert_eq!((s15.hotspot_x, s15.hotspot_y), (11, 8));
        assert_eq!((s15.logical_width, s15.logical_height), (24, 24));
        assert_eq!((s15.logical_hotspot_x, s15.logical_hotspot_y), (7, 5));
        assert_eq!(s15.scale_120, 180);
        assert_eq!(&s15.argb8888_premul[0..4], &[0x44, 0x55, 0x66, 0xff]);

        let s2 = cache.get_for_scale(CursorIcon::Default, 240).clone();
        assert_eq!((s2.width, s2.height), (48, 48));
        assert_eq!((s2.hotspot_x, s2.hotspot_y), (14, 10));
        assert_eq!((s2.logical_width, s2.logical_height), (24, 24));
        assert_eq!((s2.logical_hotspot_x, s2.logical_hotspot_y), (7, 5));
        assert_eq!(s2.scale_120, 240);
        assert_eq!(&s2.argb8888_premul[0..4], &[0x77, 0x88, 0x99, 0xff]);
    }

    #[test]
    fn reload_clears_cache_bumps_generation_and_skips_noop() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let theme_a = tmp.path().join("ThemeA/cursors");
        let theme_b = tmp.path().join("ThemeB/cursors");
        fs::create_dir_all(&theme_a).expect("mkdir ThemeA");
        fs::create_dir_all(&theme_b).expect("mkdir ThemeB");

        let bytes_a = build_synthetic_xcursor(&[SyntheticFrame {
            nominal: 24,
            w: 24,
            h: 24,
            xhot: 2,
            yhot: 3,
            bgra: [0xaa, 0x00, 0x00, 0xff],
        }]);
        let bytes_b = build_synthetic_xcursor(&[
            SyntheticFrame {
                nominal: 24,
                w: 24,
                h: 24,
                xhot: 4,
                yhot: 5,
                bgra: [0x00, 0xbb, 0x00, 0xff],
            },
            SyntheticFrame {
                nominal: 32,
                w: 32,
                h: 32,
                xhot: 6,
                yhot: 7,
                bgra: [0x00, 0x00, 0xcc, 0xff],
            },
        ]);
        fs::write(theme_a.join("default"), bytes_a).expect("write ThemeA default");
        fs::write(theme_b.join("default"), bytes_b).expect("write ThemeB default");

        let mut cache =
            CursorThemeCache::new("  ThemeA  ".to_owned(), 24, vec![tmp.path().to_path_buf()]);
        assert_eq!(cache.theme_name(), "ThemeA");
        assert_eq!(cache.target_size(), 24);
        assert_eq!(cache.generation(), 0);

        let before = cache.get(CursorIcon::Default).clone();
        assert_eq!(&before.argb8888_premul[0..4], &[0xaa, 0x00, 0x00, 0xff]);
        assert!(!cache.sprites.is_empty());

        // Identical normalized (theme, clamped_size) is a no-op.
        assert!(!cache.reload("ThemeA".to_owned(), 24));
        assert_eq!(cache.generation(), 0);
        assert!(!cache.sprites.is_empty());

        // Switching theme clears sprites, bumps generation, and reloads from ThemeB.
        assert!(cache.reload("ThemeB".to_owned(), 24));
        assert_eq!(cache.theme_name(), "ThemeB");
        assert_eq!(cache.target_size(), 24);
        assert_eq!(cache.generation(), 1);
        assert!(cache.sprites.is_empty());
        let after_theme = cache.get(CursorIcon::Default).clone();
        assert_eq!((after_theme.width, after_theme.height), (24, 24));
        assert_eq!(
            &after_theme.argb8888_premul[0..4],
            &[0x00, 0xbb, 0x00, 0xff]
        );

        // Changing size clears sprites, bumps generation, and selects 32px frame.
        assert!(cache.reload("ThemeB".to_owned(), 32));
        assert_eq!(cache.target_size(), 32);
        assert_eq!(cache.generation(), 2);
        assert!(cache.sprites.is_empty());
        let after_size = cache.get(CursorIcon::Default).clone();
        assert_eq!((after_size.width, after_size.height), (32, 32));
        assert_eq!((after_size.hotspot_x, after_size.hotspot_y), (6, 7));
        assert_eq!(&after_size.argb8888_premul[0..4], &[0x00, 0x00, 0xcc, 0xff]);

        // Empty/whitespace theme normalizes to "default" and out-of-range size clamps to 16..=64.
        assert!(cache.reload("   ".to_owned(), 999));
        assert_eq!(cache.theme_name(), "default");
        assert_eq!(cache.target_size(), MAX_CURSOR_SIZE);
        assert_eq!(cache.generation(), 3);
        assert!(!cache.reload(String::new(), 120));
        assert_eq!(cache.generation(), 3);

        assert!(cache.reload("default".to_owned(), 4));
        assert_eq!(cache.target_size(), MIN_CURSOR_SIZE);
        assert_eq!(cache.generation(), 4);
    }

    #[test]
    fn hidpi_fallback_uses_crisp_nearest_neighbor_integer_upscaling() {
        let mut cache = CursorThemeCache::new("missing-theme".to_owned(), 24, Vec::new());

        let base = cache.get_for_scale(CursorIcon::Pointer, 120).clone();
        assert_eq!((base.width, base.height), (16, 18));
        assert_eq!((base.hotspot_x, base.hotspot_y), (5, 1));
        assert_eq!((base.logical_width, base.logical_height), (16, 18));
        assert_eq!((base.logical_hotspot_x, base.logical_hotspot_y), (5, 1));
        assert_eq!(base.scale_120, 120);

        // 1.5x (180) rounds up to 2x nearest-neighbor integer upscale for sharp edges.
        let s15 = cache.get_for_scale(CursorIcon::Pointer, 180).clone();
        assert_eq!((s15.width, s15.height), (32, 36));
        assert_eq!((s15.hotspot_x, s15.hotspot_y), (10, 2));
        assert_eq!((s15.logical_width, s15.logical_height), (16, 18));
        assert_eq!((s15.logical_hotspot_x, s15.logical_hotspot_y), (5, 1));
        assert_eq!(s15.scale_120, 240);

        // 2.0x (240) produces crisp 2x2 replicated blocks with zero intermediate blurred alpha.
        let s2 = cache.get_for_scale(CursorIcon::Pointer, 240).clone();
        assert_eq!(s2, s15);
        for px in s2.rgba8_premul.as_chunks::<4>().0 {
            assert!(
                px[3] == 0 || px[3] == 255,
                "nearest-neighbor fallback must remain crisp (found alpha={})",
                px[3]
            );
        }

        // Verify exact 2x2 block replication against base sprite.
        for sy in 0..base.height {
            for sx in 0..base.width {
                let src_idx = ((sy as usize) * (base.width as usize) + (sx as usize)) * 4;
                let src_px = &base.rgba8_premul[src_idx..src_idx + 4];
                for oy in 0..2_u32 {
                    for ox in 0..2_u32 {
                        let dx = sx * 2 + ox;
                        let dy = sy * 2 + oy;
                        let dst_idx = ((dy as usize) * (s2.width as usize) + (dx as usize)) * 4;
                        assert_eq!(&s2.rgba8_premul[dst_idx..dst_idx + 4], src_px);
                    }
                }
            }
        }

        // 3.0x (360) produces 3x integer upscale with proportionally scaled hotspots.
        let s3 = cache.get_for_scale(CursorIcon::Pointer, 360).clone();
        assert_eq!((s3.width, s3.height), (48, 54));
        assert_eq!((s3.hotspot_x, s3.hotspot_y), (15, 3));
        assert_eq!((s3.logical_width, s3.logical_height), (16, 18));
        assert_eq!((s3.logical_hotspot_x, s3.logical_hotspot_y), (5, 1));
        assert_eq!(s3.scale_120, 360);
    }

    #[test]
    fn effective_cursor_config_with_env_applies_precedence_and_clamping() {
        // 1. Explicit input.toml fields beat env vars and get trimmed/clamped.
        let explicit = CursorConfig {
            theme: Some("  Bibata-Modern-Classic  ".to_owned()),
            size: Some(96),
            hide_when_typing: false,
            inactive_timeout_ms: 0,
        };
        assert_eq!(
            effective_cursor_config_with_env(&explicit, Some("Adwaita"), Some("32")),
            ("Bibata-Modern-Classic".to_owned(), MAX_CURSOR_SIZE)
        );

        // 2. Empty/whitespace input.toml theme falls back to env; explicit tiny size clamps to 16.
        let mixed = CursorConfig {
            theme: Some("   ".to_owned()),
            size: Some(4),
            hide_when_typing: false,
            inactive_timeout_ms: 0,
        };
        assert_eq!(
            effective_cursor_config_with_env(&mixed, Some("  breeze  "), Some("48")),
            ("breeze".to_owned(), MIN_CURSOR_SIZE)
        );

        // 3. Unset input.toml falls back to env vars with size clamping.
        let empty = CursorConfig::default();
        assert_eq!(
            effective_cursor_config_with_env(&empty, Some("Adwaita"), Some("36")),
            ("Adwaita".to_owned(), 36)
        );
        assert_eq!(
            effective_cursor_config_with_env(&empty, Some("Adwaita"), Some("128")),
            ("Adwaita".to_owned(), MAX_CURSOR_SIZE)
        );
        assert_eq!(
            effective_cursor_config_with_env(&empty, Some("Adwaita"), Some("8")),
            ("Adwaita".to_owned(), MIN_CURSOR_SIZE)
        );

        // 4. Missing or invalid env falls back to defaults ("default", 24).
        assert_eq!(
            effective_cursor_config_with_env(&empty, Some("   "), Some("not-a-number")),
            ("default".to_owned(), DEFAULT_CURSOR_SIZE)
        );
        assert_eq!(
            effective_cursor_config_with_env(&empty, None, None),
            ("default".to_owned(), DEFAULT_CURSOR_SIZE)
        );
    }
}
