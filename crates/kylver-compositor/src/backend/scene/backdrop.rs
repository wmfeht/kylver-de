// SPDX-License-Identifier: MIT

//! Frosted-glass panel backdrop bounds, logical AABB intersection, and dirty-region fingerprinting.

use std::collections::HashMap;

use kylver_core::{Rect, WindowPose};
use kylver_gpu::{
    BackdropBlurRegion, BackdropCacheKey, BackdropContentFingerprint, BlurColorTarget,
    CachedBackdropQuad, ClientBufferId, DmabufImportCache, MAX_SHADOW_RADIUS_PX, MemfdPanelHost,
    OutputTransform, QuadColorUniforms, SceneItem, SceneQuad, SceneTextureKey, ShmTextureCache,
    SsdDrawItem, backdrop_blur_halo_px,
};

use super::types::SOFTWARE_CURSOR_BUFFER_ID;

pub(super) struct PlannedPanelBackdrop {
    pub(super) insert_before_item: usize,
    pub(super) cache_key: BackdropCacheKey,
    pub(super) phys_region: BackdropBlurRegion,
    pub(super) logical_output_bounds: Rect,
    pub(super) fingerprint: BackdropContentFingerprint,
    pub(super) cached_hit: Option<CachedBackdropQuad>,
}

/// Output geometry parameters needed to compute a panel backdrop's logical blur halo.
#[derive(Debug, Clone, Copy)]
pub(super) struct BackdropOutputGeometry {
    pub(super) scene_phys_size: (u32, u32),
    pub(super) src_logical_size: [f32; 2],
    pub(super) scene_scale: f32,
    pub(super) scene_transform: OutputTransform,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) color_target: BlurColorTarget,
    pub(super) clear_color: [f32; 4],
}

/// Borrowed texture and revision caches consulted while hashing a panel backdrop's fingerprint.
pub(super) struct BackdropFingerprintCaches<'a> {
    pub(super) dmabuf_cache: &'a DmabufImportCache,
    pub(super) shm_cache: &'a ShmTextureCache,
    pub(super) buffer_commit_revs: &'a HashMap<ClientBufferId, u64>,
    pub(super) wallpaper_slots: &'a [(ClientBufferId, Option<u64>)],
    pub(super) cursor_generation: u64,
    pub(super) panel_host: &'a MemfdPanelHost,
    pub(super) deco_external_gens: &'a [(u64, u64)],
    pub(super) deco_content_revs: &'a HashMap<u64, u64>,
}

/// Target region and prior draw history passed to [`compute_panel_backdrop_fingerprint`].
pub(super) struct BackdropFingerprintTarget<'a> {
    pub(super) phys_region: &'a BackdropBlurRegion,
    pub(super) logical_halo_rect: Option<Rect>,
    pub(super) prior_items: &'a [SceneItem<'a>],
    pub(super) prior_backdrops: &'a [PlannedPanelBackdrop],
}

pub(super) fn panel_needs_backdrop(region: &BackdropBlurRegion) -> bool {
    let has_shadow = region.shadow_radius_px > 0.0 && region.shadow_color[3] > 0.0;
    region.blur_px > 0 || has_shadow
}

pub(super) fn compute_panel_logical_halo_rect(
    logical_region: &BackdropBlurRegion,
    phys_blur_px: u32,
    geometry: &BackdropOutputGeometry,
) -> Option<Rect> {
    if phys_blur_px == 0 {
        return None;
    }
    let phys_halo = backdrop_blur_halo_px(phys_blur_px);
    let phys_size = geometry.scene_phys_size;
    let src_logical = geometry.src_logical_size;
    let (px_per_lx, px_per_ly) = if geometry.scene_transform.swaps_axes() {
        (
            (phys_size.1 as f32) / src_logical[0].max(1.0),
            (phys_size.0 as f32) / src_logical[1].max(1.0),
        )
    } else {
        (
            (phys_size.0 as f32) / src_logical[0].max(1.0),
            (phys_size.1 as f32) / src_logical[1].max(1.0),
        )
    };
    let halo_lx = (phys_halo as f32) / px_per_lx.max(0.01) + 1.0;
    let halo_ly = (phys_halo as f32) / px_per_ly.max(0.01) + 1.0;
    Some(Rect::new(
        logical_region.rect.x - halo_lx,
        logical_region.rect.y - halo_ly,
        logical_region.rect.width + 2.0 * halo_lx,
        logical_region.rect.height + 2.0 * halo_ly,
    ))
}

fn has_valid_shadow(region: &BackdropBlurRegion) -> bool {
    let radius_ok = region.shadow_radius_px.is_finite() && region.shadow_radius_px > 0.0;
    let alpha_ok = region.shadow_color[3].is_finite() && region.shadow_color[3] > 0.0;
    radius_ok && alpha_ok
}

fn has_valid_blur_rect(region: &BackdropBlurRegion) -> bool {
    let size_ok = region.rect.width > 0.0 && region.rect.height > 0.0;
    region.blur_px > 0 && size_ok
}

pub(super) fn panel_backdrop_logical_bounds(region: &BackdropBlurRegion) -> Rect {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    if has_valid_blur_rect(region) {
        min_x = min_x.min(region.rect.x - 1.0);
        min_y = min_y.min(region.rect.y - 1.0);
        max_x = max_x.max(region.rect.x + region.rect.width + 1.0);
        max_y = max_y.max(region.rect.y + region.rect.height + 1.0);
    }
    if has_valid_shadow(region) {
        let halo = (3.0 * region.shadow_radius_px.min(MAX_SHADOW_RADIUS_PX)).ceil() + 1.0;
        let ox = if region.shadow_offset[0].is_finite() {
            region.shadow_offset[0]
        } else {
            0.0
        };
        let oy = if region.shadow_offset[1].is_finite() {
            region.shadow_offset[1]
        } else {
            0.0
        };
        min_x = min_x.min(region.rect.x + ox - halo);
        min_y = min_y.min(region.rect.y + oy - halo);
        max_x = max_x.max(region.rect.x + ox + region.rect.width + halo);
        max_y = max_y.max(region.rect.y + oy + region.rect.height + halo);
    }
    if min_x < max_x && min_y < max_y {
        Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
    } else {
        Rect::default()
    }
}

fn is_valid_pose_rect(rect: Rect) -> bool {
    rect_is_finite(rect) && rect_has_area(rect)
}

fn is_valid_pose_transform(pose: &WindowPose) -> bool {
    let scale_ok = pose.scale.is_finite() && pose.scale > 0.0;
    let anchor_ok = pose.anchor.x.is_finite() && pose.anchor.y.is_finite();
    scale_ok && anchor_ok && pose.rotation.is_finite()
}

fn is_valid_pose_geometry(pose: &WindowPose) -> bool {
    is_valid_pose_rect(pose.rect) && is_valid_pose_transform(pose)
}

pub(super) fn pose_logical_aabb(pose: &WindowPose, opacity_override: Option<f32>) -> Option<Rect> {
    let opacity = opacity_override.unwrap_or(pose.opacity);
    if !opacity.is_finite() || opacity <= 0.0 {
        return None;
    }
    if !is_valid_pose_geometry(pose) {
        return None;
    }

    if pose.rotation == 0.0 {
        let w = pose.rect.width * pose.scale;
        let h = pose.rect.height * pose.scale;
        let x = pose.rect.x + (pose.rect.width - w) * pose.anchor.x;
        let y = pose.rect.y + (pose.rect.height - h) * pose.anchor.y;
        return Some(Rect::new(x - 1.0, y - 1.0, w + 2.0, h + 2.0));
    }

    let ax = pose.rect.width * pose.anchor.x;
    let ay = pose.rect.height * pose.anchor.y;
    let (sin_r, cos_r) = pose.rotation.sin_cos();
    let corners = [
        (0.0_f32, 0.0_f32),
        (pose.rect.width, 0.0_f32),
        (0.0_f32, pose.rect.height),
        (pose.rect.width, pose.rect.height),
    ];
    let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
    let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (cx, cy) in corners {
        let rel_x = (cx - ax) * pose.scale;
        let rel_y = (cy - ay) * pose.scale;
        let px = pose.rect.x + ax + rel_x * cos_r - rel_y * sin_r;
        let py = pose.rect.y + ay + rel_x * sin_r + rel_y * cos_r;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Some(Rect::new(
        min_x - 1.0,
        min_y - 1.0,
        (max_x - min_x).max(0.0) + 2.0,
        (max_y - min_y).max(0.0) + 2.0,
    ))
}

pub(super) fn scene_item_logical_aabb(item: &SceneItem<'_>) -> Option<Rect> {
    match item {
        SceneItem::SolidRect { pose, .. } => pose_logical_aabb(pose, None),
        SceneItem::TexturedQuad { quad, .. } => {
            pose_logical_aabb(&quad.pose, quad.opacity_override)
        }
        SceneItem::SsdOverlay(ssd) => {
            if ssd.instances.is_empty() {
                None
            } else {
                pose_logical_aabb(&ssd.pose, None)
            }
        }
        SceneItem::PhysicalTexturedQuad { .. } => None,
    }
}

fn rect_is_finite(r: Rect) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite()
}

fn rect_has_area(r: Rect) -> bool {
    r.width > 0.0 && r.height > 0.0
}

pub(super) fn rects_intersect_logical(a: Rect, b: Rect) -> bool {
    if !rect_is_finite(a) || !rect_is_finite(b) {
        return true;
    }
    if !rect_has_area(a) || !rect_has_area(b) {
        return false;
    }
    let overlap_x = a.x < b.x + b.width && a.x + a.width > b.x;
    let overlap_y = a.y < b.y + b.height && a.y + a.height > b.y;
    overlap_x && overlap_y
}

pub(super) struct BackdropFingerprintHasher {
    lo: u64,
    hi: u64,
}

impl BackdropFingerprintHasher {
    pub(super) const fn new() -> Self {
        Self {
            lo: 0xcbf2_9ce4_8422_2325,
            hi: 0x9e37_79b9_7f4a_7c15,
        }
    }

    pub(super) fn mix_u64(&mut self, value: u64) {
        self.lo ^= value;
        self.lo = self.lo.wrapping_mul(0x0000_0100_0000_01b3);
        let mixed = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
        self.hi = (self.hi ^ mixed)
            .rotate_left(27)
            .wrapping_mul(0x94d0_49bb_1331_11eb);
        self.hi ^= self.lo.rotate_right(19);
    }

    pub(super) fn mix_u32(&mut self, value: u32) {
        self.mix_u64(u64::from(value));
    }

    pub(super) fn mix_f32(&mut self, value: f32) {
        let bits = if !value.is_finite() || value == 0.0 {
            0.0_f32.to_bits()
        } else {
            value.to_bits()
        };
        self.mix_u32(bits);
    }

    pub(super) fn mix_f32_slice(&mut self, values: &[f32]) {
        for &v in values {
            self.mix_f32(v);
        }
    }

    pub(super) fn mix_rect(&mut self, rect: Rect) {
        self.mix_f32(rect.x);
        self.mix_f32(rect.y);
        self.mix_f32(rect.width);
        self.mix_f32(rect.height);
    }

    pub(super) fn mix_pose(&mut self, pose: &WindowPose) {
        self.mix_rect(pose.rect);
        self.mix_f32(pose.scale);
        self.mix_f32(pose.anchor.x);
        self.mix_f32(pose.anchor.y);
        self.mix_f32(pose.rotation);
        self.mix_f32(pose.opacity);
    }

    pub(super) fn finish(mut self) -> BackdropContentFingerprint {
        self.lo ^= self.lo >> 33;
        self.lo = self.lo.wrapping_mul(0xff51_afd7_ed55_8ccd);
        self.lo ^= self.lo >> 33;
        self.hi ^= self.hi >> 30;
        self.hi = self.hi.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        self.hi ^= self.hi >> 27;
        BackdropContentFingerprint((u128::from(self.hi) << 64) | u128::from(self.lo))
    }
}

pub(super) fn transform_discriminant(t: OutputTransform) -> u64 {
    match t {
        OutputTransform::Normal => 0,
        OutputTransform::Rotate90 => 1,
        OutputTransform::Rotate180 => 2,
        OutputTransform::Rotate270 => 3,
        OutputTransform::Flipped => 4,
        OutputTransform::Flipped90 => 5,
        OutputTransform::Flipped180 => 6,
        OutputTransform::Flipped270 => 7,
    }
}

fn mix_backdrop_header(
    h: &mut BackdropFingerprintHasher,
    geometry: &BackdropOutputGeometry,
    phys_region: &BackdropBlurRegion,
) {
    h.mix_u32(geometry.scene_phys_size.0);
    h.mix_u32(geometry.scene_phys_size.1);
    h.mix_f32(geometry.src_logical_size[0]);
    h.mix_f32(geometry.src_logical_size[1]);
    h.mix_f32(geometry.scene_scale);
    h.mix_u64(transform_discriminant(geometry.scene_transform));
    h.mix_u64(u64::from(geometry.target_format.is_srgb()));
    match geometry.color_target {
        BlurColorTarget::AutoFromFormat => h.mix_u64(0),
        BlurColorTarget::HdrLinearBt2020 {
            white_nits,
            sdr_eotf,
        } => {
            let (eotf_mode, eotf_gamma) = QuadColorUniforms::sdr_eotf_params(sdr_eotf);
            h.mix_u64(1);
            h.mix_f32(white_nits);
            h.mix_u32(eotf_mode);
            h.mix_f32(eotf_gamma);
        }
    }
    h.mix_f32_slice(&geometry.clear_color);
    h.mix_rect(phys_region.rect);
    h.mix_f32(phys_region.corner_radius_px);
    h.mix_u32(phys_region.blur_px);
    h.mix_u32(u32::from(phys_region.opacity_u8));
    h.mix_f32_slice(&phys_region.tint_rgba);
    h.mix_f32(phys_region.shadow_radius_px);
    h.mix_f32(phys_region.shadow_offset[0]);
    h.mix_f32(phys_region.shadow_offset[1]);
    h.mix_f32_slice(&phys_region.shadow_color);
}

fn mix_earlier_backdrop(
    h: &mut BackdropFingerprintHasher,
    earlier: &PlannedPanelBackdrop,
    halo_rect: Rect,
) {
    if !rects_intersect_logical(earlier.logical_output_bounds, halo_rect) {
        return;
    }
    h.mix_u64(0xBADC_0FFE_0000_0001);
    h.mix_u32(earlier.cache_key.output_id);
    h.mix_u64(earlier.cache_key.panel_id);
    h.mix_u32(earlier.cache_key.region_index);
    h.mix_u64(earlier.fingerprint.0 as u64);
    h.mix_u64((earlier.fingerprint.0 >> 64) as u64);
    h.mix_rect(earlier.logical_output_bounds);
}

fn mix_shm_buffer_key(
    h: &mut BackdropFingerprintHasher,
    buf_id: ClientBufferId,
    caches: &BackdropFingerprintCaches<'_>,
) {
    h.mix_u64(11);
    h.mix_u64(buf_id.0);
    let wallpaper_rev = caches
        .wallpaper_slots
        .iter()
        .find(|(id, _)| *id == buf_id)
        .map(|(_, generation)| generation.unwrap_or(0));
    let rev = if let Some(rev) = wallpaper_rev {
        rev
    } else if buf_id == SOFTWARE_CURSOR_BUFFER_ID {
        caches.cursor_generation
    } else {
        caches.buffer_commit_revs.get(&buf_id).copied().unwrap_or(0)
    };
    h.mix_u64(rev);
    if let Some(tex) = caches.shm_cache.get(buf_id) {
        h.mix_u64(tex.generation());
        h.mix_u64(tex.upload_revision());
        h.mix_u32(tex.width());
        h.mix_u32(tex.height());
    }
}

fn mix_texture_key(
    h: &mut BackdropFingerprintHasher,
    texture: SceneTextureKey,
    caches: &BackdropFingerprintCaches<'_>,
) {
    match texture {
        SceneTextureKey::ClientBuffer(buf_id) => {
            h.mix_u64(10);
            h.mix_u64(buf_id.0);
            h.mix_u64(caches.buffer_commit_revs.get(&buf_id).copied().unwrap_or(0));
            if let Some(tex) = caches.dmabuf_cache.get(buf_id) {
                h.mix_u64(tex.generation());
                h.mix_u64(tex.upload_revision());
                h.mix_u32(tex.width());
                h.mix_u32(tex.height());
            }
        }
        SceneTextureKey::ShmBuffer(buf_id) => mix_shm_buffer_key(h, buf_id, caches),
        SceneTextureKey::SinglePixel(rgba) => {
            h.mix_u64(12);
            h.mix_u32(u32::from_le_bytes(rgba));
        }
        SceneTextureKey::ShellPanel(panel_id) => {
            h.mix_u64(13);
            h.mix_u64(panel_id.0);
            if let Some(panel) = caches.panel_host.panel(panel_id) {
                h.mix_u64(panel.target_generation());
                h.mix_u64(panel.render_count());
                h.mix_u32(panel.last_frame_seq().unwrap_or(u32::MAX));
                h.mix_u32(panel.width());
                h.mix_u32(panel.height());
            }
        }
        SceneTextureKey::ExternalView(ext_id) => {
            h.mix_u64(14);
            h.mix_u64(ext_id);
            h.mix_u64(caches.deco_content_revs.get(&ext_id).copied().unwrap_or(0));
            if let Some(&(_, generation)) = caches
                .deco_external_gens
                .iter()
                .find(|(id, _)| *id == ext_id)
            {
                h.mix_u64(generation);
            }
        }
        SceneTextureKey::CachedBackdrop(cache_key) => {
            h.mix_u64(15);
            h.mix_u32(cache_key.output_id);
            h.mix_u64(cache_key.panel_id);
            h.mix_u32(cache_key.region_index);
        }
    }
}

fn mix_textured_quad_item(
    h: &mut BackdropFingerprintHasher,
    texture: SceneTextureKey,
    quad: &SceneQuad,
    caches: &BackdropFingerprintCaches<'_>,
) {
    h.mix_u64(2);
    h.mix_pose(&quad.pose);
    h.mix_f32(quad.corner_radius_px);
    h.mix_rect(quad.uv_rect);
    h.mix_f32(quad.effective_opacity());
    h.mix_u32(
        u32::from(quad.flags.force_opaque)
            | (u32::from(quad.flags.swap_rb) << 1)
            | (u32::from(quad.flags.straight_alpha) << 2),
    );
    if let Some(clip) = quad.clip_rect {
        h.mix_u64(1);
        h.mix_rect(clip.rect);
        h.mix_f32(clip.corner_radius_px);
    } else {
        h.mix_u64(0);
    }
    super::hdr_resolve::mix_backdrop_color_uniforms(h, quad.color_uniforms);
    mix_texture_key(h, texture, caches);
}

fn mix_ssd_overlay_item(h: &mut BackdropFingerprintHasher, ssd: &SsdDrawItem<'_>) {
    h.mix_u64(3);
    h.mix_u64(ssd.window_id.0);
    h.mix_pose(&ssd.pose);
    h.mix_u64(ssd.instances.len() as u64);
    super::hdr_resolve::mix_backdrop_color_uniforms(h, ssd.color_uniforms);
    if let Some(rev) = ssd.content_revision {
        h.mix_u64(1);
        h.mix_u64(rev);
        return;
    }
    h.mix_u64(0);
    for inst in ssd.instances {
        h.mix_f32_slice(&inst.rect);
        h.mix_f32_slice(&inst.radii);
        h.mix_f32_slice(&inst.fill);
        h.mix_f32_slice(&inst.border);
        h.mix_f32_slice(&inst.params);
        h.mix_f32_slice(&inst.uv);
        h.mix_f32_slice(&inst.clip);
        for v in inst.fade {
            h.mix_u32(v);
        }
    }
}

fn mix_scene_item(
    h: &mut BackdropFingerprintHasher,
    item: &SceneItem<'_>,
    caches: &BackdropFingerprintCaches<'_>,
) {
    match item {
        SceneItem::SolidRect {
            pose,
            corner_radius_px,
            color,
            clip_rect,
            color_uniforms,
        } => {
            h.mix_u64(1);
            h.mix_pose(pose);
            h.mix_f32(*corner_radius_px);
            h.mix_f32_slice(color);
            if let Some(clip) = clip_rect {
                h.mix_u64(1);
                h.mix_rect(clip.rect);
                h.mix_f32(clip.corner_radius_px);
            } else {
                h.mix_u64(0);
            }
            super::hdr_resolve::mix_backdrop_color_uniforms(h, *color_uniforms);
        }
        SceneItem::TexturedQuad { texture, quad } => {
            mix_textured_quad_item(h, *texture, quad, caches);
        }
        SceneItem::SsdOverlay(ssd) => mix_ssd_overlay_item(h, ssd),
        SceneItem::PhysicalTexturedQuad { .. } => {}
    }
}

pub(super) fn compute_panel_backdrop_fingerprint(
    geometry: &BackdropOutputGeometry,
    target: &BackdropFingerprintTarget<'_>,
    caches: &BackdropFingerprintCaches<'_>,
) -> BackdropContentFingerprint {
    let mut h = BackdropFingerprintHasher::new();
    mix_backdrop_header(&mut h, geometry, target.phys_region);

    let Some(halo_rect) = target.logical_halo_rect else {
        // Shadow-only panel (`blur_px == 0`): does not sample scene pixels underneath.
        return h.finish();
    };

    // Walk all earlier scene items and earlier panel backdrops in exact back-to-front draw order,
    // hashing every intersecting item's geometry, style, and backing texture content revision.
    let mut backdrop_idx = 0_usize;
    for (item_idx, item) in target.prior_items.iter().enumerate() {
        while backdrop_idx < target.prior_backdrops.len()
            && target.prior_backdrops[backdrop_idx].insert_before_item == item_idx
        {
            mix_earlier_backdrop(&mut h, &target.prior_backdrops[backdrop_idx], halo_rect);
            backdrop_idx += 1;
        }
        let Some(bounds) = scene_item_logical_aabb(item) else {
            continue;
        };
        if rects_intersect_logical(bounds, halo_rect) {
            mix_scene_item(&mut h, item, caches);
        }
    }

    // Flush any remaining earlier panel backdrops positioned right at `prior_items.len()`.
    for earlier in &target.prior_backdrops[backdrop_idx..] {
        mix_earlier_backdrop(&mut h, earlier, halo_rect);
    }

    h.finish()
}
