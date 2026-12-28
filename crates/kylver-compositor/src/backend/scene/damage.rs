// SPDX-License-Identifier: MIT

use std::hash::{Hash as _, Hasher as _};

use kylver_core::{Rect, WindowPose};
use kylver_gpu::{OutputTransform, PhysicalRect, QuadColorUniforms, SceneTextureKey};
use kylver_ssd::RenderMode;
use smithay::{
    backend::renderer::utils::{CommitCounter, with_renderer_surface_state},
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface},
};

use crate::backend::damage::{
    DamageElementKey, OutputDamageTracker, TrackedDamageElement, project_buffer_damage_to_logical,
    project_logical_rect_to_physical,
};

use super::{ghost_icons::fnv1a_mix_u64, types::ResolvedSurfaceBuffer};

#[derive(Debug, Clone, Copy)]
pub(super) struct DamageProjection {
    pub(super) src_logical_size: [f32; 2],
    pub(super) scene_phys_size: (u32, u32),
    pub(super) scene_scale: f32,
    pub(super) scene_transform: OutputTransform,
}

impl DamageProjection {
    pub(super) fn project_rect(self, logical: Rect) -> Option<PhysicalRect> {
        project_logical_rect_to_physical(
            logical,
            self.src_logical_size,
            self.scene_phys_size,
            self.scene_scale,
            self.scene_transform,
            1,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct SurfaceDamageSpec<'a> {
    pub(super) key: DamageElementKey,
    pub(super) surface: &'a WlSurface,
    pub(super) resolved: &'a ResolvedSurfaceBuffer,
    pub(super) draw_rect: Rect,
    pub(super) pose: Option<&'a WindowPose>,
    pub(super) uv_rect: Rect,
    pub(super) opacity: f32,
    pub(super) corner_radius_px: f32,
    pub(super) color_uniforms: Option<QuadColorUniforms>,
    pub(super) icc_digest: Option<[u8; 32]>,
}

pub(super) fn hash_window_pose_transform(hash: &mut u64, pose: &WindowPose) {
    for bits in [
        pose.rect.x.to_bits(),
        pose.rect.y.to_bits(),
        pose.rect.width.to_bits(),
        pose.rect.height.to_bits(),
        pose.anchor.x.to_bits(),
        pose.anchor.y.to_bits(),
        pose.scale.to_bits(),
        pose.scale_x.to_bits(),
        pose.scale_y.to_bits(),
        pose.rotation.to_bits(),
        pose.rotate_x.to_bits(),
        pose.rotate_y.to_bits(),
        pose.perspective.to_bits(),
    ] {
        fnv1a_mix_u64(hash, u64::from(bits));
    }
}

pub(super) fn collect_surface_damage_since(
    surface: &WlSurface,
    prev_commit: Option<CommitCounter>,
) -> Vec<(u32, u32, u32, u32)> {
    with_renderer_surface_state(surface, |rs| {
        rs.damage_since(prev_commit)
            .into_iter()
            .filter_map(|r| {
                let x = u32::try_from(r.loc.x.max(0)).ok()?;
                let y = u32::try_from(r.loc.y.max(0)).ok()?;
                let w = u32::try_from(r.size.w).ok()?;
                let h = u32::try_from(r.size.h).ok()?;
                (w > 0 && h > 0).then_some((x, y, w, h))
            })
            .collect()
    })
    .unwrap_or_default()
}

pub(super) fn commit_counter_to_u64(commit: CommitCounter) -> Option<u64> {
    commit
        .distance(Some(CommitCounter::default()))
        .and_then(|d| u64::try_from(d).ok())
}

pub(super) fn u64_to_commit_counter(raw: u64) -> Option<CommitCounter> {
    usize::try_from(raw).ok().map(CommitCounter::from)
}

struct FnvHasher(u64);

impl std::hash::Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

pub(super) fn hash_object_id(id: &ObjectId) -> u64 {
    let mut hasher = FnvHasher(0xcbf2_9ce4_8422_2325);
    id.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn expand_rect_by_render_mode_bleed(rect: Rect, mode: RenderMode) -> Rect {
    let bleed = match mode {
        RenderMode::NineSlice { bleed, .. } | RenderMode::FullFrame { bleed, .. } => bleed,
    };
    Rect::new(
        rect.x - bleed.left as f32,
        rect.y - bleed.top as f32,
        rect.width + (bleed.left + bleed.right) as f32,
        rect.height + (bleed.top + bleed.bottom) as f32,
    )
}

pub(super) fn hash_scene_texture_key(hash: &mut u64, key: SceneTextureKey) {
    match key {
        SceneTextureKey::ClientBuffer(id) => {
            fnv1a_mix_u64(hash, 1);
            fnv1a_mix_u64(hash, id.0);
        }
        SceneTextureKey::ShmBuffer(id) => {
            fnv1a_mix_u64(hash, 2);
            fnv1a_mix_u64(hash, id.0);
        }
        SceneTextureKey::SinglePixel(rgba) => {
            fnv1a_mix_u64(hash, 3);
            for c in rgba {
                fnv1a_mix_u64(hash, u64::from(c));
            }
        }
        SceneTextureKey::ShellPanel(id) => {
            fnv1a_mix_u64(hash, 4);
            fnv1a_mix_u64(hash, id.0);
        }
        SceneTextureKey::ExternalView(id) => {
            fnv1a_mix_u64(hash, 5);
            fnv1a_mix_u64(hash, id);
        }
        SceneTextureKey::CachedBackdrop(cache_key) => {
            fnv1a_mix_u64(hash, 6);
            fnv1a_mix_u64(hash, u64::from(cache_key.output_id));
            fnv1a_mix_u64(hash, cache_key.panel_id);
        }
    }
}

fn compute_surface_state_hash(spec: &SurfaceDamageSpec<'_>, surface_commit: Option<u64>) -> u64 {
    let resolved = spec.resolved;
    let mut state_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix_u64(
        &mut state_hash,
        u64::from(resolved.buffer_size.0) | (u64::from(resolved.buffer_size.1) << 32),
    );
    fnv1a_mix_u64(
        &mut state_hash,
        u64::from(resolved.surface_size.0 as u32)
            | (u64::from(resolved.surface_size.1 as u32) << 32),
    );
    fnv1a_mix_u64(&mut state_hash, u64::from(spec.uv_rect.x.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(spec.uv_rect.y.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(spec.uv_rect.width.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(spec.uv_rect.height.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(resolved.buffer_transform as u8));
    fnv1a_mix_u64(&mut state_hash, u64::from(resolved.is_opaque));
    fnv1a_mix_u64(&mut state_hash, u64::from(spec.opacity.to_bits()));
    fnv1a_mix_u64(&mut state_hash, u64::from(spec.corner_radius_px.to_bits()));
    if let Some(raw_spb) = resolved.single_pixel_u32 {
        fnv1a_mix_u64(&mut state_hash, 0x51B0_0001);
        for c in raw_spb {
            fnv1a_mix_u64(&mut state_hash, u64::from(c));
        }
    }
    super::hdr_resolve::hash_quad_color_uniforms(&mut state_hash, spec.color_uniforms);
    super::hdr_resolve::hash_icc_digest(&mut state_hash, spec.icc_digest);
    if let Some(pose) = spec.pose
        && !pose.is_identity_transform()
    {
        fnv1a_mix_u64(&mut state_hash, 0x3D00_0001);
        hash_window_pose_transform(&mut state_hash, pose);
    }

    // Double/triple-buffered Wayland DMA-BUF and `wl_shm` clients cycle `wl_buffer` IDs on every
    // frame while posting incremental sub-surface damage; only include `texture_key` in the
    // structural hash when no `CommitCounter` is available or for single-pixel/panel textures.
    let hash_key = surface_commit.is_none()
        || matches!(
            resolved.texture_key,
            SceneTextureKey::SinglePixel(_) | SceneTextureKey::ShellPanel(_)
        );
    if hash_key {
        hash_scene_texture_key(&mut state_hash, resolved.texture_key);
    }
    state_hash
}

fn clamp_physical_rect(rect: PhysicalRect, bounds: PhysicalRect) -> Option<PhysicalRect> {
    let x0 = rect.x.max(bounds.x);
    let y0 = rect.y.max(bounds.y);
    let x1 = rect.right().min(bounds.right());
    let y1 = rect.bottom().min(bounds.bottom());
    (x1 > x0 && y1 > y0).then(|| PhysicalRect::new(x0, y0, x1 - x0, y1 - y0))
}

fn project_damage_rect_through_pose(
    logical_dmg: Rect,
    draw_rect: Rect,
    pose: Option<&WindowPose>,
) -> Option<Rect> {
    let Some(pose) = pose.filter(|p| !p.is_identity_transform()) else {
        return Some(logical_dmg);
    };
    let x0 = logical_dmg.x - draw_rect.x;
    let y0 = logical_dmg.y - draw_rect.y;
    let x1 = x0 + logical_dmg.width;
    let y1 = y0 + logical_dmg.height;
    let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
    let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (lx, ly) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        let (sx, sy) = pose.project_point(lx, ly)?;
        min_x = min_x.min(sx);
        min_y = min_y.min(sy);
        max_x = max_x.max(sx);
        max_y = max_y.max(sy);
    }
    Some(Rect::new(
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    ))
}

fn project_committed_surface_damage(
    spec: &SurfaceDamageSpec<'_>,
    projection: DamageProjection,
    visual_bounds: PhysicalRect,
    prev_cc: CommitCounter,
) -> Vec<PhysicalRect> {
    let raw_buf_rects = collect_surface_damage_since(spec.surface, Some(prev_cc));
    let mut phys_rects = Vec::with_capacity(raw_buf_rects.len());
    for buf_rect in raw_buf_rects {
        let Some(logical_dmg) = project_buffer_damage_to_logical(
            buf_rect,
            spec.resolved.buffer_size,
            spec.uv_rect,
            spec.resolved.buffer_transform,
            spec.draw_rect,
        ) else {
            continue;
        };
        let Some(projected_dmg) =
            project_damage_rect_through_pose(logical_dmg, spec.draw_rect, spec.pose)
        else {
            return vec![visual_bounds];
        };
        let Some(phys_dmg) = projection.project_rect(projected_dmg) else {
            continue;
        };
        if let Some(clamped) = clamp_physical_rect(phys_dmg, visual_bounds) {
            phys_rects.push(clamped);
        }
    }
    phys_rects
}

pub(super) fn build_surface_damage_element(
    tracker: &OutputDamageTracker,
    spec: &SurfaceDamageSpec<'_>,
    projection: DamageProjection,
) -> Option<TrackedDamageElement> {
    let bounds_rect = match spec.pose {
        Some(pose) if !pose.is_identity_transform() => pose.projected_aabb()?,
        _ => spec.draw_rect,
    };
    let visual_bounds = projection.project_rect(bounds_rect)?;
    let surface_commit = spec.resolved.commit.and_then(commit_counter_to_u64);
    let state_hash = compute_surface_state_hash(spec, surface_commit);

    let prev_raw = tracker.prev_surface_commit(spec.key);
    let prev_cc = prev_raw
        .zip(surface_commit)
        .filter(|(prev, cur)| prev != cur)
        .and_then(|(prev, _)| u64_to_commit_counter(prev));
    let committed_damage =
        prev_cc.map(|cc| project_committed_surface_damage(spec, projection, visual_bounds, cc));

    Some(TrackedDamageElement {
        key: spec.key,
        visual_bounds,
        content_bounds: Some(visual_bounds),
        blur_halo_bounds: None,
        state_hash,
        surface_commit,
        committed_damage,
    })
}

pub(super) fn mix_render_mode_geometry(mode: RenderMode, hash: &mut u64) {
    match mode {
        RenderMode::NineSlice {
            patch_width,
            patch_height,
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            ..
        } => {
            for v in [
                1_u32,
                patch_width,
                patch_height,
                slice_left,
                slice_top,
                slice_right,
                slice_bottom,
                bleed.left,
                bleed.top,
                bleed.right,
                bleed.bottom,
            ] {
                fnv1a_mix_u64(hash, u64::from(v));
            }
        }
        RenderMode::FullFrame {
            width,
            height,
            bleed,
            ..
        } => {
            for v in [
                2_u32,
                width,
                height,
                bleed.left,
                bleed.top,
                bleed.right,
                bleed.bottom,
            ] {
                fnv1a_mix_u64(hash, u64::from(v));
            }
        }
    }
}

struct RingPerimeter {
    outer_x0: f32,
    outer_y0: f32,
    outer_x1: f32,
    outer_y1: f32,
    hole_x0: f32,
    hole_y0: f32,
    hole_x1: f32,
    hole_y1: f32,
}

impl RingPerimeter {
    fn from_anchor(anchor: Rect) -> Self {
        let x1 = anchor.x + anchor.width;
        let y1 = anchor.y + anchor.height;
        Self {
            outer_x0: anchor.x,
            outer_y0: anchor.y,
            outer_x1: x1,
            outer_y1: y1,
            hole_x0: anchor.x,
            hole_y0: anchor.y,
            hole_x1: x1,
            hole_y1: y1,
        }
    }

    fn absorb_pass(&mut self, anchor: Rect, mode: RenderMode) -> bool {
        let RenderMode::NineSlice {
            slice_left,
            slice_top,
            slice_right,
            slice_bottom,
            bleed,
            ..
        } = mode
        else {
            return false;
        };
        let ox0 = anchor.x - bleed.left as f32;
        let oy0 = anchor.y - bleed.top as f32;
        let ox1 = anchor.x + anchor.width + bleed.right as f32;
        let oy1 = anchor.y + anchor.height + bleed.bottom as f32;
        self.outer_x0 = self.outer_x0.min(ox0);
        self.outer_y0 = self.outer_y0.min(oy0);
        self.outer_x1 = self.outer_x1.max(ox1);
        self.outer_y1 = self.outer_y1.max(oy1);
        self.hole_x0 = self.hole_x0.max(ox0 + slice_left as f32);
        self.hole_y0 = self.hole_y0.max(oy0 + slice_top as f32);
        self.hole_x1 = self.hole_x1.min(ox1 - slice_right as f32);
        self.hole_y1 = self.hole_y1.min(oy1 - slice_bottom as f32);
        true
    }

    fn logical_strips(&self) -> Option<[Rect; 4]> {
        if self.hole_x1 <= self.hole_x0 + 1.0 || self.hole_y1 <= self.hole_y0 + 1.0 {
            return None;
        }
        let ow = self.outer_x1 - self.outer_x0;
        let hh = self.hole_y1 - self.hole_y0;
        Some([
            Rect::new(
                self.outer_x0,
                self.outer_y0,
                ow,
                (self.hole_y0 - self.outer_y0).max(0.0),
            ),
            Rect::new(
                self.outer_x0,
                self.hole_y1,
                ow,
                (self.outer_y1 - self.hole_y1).max(0.0),
            ),
            Rect::new(
                self.outer_x0,
                self.hole_y0,
                (self.hole_x0 - self.outer_x0).max(0.0),
                hh,
            ),
            Rect::new(
                self.hole_x1,
                self.hole_y0,
                (self.outer_x1 - self.hole_x1).max(0.0),
                hh,
            ),
        ])
    }
}

pub(super) fn project_nine_slice_ring_strips(
    proj: DamageProjection,
    anchor: Rect,
    plan: super::types::WindowDecorationPlan,
) -> Option<Vec<PhysicalRect>> {
    if plan.tab_indicator.is_some() || plan.label.is_some() {
        return None;
    }
    let passes = [plan.underlay, plan.overlay];
    if passes.iter().all(Option::is_none) {
        return Some(Vec::new());
    }
    let mut perimeter = RingPerimeter::from_anchor(anchor);
    for (_, mode, _, _) in passes.into_iter().flatten() {
        if !perimeter.absorb_pass(anchor, mode) {
            return None;
        }
    }
    let strips = perimeter.logical_strips()?;
    Some(
        strips
            .into_iter()
            .filter(|r| r.width > 0.0 && r.height > 0.0)
            .filter_map(|r| proj.project_rect(r))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_gpu::DecorationSurfaceId;

    fn sample_nine_slice_mode(bleed: (u32, u32, u32, u32), slice: u32) -> RenderMode {
        RenderMode::NineSlice {
            patch_width: 200,
            patch_height: 200,
            slice_left: slice,
            slice_top: slice,
            slice_right: slice,
            slice_bottom: slice,
            bleed: kylver_ssd::BleedInsets {
                left: bleed.0,
                top: bleed.1,
                right: bleed.2,
                bottom: bleed.3,
            },
            cache_key: 1,
        }
    }

    #[test]
    fn nine_slice_ring_strips_cover_bleed_and_leave_window_interior_untouched() {
        let proj = DamageProjection {
            src_logical_size: [3840.0, 2160.0],
            scene_phys_size: (3840, 2160),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
        };
        let anchor = Rect::new(100.0, 100.0, 1800.0, 1900.0);
        let plan = super::super::types::WindowDecorationPlan {
            client_radii: [0.0; 4],
            underlay: Some((
                DecorationSurfaceId::NineSlicePatch(1),
                sample_nine_slice_mode((40, 40, 40, 45), 85),
                200,
                200,
            )),
            overlay: Some((
                DecorationSurfaceId::NineSlicePatch(2),
                sample_nine_slice_mode((3, 3, 3, 3), 10),
                64,
                64,
            )),
            label: None,
            tab_indicator: None,
        };

        let strips = project_nine_slice_ring_strips(proj, anchor, plan).expect("ring strips");
        assert_eq!(strips.len(), 4);
        let interior = PhysicalRect::new(200, 200, 1600, 1700);
        assert!(strips.iter().all(|s| !s.intersects(interior)));

        let full_frame = super::super::types::WindowDecorationPlan {
            overlay: Some((
                DecorationSurfaceId::NineSlicePatch(3),
                RenderMode::FullFrame {
                    width: 1806,
                    height: 1906,
                    bleed: kylver_ssd::BleedInsets::default(),
                    cache_key: 3,
                },
                1806,
                1906,
            )),
            ..plan
        };
        assert!(project_nine_slice_ring_strips(proj, anchor, full_frame).is_none());
    }
}
