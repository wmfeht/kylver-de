// SPDX-License-Identifier: MIT

//! Native capture bounds and output-local screencopy scaling.

use crate::{backend::scene::OutputRenderTargetSpec, output_registry::ManagedOutput};
use kylver_core::{Rect as CoreRect, Size as CoreSize, WindowId};
use kylver_gpu::{CaptureCropRect, OutputTransform, logical_rect_to_physical_transformed};
use kylver_protocol::ipc::{CaptureTarget, WindowSummary};

pub(super) fn clamp_region_to_crop(region: [i32; 4], out_w: u32, out_h: u32) -> CaptureCropRect {
    let max_x = i32::try_from(out_w.saturating_sub(1)).unwrap_or(i32::MAX);
    let max_y = i32::try_from(out_h.saturating_sub(1)).unwrap_or(i32::MAX);
    let out_w_i32 = i32::try_from(out_w).unwrap_or(i32::MAX);
    let out_h_i32 = i32::try_from(out_h).unwrap_or(i32::MAX);

    let rx = region[0].clamp(0, max_x);
    let ry = region[1].clamp(0, max_y);
    let rw = region[2].clamp(1, (out_w_i32 - rx).max(1));
    let rh = region[3].clamp(1, (out_h_i32 - ry).max(1));

    CaptureCropRect::new(
        u32::try_from(rx).unwrap_or(0),
        u32::try_from(ry).unwrap_or(0),
        u32::try_from(rw).unwrap_or(1),
        u32::try_from(rh).unwrap_or(1),
    )
}

/// Converts a clamped output-local logical rectangle into `[x, y, width, height]` integer coords.
#[must_use]
pub(crate) fn logical_rect_to_region(rect: CoreRect) -> [i32; 4] {
    [
        rect.x.round() as i32,
        rect.y.round() as i32,
        (rect.width.round() as i32).max(1),
        (rect.height.round() as i32).max(1),
    ]
}

/// Rounds a physical window crop to even dimensions `>= 2` strictly within `physical_size`.
pub(crate) fn even_physical_crop(
    crop: CaptureCropRect,
    physical_size: (u32, u32),
) -> Result<CaptureCropRect, String> {
    let (out_w, out_h) = physical_size;
    if out_w < 2 || out_h < 2 {
        return Err(format!(
            "capture output dimensions must be at least 2x2 for even-dimension video capture (got {out_w}x{out_h})"
        ));
    }
    let w = (crop.width & !1).max(2).min(out_w & !1);
    let h = (crop.height & !1).max(2).min(out_h & !1);
    let x = crop.x.min(out_w - w);
    let y = crop.y.min(out_h - h);
    Ok(CaptureCropRect::new(x, y, w, h))
}

/// Places a fixed `(width, height)` video crop at `(crop.x, crop.y)`, clamped strictly inside
/// `output_size`. Returns `None` if `output_size` is smaller than the active encoder pipe.
#[must_use]
pub(crate) fn fit_fixed_size_crop(
    crop: CaptureCropRect,
    width: u32,
    height: u32,
    output_size: (u32, u32),
) -> Option<CaptureCropRect> {
    if output_size.0 < width || output_size.1 < height {
        return None;
    }
    Some(CaptureCropRect::new(
        crop.x.min(output_size.0 - width),
        crop.y.min(output_size.1 - height),
        width,
        height,
    ))
}

/// Resolves a [`CaptureTarget`] into clamped output-local `[x, y, width, height]` bounds and an
/// optional single-window isolation [`WindowId`].
///
/// When `even_dimensions` is `true` (required for H.264 YUV420P video encoding), width and height
/// are adjusted to even integers `>= 2` while remaining strictly within `output_size`.
///
/// # Errors
/// Returns an error if `output_size` is non-positive (or smaller than `2x2` when
/// `even_dimensions` is `true`), if a target window does not exist or has empty geometry, if a
/// target region has zero width or height, or if the target does not intersect `output_size`.
pub fn resolve_target_region(
    target: CaptureTarget,
    output_size: CoreSize,
    windows: &[WindowSummary],
    even_dimensions: bool,
) -> Result<([i32; 4], Option<WindowId>), String> {
    validate_output(output_size, even_dimensions)?;
    let (raw_bounds, only_window) = target_bounds(target, output_size, windows)?;
    let out_w = output_size.width;
    let out_h = output_size.height;
    let out_w_i64 = i64::from(out_w);
    let out_h_i64 = i64::from(out_h);

    let ix0 = raw_bounds[0].max(0);
    let iy0 = raw_bounds[1].max(0);
    let ix1 = raw_bounds[2].min(out_w_i64);
    let iy1 = raw_bounds[3].min(out_h_i64);

    if ix1 <= ix0 || iy1 <= iy0 {
        return Err("capture target does not intersect output bounds".to_owned());
    }

    let x0 =
        i32::try_from(ix0).map_err(|_| "resolved capture origin x out of i32 range".to_owned())?;
    let y0 =
        i32::try_from(iy0).map_err(|_| "resolved capture origin y out of i32 range".to_owned())?;
    let mut w = i32::try_from(ix1 - ix0)
        .map_err(|_| "resolved capture width out of i32 range".to_owned())?;
    let mut h = i32::try_from(iy1 - iy0)
        .map_err(|_| "resolved capture height out of i32 range".to_owned())?;

    if even_dimensions {
        w = (w & !1).max(2);
        h = (h & !1).max(2);
        let x = x0.min(out_w - w);
        let y = y0.min(out_h - h);
        return Ok(([x, y, w, h], only_window));
    }
    Ok(([x0, y0, w, h], only_window))
}

fn validate_output(output_size: CoreSize, even_dimensions: bool) -> Result<(), String> {
    let out_w = output_size.width;
    let out_h = output_size.height;
    if out_w <= 0 || out_h <= 0 {
        return Err(format!(
            "capture output dimensions must be positive (got {out_w}x{out_h})"
        ));
    }
    if even_dimensions && out_w.min(out_h) < 2 {
        return Err(format!(
            "capture output dimensions must be at least 2x2 for even-dimension video capture (got {out_w}x{out_h})"
        ));
    }

    Ok(())
}

fn target_bounds(
    target: CaptureTarget,
    output_size: CoreSize,
    windows: &[WindowSummary],
) -> Result<([i64; 4], Option<WindowId>), String> {
    let out_w_i64 = i64::from(output_size.width);
    let out_h_i64 = i64::from(output_size.height);
    Ok(match target {
        CaptureTarget::FullScreen => ([0_i64, 0_i64, out_w_i64, out_h_i64], None),
        CaptureTarget::Region {
            x,
            y,
            width,
            height,
        } => {
            if width == 0 || height == 0 {
                return Err("capture region width and height must be positive".to_owned());
            }
            let rx0 = i64::from(x);
            let ry0 = i64::from(y);
            (
                [rx0, ry0, rx0 + i64::from(width), ry0 + i64::from(height)],
                None,
            )
        }

        CaptureTarget::Window { id } => (window_bounds(id, windows)?, Some(WindowId(id))),
    })
}

fn window_bounds(id: u64, windows: &[WindowSummary]) -> Result<[i64; 4], String> {
    let win = windows
        .iter()
        .find(|w| w.id == id)
        .ok_or_else(|| format!("window {id} not found for capture"))?;
    if win.stashed {
        return Err(format!("window {id} is stashed"));
    }
    if win.geometry[2] <= 0 || win.geometry[3] <= 0 {
        return Err(format!("window {id} has no visible geometry to capture"));
    }
    let rx0 = i64::from(win.geometry[0]);
    let ry0 = i64::from(win.geometry[1]);

    Ok([
        rx0,
        ry0,
        rx0 + i64::from(win.geometry[2]),
        ry0 + i64::from(win.geometry[3]),
    ])
}

pub(crate) fn output_render_target_spec(managed: &ManagedOutput) -> OutputRenderTargetSpec {
    let scale =
        f32::from(u16::try_from(managed.info.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0;
    OutputRenderTargetSpec {
        output_id: managed.id,
        logical_rect: managed.logical_rect,
        physical_size: (managed.info.width.max(1), managed.info.height.max(1)),
        scale,
        transform: OutputTransform::from_quarter_turns(managed.info.transform),
        mirror_source: managed.mirror_of,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    }
}

pub(super) struct OutputMapping {
    pub(super) logical_size: CoreSize,
    pub(super) physical_size: (u32, u32),
    pub(super) scale: f32,
    pub(super) transform: OutputTransform,
}

impl OutputMapping {
    pub(super) fn map_region(self, region: [i32; 4]) -> Option<[i32; 4]> {
        let Self {
            logical_size,
            physical_size,
            scale,
            transform,
        } = self;
        let [x, y, width, height] = region;
        let log_w = i64::from(logical_size.width.max(1));
        let log_h = i64::from(logical_size.height.max(1));

        validate_span(x, width, log_w)?;
        validate_span(y, height, log_h)?;
        let phys_w = i64::from(physical_size.0.max(1));
        let phys_h = i64::from(physical_size.1.max(1));

        if transform == OutputTransform::Normal && (phys_w, phys_h) == (log_w, log_h) {
            return Some([x, y, width, height]);
        }

        let phys_rect = logical_rect_to_physical_transformed(
            CoreRect::new(x as f32, y as f32, width as f32, height as f32),
            [log_w as f32, log_h as f32],
            (physical_size.0.max(1), physical_size.1.max(1)),
            scale,
            transform,
        );

        pixel_bounds(phys_rect, phys_w, phys_h)
    }
}

fn validate_span(start: i32, length: i32, limit: i64) -> Option<()> {
    if start < 0 || length <= 0 {
        return None;
    }
    (i64::from(start).checked_add(i64::from(length))? <= limit).then_some(())
}

fn pixel_bounds(phys_rect: CoreRect, phys_w: i64, phys_h: i64) -> Option<[i32; 4]> {
    if phys_rect.width <= 0.0 || phys_rect.height <= 0.0 {
        return None;
    }
    // Absorb minor f32 rounding noise (< 1e-3 px up to 8K) without altering genuine fractional
    // pixel coverage (minimum scale_120 step is 1/120 ~= 0.0083 px).
    const EPS: f32 = 1e-3;
    let px0 = ((phys_rect.x + EPS).floor() as i64).clamp(0, phys_w - 1);
    let py0 = ((phys_rect.y + EPS).floor() as i64).clamp(0, phys_h - 1);
    let px1 = ((phys_rect.x + phys_rect.width - EPS).ceil() as i64).clamp(px0 + 1, phys_w);
    let py1 = ((phys_rect.y + phys_rect.height - EPS).ceil() as i64).clamp(py0 + 1, phys_h);
    Some([
        i32::try_from(px0).ok()?,
        i32::try_from(py0).ok()?,
        i32::try_from(px1 - px0).ok()?,
        i32::try_from(py1 - py0).ok()?,
    ])
}
