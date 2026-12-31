// SPDX-License-Identifier: MIT

use std::cell::Cell;

use kylver_core::{Anchor, DecorationStyle, Rect, WindowPose};
use kylver_gpu::{OutputTransform, RoundedClipRect, SceneItem, SceneQuad, SceneTextureKey};
use smithay::{
    backend::renderer::utils::RendererSurfaceStateUserData,
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
    wayland::compositor::{
        SubsurfaceCachedState, SurfaceData, TraversalAction, with_surface_tree_downward,
        with_surface_tree_upward,
    },
};

use super::types::{ResolvedSurfaceBuffer, SyncedSurfaceBuffers};

pub(super) fn screen_pose(rect: Rect, opacity: f32) -> WindowPose {
    WindowPose {
        rect,
        opacity,
        decorations: DecorationStyle::None,
        ..WindowPose::default()
    }
}

pub(super) fn pose_is_rotated_or_tilted(pose: &WindowPose) -> bool {
    !pose.rotation.is_finite()
        || !pose.rotate_x.is_finite()
        || !pose.rotate_y.is_finite()
        || pose.rotation.abs() > 1e-4
        || pose.rotate_x.abs() > 1e-4
        || pose.rotate_y.abs() > 1e-4
}

fn non_trivial_axis_scale(pose: &WindowPose) -> Option<(f32, f32)> {
    if pose_is_rotated_or_tilted(pose) {
        return None;
    }
    let (sx, sy) = pose.effective_scale();
    let valid = sx.is_finite() && sy.is_finite() && sx > 1e-4 && sy > 1e-4;
    let unit = (sx - 1.0).abs() <= 1e-4 && (sy - 1.0).abs() <= 1e-4;
    (valid && !unit).then_some((sx, sy))
}

pub(super) fn unscale_clip_for_pose(clip: Rect, pose: &WindowPose) -> Rect {
    let Some((sx, sy)) = non_trivial_axis_scale(pose) else {
        return clip;
    };
    let pivot_x = pose.rect.x + pose.rect.width * pose.anchor.x;
    let pivot_y = pose.rect.y + pose.rect.height * pose.anchor.y;
    let inv_sx = 1.0 / sx;
    let inv_sy = 1.0 / sy;
    let x0 = pivot_x + (clip.x - pivot_x) * inv_sx;
    let y0 = pivot_y + (clip.y - pivot_y) * inv_sy;
    let x1 = pivot_x + (clip.x + clip.width - pivot_x) * inv_sx;
    let y1 = pivot_y + (clip.y + clip.height - pivot_y) * inv_sy;
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

pub(super) fn child_pose_sharing_pivot(parent_pose: &WindowPose, child_rect: Rect) -> WindowPose {
    let pivot_x = parent_pose.rect.x + parent_pose.rect.width * parent_pose.anchor.x;
    let pivot_y = parent_pose.rect.y + parent_pose.rect.height * parent_pose.anchor.y;
    let anchor = if child_rect.width > f32::EPSILON && child_rect.height > f32::EPSILON {
        Anchor {
            x: (pivot_x - child_rect.x) / child_rect.width,
            y: (pivot_y - child_rect.y) / child_rect.height,
        }
    } else {
        parent_pose.anchor
    };
    WindowPose {
        rect: child_rect,
        anchor,
        ..parent_pose.clone()
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PixelSnapFlags {
    pub(super) in_overview: bool,
    pub(super) outgoing: bool,
    pub(super) overview_active: bool,
    pub(super) is_workspace_sliding: bool,
    pub(super) window_geometry_animating: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct NativeCropParams {
    pub(super) content_rect: Rect,
    pub(super) surface_size: (f32, f32),
    pub(super) src_uv: Rect,
    pub(super) geo_offset: (f32, f32),
    pub(super) anchor_offset: (f32, f32),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SurfaceQuadLayout<'a> {
    pub(super) pose: &'a WindowPose,
    pub(super) content_rect: Rect,
    pub(super) clipped_content_rect: Rect,
    pub(super) content_radii_px: [f32; 4],
    pub(super) geo_offset: Point<i32, Logical>,
    pub(super) anchor_offset: (f32, f32),
    pub(super) px_per_logical: (f32, f32),
    pub(super) snap_pixel_grid: bool,
}

pub(super) fn physical_pixels_per_logical(
    phys_size: (u32, u32),
    logical_size: [f32; 2],
    transform: OutputTransform,
) -> (f32, f32) {
    let (phys_x, phys_y) = if transform.swaps_axes() {
        (phys_size.1.max(1) as f32, phys_size.0.max(1) as f32)
    } else {
        (phys_size.0.max(1) as f32, phys_size.1.max(1) as f32)
    };
    let lw = if logical_size[0].is_finite() && logical_size[0] > 0.0 {
        logical_size[0]
    } else {
        phys_x
    };
    let lh = if logical_size[1].is_finite() && logical_size[1] > 0.0 {
        logical_size[1]
    } else {
        phys_y
    };
    (phys_x / lw, phys_y / lh)
}

fn is_positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

fn has_positive_size(rect: Rect) -> bool {
    rect.width > 0.0 && rect.height > 0.0
}

pub(super) fn snap_coord_to_physical_grid(coord: f32, px_per_logical: f32) -> f32 {
    if !coord.is_finite() || !is_positive_finite(px_per_logical) {
        return coord;
    }
    (coord * px_per_logical).round() / px_per_logical
}

pub(super) fn snap_extent_to_physical_grid(extent: f32, px_per_logical: f32) -> f32 {
    if !extent.is_finite() || !is_positive_finite(px_per_logical) {
        return extent;
    }
    (extent * px_per_logical).round().max(1.0) / px_per_logical
}

pub(super) fn should_snap_window_to_pixel_grid(pose: &WindowPose, flags: PixelSnapFlags) -> bool {
    let static_scene = !flags.in_overview
        && !flags.outgoing
        && !flags.overview_active
        && !flags.is_workspace_sliding
        && !flags.window_geometry_animating;
    static_scene && pose.is_identity_transform()
}

pub(super) fn snap_window_pose_and_content_rect(
    pose: &WindowPose,
    insets: kylver_ssd::SsdInsets,
    px_per_logical: (f32, f32),
) -> (WindowPose, Rect) {
    let raw_content = insets.content_rect(pose.rect);
    let snapped_x = snap_coord_to_physical_grid(raw_content.x, px_per_logical.0);
    let snapped_y = snap_coord_to_physical_grid(raw_content.y, px_per_logical.1);
    let snapped_w = snap_extent_to_physical_grid(raw_content.width, px_per_logical.0);
    let snapped_h = snap_extent_to_physical_grid(raw_content.height, px_per_logical.1);
    let dx = snapped_x - raw_content.x;
    let dy = snapped_y - raw_content.y;
    let dw = snapped_w - raw_content.width;
    let dh = snapped_h - raw_content.height;

    let mut snapped_pose = pose.clone();
    snapped_pose.rect = Rect::new(
        pose.rect.x + dx,
        pose.rect.y + dy,
        (pose.rect.width + dw).max(1.0),
        (pose.rect.height + dh).max(1.0),
    );
    let snapped_content = Rect::new(snapped_x, snapped_y, snapped_w, snapped_h);
    (snapped_pose, snapped_content)
}

fn resolve_native_axis(logical: f32, src_texels: f32, scale: f32) -> (f32, bool) {
    let valid_texels = src_texels.is_finite() && src_texels >= 1.0;
    if !is_positive_finite(scale) || !valid_texels {
        return (logical, false);
    }
    let expected_phys = logical * scale;
    if (src_texels - expected_phys).abs() <= 1.25 {
        (src_texels / scale, true)
    } else {
        (logical, false)
    }
}

pub(super) fn resolve_surface_logical_draw_size(
    resolved: &ResolvedSurfaceBuffer,
    px_per_logical: (f32, f32),
    snap_pixel_grid: bool,
) -> (f32, f32, bool, bool) {
    let logical_w = resolved.surface_size.0.max(1) as f32;
    let logical_h = resolved.surface_size.1.max(1) as f32;
    if !snap_pixel_grid || matches!(resolved.texture_key, SceneTextureKey::SinglePixel(_)) {
        return (logical_w, logical_h, false, false);
    }
    let (buf_w, buf_h) = if resolved.buffer_transform.swaps_axes() {
        (resolved.buffer_size.1 as f32, resolved.buffer_size.0 as f32)
    } else {
        (resolved.buffer_size.0 as f32, resolved.buffer_size.1 as f32)
    };
    let src_texels_w = buf_w * resolved.src_uv.width;
    let src_texels_h = buf_h * resolved.src_uv.height;

    let (eff_w, native_x) = resolve_native_axis(logical_w, src_texels_w, px_per_logical.0);
    let (eff_h, native_y) = resolve_native_axis(logical_h, src_texels_h, px_per_logical.1);
    (eff_w, eff_h, native_x, native_y)
}

pub(super) fn compute_native_cropped_quad(
    content_rect: Rect,
    surface_size: (i32, i32),
    src_uv: Rect,
    geo_offset: Point<i32, Logical>,
) -> Option<(Rect, Rect)> {
    compute_native_cropped_quad_f32(NativeCropParams {
        content_rect,
        surface_size: (surface_size.0 as f32, surface_size.1 as f32),
        src_uv,
        geo_offset: (geo_offset.x as f32, geo_offset.y as f32),
        anchor_offset: (0.0, 0.0),
    })
}

pub(super) fn compute_native_cropped_quad_f32(params: NativeCropParams) -> Option<(Rect, Rect)> {
    let (surf_w, surf_h) = params.surface_size;
    let content = params.content_rect;
    let valid_surface = surf_w > 0.0 && surf_h > 0.0;
    if !valid_surface || !has_positive_size(content) {
        return None;
    }

    // Positive `geo_offset` crops off left/top CSD shadow regions inside the root surface before
    // placement so shadows never bleed into exposed resize pad strips. Negative `geo_offset`
    // (valid only when a mapped subsurface extends past `(0, 0)`) shifts the root surface inward
    // relative to the window geometry origin.
    let crop_l = params.geo_offset.0.clamp(0.0, surf_w);
    let crop_t = params.geo_offset.1.clamp(0.0, surf_h);
    let neg_x = (-params.geo_offset.0).max(0.0);
    let neg_y = (-params.geo_offset.1).max(0.0);
    let avail_w = (surf_w - crop_l).max(0.0);
    let avail_h = (surf_h - crop_t).max(0.0);
    if avail_w <= 0.0 || avail_h <= 0.0 {
        return None;
    }

    let base_rect = Rect::new(
        content.x + params.anchor_offset.0 + neg_x,
        content.y + params.anchor_offset.1 + neg_y,
        avail_w,
        avail_h,
    );
    let base_uv = Rect::new(
        params.src_uv.x + (crop_l / surf_w) * params.src_uv.width,
        params.src_uv.y + (crop_t / surf_h) * params.src_uv.height,
        (avail_w / surf_w) * params.src_uv.width,
        (avail_h / surf_h) * params.src_uv.height,
    );

    clip_rect_with_uv(base_rect, base_uv, content)
}

fn maybe_snap_coord(coord: f32, px_per_logical: f32, snap: bool) -> f32 {
    if snap {
        snap_coord_to_physical_grid(coord, px_per_logical)
    } else {
        coord
    }
}

pub(super) fn build_root_surface_quad(
    layout: &SurfaceQuadLayout<'_>,
    resolved: &ResolvedSurfaceBuffer,
) -> Option<SceneQuad> {
    let (eff_w, eff_h, native_x, native_y) =
        resolve_surface_logical_draw_size(resolved, layout.px_per_logical, layout.snap_pixel_grid);
    let eff_geo = (
        maybe_snap_coord(
            layout.geo_offset.x as f32,
            layout.px_per_logical.0,
            native_x,
        ),
        maybe_snap_coord(
            layout.geo_offset.y as f32,
            layout.px_per_logical.1,
            native_y,
        ),
    );
    let eff_anchor = (
        maybe_snap_coord(
            layout.anchor_offset.0,
            layout.px_per_logical.0,
            layout.snap_pixel_grid,
        ),
        maybe_snap_coord(
            layout.anchor_offset.1,
            layout.px_per_logical.1,
            layout.snap_pixel_grid,
        ),
    );
    let (draw_rect, uv_rect) = compute_native_cropped_quad_f32(NativeCropParams {
        content_rect: layout.content_rect,
        surface_size: (eff_w, eff_h),
        src_uv: resolved.src_uv,
        geo_offset: eff_geo,
        anchor_offset: eff_anchor,
    })?;
    let (final_rect, final_uv) =
        clip_rect_with_uv(draw_rect, uv_rect, layout.clipped_content_rect)?;
    let mut quad = SceneQuad::new(child_pose_sharing_pivot(layout.pose, final_rect));
    quad.uv_rect = final_uv;
    if layout.content_radii_px.iter().any(|&r| r > 0.0) {
        quad.clip_rect = Some(RoundedClipRect::with_radii(
            layout.content_rect,
            layout.content_radii_px,
        ));
    }
    Some(quad)
}

pub(super) fn build_subsurface_quad(
    layout: &SurfaceQuadLayout<'_>,
    resolved: &ResolvedSurfaceBuffer,
    sub_offset: Point<i32, Logical>,
) -> Option<SceneQuad> {
    let (eff_w, eff_h, _, _) =
        resolve_surface_logical_draw_size(resolved, layout.px_per_logical, layout.snap_pixel_grid);
    let rel_x = layout.anchor_offset.0 + (sub_offset.x - layout.geo_offset.x) as f32;
    let rel_y = layout.anchor_offset.1 + (sub_offset.y - layout.geo_offset.y) as f32;
    let sub_x = layout.content_rect.x
        + maybe_snap_coord(rel_x, layout.px_per_logical.0, layout.snap_pixel_grid);
    let sub_y = layout.content_rect.y
        + maybe_snap_coord(rel_y, layout.px_per_logical.1, layout.snap_pixel_grid);
    let sub_rect = Rect::new(sub_x, sub_y, eff_w, eff_h);
    let (clipped_rect, clipped_uv) =
        clip_rect_with_uv(sub_rect, resolved.src_uv, layout.clipped_content_rect)?;
    let mut quad = SceneQuad::new(child_pose_sharing_pivot(layout.pose, clipped_rect));
    quad.uv_rect = clipped_uv;
    if layout.content_radii_px.iter().any(|&r| r > 0.0) {
        quad.clip_rect = Some(RoundedClipRect::with_radii(
            layout.content_rect,
            layout.content_radii_px,
        ));
    }
    Some(quad)
}

pub(super) fn clip_rect_with_uv(rect: Rect, uv: Rect, clip: Rect) -> Option<(Rect, Rect)> {
    if !has_positive_size(rect) || !has_positive_size(clip) {
        return None;
    }
    let x0 = rect.x.max(clip.x);
    let y0 = rect.y.max(clip.y);
    let x1 = (rect.x + rect.width).min(clip.x + clip.width);
    let y1 = (rect.y + rect.height).min(clip.y + clip.height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let fx0 = (x0 - rect.x) / rect.width;
    let fy0 = (y0 - rect.y) / rect.height;
    let fw = (x1 - x0) / rect.width;
    let fh = (y1 - y0) / rect.height;

    Some((
        Rect::new(x0, y0, x1 - x0, y1 - y0),
        Rect::new(
            uv.x + fx0 * uv.width,
            uv.y + fy0 * uv.height,
            fw * uv.width,
            fh * uv.height,
        ),
    ))
}

fn subsurface_offset_from_states(
    surf: &WlSurface,
    root_id: &ObjectId,
    states: &SurfaceData,
) -> Point<i32, Logical> {
    if surf.id() == *root_id {
        return Point::from((0, 0));
    }
    states
        .cached_state
        .get::<SubsurfaceCachedState>()
        .current()
        .location
}

pub(super) fn collect_surface_tree_back_to_front(
    root: &WlSurface,
    origin: (i32, i32),
) -> Vec<(WlSurface, Point<i32, Logical>)> {
    let root_id = root.id();
    let mut entries: Vec<(WlSurface, Point<i32, Logical>)> = Vec::new();
    with_surface_tree_upward(
        root,
        Point::<i32, Logical>::from(origin),
        |surf, states, &parent_loc| {
            let is_mapped = states
                .data_map
                .get::<RendererSurfaceStateUserData>()
                .is_none_or(|data| {
                    data.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .view()
                        .is_some()
                });
            if !is_mapped {
                return TraversalAction::SkipChildren;
            }
            let loc = parent_loc + subsurface_offset_from_states(surf, &root_id, states);
            TraversalAction::DoChildren(loc)
        },
        |surf, states, &parent_loc| {
            let loc = parent_loc + subsurface_offset_from_states(surf, &root_id, states);
            entries.push((surf.clone(), loc));
        },
        |_, _, _| true,
    );
    entries
}

pub(super) fn surface_has_subsurfaces(root: &WlSurface) -> bool {
    let root_id = root.id();
    let found = Cell::new(false);
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |surf, _, ()| {
            if surf.id() != root_id {
                found.set(true);
            }
        },
        |_, _, ()| !found.get(),
    );
    found.get()
}

pub(super) fn push_surface_tree_items_with_hdr(
    items: &mut Vec<SceneItem<'_>>,
    root: &WlSurface,
    origin_and_opacity: ((i32, i32), f32),
    synced: &SyncedSurfaceBuffers,
    hdr: (
        &super::hdr_resolve::OutputHdrFrameState,
        &crate::state::KylverState,
        Option<kylver_core::WindowId>,
    ),
) {
    let (origin, opacity) = origin_and_opacity;
    let (hdr_ctx, state, owner_window_id) = hdr;
    for (surf, loc) in collect_surface_tree_back_to_front(root, origin) {
        let Some(resolved) = synced.get(&surf) else {
            continue;
        };
        let w = resolved.surface_size.0.max(1) as f32;
        let h = resolved.surface_size.1.max(1) as f32;
        let eff_opacity = crate::alpha_modifier::multiply_opacity(
            opacity,
            crate::alpha_modifier::surface_alpha_multiplier(&surf),
        );
        let mut quad = SceneQuad::new(screen_pose(
            Rect::new(loc.x as f32, loc.y as f32, w, h),
            eff_opacity,
        ));
        quad.uv_rect = resolved.src_uv;
        let is_10bit = super::hdr_resolve::is_10bit_resolved_buffer(resolved);
        let color = hdr_ctx.surface_color_and_icc(state, owner_window_id, &surf, is_10bit);
        quad.color_uniforms = color.uniforms;
        quad.icc_digest = color.icc_digest;
        let is_hdr = super::hdr_resolve::surface_desc_is_hdr(&surf);
        items.push(super::hdr_resolve::build_surface_scene_item(
            resolved, quad, is_hdr,
        ));
    }
}
