// SPDX-License-Identifier: MIT

use super::*;

/// Maps an output-local logical point `(local_x, local_y)` into transformed physical framebuffer
/// coordinates matching [`kylver_gpu::logical_rect_to_physical_transformed`].
#[must_use]
pub(super) fn logical_point_to_physical_transformed(
    (local_x, local_y): (f64, f64),
    logical_size: (f64, f64),
    phys_size: (u32, u32),
    transform: OutputTransform,
) -> (f64, f64) {
    let lw = logical_size.0.max(1.0);
    let lh = logical_size.1.max(1.0);
    let pw = f64::from(phys_size.0.max(1));
    let ph = f64::from(phys_size.1.max(1));
    let sx = local_x / lw;
    let sy = local_y / lh;
    match transform {
        OutputTransform::Normal => (sx * pw, sy * ph),
        OutputTransform::Rotate90 => (sy * pw, (1.0 - sx) * ph),
        OutputTransform::Rotate180 => ((1.0 - sx) * pw, (1.0 - sy) * ph),
        OutputTransform::Rotate270 => ((1.0 - sy) * pw, sx * ph),
        OutputTransform::Flipped => ((1.0 - sx) * pw, sy * ph),
        OutputTransform::Flipped90 => (sy * pw, sx * ph),
        OutputTransform::Flipped180 => (sx * pw, (1.0 - sy) * ph),
        OutputTransform::Flipped270 => ((1.0 - sy) * pw, (1.0 - sx) * ph),
    }
}

pub(super) fn resolve_target_geometry(
    state: &KylverState,
    target: &CaptureSourceTarget,
) -> Option<ResolvedTargetGeometry> {
    match target {
        CaptureSourceTarget::Invalid => None,
        CaptureSourceTarget::Output(name) => {
            let managed = state
                .outputs
                .output_by_name(name)
                .filter(|out| out.is_independent())?;
            let target_spec = output_render_target_spec(managed);
            let (phys_w, phys_h) = target_spec.physical_size;
            let logical_size = managed.logical_size();
            Some(ResolvedTargetGeometry {
                output_id: managed.id,
                output_logical_rect: managed.logical_rect,
                local_logical_rect: CoreRect::new(
                    0.0,
                    0.0,
                    logical_size.width.max(1) as f32,
                    logical_size.height.max(1) as f32,
                ),
                target_spec,
                crop: CaptureCropRect::new(0, 0, phys_w, phys_h),
                only_window: None,
                output_is_hdr: crate::backend::scene::output_id_is_hdr(state, managed.id),
            })
        }
        CaptureSourceTarget::Toplevel(win_id) => resolve_window_geometry(state, *win_id),
    }
}

/// Resolves the canonical output, output-local logical rectangle, and physical crop rectangle for
/// isolated capture of `win_id` across multi-monitor, HiDPI, rotated, and off-workspace states.
pub(crate) fn resolve_window_geometry(
    state: &KylverState,
    win_id: WindowId,
) -> Option<ResolvedTargetGeometry> {
    let output_id = state
        .core
        .output_for_window(win_id)
        .or_else(|| state.primary_output().map(|o| o.id))?;
    let managed = state
        .outputs
        .get(output_id)
        .filter(|out| out.is_independent())
        .or_else(|| state.primary_output())?;
    let pose = resolve_isolated_window_pose(state, win_id, managed.id)?;
    let target_spec = output_render_target_spec(managed);
    let rect = pose.rect;

    let local_x = rect.x - managed.logical_rect.x;
    let local_y = rect.y - managed.logical_rect.y;
    let logical_size = managed.logical_size();
    let log_w = logical_size.width.max(1) as f32;
    let log_h = logical_size.height.max(1) as f32;

    let clamped_x0 = local_x.clamp(0.0, (log_w - 1.0).max(0.0));
    let clamped_y0 = local_y.clamp(0.0, (log_h - 1.0).max(0.0));
    let clamped_x1 = (local_x + rect.width).clamp(clamped_x0 + 1.0, log_w);
    let clamped_y1 = (local_y + rect.height).clamp(clamped_y0 + 1.0, log_h);
    let local_rect = CoreRect::new(
        clamped_x0,
        clamped_y0,
        (clamped_x1 - clamped_x0).max(1.0),
        (clamped_y1 - clamped_y0).max(1.0),
    );

    let crop = physical_crop_for_window(
        local_rect,
        [log_w, log_h],
        target_spec.physical_size,
        target_spec.scale,
        target_spec.transform,
    );

    Some(ResolvedTargetGeometry {
        output_id: managed.id,
        output_logical_rect: managed.logical_rect,
        local_logical_rect: local_rect,
        target_spec,
        crop,
        only_window: Some(win_id),
        output_is_hdr: crate::backend::scene::output_id_is_hdr(state, managed.id),
    })
}

/// Returns an unrotated, unflipped offscreen render target spec and matching physical crop derived
/// from `geom.local_logical_rect` and `geom.target_spec.scale` so single-window recordings stay
/// upright with unswapped dimensions on rotated or flipped outputs.
#[must_use]
pub(crate) fn unrotated_window_render_target(
    geom: &ResolvedTargetGeometry,
) -> (OutputRenderTargetSpec, CaptureCropRect) {
    let spec = geom.target_spec;
    let physical_size = if spec.transform.swaps_axes() {
        (spec.physical_size.1, spec.physical_size.0)
    } else {
        spec.physical_size
    };
    let target_spec = OutputRenderTargetSpec {
        physical_size,
        transform: OutputTransform::Normal,
        ..spec
    };
    let logical_size = [
        geom.output_logical_rect.width.round().max(1.0),
        geom.output_logical_rect.height.round().max(1.0),
    ];
    let crop = physical_crop_for_window(
        geom.local_logical_rect,
        logical_size,
        physical_size,
        target_spec.scale,
        OutputTransform::Normal,
    );
    (target_spec, crop)
}

fn physical_crop_for_window(
    local_rect: CoreRect,
    logical_size: [f32; 2],
    phys_size: (u32, u32),
    scale: f32,
    transform: OutputTransform,
) -> CaptureCropRect {
    let unscaled = transform == OutputTransform::Normal
        && phys_size.0 == (logical_size[0].round().max(1.0) as u32)
        && phys_size.1 == (logical_size[1].round().max(1.0) as u32);
    if unscaled {
        return pixel_crop(local_rect, phys_size, f32::round, f32::round);
    }
    let phys_rect =
        logical_rect_to_physical_transformed(local_rect, logical_size, phys_size, scale, transform);
    // Cover the transformed bounds without including a neighbouring pixel
    // for floating-point noise near an integral edge.
    const EPS: f32 = 1e-3;
    pixel_crop(
        phys_rect,
        phys_size,
        |start| (start + EPS).floor(),
        |end| (end - EPS).ceil(),
    )
}

fn pixel_crop(
    rect: CoreRect,
    (phys_w, phys_h): (u32, u32),
    start: impl Fn(f32) -> f32,
    end: impl Fn(f32) -> f32,
) -> CaptureCropRect {
    let px0 = (start(rect.x) as i64).clamp(0, i64::from(phys_w) - 1);
    let py0 = (start(rect.y) as i64).clamp(0, i64::from(phys_h) - 1);
    let px1 = (end(rect.x + rect.width) as i64).clamp(px0 + 1, i64::from(phys_w));
    let py1 = (end(rect.y + rect.height) as i64).clamp(py0 + 1, i64::from(phys_h));
    CaptureCropRect::new(
        u32::try_from(px0).unwrap_or(0),
        u32::try_from(py0).unwrap_or(0),
        u32::try_from(px1 - px0).unwrap_or(1),
        u32::try_from(py1 - py0).unwrap_or(1),
    )
}

/// Maps a Kylver [`OutputTransform`] onto the corresponding Wayland [`wl_output::Transform`].
#[must_use]
pub(crate) const fn output_transform_to_wl(transform: OutputTransform) -> wl_output::Transform {
    match transform {
        OutputTransform::Normal => wl_output::Transform::Normal,
        OutputTransform::Rotate90 => wl_output::Transform::_90,
        OutputTransform::Rotate180 => wl_output::Transform::_180,
        OutputTransform::Rotate270 => wl_output::Transform::_270,
        OutputTransform::Flipped => wl_output::Transform::Flipped,
        OutputTransform::Flipped90 => wl_output::Transform::Flipped90,
        OutputTransform::Flipped180 => wl_output::Transform::Flipped180,
        OutputTransform::Flipped270 => wl_output::Transform::Flipped270,
    }
}
