// SPDX-License-Identifier: MIT

//! DRM plane transform, logical-to-physical coordinate, hotspot, and scanout rectangle helpers.

use kylver_core::Rect;
use kylver_gpu::{OutputScanoutCaps, OutputTransform};
use smithay::utils::{Physical, Rectangle, Transform};

/// Pure plan specifying how a plane transform is split between KMS hardware `"rotation"` and
/// compositor/sprite pre-rotation so buffers are never double-rotated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlaneTransformPlan {
    /// Transform to pass on KMS `PlaneConfig::transform`.
    pub(super) kms_transform: Transform,
    /// Residual transform that must be pre-baked into the buffer (`OutputTransform::Normal` when
    /// the buffer already matches physical orientation or KMS hardware handles rotation).
    pub(super) pre_rotate: OutputTransform,
}

/// Inputs for mapping an output-local logical point into physical CRTC pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LogicalPointTransform {
    pub(super) local_x: f64,
    pub(super) local_y: f64,
    pub(super) scale: f64,
    pub(super) physical_size: (u32, u32),
    pub(super) output_transform: OutputTransform,
}

/// Inputs for remapping a cursor hotspot inside a dumb buffer under a hardware KMS transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BufferHotspotTransform {
    pub(super) hotspot: (i32, i32),
    pub(super) buffer_size: (u32, u32),
    pub(super) kms_transform: Transform,
}

/// Converts a Smithay-free [`OutputTransform`] to a Smithay [`Transform`].
pub(super) const fn output_transform_to_smithay(transform: OutputTransform) -> Transform {
    match transform {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_90,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
}

/// Converts a Smithay [`Transform`] to a Smithay-free [`OutputTransform`].
pub(super) const fn map_smithay_transform(transform: Transform) -> OutputTransform {
    match transform {
        Transform::Normal => OutputTransform::Normal,
        Transform::_90 => OutputTransform::Rotate90,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate270,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped90,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped270,
    }
}

/// Resolves whether a KMS plane can present a buffer with `buffer_transform` on an output with
/// physical `output_transform` using hardware `"rotation"` (`supported_transforms`) or must fall
/// back to pre-rotating pixels (`pre_rotate`) and passing `Transform::Normal` to KMS.
pub(super) fn resolve_plane_transform_for_buffer(
    buffer_transform: OutputTransform,
    output_transform: OutputTransform,
    supported_transforms: &[OutputTransform],
) -> PlaneTransformPlan {
    if buffer_transform == output_transform {
        return PlaneTransformPlan {
            kms_transform: Transform::Normal,
            pre_rotate: OutputTransform::Normal,
        };
    }
    if buffer_transform == OutputTransform::Normal
        && supported_transforms.contains(&output_transform)
    {
        return PlaneTransformPlan {
            kms_transform: output_transform_to_smithay(output_transform),
            pre_rotate: OutputTransform::Normal,
        };
    }
    PlaneTransformPlan {
        kms_transform: Transform::Normal,
        pre_rotate: output_transform,
    }
}

/// Maps an output-local logical pointer position into physical CRTC pixel coordinates accounting
/// for fractional `scale` and `output_transform`.
pub(super) fn map_point_logical_to_physical(spec: LogicalPointTransform) -> (i32, i32) {
    let eff_scale = if spec.scale.is_finite() && spec.scale > 0.0 {
        spec.scale
    } else {
        1.0
    };
    let sx = spec.local_x * eff_scale;
    let sy = spec.local_y * eff_scale;
    let pw = f64::from(spec.physical_size.0.max(1));
    let ph = f64::from(spec.physical_size.1.max(1));
    let (px, py) = rotate_scaled_point((sx, sy), (pw, ph), spec.output_transform);
    (px.round() as i32, py.round() as i32)
}

fn rotate_scaled_point(
    scaled: (f64, f64),
    physical: (f64, f64),
    transform: OutputTransform,
) -> (f64, f64) {
    let (sx, sy) = scaled;
    let (pw, ph) = physical;
    match transform {
        OutputTransform::Normal => (sx, sy),
        OutputTransform::Rotate90 => (sy, ph - sx),
        OutputTransform::Rotate180 => (pw - sx, ph - sy),
        OutputTransform::Rotate270 => (pw - sy, sx),
        OutputTransform::Flipped => (pw - sx, sy),
        OutputTransform::Flipped90 => (sy, sx),
        OutputTransform::Flipped180 => (sx, ph - sy),
        OutputTransform::Flipped270 => (pw - sy, ph - sx),
    }
}

/// Remaps a hotspot inside a cursor dumb buffer when KMS rotates the hardware cursor plane by
/// `kms_transform` in hardware.
pub(super) fn map_buffer_hotspot_for_transform(spec: BufferHotspotTransform) -> (i32, i32) {
    let w = i32::try_from(spec.buffer_size.0.max(1)).unwrap_or(1);
    let h = i32::try_from(spec.buffer_size.1.max(1)).unwrap_or(1);
    let cx = spec.hotspot.0.clamp(0, w.saturating_sub(1));
    let cy = spec.hotspot.1.clamp(0, h.saturating_sub(1));
    let max_x = w.saturating_sub(1);
    let max_y = h.saturating_sub(1);
    match map_smithay_transform(spec.kms_transform) {
        OutputTransform::Normal => (cx, cy),
        OutputTransform::Rotate90 => (cy, max_x.saturating_sub(cx)),
        OutputTransform::Rotate180 => (max_x.saturating_sub(cx), max_y.saturating_sub(cy)),
        OutputTransform::Rotate270 => (max_y.saturating_sub(cy), cx),
        OutputTransform::Flipped => (max_x.saturating_sub(cx), cy),
        OutputTransform::Flipped90 => (cy, cx),
        OutputTransform::Flipped180 => (cx, max_y.saturating_sub(cy)),
        OutputTransform::Flipped270 => (max_y.saturating_sub(cy), max_x.saturating_sub(cx)),
    }
}

pub(super) fn scale_rect(rect: Rect, scale: f32) -> Rect {
    Rect::new(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    )
}

pub(super) fn logical_to_physical_scanout_rect(local_rect: Rect, caps: &OutputScanoutCaps) -> Rect {
    let scale = if caps.scale.is_finite() && caps.scale > 0.0 {
        caps.scale
    } else {
        1.0
    };
    let scaled = scale_rect(local_rect, scale);
    let pw = caps.output_size.width.max(0) as f32;
    let ph = caps.output_size.height.max(0) as f32;
    rotate_scaled_rect(scaled, (pw, ph), caps.transform)
}

fn rotate_scaled_rect(scaled: Rect, physical: (f32, f32), transform: OutputTransform) -> Rect {
    let (pw, ph) = physical;
    match transform {
        OutputTransform::Normal => scaled,
        OutputTransform::Rotate90 => Rect::new(
            scaled.y,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Rotate180 => Rect::new(
            pw - scaled.x - scaled.width,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Rotate270 => Rect::new(
            pw - scaled.y - scaled.height,
            scaled.x,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Flipped => Rect::new(
            pw - scaled.x - scaled.width,
            scaled.y,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped90 => Rect::new(scaled.y, scaled.x, scaled.height, scaled.width),
        OutputTransform::Flipped180 => Rect::new(
            scaled.x,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped270 => Rect::new(
            pw - scaled.y - scaled.height,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
    }
}

fn rect_is_finite(rect: Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

pub(super) fn rect_to_physical_i32(rect: Rect) -> Option<Rectangle<i32, Physical>> {
    if !rect_is_finite(rect) {
        return None;
    }
    let w = rect.width.round() as i32;
    let h = rect.height.round() as i32;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(Rectangle::new(
        (rect.x.round() as i32, rect.y.round() as i32).into(),
        (w, h).into(),
    ))
}
