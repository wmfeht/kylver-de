// SPDX-License-Identifier: MIT

//! 9-slice and full-frame decoration quad emission for Stage B scene items.

use kylver_core::{Rect, WindowPose};
use kylver_gpu::{SceneItem, SceneQuad, SceneTextureKey};
use kylver_ssd::RenderMode;

use super::quads::{
    child_pose_sharing_pivot, clip_rect_with_uv, pose_is_rotated_or_tilted, screen_pose,
    unscale_clip_for_pose,
};

/// Draw parameters for a single decoration sub-quad emitted from an external decoration texture.
#[derive(Debug, Clone, Copy)]
pub(super) struct DecorationSubquadSpec<'a> {
    pub(super) external_view_id: u64,
    pub(super) src_uv: Rect,
    pub(super) dst_rect: Rect,
    pub(super) alpha: f32,
    pub(super) parent_pose: Option<&'a WindowPose>,
    pub(super) viewport_clip: Option<Rect>,
}

/// Draw parameters for emitting all quads of a compiled decoration pass (`NineSlice` or `FullFrame`).
#[derive(Debug, Clone, Copy)]
pub(super) struct DecorationPassDrawSpec<'a> {
    pub(super) external_view_id: u64,
    pub(super) mode: RenderMode,
    pub(super) target_size: (u32, u32),
    pub(super) window_rect: Rect,
    pub(super) alpha: f32,
    pub(super) parent_pose: Option<&'a WindowPose>,
    pub(super) viewport_clip: Option<Rect>,
}

fn is_drawable_subquad(spec: &DecorationSubquadSpec<'_>) -> bool {
    let valid_dst = spec.dst_rect.width > 0.0 && spec.dst_rect.height > 0.0;
    let valid_uv = spec.src_uv.width > 0.0 && spec.src_uv.height > 0.0;
    valid_dst && valid_uv && spec.alpha > 0.005
}

fn has_non_uniform_or_3d(parent_pose: Option<&WindowPose>) -> bool {
    parent_pose.is_some_and(|parent| {
        parent.has_non_uniform_or_3d_transform() || parent.rotation.abs() > 1e-4
    })
}

fn clip_subquad(
    spec: &DecorationSubquadSpec<'_>,
    rotated_or_tilted: bool,
    non_uniform_or_3d: bool,
) -> Option<(Rect, Rect)> {
    let Some(vp) = spec.viewport_clip.filter(|_| !rotated_or_tilted) else {
        return Some((spec.dst_rect, spec.src_uv));
    };
    let clip = spec
        .parent_pose
        .filter(|_| non_uniform_or_3d)
        .map_or(vp, |parent| unscale_clip_for_pose(vp, parent));
    clip_rect_with_uv(spec.dst_rect, spec.src_uv, clip)
}

fn build_subquad_pose(
    spec: &DecorationSubquadSpec<'_>,
    final_rect: Rect,
    non_uniform_or_3d: bool,
) -> WindowPose {
    if non_uniform_or_3d && let Some(parent) = spec.parent_pose {
        let mut p = child_pose_sharing_pivot(parent, final_rect);
        p.opacity = spec.alpha;
        return p;
    }
    screen_pose(final_rect, spec.alpha)
}

pub(super) fn push_decoration_subquad_item(
    items: &mut Vec<SceneItem<'_>>,
    spec: DecorationSubquadSpec<'_>,
) {
    if !is_drawable_subquad(&spec) {
        return;
    }
    let rotated_or_tilted = spec.parent_pose.is_some_and(pose_is_rotated_or_tilted);
    let non_uniform_or_3d = has_non_uniform_or_3d(spec.parent_pose);
    let Some((final_rect, final_uv)) = clip_subquad(&spec, rotated_or_tilted, non_uniform_or_3d)
    else {
        return;
    };
    let screen_clip = rotated_or_tilted.then_some(spec.viewport_clip).flatten();
    if let Some(vp) = screen_clip {
        items.push(SceneItem::SetScreenClip(Some(vp)));
    }
    let mut quad = SceneQuad::new(build_subquad_pose(&spec, final_rect, non_uniform_or_3d));
    quad.uv_rect = final_uv;
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ExternalView(spec.external_view_id),
        quad,
    });
    if screen_clip.is_some() {
        items.push(SceneItem::SetScreenClip(None));
    }
}

fn build_nine_slice_quads(
    spec: DecorationPassDrawSpec<'_>,
    tw: f32,
    th: f32,
) -> Option<[(Rect, Rect); 8]> {
    let RenderMode::NineSlice {
        patch_width,
        patch_height,
        slice_left,
        slice_top,
        slice_right,
        slice_bottom,
        bleed,
        ..
    } = spec.mode
    else {
        return None;
    };
    let ox = spec.window_rect.x - bleed.left as f32;
    let oy = spec.window_rect.y - bleed.top as f32;
    let ow = spec.window_rect.width + (bleed.left + bleed.right) as f32;
    let oh = spec.window_rect.height + (bleed.top + bleed.bottom) as f32;
    let (sl, st, sr, sb) = (
        slice_left as f32,
        slice_top as f32,
        slice_right as f32,
        slice_bottom as f32,
    );
    let (pw, ph) = (patch_width as f32, patch_height as f32);
    let mid_src_w = (pw - sl - sr).max(1.0);
    let mid_src_h = (ph - st - sb).max(1.0);
    let mid_dst_w = ow - sl - sr;
    let mid_dst_h = oh - st - sb;

    let uv = |sx: f32, sy: f32, sw: f32, sh: f32| Rect::new(sx / tw, sy / th, sw / tw, sh / th);

    // 8 non-overlapping corner + edge quads (center intentionally omitted: 0 interior overdraw)
    Some([
        (uv(0.0, 0.0, sl, st), Rect::new(ox, oy, sl, st)),
        (
            uv(sl, 0.0, mid_src_w, st),
            Rect::new(ox + sl, oy, mid_dst_w, st),
        ),
        (
            uv(pw - sr, 0.0, sr, st),
            Rect::new(ox + ow - sr, oy, sr, st),
        ),
        (
            uv(0.0, st, sl, mid_src_h),
            Rect::new(ox, oy + st, sl, mid_dst_h),
        ),
        (
            uv(pw - sr, st, sr, mid_src_h),
            Rect::new(ox + ow - sr, oy + st, sr, mid_dst_h),
        ),
        (
            uv(0.0, ph - sb, sl, sb),
            Rect::new(ox, oy + oh - sb, sl, sb),
        ),
        (
            uv(sl, ph - sb, mid_src_w, sb),
            Rect::new(ox + sl, oy + oh - sb, mid_dst_w, sb),
        ),
        (
            uv(pw - sr, ph - sb, sr, sb),
            Rect::new(ox + ow - sr, oy + oh - sb, sr, sb),
        ),
    ])
}

pub(super) fn push_decoration_pass_items(
    items: &mut Vec<SceneItem<'_>>,
    spec: DecorationPassDrawSpec<'_>,
) {
    let tw = spec.target_size.0.max(1) as f32;
    let th = spec.target_size.1.max(1) as f32;

    if let Some(slices) = build_nine_slice_quads(spec, tw, th) {
        for (src_uv, dst_rect) in slices {
            push_decoration_subquad_item(
                items,
                DecorationSubquadSpec {
                    external_view_id: spec.external_view_id,
                    src_uv,
                    dst_rect,
                    alpha: spec.alpha,
                    parent_pose: spec.parent_pose,
                    viewport_clip: spec.viewport_clip,
                },
            );
        }
        return;
    }

    if let RenderMode::FullFrame {
        width,
        height,
        bleed,
        ..
    } = spec.mode
    {
        let ox = spec.window_rect.x - bleed.left as f32;
        let oy = spec.window_rect.y - bleed.top as f32;
        let cw = width as f32;
        let ch = height as f32;
        let src_uv = Rect::new(0.0, 0.0, cw / tw, ch / th);
        push_decoration_subquad_item(
            items,
            DecorationSubquadSpec {
                external_view_id: spec.external_view_id,
                src_uv,
                dst_rect: Rect::new(ox, oy, cw, ch),
                alpha: spec.alpha,
                parent_pose: spec.parent_pose,
                viewport_clip: spec.viewport_clip,
            },
        );
    }
}
