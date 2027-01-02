// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::{LayerLevel, OutputId, Rect, WindowId, WindowPose};
use kylver_gpu::{
    BackdropBlurRegion, DecorationSurfaceId, MemfdPanelHost, MemfdPanelSurface, OutputTransform,
    PhysicalRect,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use kylver_ssd::{SsdInsets, SsdMetrics, SsdWindowSpec};
use smithay::{
    desktop::PopupManager,
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{IsAlive, Logical, Point},
    wayland::compositor::with_states,
};

use crate::{
    backend::damage::{
        DamageElementKey, OutputDamageTracker, OutputSceneGlobalState, OutputSceneSnapshot,
        TrackedDamageElement,
    },
    ssd_input::SsdCursorIcon,
    state::{KylverState, compute_resize_anchor_offset, window_geometry_offset},
    xwayland::ManagedWindow,
};

use super::{
    cursor::scale_to_scale_120,
    damage::{
        DamageProjection, SurfaceDamageSpec, build_surface_damage_element,
        expand_rect_by_render_mode_bleed, hash_object_id, hash_window_pose_transform,
        mix_render_mode_geometry, project_nine_slice_ring_hole,
    },
    ghost_icons::fnv1a_mix_u64,
    hdr_resolve::{
        OutputHdrFrameState, hash_icc_digest, hash_quad_color_uniforms, is_10bit_resolved_buffer,
        resolve_ime_parent_window_id, window_is_native_hdr,
    },
    layer_surfaces::{
        NON_OVERLAY_LAYER_LEVELS, OVERLAY_LAYER_LEVELS, collect_layer_popups_back_to_front,
        layer_popup_origin, snapped_surface_draw_rect, top_chrome_placement,
        uses_tier2_window_backdrop,
    },
    panels::PanelDrawSpec,
    quads::{
        PixelSnapFlags, SurfaceQuadLayout, build_root_surface_quad, build_subsurface_quad,
        child_pose_sharing_pivot, collect_surface_tree_back_to_front, pose_is_rotated_or_tilted,
        resolve_surface_logical_draw_size, should_snap_window_to_pixel_grid,
        snap_coord_to_physical_grid, snap_window_pose_and_content_rect,
    },
    types::{OutputRenderTargetSpec, PendingSsdDraw, SyncedSurfaceBuffers, WindowDecorationPlan},
    window_layout::OrderedVisibleWindow,
};

pub(super) struct DamageSnapshotInput<'a> {
    pub(super) tracker: &'a OutputDamageTracker,
    pub(super) state: &'a KylverState,
    pub(super) panel_host: &'a MemfdPanelHost,
    pub(super) synced: &'a SyncedSurfaceBuffers,
    pub(super) ordered_windows: &'a [OrderedVisibleWindow],
    pub(super) window_ssd_specs: &'a HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    pub(super) window_decorations: &'a HashMap<WindowId, WindowDecorationPlan>,
    pub(super) deco_view_ids: &'a HashMap<DecorationSurfaceId, (u64, u64)>,
    pub(super) deco_content_revs: &'a HashMap<u64, u64>,
    pub(super) panel_specs: &'a [PanelDrawSpec],
    pub(super) ssd_metrics: &'a SsdMetrics,
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) src_origin: (f32, f32),
    pub(super) src_logical_size: [f32; 2],
    pub(super) scene_phys_size: (u32, u32),
    pub(super) scene_scale: f32,
    pub(super) scene_transform: OutputTransform,
    pub(super) px_per_logical: (f32, f32),
    pub(super) multi_output: bool,
    pub(super) scene_output_id: OutputId,
    pub(super) target_workspace: u32,
    pub(super) theme_revision: u64,
    pub(super) wallpaper_generations: [Option<u64>; 2],
    pub(super) has_fullscreen: bool,
    pub(super) active_color_matrix: Option<[f32; 9]>,
    pub(super) force_full_frame: bool,
    pub(super) software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    pub(super) ssd_hover_cursor: SsdCursorIcon,
    pub(super) overview_active: bool,
    pub(super) isolating_window: bool,
    pub(super) is_workspace_sliding: bool,
    pub(super) hdr_ctx: &'a OutputHdrFrameState,
}

impl DamageSnapshotInput<'_> {
    fn projection(&self) -> DamageProjection {
        DamageProjection {
            src_logical_size: self.src_logical_size,
            scene_phys_size: self.scene_phys_size,
            scene_scale: self.scene_scale,
            scene_transform: self.scene_transform,
        }
    }
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn hash_panel_state(panel: &PanelDrawSpec, panel_host: &MemfdPanelHost) -> u64 {
    let mut state_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix_u64(&mut state_hash, panel.layer as u64);
    fnv1a_mix_u64(&mut state_hash, panel.blur_regions.len() as u64);
    for br in &panel.blur_regions {
        for v in [br.rect.x, br.rect.y, br.rect.width, br.rect.height] {
            fnv1a_mix_u64(&mut state_hash, u64::from(v.to_bits()));
        }
        fnv1a_mix_u64(&mut state_hash, u64::from(br.blur_px));
        for r in br.corner_radii_px {
            fnv1a_mix_u64(&mut state_hash, u64::from(r.to_bits()));
        }
        fnv1a_mix_u64(&mut state_hash, u64::from(br.shadow_radius_px.to_bits()));
        fnv1a_mix_u64(&mut state_hash, u64::from(br.shadow_offset[0].to_bits()));
        fnv1a_mix_u64(&mut state_hash, u64::from(br.shadow_offset[1].to_bits()));
        fnv1a_mix_u64(&mut state_hash, u64::from(br.opacity_u8));
        for c in br.tint_rgba {
            fnv1a_mix_u64(&mut state_hash, u64::from(c.to_bits()));
        }
        for c in br.shadow_color {
            fnv1a_mix_u64(&mut state_hash, u64::from(c.to_bits()));
        }
    }
    if let Some(surf) = panel_host.panel(panel.panel_id) {
        fnv1a_mix_u64(&mut state_hash, surf.target_generation());
    }
    if panel.desktop_sample_rev != 0 {
        fnv1a_mix_u64(&mut state_hash, panel.desktop_sample_rev);
    }
    state_hash
}

fn clamp_panel_rect(rect: PhysicalRect, bounds: PhysicalRect) -> Option<PhysicalRect> {
    let x0 = rect.x.max(bounds.x);
    let y0 = rect.y.max(bounds.y);
    let x1 = rect.right().min(bounds.right());
    let y1 = rect.bottom().min(bounds.bottom());
    (x1 > x0 && y1 > y0).then(|| PhysicalRect::new(x0, y0, x1 - x0, y1 - y0))
}

fn project_panel_damage(
    panel: &PanelDrawSpec,
    surf: &MemfdPanelSurface,
    prev_seq: u32,
    proj: DamageProjection,
) -> Option<Vec<PhysicalRect>> {
    let raw_rects = surf.damage_since(prev_seq)?;
    let sx = panel.rect.width / (surf.width().max(1) as f32);
    let sy = panel.rect.height / (surf.height().max(1) as f32);
    let out = raw_rects
        .into_iter()
        .filter_map(|r| {
            let logical = Rect::new(
                panel.rect.x + (r.x as f32) * sx,
                panel.rect.y + (r.y as f32) * sy,
                (r.width as f32) * sx,
                (r.height as f32) * sy,
            );
            proj.project_rect(logical)
        })
        .collect();
    Some(out)
}

fn expand_rect_pad(rect: Rect, pad: f32) -> Rect {
    Rect::new(
        rect.x - pad,
        rect.y - pad,
        rect.width + pad * 2.0,
        rect.height + pad * 2.0,
    )
}

fn logical_blur_halo_pad(logical_blur_px: u32, scale: f32) -> f32 {
    if logical_blur_px == 0 {
        return 0.0;
    }
    let eff_scale = scale.max(0.25);
    let phys_blur = ((logical_blur_px as f32) * eff_scale).round().max(1.0) as u32;
    (kylver_gpu::backdrop_blur_halo_px(phys_blur) as f32) / eff_scale
}

fn blur_region_extents(br: &BackdropBlurRegion, scale: f32) -> (Option<Rect>, Option<Rect>) {
    let has_shadow = br.shadow_radius_px > 0.0 && br.shadow_color[3] > 0.0;
    let shadow_pad = if has_shadow {
        3.0 * br.shadow_radius_px.min(kylver_gpu::MAX_SHADOW_RADIUS_PX)
            + br.shadow_offset[0].abs().max(br.shadow_offset[1].abs())
            + 2.0
    } else {
        0.0
    };
    let blur_pad = logical_blur_halo_pad(br.blur_px, scale);
    let shadow = has_shadow.then(|| expand_rect_pad(br.rect, shadow_pad));
    let halo = (br.blur_px > 0 || has_shadow)
        .then(|| expand_rect_pad(br.rect, blur_pad.max(shadow_pad) + 2.0));
    (shadow, halo)
}

fn panel_blur_and_shadow_bounds(panel: &PanelDrawSpec, scale: f32) -> (Rect, Option<Rect>) {
    let mut visual_logical = panel.rect;
    let mut halo_logical: Option<Rect> = None;
    for br in &panel.blur_regions {
        let (shadow, halo) = blur_region_extents(br, scale);
        if let Some(expanded) = shadow {
            visual_logical = union_rect(visual_logical, expanded);
        }
        if let Some(next_halo) = halo {
            halo_logical = Some(halo_logical.map_or(next_halo, |prev| union_rect(prev, next_halo)));
        }
    }
    (visual_logical, halo_logical)
}

fn push_panel_layer_elements(
    input: &DamageSnapshotInput<'_>,
    layer: PanelLayer,
    out: &mut Vec<TrackedDamageElement>,
) {
    let proj = input.projection();
    for panel in input.panel_specs.iter().filter(|p| p.layer == layer) {
        let (visual_logical, halo_logical) = panel_blur_and_shadow_bounds(panel, proj.scene_scale);
        let Some(visual_bounds) = proj.project_rect(visual_logical) else {
            continue;
        };
        let blur_halo_bounds = halo_logical.and_then(|rect| proj.project_rect(rect));
        let key = DamageElementKey::ShellPanel(panel.panel_id.0);
        let surf = input.panel_host.panel(panel.panel_id);
        let surface_commit = surf
            .and_then(MemfdPanelSurface::last_frame_seq)
            .map(u64::from);
        let committed_damage = if !panel.desktop_damage_rects.is_empty() {
            let rects: Vec<PhysicalRect> = panel
                .desktop_damage_rects
                .iter()
                .filter_map(|&r| proj.project_rect(r))
                .filter_map(|r| clamp_panel_rect(r, visual_bounds))
                .collect();
            (!rects.is_empty()).then_some(rects)
        } else {
            input
                .tracker
                .prev_surface_commit(key)
                .zip(surface_commit)
                .filter(|(prev, cur)| prev != cur)
                .and_then(|(prev, _)| u32::try_from(prev).ok())
                .and_then(|prev_seq| project_panel_damage(panel, surf?, prev_seq, proj))
                .map(|rects| {
                    rects
                        .into_iter()
                        .filter_map(|r| clamp_panel_rect(r, visual_bounds))
                        .collect()
                })
        };
        out.push(TrackedDamageElement {
            key,
            visual_bounds,
            content_bounds: Some(visual_bounds),
            blur_halo_bounds,
            chrome_ring_hole: None,
            state_hash: hash_panel_state(panel, input.panel_host),
            surface_commit,
            committed_damage,
        });
    }
}

fn resolve_window_ssd_chrome<'a>(
    input: &DamageSnapshotInput<'a>,
    win_id: WindowId,
    is_fullscreen: bool,
    has_deco_plan: bool,
) -> (SsdInsets, [f32; 4], SsdInsets, Option<&'a PendingSsdDraw>) {
    let Some((ssd_spec, pending)) = input.window_ssd_specs.get(&win_id) else {
        return (SsdInsets::ZERO, [0.0; 4], SsdInsets::ZERO, None);
    };
    let (insets, radii, chrome_insets) = super::render_windows::resolve_window_ssd_geometry(
        *input.ssd_metrics,
        (ssd_spec, pending.as_ref()),
        is_fullscreen,
        has_deco_plan,
    );
    (insets, radii, chrome_insets, pending.as_ref())
}

fn mix_deco_view_id(
    deco_view_ids: &HashMap<DecorationSurfaceId, (u64, u64)>,
    deco_content_revs: &HashMap<u64, u64>,
    surf_id: DecorationSurfaceId,
    chrome_hash: &mut u64,
) {
    if let Some(&(ext_id, generation)) = deco_view_ids.get(&surf_id) {
        fnv1a_mix_u64(chrome_hash, ext_id);
        fnv1a_mix_u64(chrome_hash, generation);
        let content_rev = deco_content_revs.get(&ext_id).copied().unwrap_or(0);
        fnv1a_mix_u64(chrome_hash, content_rev);
    }
}

fn mix_deco_plan_chrome(
    deco_plan: WindowDecorationPlan,
    input: &DamageSnapshotInput<'_>,
    pose_and_visual: (&WindowPose, Rect),
    chrome_state: (&mut Rect, &mut u64),
) -> u64 {
    let (pose, visual_rect) = pose_and_visual;
    let (chrome_logical, chrome_hash) = chrome_state;
    for r in deco_plan.client_radii {
        fnv1a_mix_u64(chrome_hash, u64::from(r.to_bits()));
    }
    let transformed = pose_is_rotated_or_tilted(pose) || pose.has_non_uniform_or_3d_transform();
    let anchor_rect = if transformed { pose.rect } else { visual_rect };
    let project_deco = |r: Rect| -> Rect {
        if transformed {
            child_pose_sharing_pivot(pose, r)
                .projected_aabb()
                .unwrap_or(r)
        } else {
            r
        }
    };
    let mut deco_commit_hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (pass_tag, pass) in [deco_plan.underlay, deco_plan.overlay]
        .into_iter()
        .enumerate()
    {
        fnv1a_mix_u64(&mut deco_commit_hash, pass_tag as u64);
        let Some((surf_id, mode, _, _)) = pass else {
            fnv1a_mix_u64(&mut deco_commit_hash, 0);
            continue;
        };
        *chrome_logical = union_rect(
            *chrome_logical,
            project_deco(expand_rect_by_render_mode_bleed(anchor_rect, mode)),
        );
        mix_render_mode_geometry(mode, &mut deco_commit_hash);
        mix_deco_view_id(
            input.deco_view_ids,
            input.deco_content_revs,
            surf_id,
            &mut deco_commit_hash,
        );
    }
    if let Some((tab_id, off_x, off_y, cw, ch, _, _)) = deco_plan.tab_indicator {
        let tab_rect = Rect::new(
            anchor_rect.x + off_x as f32,
            anchor_rect.y + off_y as f32,
            cw.max(1) as f32,
            ch.max(1) as f32,
        );
        *chrome_logical = union_rect(*chrome_logical, project_deco(tab_rect));
        mix_deco_view_id(
            input.deco_view_ids,
            input.deco_content_revs,
            tab_id,
            chrome_hash,
        );
    }
    deco_commit_hash
}

fn hash_window_chrome_pose(
    hash: &mut u64,
    pose: &WindowPose,
    frame_radii_px: [f32; 4],
    content_radii_px: [f32; 4],
) {
    hash_window_pose_transform(hash, pose);
    fnv1a_mix_u64(hash, u64::from(pose.opacity.to_bits()));
    for r in frame_radii_px {
        fnv1a_mix_u64(hash, u64::from(r.to_bits()));
    }
    for r in content_radii_px {
        fnv1a_mix_u64(hash, u64::from(r.to_bits()));
    }
}

fn project_chrome_content_and_halo(
    proj: DamageProjection,
    item: &OrderedVisibleWindow,
    pose: &WindowPose,
    content_rect: Rect,
    has_layer_underlay: bool,
) -> (
    Option<kylver_gpu::PhysicalRect>,
    Option<kylver_gpu::PhysicalRect>,
) {
    let content_logical = if pose.is_identity_transform() {
        Some(content_rect)
    } else {
        child_pose_sharing_pivot(pose, content_rect).projected_aabb()
    };
    let content_bounds = content_logical.and_then(|r| proj.project_rect(r));
    let blur_halo_bounds = (uses_tier2_window_backdrop(item.floating, has_layer_underlay)
        && !item.in_overview
        && item.transparency.blur_enabled
        && item.transparency.blur_px > 0)
        .then(|| {
            let pad = logical_blur_halo_pad(item.transparency.blur_px, proj.scene_scale) + 2.0;
            Rect::new(
                content_rect.x - pad,
                content_rect.y - pad,
                content_rect.width + pad * 2.0,
                content_rect.height + pad * 2.0,
            )
        })
        .and_then(|r| proj.project_rect(r));
    (content_bounds, blur_halo_bounds)
}

fn hash_window_chrome_base(
    input: &DamageSnapshotInput<'_>,
    item: &OrderedVisibleWindow,
    pose: &WindowPose,
    frame_radii_px: [f32; 4],
    content_radii_px: [f32; 4],
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash_window_chrome_pose(&mut hash, pose, frame_radii_px, content_radii_px);
    for v in [
        u64::from(item.committed_size.width as u32),
        u64::from(item.committed_size.height as u32),
        u64::from(input.state.has_active_modal_child(item.id)),
        u64::from(item.transparency.opacity_multiplier.to_bits()),
        u64::from(item.transparency.blur_enabled),
        u64::from(item.transparency.blur_px),
        u64::from(item.floating),
        u64::from(item.fullscreen),
    ] {
        fnv1a_mix_u64(&mut hash, v);
    }
    hash
}

fn build_window_chrome_element(
    input: &DamageSnapshotInput<'_>,
    item: &OrderedVisibleWindow,
    pose_and_rects: (&WindowPose, Rect, Rect, [f32; 4], [f32; 4]),
    chrome_extras: (Option<&PendingSsdDraw>, Option<WindowDecorationPlan>),
) -> Option<TrackedDamageElement> {
    let (pose, visual_rect, content_rect, frame_radii_px, content_radii_px) = pose_and_rects;
    let (pending_ssd, deco_plan) = chrome_extras;
    let mut chrome_logical = visual_rect;
    let mut chrome_hash =
        hash_window_chrome_base(input, item, pose, frame_radii_px, content_radii_px);
    if let Some(ssd) = pending_ssd {
        fnv1a_mix_u64(&mut chrome_hash, ssd.content_revision);
        let win_is_hdr = window_is_native_hdr(input.state, ssd.window_id, input.hdr_ctx.output_id);
        hash_quad_color_uniforms(
            &mut chrome_hash,
            input
                .hdr_ctx
                .ssd_color_uniforms(input.state, ssd.window_id, win_is_hdr),
        );
    }
    let deco_commit_hash = deco_plan.map(|plan| {
        mix_deco_plan_chrome(
            plan,
            input,
            (pose, visual_rect),
            (&mut chrome_logical, &mut chrome_hash),
        )
    });

    let proj = input.projection();
    let chrome_bounds = proj.project_rect(chrome_logical)?;
    let has_layer_underlay = input
        .state
        .layer_shell
        .has_mapped_underlay_on_output(input.scene_output_id);
    let (content_bounds, blur_halo_bounds) =
        project_chrome_content_and_halo(proj, item, pose, content_rect, has_layer_underlay);
    let ring_eligible =
        pending_ssd.is_none() && blur_halo_bounds.is_none() && pose.is_identity_transform();
    let (surface_commit, chrome_ring_hole) = resolve_chrome_ring_damage(
        (proj, visual_rect, chrome_bounds, ring_eligible),
        (deco_plan, deco_commit_hash),
        &mut chrome_hash,
    );

    Some(TrackedDamageElement {
        key: DamageElementKey::WindowChrome(item.id.0),
        visual_bounds: chrome_bounds,
        content_bounds,
        blur_halo_bounds,
        chrome_ring_hole,
        state_hash: chrome_hash,
        surface_commit,
        committed_damage: None,
    })
}

fn resolve_chrome_ring_damage(
    geom: (DamageProjection, Rect, PhysicalRect, bool),
    deco: (Option<WindowDecorationPlan>, Option<u64>),
    chrome_hash: &mut u64,
) -> (Option<u64>, Option<PhysicalRect>) {
    let (proj, visual_rect, chrome_bounds, ring_eligible) = geom;
    let (deco_plan, deco_commit_hash) = deco;
    let ring_hole = deco_plan
        .filter(|_| ring_eligible)
        .and_then(|plan| project_nine_slice_ring_hole(proj, visual_rect, chrome_bounds, plan));
    match (ring_hole, deco_commit_hash) {
        (Some(hole), Some(commit_hash)) => (Some(commit_hash), Some(hole)),
        (_, Some(commit_hash)) => {
            fnv1a_mix_u64(chrome_hash, commit_hash);
            (None, None)
        }
        _ => (None, None),
    }
}

fn push_rune_window_damage_element(
    input: &DamageSnapshotInput<'_>,
    win_and_surf: (WindowId, &WlSurface, &WindowPose, Rect, [f32; 4]),
    override_client_alpha: bool,
    out: &mut Vec<TrackedDamageElement>,
) -> bool {
    let (win_id, wl_surface, pose, content_rect, content_radii_px) = win_and_surf;
    let Some(rune_surf) = input.state.rune_surfaces.surface(&wl_surface.id()) else {
        return false;
    };
    let Some(panel_surf) = input.panel_host.panel(rune_surf.id) else {
        return true;
    };
    let rune_pose = child_pose_sharing_pivot(pose, content_rect);
    let Some(rune_rect) = rune_pose.projected_aabb() else {
        return true;
    };
    let Some(rune_bounds) = input.projection().project_rect(rune_rect) else {
        return true;
    };
    let eff_opacity = if override_client_alpha {
        pose.opacity
    } else {
        crate::alpha_modifier::multiply_opacity(
            pose.opacity,
            crate::alpha_modifier::surface_alpha_multiplier(wl_surface),
        )
    };
    let mut rune_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix_u64(&mut rune_hash, rune_surf.id.0);
    fnv1a_mix_u64(&mut rune_hash, panel_surf.target_generation());
    fnv1a_mix_u64(
        &mut rune_hash,
        panel_surf.last_frame_seq().map_or(u64::MAX, u64::from),
    );
    fnv1a_mix_u64(&mut rune_hash, u64::from(eff_opacity.to_bits()));
    for r in content_radii_px {
        fnv1a_mix_u64(&mut rune_hash, u64::from(r.to_bits()));
    }
    if !rune_pose.is_identity_transform() {
        fnv1a_mix_u64(&mut rune_hash, 0x3D00_0001);
        hash_window_pose_transform(&mut rune_hash, &rune_pose);
    }
    let color = input
        .hdr_ctx
        .surface_color_and_icc(input.state, Some(win_id), wl_surface, false);
    hash_quad_color_uniforms(&mut rune_hash, color.uniforms);
    hash_icc_digest(&mut rune_hash, color.icc_digest);
    out.push(TrackedDamageElement {
        key: DamageElementKey::WindowSurface {
            window_id: win_id.0,
            surface_hash: hash_object_id(&wl_surface.id()),
        },
        visual_bounds: rune_bounds,
        content_bounds: Some(rune_bounds),
        blur_halo_bounds: None,
        chrome_ring_hole: None,
        state_hash: rune_hash,
        surface_commit: None,
        committed_damage: None,
    });
    true
}

fn mix_client_blur_into_damage(
    elem: &mut TrackedDamageElement,
    plans: &[super::client_blur::ClientBlurPlan],
    proj: DamageProjection,
) {
    if plans.is_empty() {
        return;
    }
    fnv1a_mix_u64(&mut elem.state_hash, 0xB102_0001);
    fnv1a_mix_u64(&mut elem.state_hash, plans.len() as u64);
    let mut halo_logical: Option<Rect> = None;
    for plan in plans {
        let br = &plan.blur_region;
        fnv1a_mix_u64(&mut elem.state_hash, u64::from(br.blur_px));
        for v in [br.rect.x, br.rect.y, br.rect.width, br.rect.height] {
            fnv1a_mix_u64(&mut elem.state_hash, u64::from(v.to_bits()));
        }
        for r in br.corner_radii_px {
            fnv1a_mix_u64(&mut elem.state_hash, u64::from(r.to_bits()));
        }
        let (_, halo) = blur_region_extents(br, proj.scene_scale);
        if let Some(next_halo) = halo {
            halo_logical = Some(halo_logical.map_or(next_halo, |prev| union_rect(prev, next_halo)));
        }
    }
    elem.blur_halo_bounds = halo_logical.and_then(|r| proj.project_rect(r));
}

fn build_window_node_damage_element(
    input: &DamageSnapshotInput<'_>,
    win_and_override: (WindowId, bool),
    layout: &SurfaceQuadLayout<'_>,
    node: (&WlSurface, bool, Point<i32, Logical>),
    client_blur_px: u32,
) -> Option<TrackedDamageElement> {
    let (win_id, override_client_alpha) = win_and_override;
    let (surf, is_root, sub_offset) = node;
    let resolved = input.synced.get(surf)?;
    let mut quad = if is_root {
        build_root_surface_quad(layout, resolved)
    } else {
        build_subsurface_quad(layout, resolved, sub_offset)
    }?;
    if !override_client_alpha {
        quad.pose.opacity = crate::alpha_modifier::multiply_opacity(
            quad.pose.opacity,
            crate::alpha_modifier::surface_alpha_multiplier(surf),
        );
    }
    let effective_opacity = quad.effective_opacity();
    let color = input.hdr_ctx.surface_color_and_icc(
        input.state,
        Some(win_id),
        surf,
        is_10bit_resolved_buffer(resolved),
    );
    let spec = SurfaceDamageSpec {
        key: DamageElementKey::WindowSurface {
            window_id: win_id.0,
            surface_hash: hash_object_id(&surf.id()),
        },
        surface: surf,
        resolved,
        draw_rect: quad.pose.rect,
        pose: Some(&quad.pose),
        uv_rect: quad.uv_rect,
        opacity: effective_opacity,
        corner_radii_px: quad.corner_radii_px,
        clip_rect: quad.clip_rect,
        color_uniforms: color.uniforms,
        icc_digest: color.icc_digest,
    };
    let mut elem = build_surface_damage_element(input.tracker, &spec, input.projection())?;
    if effective_opacity > 0.01 {
        let plans = super::client_blur::window_node_client_blur_plans(
            surf,
            is_root,
            sub_offset,
            layout,
            resolved,
            client_blur_px,
        );
        mix_client_blur_into_damage(&mut elem, &plans, input.projection());
    }
    Some(elem)
}

fn push_window_surface_elements(
    input: &DamageSnapshotInput<'_>,
    win_and_override: (WindowId, bool),
    layout: &SurfaceQuadLayout<'_>,
    client_blur_px: u32,
    out: &mut Vec<TrackedDamageElement>,
) {
    let (win_id, override_client_alpha) = win_and_override;
    let Some(window) = input.state.windows.get(&win_id) else {
        return;
    };
    let Some(wl_surface) = window.wl_surface() else {
        return;
    };
    if matches!(window, ManagedWindow::Wayland(_))
        && push_rune_window_damage_element(
            input,
            (
                win_id,
                &wl_surface,
                layout.pose,
                layout.content_rect,
                layout.content_radii_px,
            ),
            override_client_alpha,
            out,
        )
    {
        return;
    }

    let root_id = wl_surface.id();
    for (surf, sub_offset) in collect_surface_tree_back_to_front(&wl_surface, (0, 0)) {
        if let Some(elem) = build_window_node_damage_element(
            input,
            (win_id, override_client_alpha),
            layout,
            (&surf, surf.id() == root_id, sub_offset),
            client_blur_px,
        ) {
            out.push(elem);
        }
    }
}

fn window_geo_offset(state: &KylverState, win_id: WindowId) -> Point<i32, Logical> {
    state
        .windows
        .get(&win_id)
        .and_then(|win| match win {
            ManagedWindow::Wayland(_) => win.wl_surface().map(|s| window_geometry_offset(&s)),
            ManagedWindow::X11(_) => Some((0, 0).into()),
        })
        .unwrap_or_else(|| (0, 0).into())
}

fn push_single_managed_window_damage(
    input: &DamageSnapshotInput<'_>,
    item: &OrderedVisibleWindow,
    sliding_this_output: bool,
    out: &mut Vec<TrackedDamageElement>,
) {
    let deco_plan = input.window_decorations.get(&item.id).copied();
    let (insets, ssd_radii_px, chrome_insets, pending_ssd) =
        resolve_window_ssd_chrome(input, item.id, item.fullscreen, deco_plan.is_some());
    let snap_pixel_grid = should_snap_window_to_pixel_grid(
        &item.pose,
        PixelSnapFlags {
            in_overview: item.in_overview,
            outgoing: item.outgoing,
            overview_active: input.overview_active,
            is_workspace_sliding: sliding_this_output,
            window_geometry_animating: input.state.reconciler.is_window_geometry_animating(item.id),
        },
    );
    let (effective_pose, content_rect) = if snap_pixel_grid {
        snap_window_pose_and_content_rect(&item.pose, insets, input.px_per_logical)
    } else {
        (item.pose.clone(), insets.content_rect(item.pose.rect))
    };

    let Some(visual_rect) = effective_pose.projected_aabb() else {
        return;
    };
    if visual_rect.y + visual_rect.height <= 0.0 || visual_rect.y >= input.src_logical_size[1] {
        return;
    }
    let (eff_sx, eff_sy) = effective_pose.effective_scale();
    let deco_radii_px =
        super::render_windows::compute_deco_radii(deco_plan, eff_sx.min(eff_sy), item.fullscreen);
    let (frame_radii_px, content_radii_px) =
        super::render_windows::resolve_window_radii(ssd_radii_px, deco_radii_px, chrome_insets);

    if let Some(chrome) = build_window_chrome_element(
        input,
        item,
        (
            &effective_pose,
            visual_rect,
            content_rect,
            frame_radii_px,
            content_radii_px,
        ),
        (pending_ssd, deco_plan),
    ) {
        out.push(chrome);
    }

    let anchor_offset = compute_resize_anchor_offset(
        content_rect,
        item.committed_size,
        input.state.content_resize_anchor(item.id),
    );
    let mut surface_pose = effective_pose;
    surface_pose.opacity = item.transparency.combined_opacity(surface_pose.opacity);
    let layout = SurfaceQuadLayout {
        pose: &surface_pose,
        content_rect,
        clipped_content_rect: content_rect,
        content_radii_px,
        geo_offset: window_geo_offset(input.state, item.id),
        anchor_offset,
        px_per_logical: input.px_per_logical,
        snap_pixel_grid,
    };
    let client_blur_px = if !item.in_overview
        && !input.isolating_window
        && !item.compositor_blur_overrides_client
        && surface_pose.is_identity_transform()
        && surface_pose.opacity > 0.01
    {
        input.state.client_backdrop_blur_px()
    } else {
        0
    };
    push_window_surface_elements(
        input,
        (item.id, item.transparency.overrides_client_alpha_modifier()),
        &layout,
        client_blur_px,
        out,
    );
}

fn push_managed_window_elements(
    input: &DamageSnapshotInput<'_>,
    out: &mut Vec<TrackedDamageElement>,
) {
    let sliding_this_output = input.is_workspace_sliding
        && (!input.multi_output || input.state.core.focused_output() == input.scene_output_id);
    for item in input.ordered_windows {
        push_single_managed_window_damage(input, item, sliding_this_output, out);
    }
}

fn push_surface_tree_damage(
    input: &DamageSnapshotInput<'_>,
    root_and_origin: (&WlSurface, (i32, i32), f32, Option<WindowId>),
    apply_client_blur: bool,
    key_fn: impl Fn(u64) -> DamageElementKey,
    out: &mut Vec<TrackedDamageElement>,
) -> bool {
    let (root, origin, opacity, owner_window_id) = root_and_origin;
    let proj = input.projection();
    let blur_px = if apply_client_blur && !input.isolating_window && opacity > 0.01 {
        input.state.client_backdrop_blur_px()
    } else {
        0
    };
    let mut pushed = false;
    for (surf, sub_offset) in collect_surface_tree_back_to_front(root, origin) {
        let Some(resolved) = input.synced.get(&surf) else {
            continue;
        };
        let dst = Rect::new(
            sub_offset.x as f32,
            sub_offset.y as f32,
            resolved.surface_size.0.max(1) as f32,
            resolved.surface_size.1.max(1) as f32,
        );
        let color = input.hdr_ctx.surface_color_and_icc(
            input.state,
            owner_window_id,
            &surf,
            is_10bit_resolved_buffer(resolved),
        );
        let eff_opacity = crate::alpha_modifier::multiply_opacity(
            opacity,
            crate::alpha_modifier::surface_alpha_multiplier(&surf),
        );
        let spec = SurfaceDamageSpec {
            key: key_fn(hash_object_id(&surf.id())),
            surface: &surf,
            resolved,
            draw_rect: dst,
            pose: None,
            uv_rect: resolved.src_uv,
            opacity: eff_opacity,
            corner_radii_px: [0.0; 4],
            clip_rect: None,
            color_uniforms: color.uniforms,
            icc_digest: color.icc_digest,
        };
        if let Some(mut elem) = build_surface_damage_element(input.tracker, &spec, proj) {
            if eff_opacity > 0.01 {
                let plans = super::client_blur::rect_surface_client_blur_plans(
                    &surf, resolved, dst, blur_px,
                );
                mix_client_blur_into_damage(&mut elem, &plans, proj);
            }
            out.push(elem);
            pushed = true;
        }
    }
    pushed
}

fn push_popup_elements(input: &DamageSnapshotInput<'_>, out: &mut Vec<TrackedDamageElement>) {
    for item in input.ordered_windows {
        if item.outgoing || item.pose.projected_corners().is_none() {
            continue;
        }
        let Some(ManagedWindow::Wayland(toplevel)) = input.state.windows.get(&item.id) else {
            continue;
        };
        let insets = input
            .window_ssd_specs
            .get(&item.id)
            .and_then(|(ssd_spec, pending)| {
                pending.as_ref().map(|draw| {
                    super::render_windows::resolve_window_ssd_metrics(
                        *input.ssd_metrics,
                        ssd_spec,
                        draw,
                    )
                    .insets(ssd_spec.chrome_mode, ssd_spec.state)
                })
            })
            .unwrap_or(SsdInsets::ZERO);
        for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
            let Some(origin) = super::render_windows::project_popup_origin(
                &item.pose,
                insets,
                popup_loc,
                popup.geometry().loc,
            ) else {
                continue;
            };
            let _ = push_surface_tree_damage(
                input,
                (popup.wl_surface(), origin, item.pose.opacity, Some(item.id)),
                !input.isolating_window,
                DamageElementKey::PopupSurface,
                out,
            );
        }
    }
}

fn rect_outside_output(rect: Rect, logical_size: [f32; 2]) -> bool {
    let out_x = rect.x >= logical_size[0] || rect.x + rect.width <= 0.0;
    let out_y = rect.y >= logical_size[1] || rect.y + rect.height <= 0.0;
    out_x || out_y
}

fn push_single_override_redirect_damage(
    input: &DamageSnapshotInput<'_>,
    or_win: &smithay::xwayland::X11Surface,
    out: &mut Vec<TrackedDamageElement>,
) {
    if !or_win.alive() {
        return;
    }
    let Some(wl_surface) = or_win.wl_surface() else {
        return;
    };
    let geo = input.state.x11_surface_logical_rect(or_win);
    let local_x = snap_coord_to_physical_grid(geo.x - input.src_origin.0, input.px_per_logical.0);
    let local_y = snap_coord_to_physical_grid(geo.y - input.src_origin.1, input.px_per_logical.1);
    let or_rect = Rect::new(local_x, local_y, geo.width.max(1.0), geo.height.max(1.0));
    if input.multi_output && rect_outside_output(or_rect, input.src_logical_size) {
        return;
    }
    let parent_win = input.state.resolve_override_redirect_parent_window(or_win);
    let proj = input.projection();
    for (surf, sub_offset) in collect_surface_tree_back_to_front(&wl_surface, (0, 0)) {
        let Some(resolved) = input.synced.get(&surf) else {
            continue;
        };
        let (eff_w, eff_h, _, _) =
            resolve_surface_logical_draw_size(resolved, input.px_per_logical, true);
        let color = input.hdr_ctx.surface_color_and_icc(
            input.state,
            parent_win,
            &surf,
            is_10bit_resolved_buffer(resolved),
        );
        let spec = SurfaceDamageSpec {
            key: DamageElementKey::OverrideRedirectSurface(hash_object_id(&surf.id())),
            surface: &surf,
            resolved,
            draw_rect: Rect::new(
                local_x + sub_offset.x as f32,
                local_y + sub_offset.y as f32,
                eff_w,
                eff_h,
            ),
            pose: None,
            uv_rect: resolved.src_uv,
            opacity: crate::alpha_modifier::surface_alpha_multiplier(&surf),
            corner_radii_px: [0.0; 4],
            clip_rect: None,
            color_uniforms: color.uniforms,
            icc_digest: color.icc_digest,
        };
        if let Some(elem) = build_surface_damage_element(input.tracker, &spec, proj) {
            out.push(elem);
        }
    }
}

fn push_override_redirect_elements(
    input: &DamageSnapshotInput<'_>,
    out: &mut Vec<TrackedDamageElement>,
) {
    for or_win in &input.state.override_redirect_windows {
        push_single_override_redirect_damage(input, or_win, out);
    }
}

fn push_ime_popup_elements(input: &DamageSnapshotInput<'_>, out: &mut Vec<TrackedDamageElement>) {
    if input.state.core.is_locked() || input.isolating_window {
        return;
    }
    let ime_popups = if input.multi_output {
        input
            .state
            .ime
            .visible_popups_for_output(input.scene_output_id)
    } else {
        input.state.ime.visible_popups()
    };
    for popup in ime_popups {
        let parent_win = resolve_ime_parent_window_id(input.state, &popup.surface);
        let _ = push_surface_tree_damage(
            input,
            (
                popup.surface.wl_surface(),
                (popup.origin.x, popup.origin.y),
                1.0,
                parent_win,
            ),
            false,
            DamageElementKey::ImePopupSurface,
            out,
        );
    }
}

fn push_software_cursor_damage_element(
    input: &DamageSnapshotInput<'_>,
    cursor: (Point<f64, Logical>, (u32, u32, i32, i32), bool),
    out: &mut Vec<TrackedDamageElement>,
) {
    let (local_pointer, (cursor_w, cursor_h, cursor_hx, cursor_hy), include_hover_and_named) =
        cursor;
    let dst = Rect::new(
        local_pointer.x.round() as f32 - cursor_hx as f32,
        local_pointer.y.round() as f32 - cursor_hy as f32,
        cursor_w as f32,
        cursor_h as f32,
    );
    let Some(bounds) = input.projection().project_rect(dst) else {
        return;
    };
    let mut cur_hash: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_mix_u64(&mut cur_hash, input.state.cursor_generation());
    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_w));
    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_h));
    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_hx as u32));
    fnv1a_mix_u64(&mut cur_hash, u64::from(cursor_hy as u32));
    if include_hover_and_named {
        fnv1a_mix_u64(&mut cur_hash, input.ssd_hover_cursor as u64);
        if let CursorImageStatus::Named(named) = input.state.cursor_status {
            fnv1a_mix_u64(&mut cur_hash, named as u64);
        }
    }
    out.push(TrackedDamageElement {
        key: DamageElementKey::SoftwareCursor,
        visual_bounds: bounds,
        content_bounds: Some(bounds),
        blur_halo_bounds: None,
        chrome_ring_hole: None,
        state_hash: cur_hash,
        surface_commit: None,
        committed_damage: None,
    });
}

fn is_pointer_near_output(
    local_pointer: Point<f64, Logical>,
    logical_size: [f32; 2],
    multi_output: bool,
) -> bool {
    if !multi_output {
        return true;
    }
    let in_x = local_pointer.x >= -64.0 && local_pointer.x <= f64::from(logical_size[0]) + 64.0;
    let in_y = local_pointer.y >= -64.0 && local_pointer.y <= f64::from(logical_size[1]) + 64.0;
    in_x && in_y
}

fn push_dnd_icon_damage(
    input: &DamageSnapshotInput<'_>,
    local_pointer: Point<f64, Logical>,
    out: &mut Vec<TrackedDamageElement>,
) {
    let Some(ref dnd_icon) = input.state.dnd_icon else {
        return;
    };
    if !dnd_icon.surface.alive() {
        return;
    }
    let origin = (
        local_pointer.x.round() as i32 + dnd_icon.offset.x,
        local_pointer.y.round() as i32 + dnd_icon.offset.y,
    );
    let _ = push_surface_tree_damage(
        input,
        (&dnd_icon.surface, origin, 1.0, None),
        false,
        DamageElementKey::DndIconSurface,
        out,
    );
}

fn push_client_cursor_damage(
    input: &DamageSnapshotInput<'_>,
    cursor_surface: &WlSurface,
    local_pointer: Point<f64, Logical>,
    out: &mut Vec<TrackedDamageElement>,
) -> bool {
    let hotspot = with_states(cursor_surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
            .unwrap_or_default()
    });
    let origin = (
        local_pointer.x.round() as i32 - hotspot.x,
        local_pointer.y.round() as i32 - hotspot.y,
    );
    push_surface_tree_damage(
        input,
        (cursor_surface, origin, 1.0, None),
        false,
        DamageElementKey::ClientCursorSurface,
        out,
    )
}

fn is_cursor_hidden_for_damage(input: &DamageSnapshotInput<'_>, force_default: bool) -> bool {
    if force_default {
        return false;
    }
    input.state.is_pointer_locked()
        || matches!(input.state.cursor_status, CursorImageStatus::Hidden)
}

fn active_client_cursor_surface<'a>(
    input: &'a DamageSnapshotInput<'_>,
    force_default: bool,
) -> Option<&'a WlSurface> {
    if force_default || input.ssd_hover_cursor != SsdCursorIcon::Default {
        return None;
    }
    match &input.state.cursor_status {
        CursorImageStatus::Surface(surface) => Some(surface),
        _ => None,
    }
}

fn push_cursor_damage_element(
    input: &DamageSnapshotInput<'_>,
    local_pointer: Point<f64, Logical>,
    metrics: (u32, u32, i32, i32),
    out: &mut Vec<TrackedDamageElement>,
) {
    let force_default =
        input.state.shell.has_visible_overlay_or_launcher() || input.overview_active;
    if is_cursor_hidden_for_damage(input, force_default) {
        return;
    }
    if let Some(cursor_surface) = active_client_cursor_surface(input, force_default) {
        if !push_client_cursor_damage(input, cursor_surface, local_pointer, out) {
            push_software_cursor_damage_element(input, (local_pointer, metrics, false), out);
        }
        return;
    }
    push_software_cursor_damage_element(input, (local_pointer, metrics, true), out);
}

fn push_pointer_and_dnd_elements(
    input: &DamageSnapshotInput<'_>,
    out: &mut Vec<TrackedDamageElement>,
) {
    let local_pointer = Point::<f64, Logical>::from((
        input.state.pointer_location.x - f64::from(input.src_origin.0),
        input.state.pointer_location.y - f64::from(input.src_origin.1),
    ));
    if !is_pointer_near_output(local_pointer, input.src_logical_size, input.multi_output) {
        return;
    }

    push_dnd_icon_damage(input, local_pointer, out);

    if let Some(metrics) = input.software_cursor_metrics {
        push_cursor_damage_element(input, local_pointer, metrics, out);
    }
}

fn push_snapped_surface_tree_damage(
    input: &DamageSnapshotInput<'_>,
    root: &WlSurface,
    origin: (f32, f32),
    key_fn: impl Fn(u64) -> DamageElementKey,
    out: &mut Vec<TrackedDamageElement>,
) {
    let proj = input.projection();
    for (surf, sub_offset) in collect_surface_tree_back_to_front(root, (0, 0)) {
        let Some(resolved) = input.synced.get(&surf) else {
            continue;
        };
        let draw_rect =
            snapped_surface_draw_rect(origin, sub_offset, resolved, input.px_per_logical);
        let color = input.hdr_ctx.surface_color_and_icc(
            input.state,
            None,
            &surf,
            is_10bit_resolved_buffer(resolved),
        );
        let eff_opacity = crate::alpha_modifier::surface_alpha_multiplier(&surf);
        let spec = SurfaceDamageSpec {
            key: key_fn(hash_object_id(&surf.id())),
            surface: &surf,
            resolved,
            draw_rect,
            pose: None,
            uv_rect: resolved.src_uv,
            opacity: eff_opacity,
            corner_radii_px: [0.0; 4],
            clip_rect: None,
            color_uniforms: color.uniforms,
            icc_digest: color.icc_digest,
        };
        if let Some(mut elem) = build_surface_damage_element(input.tracker, &spec, proj) {
            if eff_opacity > 0.01 {
                let plans = super::client_blur::rect_surface_client_blur_plans(
                    &surf,
                    resolved,
                    draw_rect,
                    input.state.client_backdrop_blur_px(),
                );
                mix_client_blur_into_damage(&mut elem, &plans, proj);
            }
            out.push(elem);
        }
    }
}

fn push_layer_level_elements(
    input: &DamageSnapshotInput<'_>,
    layer: LayerLevel,
    out: &mut Vec<TrackedDamageElement>,
) {
    if input.isolating_window || input.state.core.is_locked() {
        return;
    }
    for record in input
        .state
        .layer_shell
        .mapped_surfaces_for_output_and_layer(input.scene_output_id, layer)
    {
        if !record.wl_surface.alive() {
            continue;
        }
        let layer_id = record.id.0;
        push_snapped_surface_tree_damage(
            input,
            &record.wl_surface,
            (record.geometry.x as f32, record.geometry.y as f32),
            |surface_hash| DamageElementKey::LayerSurface {
                layer_id,
                surface_hash,
            },
            out,
        );
    }
}

fn push_layer_popup_elements(
    input: &DamageSnapshotInput<'_>,
    layers: &[LayerLevel],
    out: &mut Vec<TrackedDamageElement>,
) {
    if input.isolating_window || input.state.core.is_locked() {
        return;
    }
    for &layer in layers {
        for record in input
            .state
            .layer_shell
            .mapped_surfaces_for_output_and_layer(input.scene_output_id, layer)
        {
            if !record.wl_surface.alive() {
                continue;
            }
            for (popup, popup_loc) in collect_layer_popups_back_to_front(record) {
                let popup_wl = popup.wl_surface();
                if !popup_wl.alive() {
                    continue;
                }
                let origin = layer_popup_origin(record, popup_loc, popup.geometry().loc);
                push_snapped_surface_tree_damage(
                    input,
                    popup_wl,
                    (origin.0 as f32, origin.1 as f32),
                    DamageElementKey::LayerPopupSurface,
                    out,
                );
            }
        }
    }
}

pub(super) fn build_output_damage_snapshot(input: &DamageSnapshotInput<'_>) -> OutputSceneSnapshot {
    let global = OutputSceneGlobalState {
        physical_size: input.spec.physical_size,
        scale_120: scale_to_scale_120(input.spec.effective_scale()),
        transform: input.spec.transform as u8,
        mirror_of: input.spec.mirror_source.map(|id| u64::from(id.0)),
        theme_revision: input.theme_revision,
        wallpaper_generations: input.wallpaper_generations,
        active_workspace: input.target_workspace,
        has_fullscreen: input.has_fullscreen,
        shader_ctm_bits: input.active_color_matrix.map(|m| m.map(f32::to_bits)),
        force_full_frame: input.force_full_frame,
    };

    if input.force_full_frame {
        return OutputSceneSnapshot {
            global,
            elements: Vec::new(),
        };
    }

    let (top_behind_overview, top_above_stage) = top_chrome_placement(
        input.isolating_window || input.state.core.is_locked(),
        input.has_fullscreen,
        input.overview_active,
        input.state.overview_show_top_chrome(),
    );
    let mut elements =
        Vec::with_capacity(input.ordered_windows.len() * 2 + input.panel_specs.len() + 8);
    push_layer_level_elements(input, LayerLevel::Background, &mut elements);
    push_panel_layer_elements(input, PanelLayer::Background, &mut elements);
    push_layer_level_elements(input, LayerLevel::Bottom, &mut elements);
    push_panel_layer_elements(input, PanelLayer::Bottom, &mut elements);
    if top_behind_overview {
        push_panel_layer_elements(input, PanelLayer::Bar, &mut elements);
        push_layer_level_elements(input, LayerLevel::Top, &mut elements);
        push_layer_popup_elements(input, NON_OVERLAY_LAYER_LEVELS, &mut elements);
        push_panel_layer_elements(input, PanelLayer::Top, &mut elements);
    }
    push_managed_window_elements(input, &mut elements);
    if top_above_stage {
        push_panel_layer_elements(input, PanelLayer::Bar, &mut elements);
    }
    push_popup_elements(input, &mut elements);
    push_override_redirect_elements(input, &mut elements);
    if top_above_stage {
        push_layer_level_elements(input, LayerLevel::Top, &mut elements);
        push_layer_popup_elements(input, NON_OVERLAY_LAYER_LEVELS, &mut elements);
        push_panel_layer_elements(input, PanelLayer::Top, &mut elements);
    }
    push_layer_level_elements(input, LayerLevel::Overlay, &mut elements);
    push_layer_popup_elements(input, OVERLAY_LAYER_LEVELS, &mut elements);
    push_panel_layer_elements(input, PanelLayer::Overlay, &mut elements);
    push_ime_popup_elements(input, &mut elements);
    push_pointer_and_dnd_elements(input, &mut elements);

    OutputSceneSnapshot { global, elements }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_place_decoration_content_rev_bump_changes_chrome_hash() {
        let surf_id = DecorationSurfaceId::NineSlicePatch(42);
        let deco_view_ids = HashMap::from([(surf_id, (700_u64, 1_u64))]);
        let rev_a = HashMap::from([(700_u64, 1_u64)]);
        let rev_b = HashMap::from([(700_u64, 2_u64)]);

        let mut hash_a = 0xcbf2_9ce4_8422_2325_u64;
        let mut hash_b = 0xcbf2_9ce4_8422_2325_u64;
        mix_deco_view_id(&deco_view_ids, &rev_a, surf_id, &mut hash_a);
        mix_deco_view_id(&deco_view_ids, &rev_b, surf_id, &mut hash_b);
        assert_ne!(hash_a, hash_b);
    }

    #[test]
    fn blur_region_extents_respects_fractional_scale_and_shadow_offset_hash() {
        let br = BackdropBlurRegion {
            rect: Rect::new(100.0, 100.0, 200.0, 40.0),
            blur_px: 16,
            corner_radii_px: [8.0; 4],
            shadow_radius_px: 10.0,
            shadow_offset: [0.0, 4.0],
            shadow_color: [0.0, 0.0, 0.0, 0.5],
            ..BackdropBlurRegion::default()
        };

        let (shadow, halo_half) = blur_region_extents(&br, 0.5);
        let shadow_rect = shadow.expect("shadow bounds");
        assert!(shadow_rect.x <= 100.0 - 34.0);
        let halo_rect = halo_half.expect("half-scale halo bounds");
        let phys_blur = ((16.0_f32 * 0.5).round() as u32).max(1);
        let expected_logical_blur_pad = (kylver_gpu::backdrop_blur_halo_px(phys_blur) as f32) / 0.5;
        assert!(100.0 - halo_rect.x >= expected_logical_blur_pad);

        let panel_a = PanelDrawSpec {
            panel_id: kylver_gpu::PanelId(1),
            layer: PanelLayer::Bar,
            rect: br.rect,
            blur_regions: vec![br],
            desktop_sample_rev: 0,
            desktop_damage_rects: Vec::new(),
        };
        let br_flipped = BackdropBlurRegion {
            shadow_offset: [0.0, -4.0],
            ..br
        };
        let panel_b = PanelDrawSpec {
            panel_id: kylver_gpu::PanelId(1),
            layer: PanelLayer::Bar,
            rect: br.rect,
            blur_regions: vec![br_flipped],
            desktop_sample_rev: 0,
            desktop_damage_rects: Vec::new(),
        };
        let ctx = kylver_gpu::VulkanHostContext::new().expect("ctx");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        assert_ne!(
            hash_panel_state(&panel_a, &panel_host),
            hash_panel_state(&panel_b, &panel_host)
        );
    }
}

#[cfg(test)]
mod layer_shell_tests {
    use super::*;
    use crate::backend::scene::{
        hdr_resolve::OutputHdrFrameState,
        layer_surfaces::test_helpers::{TestLayerClient, make_state},
        types::ResolvedSurfaceBuffer,
    };
    use kylver_core::{Action, Size};
    use kylver_gpu::{
        ClientBufferId, OutputTargetEncoding, PanelId, SceneTextureKey, VulkanHostContext,
    };
    use smithay::reexports::wayland_server::Resource;

    fn make_resolved(id: u64, size: (i32, i32)) -> ResolvedSurfaceBuffer {
        ResolvedSurfaceBuffer {
            texture_key: SceneTextureKey::ShmBuffer(ClientBufferId(id)),
            buffer_id: Some(ClientBufferId(id)),
            buffer_size: (size.0 as u32, size.1 as u32),
            surface_size: size,
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            commit: None,
            is_dmabuf: false,
            dmabuf_format: None,
            buffer_transform: OutputTransform::Normal,
            is_opaque: false,
            single_pixel_u32: None,
            held_buffer: None,
        }
    }

    fn make_panel_spec(id: u64, layer: PanelLayer) -> PanelDrawSpec {
        PanelDrawSpec {
            panel_id: PanelId(id),
            layer,
            rect: Rect::new(0.0, 0.0, 200.0, 32.0),
            blur_regions: Vec::new(),
            desktop_sample_rev: 0,
            desktop_damage_rects: Vec::new(),
        }
    }

    fn make_synced_for_all_layers(state: &KylverState) -> SyncedSurfaceBuffers {
        let mut synced = SyncedSurfaceBuffers::default();
        let mut next = 1_u64;
        for record in state.layer_shell.all_mapped_records() {
            for (surf, _) in collect_surface_tree_back_to_front(&record.wl_surface, (0, 0)) {
                synced
                    .surfaces
                    .insert(surf.id(), make_resolved(next, (120, 40)));
                next += 1;
            }
            for (popup, _) in PopupManager::popups_for_surface(&record.wl_surface) {
                for (surf, _) in collect_surface_tree_back_to_front(popup.wl_surface(), (0, 0)) {
                    synced
                        .surfaces
                        .insert(surf.id(), make_resolved(next, (80, 50)));
                    next += 1;
                }
            }
        }
        synced
    }

    #[test]
    fn damage_snapshot_orders_layers_subsurfaces_popups_overview_and_mirrors() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let out_id = state.core.focused_output();
        let mut client = TestLayerClient::connect(&mut display, &mut state);

        let (bg_wl, _, bg_id) =
            client.create_mapped_layer(&mut display, &mut state, 0, "bg", (1280, 720), 0);
        let bg_sub = client.add_subsurface(&mut display, &mut state, &bg_wl, (10, 10), (50, 50));
        let (_, _, bot_id) =
            client.create_mapped_layer(&mut display, &mut state, 1, "bot", (300, 100), 0);
        let (_, top_ls_id, top_id) =
            client.create_mapped_layer(&mut display, &mut state, 2, "top", (1280, 32), 0);
        let (_, top_parent_popup) = client.add_layer_popup(
            &mut display,
            &mut state,
            &top_ls_id,
            (0, 0, 100, 32),
            (100, 60),
            (0, 0),
        );
        let _top_child_popup =
            client.add_nested_popup(&mut display, &mut state, &top_parent_popup, (80, 50));
        let (_, _, ov_id) =
            client.create_mapped_layer(&mut display, &mut state, 3, "ov", (200, 40), 0);
        let _ = bg_sub;

        let synced = make_synced_for_all_layers(&state);
        let panel_specs = [
            make_panel_spec(10, PanelLayer::Background),
            make_panel_spec(11, PanelLayer::Bottom),
            make_panel_spec(12, PanelLayer::Bar),
            make_panel_spec(13, PanelLayer::Top),
            make_panel_spec(14, PanelLayer::Overlay),
        ];
        let spec = OutputRenderTargetSpec {
            output_id: OutputId(99),
            logical_rect: Rect::new(0.0, 0.0, 1280.0, 720.0),
            physical_size: (1280, 720),
            scale: 1.0,
            transform: OutputTransform::Normal,
            mirror_source: Some(out_id),
            target_encoding: OutputTargetEncoding::SdrSrgb,
            hdr_swap_rb: false,
            color_matrix: None,
        };
        let hdr_ctx = OutputHdrFrameState::resolve(&state, spec, false);
        let ctx = VulkanHostContext::new().expect("vulkan host");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let tracker = OutputDamageTracker::new();
        let ssd_metrics = SsdMetrics::from_tokens(&kylver_tokens::SemanticTokens::default());

        let run_snap = |state: &KylverState, isolating: bool, overview: bool, has_fs: bool| {
            build_output_damage_snapshot(&DamageSnapshotInput {
                tracker: &tracker,
                state,
                panel_host: &panel_host,
                synced: &synced,
                ordered_windows: &[],
                window_ssd_specs: &HashMap::new(),
                window_decorations: &HashMap::new(),
                deco_view_ids: &HashMap::new(),
                deco_content_revs: &HashMap::new(),
                panel_specs: &panel_specs,
                ssd_metrics: &ssd_metrics,
                spec,
                src_origin: (0.0, 0.0),
                src_logical_size: [1280.0, 720.0],
                scene_phys_size: (1280, 720),
                scene_scale: 1.0,
                scene_transform: OutputTransform::Normal,
                px_per_logical: (1.0, 1.0),
                multi_output: false,
                scene_output_id: out_id,
                target_workspace: 1,
                theme_revision: 1,
                wallpaper_generations: [None, None],
                has_fullscreen: has_fs,
                active_color_matrix: None,
                force_full_frame: false,
                software_cursor_metrics: None,
                ssd_hover_cursor: SsdCursorIcon::Default,
                overview_active: overview,
                isolating_window: isolating,
                is_workspace_sliding: false,
                hdr_ctx: &hdr_ctx,
            })
        };

        let normal = run_snap(&state, false, false, false);
        let keys: Vec<DamageElementKey> = normal.elements.iter().map(|e| e.key).collect();
        let bg_count = keys
            .iter()
            .filter(|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == bg_id.0))
            .count();
        assert_eq!(bg_count, 2);

        let top_rec = state.layer_shell.record(top_id).expect("top");
        let parent_popup_hash = hash_object_id(
            &PopupManager::popups_for_surface(&top_rec.wl_surface)
                .last()
                .expect("parent popup")
                .0
                .wl_surface()
                .id(),
        );
        let child_popup_hash = hash_object_id(
            &PopupManager::popups_for_surface(&top_rec.wl_surface)
                .next()
                .expect("child popup")
                .0
                .wl_surface()
                .id(),
        );
        let pos = |pred: &dyn Fn(&DamageElementKey) -> bool| {
            keys.iter().position(pred).expect("key present")
        };
        assert!(
            pos(
                &|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == bg_id.0)
            ) < pos(&|k| *k == DamageElementKey::ShellPanel(10))
        );
        assert!(
            pos(&|k| *k == DamageElementKey::ShellPanel(10))
                < pos(
                    &|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == bot_id.0)
                )
        );
        assert!(
            pos(
                &|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == bot_id.0)
            ) < pos(&|k| *k == DamageElementKey::ShellPanel(11))
        );
        assert!(
            pos(&|k| *k == DamageElementKey::ShellPanel(11))
                < pos(&|k| *k == DamageElementKey::ShellPanel(12))
        );
        assert!(
            pos(&|k| *k == DamageElementKey::ShellPanel(12))
                < pos(
                    &|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == top_id.0)
                )
        );
        assert!(
            pos(&|k| *k == DamageElementKey::LayerPopupSurface(parent_popup_hash))
                < pos(&|k| *k == DamageElementKey::LayerPopupSurface(child_popup_hash))
        );
        assert!(
            pos(&|k| *k == DamageElementKey::LayerPopupSurface(child_popup_hash))
                < pos(&|k| *k == DamageElementKey::ShellPanel(13))
        );
        assert!(
            pos(&|k| *k == DamageElementKey::ShellPanel(13))
                < pos(
                    &|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == ov_id.0)
                )
        );
        assert!(
            pos(
                &|k| matches!(k, DamageElementKey::LayerSurface { layer_id, .. } if *layer_id == ov_id.0)
            ) < pos(&|k| *k == DamageElementKey::ShellPanel(14))
        );

        let isolated = run_snap(&state, true, false, false);
        assert!(isolated.elements.iter().all(|e| !matches!(
            e.key,
            DamageElementKey::LayerSurface { .. } | DamageElementKey::LayerPopupSurface(_)
        )));

        state.core.set_overview_show_top_chrome(false);
        let ov_hidden = run_snap(&state, false, true, false);
        let bar_count = ov_hidden
            .elements
            .iter()
            .filter(|e| e.key == DamageElementKey::ShellPanel(12))
            .count();
        let top_layer_count = ov_hidden
            .elements
            .iter()
            .filter(|e| matches!(e.key, DamageElementKey::LayerSurface { layer_id, .. } if layer_id == top_id.0))
            .count();
        let top_panel_count = ov_hidden
            .elements
            .iter()
            .filter(|e| e.key == DamageElementKey::ShellPanel(13))
            .count();
        assert_eq!((bar_count, top_layer_count, top_panel_count), (1, 1, 1));

        let fs = run_snap(&state, false, false, true);
        assert!(fs.elements.iter().all(|e| {
            !matches!(e.key, DamageElementKey::LayerSurface { layer_id, .. } if layer_id == top_id.0)
                && !matches!(e.key, DamageElementKey::LayerPopupSurface(_))
        }));
        assert!(fs.elements.iter().any(|e| {
            matches!(e.key, DamageElementKey::LayerSurface { layer_id, .. } if layer_id == ov_id.0)
        }));

        state.dispatch(Action::LockSession);
        let locked = run_snap(&state, false, false, false);
        assert!(locked.elements.iter().all(|e| !matches!(
            e.key,
            DamageElementKey::LayerSurface { .. } | DamageElementKey::LayerPopupSurface(_)
        )));
    }

    #[test]
    fn project_chrome_content_and_halo_enables_tier2_halo_when_underlay_mapped() {
        let proj = DamageProjection {
            src_logical_size: [1280.0, 720.0],
            scene_phys_size: (1280, 720),
            scene_scale: 1.0,
            scene_transform: OutputTransform::Normal,
        };
        let item = OrderedVisibleWindow {
            id: WindowId(5),
            pose: WindowPose::default(),
            committed_size: kylver_core::Size::new(400, 300),
            floating: false,
            fullscreen: false,
            in_overview: false,
            outgoing: false,
            transparency: kylver_core::rules::EffectiveWindowTransparency {
                ruled: true,
                opacity_multiplier: 0.8,
                blur_enabled: true,
                blur_px: 12,
                native_source: kylver_core::rules::NativeTransparencySource::None,
                fullscreen_exempted: false,
            },
            compositor_blur_overrides_client: true,
        };
        let content = Rect::new(100.0, 100.0, 400.0, 300.0);
        let (_, no_underlay_halo) =
            project_chrome_content_and_halo(proj, &item, &item.pose, content, false);
        let (_, with_underlay_halo) =
            project_chrome_content_and_halo(proj, &item, &item.pose, content, true);
        assert!(no_underlay_halo.is_none());
        assert!(with_underlay_halo.is_some());
    }
}
