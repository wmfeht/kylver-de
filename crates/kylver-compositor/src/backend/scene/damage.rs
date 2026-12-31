// SPDX-License-Identifier: MIT

use std::hash::{Hash as _, Hasher as _};

use kylver_core::{Rect, WindowPose};
use kylver_gpu::{
    OutputTransform, PhysicalRect, QuadColorUniforms, RoundedClipRect, SceneTextureKey,
};
use kylver_ssd::RenderMode;
use smithay::{
    backend::renderer::utils::{CommitCounter, with_renderer_surface_state},
    reexports::wayland_server::{backend::ObjectId, protocol::wl_surface::WlSurface},
};

use crate::backend::damage::{
    DamageElementKey, OutputDamageTracker, TrackedDamageElement, project_buffer_damage_to_logical,
    project_logical_rect_to_physical, project_logical_rect_to_physical_inward,
};

use super::{ghost_icons::fnv1a_mix_u64, types::ResolvedSurfaceBuffer};

#[derive(Debug, Clone, Copy)]
pub(crate) struct DamageProjection {
    pub(crate) src_logical_size: [f32; 2],
    pub(crate) scene_phys_size: (u32, u32),
    pub(crate) scene_scale: f32,
    pub(crate) scene_transform: OutputTransform,
}

impl DamageProjection {
    pub(crate) fn project_rect(self, logical: Rect) -> Option<PhysicalRect> {
        project_logical_rect_to_physical(
            logical,
            self.src_logical_size,
            self.scene_phys_size,
            self.scene_scale,
            self.scene_transform,
            1,
        )
    }

    pub(super) fn project_rect_inward(self, logical: Rect) -> Option<PhysicalRect> {
        project_logical_rect_to_physical_inward(
            logical,
            (
                self.src_logical_size,
                self.scene_phys_size,
                self.scene_scale,
                self.scene_transform,
            ),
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
    pub(super) corner_radii_px: [f32; 4],
    pub(super) clip_rect: Option<RoundedClipRect>,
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

fn hash_clip_rect(hash: &mut u64, clip_rect: Option<RoundedClipRect>) {
    if let Some(clip) = clip_rect {
        fnv1a_mix_u64(hash, 1);
        for v in [clip.rect.x, clip.rect.y, clip.rect.width, clip.rect.height] {
            fnv1a_mix_u64(hash, u64::from(v.to_bits()));
        }
        for r in clip.corner_radii_px {
            fnv1a_mix_u64(hash, u64::from(r.to_bits()));
        }
    } else {
        fnv1a_mix_u64(hash, 0);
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
    for r in spec.corner_radii_px {
        fnv1a_mix_u64(&mut state_hash, u64::from(r.to_bits()));
    }
    hash_clip_rect(&mut state_hash, spec.clip_rect);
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
        chrome_ring_hole: None,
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

struct RingHole {
    hole_x0: f32,
    hole_y0: f32,
    hole_x1: f32,
    hole_y1: f32,
}

impl RingHole {
    fn from_anchor(anchor: Rect) -> Self {
        Self {
            hole_x0: anchor.x,
            hole_y0: anchor.y,
            hole_x1: anchor.x + anchor.width,
            hole_y1: anchor.y + anchor.height,
        }
    }

    fn absorb_pass(&mut self, anchor: Rect, mode: RenderMode, hole_inset_cap: Option<f32>) -> bool {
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
        let eff_inset = |slice: u32, bleed_side: u32| -> f32 {
            let patch_inset = slice as f32 - bleed_side as f32;
            hole_inset_cap.map_or(patch_inset, |cap| patch_inset.min(cap))
        };
        self.hole_x0 = self
            .hole_x0
            .max(anchor.x + eff_inset(slice_left, bleed.left));
        self.hole_y0 = self.hole_y0.max(anchor.y + eff_inset(slice_top, bleed.top));
        self.hole_x1 = self
            .hole_x1
            .min(anchor.x + anchor.width - eff_inset(slice_right, bleed.right));
        self.hole_y1 = self
            .hole_y1
            .min(anchor.y + anchor.height - eff_inset(slice_bottom, bleed.bottom));
        true
    }

    fn logical_rect(&self) -> Option<Rect> {
        let w = self.hole_x1 - self.hole_x0;
        let h = self.hole_y1 - self.hole_y0;
        (w > 1.0 && h > 1.0).then(|| Rect::new(self.hole_x0, self.hole_y0, w, h))
    }
}

pub(super) fn project_nine_slice_ring_hole(
    proj: DamageProjection,
    anchor: Rect,
    outer_bounds: PhysicalRect,
    plan: super::types::WindowDecorationPlan,
) -> Option<PhysicalRect> {
    if plan.tab_indicator.is_some() || plan.label.is_some() {
        return None;
    }
    let passes = [
        (plan.underlay, plan.underlay_hole_inset),
        (plan.overlay, None),
    ];
    if passes.iter().all(|(p, _)| p.is_none()) {
        return Some(outer_bounds);
    }
    let mut ring = RingHole::from_anchor(anchor);
    for (pass, inset_cap) in passes {
        let Some((_, mode, _, _)) = pass else {
            continue;
        };
        if !ring.absorb_pass(anchor, mode, inset_cap) {
            return None;
        }
    }
    let hole = proj.project_rect_inward(ring.logical_rect()?)?;
    hole.intersect(outer_bounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::damage::subtract_rect;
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
    fn nine_slice_ring_hole_yields_disjoint_strips_and_excludes_window_interior() {
        let proj = DamageProjection {
            src_logical_size: [3840.0, 2160.0],
            scene_phys_size: (3840, 2160),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
        };
        let anchor = Rect::new(100.0, 100.0, 1800.0, 1900.0);
        let outer = proj
            .project_rect(Rect::new(60.0, 60.0, 1880.0, 1985.0))
            .expect("outer bounds");
        let plan = super::super::types::WindowDecorationPlan {
            client_radii: [0.0; 4],
            underlay_hole_inset: None,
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
            label_icon_view: None,
            tab_indicator: None,
        };

        let hole = project_nine_slice_ring_hole(proj, anchor, outer, plan).expect("ring hole");
        let strips = subtract_rect(outer, hole);
        assert_eq!(strips.len(), 4);
        let interior = PhysicalRect::new(200, 200, 1600, 1700);
        assert!(strips.iter().all(|s| !s.intersects(interior)));
        for i in 0..strips.len() {
            for j in (i + 1)..strips.len() {
                assert!(!strips[i].intersects(strips[j]));
            }
        }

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
        assert!(project_nine_slice_ring_hole(proj, anchor, outer, full_frame).is_none());
    }

    fn test_global(
        phys: (u32, u32),
        scale_120: u32,
        transform: OutputTransform,
    ) -> crate::backend::damage::OutputSceneGlobalState {
        crate::backend::damage::OutputSceneGlobalState {
            physical_size: phys,
            scale_120,
            transform: transform as u8,
            mirror_of: None,
            theme_revision: 1,
            wallpaper_generations: [None, None],
            active_workspace: 1,
            has_fullscreen: false,
            shader_ctm_bits: None,
            force_full_frame: false,
        }
    }

    fn build_ring_chrome_element(
        proj: DamageProjection,
        win_and_commit: (u64, u64),
        anchor: Rect,
        plan: super::super::types::WindowDecorationPlan,
    ) -> TrackedDamageElement {
        let (win_id, commit) = win_and_commit;
        let mut chrome_logical = anchor;
        for (_, mode, _, _) in [plan.underlay, plan.overlay].into_iter().flatten() {
            let expanded = expand_rect_by_render_mode_bleed(anchor, mode);
            let x0 = chrome_logical.x.min(expanded.x);
            let y0 = chrome_logical.y.min(expanded.y);
            let x1 = (chrome_logical.x + chrome_logical.width).max(expanded.x + expanded.width);
            let y1 = (chrome_logical.y + chrome_logical.height).max(expanded.y + expanded.height);
            chrome_logical = Rect::new(x0, y0, x1 - x0, y1 - y0);
        }
        let visual_bounds = proj.project_rect(chrome_logical).expect("visual bounds");
        let content_bounds = proj.project_rect(anchor);
        let chrome_ring_hole = project_nine_slice_ring_hole(proj, anchor, visual_bounds, plan);
        TrackedDamageElement {
            key: DamageElementKey::WindowChrome(win_id),
            visual_bounds,
            content_bounds,
            blur_halo_bounds: None,
            chrome_ring_hole,
            state_hash: 42,
            surface_commit: Some(commit),
            committed_damage: None,
        }
    }

    fn assert_pairwise_disjoint(rects: &[PhysicalRect]) {
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                assert!(
                    !rects[i].intersects(rects[j]),
                    "damage rects must be pairwise disjoint: {:?} vs {:?}",
                    rects[i],
                    rects[j]
                );
            }
        }
    }

    fn plan_for_bleed(bleed: u32, slice: u32) -> super::super::types::WindowDecorationPlan {
        super::super::types::WindowDecorationPlan {
            client_radii: [0.0; 4],
            underlay_hole_inset: None,
            underlay: Some((
                DecorationSurfaceId::NineSlicePatch(1),
                sample_nine_slice_mode((bleed, bleed, bleed, bleed), slice),
                256,
                256,
            )),
            overlay: Some((
                DecorationSurfaceId::NineSlicePatch(2),
                sample_nine_slice_mode((3, 3, 3, 3), 10),
                64,
                64,
            )),
            label: None,
            label_icon_view: None,
            tab_indicator: None,
        }
    }

    #[test]
    fn nine_slice_ring_hole_end_to_end_double_buffered_bleed_shift_shrink_and_empty_transition() {
        let proj = DamageProjection {
            src_logical_size: [3840.0, 2160.0],
            scene_phys_size: (3840, 2160),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
        };
        let global = test_global((3840, 2160), 120, OutputTransform::Normal);
        let anchor = Rect::new(100.0, 100.0, 1800.0, 1900.0);
        let deep_interior = PhysicalRect::new(260, 260, 1480, 1580);
        let mut tracker = OutputDamageTracker::new();

        let make_snap = |plan, commit| crate::backend::damage::OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![build_ring_chrome_element(proj, (7, commit), anchor, plan)],
        };

        // Prime double-buffered swapchain (slots 1 and 2).
        let p1 = tracker.plan_frame(1, make_snap(plan_for_bleed(40, 85), 1));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(2, make_snap(plan_for_bleed(40, 85), 1));
        tracker.commit(p2.pending_commit);

        // 1. Steady-state commit bump + bleed growth (40 -> 45) on slot 1.
        let p3 = tracker.plan_frame(1, make_snap(plan_for_bleed(45, 85), 2));
        let r3 = p3.render_damage_rects.as_ref().expect("partial growth");
        assert_pairwise_disjoint(r3);
        assert!(r3.iter().all(|r| !r.intersects(deep_interior)));
        assert!(
            r3.iter()
                .any(|r| r.intersects(PhysicalRect::new(55, 55, 1890, 5)))
        );
        tracker.commit(p3.pending_commit);

        // 2. Bleed shrinkage (45 -> 40) + slice shift (85 -> 95) on slot 2 (buffer_age == 2):
        //    history union combines shifting outer & inner boundaries without swallowing interior.
        let p4 = tracker.plan_frame(2, make_snap(plan_for_bleed(40, 95), 3));
        assert_eq!(p4.buffer_age, 2);
        let r4 = p4.render_damage_rects.as_ref().expect("partial shrink");
        assert_pairwise_disjoint(r4);
        assert!(r4.iter().all(|r| !r.intersects(deep_interior)));
        assert!(
            r4.iter()
                .any(|r| r.intersects(PhysicalRect::new(55, 55, 1890, 5)))
        );
        tracker.commit(p4.pending_commit);

        // 3. Transition active NineSlice -> empty decoration (e.g. Everfjord focused borderless).
        let empty_plan = super::super::types::WindowDecorationPlan {
            client_radii: [0.0; 4],
            underlay_hole_inset: None,
            underlay: None,
            overlay: None,
            label: None,
            label_icon_view: None,
            tab_indicator: None,
        };
        let p5 = tracker.plan_frame(1, make_snap(empty_plan, 4));
        let r5 = p5.render_damage_rects.as_ref().expect("partial to empty");
        assert_pairwise_disjoint(r5);
        assert!(r5.iter().all(|r| !r.intersects(deep_interior)));
        assert!(
            r5.iter()
                .any(|r| r.intersects(PhysicalRect::new(60, 60, 1880, 10)))
        );
        tracker.commit(p5.pending_commit);

        // 4. Transition empty -> active NineSlice again.
        let p6 = tracker.plan_frame(2, make_snap(plan_for_bleed(40, 85), 5));
        let r6 = p6.render_damage_rects.as_ref().expect("partial from empty");
        assert_pairwise_disjoint(r6);
        assert!(r6.iter().all(|r| !r.intersects(deep_interior)));
    }

    #[test]
    fn adjacent_tiled_windows_with_overlapping_shadow_bleeds_keep_interiors_undamaged() {
        let proj = DamageProjection {
            src_logical_size: [3840.0, 2160.0],
            scene_phys_size: (3840, 2160),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
        };
        let global = test_global((3840, 2160), 120, OutputTransform::Normal);
        let left_win = Rect::new(16.0, 16.0, 1896.0, 2128.0);
        let right_win = Rect::new(1928.0, 16.0, 1896.0, 2128.0);
        let left_interior = PhysicalRect::new(200, 200, 1520, 1760);
        let right_interior = PhysicalRect::new(2120, 200, 1520, 1760);
        let mut tracker = OutputDamageTracker::new();

        let make_snap = |l_bleed, r_bleed, commit| crate::backend::damage::OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![
                build_ring_chrome_element(proj, (1, commit), left_win, plan_for_bleed(l_bleed, 85)),
                build_ring_chrome_element(
                    proj,
                    (2, commit),
                    right_win,
                    plan_for_bleed(r_bleed, 85),
                ),
            ],
        };

        let p1 = tracker.plan_frame(1, make_snap(45, 40, 1));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(2, make_snap(45, 40, 1));
        tracker.commit(p2.pending_commit);

        // Hover switches focus left -> right and back across double-buffered slots.
        let p3 = tracker.plan_frame(1, make_snap(40, 45, 2));
        let r3 = p3.render_damage_rects.as_ref().expect("partial swap 1");
        assert_pairwise_disjoint(r3);
        assert!(r3.iter().all(|r| !r.intersects(left_interior)));
        assert!(r3.iter().all(|r| !r.intersects(right_interior)));
        tracker.commit(p3.pending_commit);

        let p4 = tracker.plan_frame(2, make_snap(45, 40, 3));
        let r4 = p4.render_damage_rects.as_ref().expect("partial swap 2");
        assert_pairwise_disjoint(r4);
        assert!(r4.iter().all(|r| !r.intersects(left_interior)));
        assert!(r4.iter().all(|r| !r.intersects(right_interior)));
        let total_damage_px: u64 = r4.iter().map(|r| r.area()).sum();
        assert!(
            total_damage_px < 2_500_000,
            "two-window ring damage should stay far below full 4K frame (8.3M px), got {total_damage_px}"
        );
    }

    #[test]
    fn nine_slice_ring_hole_handles_fractional_scale_and_rotate90_transform() {
        let proj = DamageProjection {
            src_logical_size: [720.0, 1280.0],
            scene_phys_size: (1920, 1080),
            scene_scale: 1.5,
            scene_transform: OutputTransform::Rotate90,
        };
        let global = test_global((1920, 1080), 180, OutputTransform::Rotate90);
        let anchor = Rect::new(80.0, 80.0, 560.0, 1120.0);
        let mut tracker = OutputDamageTracker::new();

        let make_snap = |bleed, commit| crate::backend::damage::OutputSceneSnapshot {
            global: global.clone(),
            elements: vec![build_ring_chrome_element(
                proj,
                (9, commit),
                anchor,
                plan_for_bleed(bleed, 60),
            )],
        };

        let p1 = tracker.plan_frame(1, make_snap(20, 1));
        tracker.commit(p1.pending_commit);
        let p2 = tracker.plan_frame(2, make_snap(20, 1));
        tracker.commit(p2.pending_commit);

        let p3 = tracker.plan_frame(1, make_snap(24, 2));
        let r3 = p3
            .render_damage_rects
            .as_ref()
            .expect("rotated ring partial");
        assert_pairwise_disjoint(r3);
        let rotated_interior = proj
            .project_rect_inward(Rect::new(150.0, 150.0, 420.0, 980.0))
            .expect("rotated interior");
        assert!(
            r3.iter().all(|r| !r.intersects(rotated_interior)),
            "rotated fractional-scale interior must stay undamaged: {r3:?} vs {rotated_interior:?}"
        );
        assert!(r3.iter().all(|r| r.right() <= 1920 && r.bottom() <= 1080));
    }

    #[test]
    fn punched_underlay_hole_inset_tightens_ring_hole_against_large_shadow_slice() {
        let proj = DamageProjection {
            src_logical_size: [3840.0, 2160.0],
            scene_phys_size: (3840, 2160),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
        };
        let anchor = Rect::new(100.0, 100.0, 2093.0, 2106.0);
        let outer = proj
            .project_rect(Rect::new(60.0, 60.0, 2173.0, 2196.0))
            .expect("outer bounds");
        let base_plan = super::super::types::WindowDecorationPlan {
            client_radii: [16.0; 4],
            underlay_hole_inset: None,
            underlay: Some((
                DecorationSurfaceId::NineSlicePatch(1),
                sample_nine_slice_mode((40, 40, 40, 48), 94),
                200,
                200,
            )),
            overlay: Some((
                DecorationSurfaceId::NineSlicePatch(2),
                sample_nine_slice_mode((3, 3, 3, 3), 23),
                64,
                64,
            )),
            label: None,
            label_icon_view: None,
            tab_indicator: None,
        };
        let tight_plan = super::super::types::WindowDecorationPlan {
            underlay_hole_inset: Some(27.0),
            ..base_plan
        };

        let wide_hole = project_nine_slice_ring_hole(proj, anchor, outer, base_plan).expect("wide");
        let tight_hole =
            project_nine_slice_ring_hole(proj, anchor, outer, tight_plan).expect("tight");
        assert!(tight_hole.area() > wide_hole.area());
        assert_eq!(tight_hole.x, 128);
        assert_eq!(tight_hole.y, 128);
        assert_eq!(wide_hole.x, 155);
    }

    #[test]
    fn surface_state_hash_tracks_every_clip_rect_corner_radius() {
        let hash_of = |clip: Option<RoundedClipRect>| {
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            hash_clip_rect(&mut h, clip);
            h
        };
        let clip_rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        let base_hash = hash_of(Some(RoundedClipRect::with_radii(clip_rect, [8.0; 4])));
        assert_ne!(hash_of(None), base_hash);
        for corner in 0..4 {
            let mut radii = [8.0; 4];
            radii[corner] = 0.0;
            assert_ne!(
                hash_of(Some(RoundedClipRect::with_radii(clip_rect, radii))),
                base_hash,
                "clip_rect corner {corner} change must change surface state hash"
            );
        }
    }
}
