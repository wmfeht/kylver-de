// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::{Rect, Size, WindowId, WindowPose};
use kylver_gpu::{
    BackdropBlurRegion, BackdropCacheKey, DecorationSurfaceId, MemfdPanelHost, RoundedClipRect,
    SceneItem, SceneQuad, SceneTextureKey, SsdDrawItem,
};
use kylver_ssd::{SsdInsets, SsdMetrics, SsdWindowSpec};
use rune::render::Instance;
use smithay::{
    desktop::PopupManager,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point},
};

use crate::{
    state::{KylverState, compute_resize_anchor_offset, window_geometry_offset},
    xwayland::ManagedWindow,
};

use super::{
    backdrop::{
        BackdropFingerprintCaches, BackdropFingerprintTarget, PlannedPanelBackdrop,
        compute_panel_backdrop_fingerprint, compute_panel_logical_halo_rect,
        panel_backdrop_logical_bounds,
    },
    crossfade::compute_logical_pad_strips,
    decorations_quads::{
        DecorationPassDrawSpec, DecorationSubquadSpec, push_decoration_pass_items,
        push_decoration_subquad_item,
    },
    hdr_resolve::{
        OutputHdrFrameState, build_surface_scene_item, is_10bit_resolved_buffer,
        surface_desc_is_hdr, window_is_native_hdr,
    },
    output_viewport::OutputSceneViewport,
    quads::{
        NativeCropParams, PixelSnapFlags, SurfaceQuadLayout, build_root_surface_quad,
        build_subsurface_quad, child_pose_sharing_pivot, clip_rect_with_uv,
        collect_surface_tree_back_to_front, compute_native_cropped_quad,
        compute_native_cropped_quad_f32, pose_is_rotated_or_tilted,
        push_surface_tree_items_with_hdr, resolve_surface_logical_draw_size, screen_pose,
        should_snap_window_to_pixel_grid, snap_coord_to_physical_grid,
        snap_window_pose_and_content_rect, unscale_clip_for_pose,
    },
    render_backdrop::PanelLayerPlanCtx,
    types::{
        ActiveCrossfadeDraw, MODAL_PARENT_SCRIM_COLOR, PendingSsdDraw, SyncedSurfaceBuffers,
        WindowDecorationPlan, window_backdrop_panel_id,
    },
    window_layout::OrderedVisibleWindow,
};

pub(super) struct WindowEmitCtx<'a, 's> {
    pub(super) state: &'s KylverState,
    pub(super) panel_host: &'s MemfdPanelHost,
    pub(super) synced: &'s SyncedSurfaceBuffers,
    pub(super) viewport: &'s OutputSceneViewport,
    pub(super) hdr_ctx: &'a OutputHdrFrameState,
    pub(super) window_ssd_specs: &'s HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    pub(super) ssd_instances: &'a [Instance],
    pub(super) ssd_metrics: SsdMetrics,
    pub(super) window_decorations: &'s HashMap<WindowId, WindowDecorationPlan>,
    pub(super) deco_view_ids: &'s HashMap<DecorationSurfaceId, (u64, u64)>,
    pub(super) active_fades: &'s HashMap<WindowId, ActiveCrossfadeDraw>,
    pub(super) px_per_logical: (f32, f32),
    pub(super) viewport_clip: Option<Rect>,
    pub(super) overview_active: bool,
    pub(super) isolating_window: bool,
    pub(super) sliding_this_output: bool,
    pub(super) cull_top: f32,
    pub(super) pad_color: [f32; 4],
    pub(super) drop_preview_rect: Option<Rect>,
    pub(super) drop_preview_color: [f32; 4],
    pub(super) grabbed_id: Option<WindowId>,
    pub(super) wallpaper_blur_layers: &'s [super::wallpaper_blur::BlurredWallpaperLayer],
    pub(super) clear_color: [f32; 4],
    pub(super) client_blur_px: u32,
}

struct WindowGeometryPrep<'a> {
    pose: WindowPose,
    content_rect: Rect,
    visual_rect: Rect,
    frame_radii_px: [f32; 4],
    content_radii_px: [f32; 4],
    snap_pixel_grid: bool,
    pending_ssd: Option<&'a PendingSsdDraw>,
    deco_plan: Option<WindowDecorationPlan>,
}

impl<'a, 's> WindowEmitCtx<'a, 's> {
    fn resolve_ssd_info(
        &self,
        win_id: WindowId,
        is_fullscreen: bool,
        has_deco_plan: bool,
    ) -> (SsdInsets, [f32; 4], SsdInsets, Option<&'s PendingSsdDraw>) {
        let Some((spec, pending)) = self.window_ssd_specs.get(&win_id) else {
            return (SsdInsets::ZERO, [0.0; 4], SsdInsets::ZERO, None);
        };
        let (insets, radii, chrome_insets) = resolve_window_ssd_geometry(
            self.ssd_metrics,
            (spec, pending.as_ref()),
            is_fullscreen,
            has_deco_plan,
        );
        (insets, radii, chrome_insets, pending.as_ref())
    }

    fn prepare_window_geometry(
        &self,
        item: &OrderedVisibleWindow,
    ) -> Option<WindowGeometryPrep<'s>> {
        let deco_plan = self.window_decorations.get(&item.id).copied();
        let (insets, ssd_radii_px, chrome_insets, pending_ssd) =
            self.resolve_ssd_info(item.id, item.fullscreen, deco_plan.is_some());
        let snap_pixel_grid = should_snap_window_to_pixel_grid(
            &item.pose,
            PixelSnapFlags {
                in_overview: item.in_overview,
                outgoing: item.outgoing,
                overview_active: self.overview_active,
                is_workspace_sliding: self.sliding_this_output,
                window_geometry_animating: self
                    .state
                    .reconciler
                    .is_window_geometry_animating(item.id),
            },
        );
        let (pose, content_rect) = if snap_pixel_grid {
            snap_window_pose_and_content_rect(&item.pose, insets, self.px_per_logical)
        } else {
            (item.pose.clone(), insets.content_rect(item.pose.rect))
        };

        let bounds = pose.projected_aabb()?;
        if bounds.y + bounds.height <= self.cull_top
            || bounds.y >= self.viewport.src_logical_size[1]
        {
            return None;
        }
        let (eff_sx, eff_sy) = pose.effective_scale();
        let vis_w = (pose.rect.width * eff_sx).max(1.0);
        let vis_h = (pose.rect.height * eff_sy).max(1.0);
        let vis_x = pose.rect.x + (pose.rect.width - vis_w) * pose.anchor.x;
        let vis_y = pose.rect.y + (pose.rect.height - vis_h) * pose.anchor.y;
        let deco_radii_px = compute_deco_radii(deco_plan, eff_sx.min(eff_sy), item.fullscreen);
        let (frame_radii_px, content_radii_px) =
            resolve_window_radii(ssd_radii_px, deco_radii_px, chrome_insets);
        Some(WindowGeometryPrep {
            pose,
            content_rect,
            visual_rect: Rect::new(vis_x, vis_y, vis_w, vis_h),
            frame_radii_px,
            content_radii_px,
            snap_pixel_grid,
            pending_ssd,
            deco_plan,
        })
    }

    fn push_grow_pad_strips(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        win_and_size: (WindowId, Size),
        prep_and_clip: (&WindowGeometryPrep<'_>, Option<Rect>),
    ) {
        let (win_id, committed_size) = win_and_size;
        let (prep, content_viewport_clip) = prep_and_clip;
        let resize_anchor = self.state.content_resize_anchor(win_id);
        for strip in compute_logical_pad_strips(prep.content_rect, committed_size, resize_anchor)
            .into_iter()
            .flatten()
        {
            if let Some(clipped) = clip_rect_optional(strip, content_viewport_clip) {
                items.push(SceneItem::SolidRect {
                    pose: child_pose_sharing_pivot(&prep.pose, clipped),
                    corner_radius_px: 0.0,
                    color: self.pad_color,
                    clip_rect: None,
                    color_uniforms: None,
                });
            }
        }
    }

    fn try_push_rune_window_surface(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        win_id: WindowId,
        wl_surface: &WlSurface,
        layout: &SurfaceQuadLayout<'_>,
        override_client_alpha: bool,
    ) -> bool {
        let Some(rune_surf) = self.state.rune_surfaces.surface(&wl_surface.id()) else {
            return false;
        };
        if self.panel_host.panel(rune_surf.id).is_none() {
            return true;
        }
        // The texture is in physical pixels; lay the quad out at the committed logical size.
        let Some(logical) = rune_surf.logical_size() else {
            return true;
        };
        let rune_w = logical.width as f32;
        let rune_h = logical.height as f32;
        let Some((draw_rect, uv_rect)) = compute_native_cropped_quad_f32(NativeCropParams {
            content_rect: layout.content_rect,
            surface_size: (rune_w, rune_h),
            src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
            geo_offset: (layout.geo_offset.x as f32, layout.geo_offset.y as f32),
            anchor_offset: layout.anchor_offset,
        }) else {
            return true;
        };
        if let Some((final_rect, final_uv)) =
            clip_rect_with_uv(draw_rect, uv_rect, layout.clipped_content_rect)
        {
            let mut quad = SceneQuad::new(child_pose_sharing_pivot(layout.pose, final_rect));
            if !override_client_alpha {
                quad.pose.opacity = crate::alpha_modifier::multiply_opacity(
                    quad.pose.opacity,
                    crate::alpha_modifier::surface_alpha_multiplier(wl_surface),
                );
            }
            if layout.content_radii_px.iter().any(|&r| r > 0.0) {
                quad.clip_rect = Some(RoundedClipRect::with_radii(
                    layout.content_rect,
                    layout.content_radii_px,
                ));
            }
            quad.uv_rect = final_uv;
            let color =
                self.hdr_ctx
                    .surface_color_and_icc(self.state, Some(win_id), wl_surface, false);
            quad.color_uniforms = color.uniforms;
            quad.icc_digest = color.icc_digest;
            items.push(SceneItem::TexturedQuad {
                texture: SceneTextureKey::ShellPanel(rune_surf.id),
                quad,
            });
        }
        true
    }

    fn push_wayland_surface_tree(
        &self,
        mut contents: Option<&mut crate::presentation::FrameContents>,
        items: &mut Vec<SceneItem<'_>>,
        win_and_override: (WindowId, bool),
        wl_surface: &WlSurface,
        layout: &SurfaceQuadLayout<'_>,
        client_blur: (u32, &PanelLayerPlanCtx<'_>, &mut Vec<PlannedPanelBackdrop>),
    ) {
        let (win_id, override_client_alpha) = win_and_override;
        let (blur_px, backdrop_ctx, planned_backdrops) = client_blur;
        let root_id = wl_surface.id();
        for (surf, sub_offset) in collect_surface_tree_back_to_front(wl_surface, (0, 0)) {
            let Some(resolved) = self.synced.get(&surf) else {
                continue;
            };
            let is_root = surf.id() == root_id;
            let quad = if is_root {
                build_root_surface_quad(layout, resolved)
            } else {
                build_subsurface_quad(layout, resolved, sub_offset)
            };
            if let Some(mut quad) = quad {
                if !override_client_alpha {
                    quad.pose.opacity = crate::alpha_modifier::multiply_opacity(
                        quad.pose.opacity,
                        crate::alpha_modifier::surface_alpha_multiplier(&surf),
                    );
                }
                if quad.effective_opacity() > 0.01 {
                    let plans = super::client_blur::window_node_client_blur_plans(
                        &surf, is_root, sub_offset, layout, resolved, blur_px,
                    );
                    super::client_blur::push_planned_client_backdrops(
                        backdrop_ctx,
                        &plans,
                        items,
                        planned_backdrops,
                    );
                }
                if is_root && let Some(contents) = contents.take() {
                    contents.record_window_commit(
                        win_id,
                        crate::state::surface_content_commit_seq(&surf),
                    );
                }
                let is_10bit = is_10bit_resolved_buffer(resolved);
                let color =
                    self.hdr_ctx
                        .surface_color_and_icc(self.state, Some(win_id), &surf, is_10bit);
                quad.color_uniforms = color.uniforms;
                quad.icc_digest = color.icc_digest;
                let is_hdr = surface_desc_is_hdr(&surf);
                items.push(build_surface_scene_item(resolved, quad, is_hdr));
            }
        }
    }

    fn push_window_client_surfaces(
        &self,
        contents: Option<&mut crate::presentation::FrameContents>,
        items: &mut Vec<SceneItem<'_>>,
        win_spec: (WindowId, Size, bool),
        surface_pose: &WindowPose,
        prep_and_clip: (&WindowGeometryPrep<'_>, Rect),
        client_blur: (u32, &PanelLayerPlanCtx<'_>, &mut Vec<PlannedPanelBackdrop>),
    ) {
        let (win_id, committed_size, override_client_alpha) = win_spec;
        let (prep, clipped_content_rect) = prep_and_clip;
        let Some(window) = self.state.windows.get(&win_id) else {
            return;
        };
        let Some(wl_surface) = window.wl_surface() else {
            return;
        };
        let geo_offset: Point<i32, Logical> = match window {
            ManagedWindow::Wayland(_) => window_geometry_offset(&wl_surface),
            ManagedWindow::X11(_) => (0, 0).into(),
        };
        let anchor_offset = compute_resize_anchor_offset(
            prep.content_rect,
            committed_size,
            self.state.content_resize_anchor(win_id),
        );
        let layout = SurfaceQuadLayout {
            pose: surface_pose,
            content_rect: prep.content_rect,
            clipped_content_rect,
            content_radii_px: prep.content_radii_px,
            geo_offset,
            anchor_offset,
            px_per_logical: self.px_per_logical,
            snap_pixel_grid: prep.snap_pixel_grid,
        };
        let before = items.len();
        if matches!(window, ManagedWindow::Wayland(_))
            && self.try_push_rune_window_surface(
                items,
                win_id,
                &wl_surface,
                &layout,
                override_client_alpha,
            )
        {
            if items.len() > before
                && let Some(contents) = contents
            {
                contents.record_window_commit(
                    win_id,
                    crate::state::surface_content_commit_seq(&wl_surface),
                );
            }
            return;
        }
        self.push_wayland_surface_tree(
            contents,
            items,
            (win_id, override_client_alpha),
            &wl_surface,
            &layout,
            client_blur,
        );
    }

    fn push_window_resize_crossfade(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        win_and_override: (WindowId, bool),
        surface_pose: &WindowPose,
        prep_and_clip: (&WindowGeometryPrep<'_>, Rect),
    ) {
        let (win_id, override_client_alpha) = win_and_override;
        let (prep, clipped_content_rect) = prep_and_clip;
        let Some(&fade) = self.active_fades.get(&win_id) else {
            return;
        };
        let Some((draw_rect, uv_rect)) = compute_native_cropped_quad(
            prep.content_rect,
            fade.surface_size,
            fade.src_uv,
            fade.geo_offset,
        ) else {
            return;
        };
        if let Some((final_rect, final_uv)) =
            clip_rect_with_uv(draw_rect, uv_rect, clipped_content_rect)
        {
            let mut quad = SceneQuad::new(child_pose_sharing_pivot(surface_pose, final_rect));
            if prep.content_radii_px.iter().any(|&r| r > 0.0) {
                quad.clip_rect = Some(RoundedClipRect::with_radii(
                    prep.content_rect,
                    prep.content_radii_px,
                ));
            }
            quad.uv_rect = final_uv;
            let client_root_alpha = if override_client_alpha {
                1.0
            } else {
                self.state.window_root_alpha_multiplier(win_id)
            };
            quad.opacity_override = Some(fade.alpha * surface_pose.opacity * client_root_alpha);
            let win_cfg = self.hdr_ctx.window_configs(self.state, win_id);
            let color = self.hdr_ctx.resolve_color_and_icc_from_meta(
                Some(win_cfg),
                fade.color_desc,
                fade.color_repr,
                fade.is_10bit_buffer,
            );
            quad.color_uniforms = color.uniforms;
            quad.icc_digest = color.icc_digest;
            items.push(SceneItem::TexturedQuad {
                texture: fade.texture_key,
                quad,
            });
        }
    }

    fn deco_anchor_rect(&self, prep: &WindowGeometryPrep<'_>) -> Rect {
        if prep.pose.has_non_uniform_or_3d_transform() || prep.pose.rotation.abs() > 1e-4 {
            prep.pose.rect
        } else {
            prep.visual_rect
        }
    }

    fn push_window_deco_pass(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        pass: Option<(DecorationSurfaceId, kylver_ssd::RenderMode, u32, u32)>,
        placement: (Rect, f32, Option<&WindowPose>, Option<Rect>),
    ) {
        let Some((surf_id, mode, tw, th)) = pass else {
            return;
        };
        let Some(&(ext_id, _)) = self.deco_view_ids.get(&surf_id) else {
            return;
        };
        let (window_rect, alpha, parent_pose, viewport_clip) = placement;
        push_decoration_pass_items(
            items,
            DecorationPassDrawSpec {
                external_view_id: ext_id,
                mode,
                target_size: (tw, th),
                window_rect,
                alpha,
                parent_pose,
                viewport_clip,
            },
        );
    }

    fn push_window_tab_indicator(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        in_overview: bool,
        prep_and_clip: (&WindowGeometryPrep<'_>, Option<Rect>),
    ) {
        if in_overview {
            return;
        }
        let (prep, viewport_clip) = prep_and_clip;
        let Some((tab_surf_id, off_x, off_y, cw, ch, tw, th)) =
            prep.deco_plan.and_then(|plan| plan.tab_indicator)
        else {
            return;
        };
        let Some(&(ext_id, _)) = self.deco_view_ids.get(&tab_surf_id) else {
            return;
        };
        let cw_f = cw.max(1) as f32;
        let ch_f = ch.max(1) as f32;
        let anchor_rect = self.deco_anchor_rect(prep);
        push_decoration_subquad_item(
            items,
            DecorationSubquadSpec {
                external_view_id: ext_id,
                src_uv: Rect::new(0.0, 0.0, cw_f / tw.max(1) as f32, ch_f / th.max(1) as f32),
                dst_rect: Rect::new(
                    anchor_rect.x + off_x as f32,
                    anchor_rect.y + off_y as f32,
                    cw_f,
                    ch_f,
                ),
                alpha: prep.pose.opacity,
                parent_pose: Some(&prep.pose),
                viewport_clip,
            },
        );
    }

    fn push_modal_parent_scrim(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        item: &OrderedVisibleWindow,
        prep_and_clip: (&WindowGeometryPrep<'_>, Option<Rect>),
    ) {
        let (prep, content_viewport_clip) = prep_and_clip;
        let eligible = !item.outgoing && !item.in_overview && !self.isolating_window;
        if !eligible || !self.state.has_active_modal_child(item.id) {
            return;
        }
        if let Some(scrim_rect) = clip_rect_optional(prep.pose.rect, content_viewport_clip) {
            let radii = prep.frame_radii_px;
            let has_any = radii.iter().any(|&r| r > 0.0);
            let all_equal = radii.iter().all(|&r| r == radii[0]);
            let (corner_radius_px, clip_rect) = if !has_any {
                (0.0, None)
            } else if all_equal && scrim_rect == prep.pose.rect {
                (radii[0], None)
            } else {
                (
                    0.0,
                    Some(RoundedClipRect::with_radii(prep.pose.rect, radii)),
                )
            };
            items.push(SceneItem::SolidRect {
                pose: child_pose_sharing_pivot(&prep.pose, scrim_rect),
                corner_radius_px,
                color: MODAL_PARENT_SCRIM_COLOR,
                clip_rect,
                color_uniforms: None,
            });
        }
    }

    fn push_window_chrome_and_modal_scrim(
        &self,
        items: &mut Vec<SceneItem<'a>>,
        item: &OrderedVisibleWindow,
        prep_and_clips: (&WindowGeometryPrep<'s>, Option<Rect>, Option<Rect>),
    ) {
        let (prep, content_viewport_clip, deco_viewport_clip) = prep_and_clips;
        if let Some(ssd) = prep.pending_ssd {
            let win_is_hdr =
                window_is_native_hdr(self.state, ssd.window_id, self.hdr_ctx.output_id);
            items.push(SceneItem::SsdOverlay(SsdDrawItem {
                window_id: ssd.window_id,
                pose: prep.pose.clone(),
                instances: &self.ssd_instances[ssd.start..ssd.end],
                content_revision: Some(ssd.content_revision),
                color_uniforms: self.hdr_ctx.ssd_color_uniforms(
                    self.state,
                    ssd.window_id,
                    win_is_hdr,
                ),
            }));
        }
        let legacy_draws_border = prep.pending_ssd.is_some_and(|ssd| ssd.draw_border);
        if !legacy_draws_border && let Some(plan) = prep.deco_plan {
            self.push_window_deco_pass(
                items,
                plan.overlay,
                (
                    self.deco_anchor_rect(prep),
                    prep.pose.opacity,
                    Some(&prep.pose),
                    deco_viewport_clip,
                ),
            );
        }
        self.push_window_tab_indicator(items, item.in_overview, (prep, deco_viewport_clip));
        self.push_modal_parent_scrim(items, item, (prep, content_viewport_clip));
    }

    fn maybe_emit_drop_preview(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        item: &OrderedVisibleWindow,
        drop_preview_emitted: &mut bool,
    ) {
        let should_emit =
            !*drop_preview_emitted && !item.outgoing && self.grabbed_id == Some(item.id);
        if should_emit && let Some(preview_rect) = self.drop_preview_rect {
            items.push(SceneItem::SolidRect {
                pose: screen_pose(preview_rect, 1.0),
                corner_radius_px: 0.0,
                color: self.drop_preview_color,
                clip_rect: None,
                color_uniforms: None,
            });
            *drop_preview_emitted = true;
        }
    }

    fn emit_blurred_wallpaper_quads(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        prep: &WindowGeometryPrep<'_>,
        (clipped, clip_rect): (Rect, Option<RoundedClipRect>),
    ) {
        let use_screen_uv = !prep.pose.is_identity_transform();
        let uv_rect = tiled_blur_uv_rect(clipped, self.viewport.src_logical_size, use_screen_uv);
        for layer in self.wallpaper_blur_layers {
            let mut pose = child_pose_sharing_pivot(&prep.pose, clipped);
            pose.opacity = (pose.opacity * layer.alpha).clamp(0.0, 1.0);
            let mut quad = SceneQuad::new(pose);
            quad.uv_rect = uv_rect;
            quad.clip_rect = clip_rect;
            quad.flags.straight_alpha = true;
            quad.flags.screen_space_uv = use_screen_uv;
            quad.color_uniforms = layer
                .is_linear_bt2020
                .then(kylver_gpu::QuadColorUniforms::linear_bt2020_passthrough);
            items.push(SceneItem::TexturedQuad {
                texture: SceneTextureKey::ExternalView(layer.view_id),
                quad,
            });
        }
    }

    fn push_tiled_wallpaper_blur_quad(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        prep: &WindowGeometryPrep<'_>,
        clipped: Rect,
    ) {
        let clip_rect = prep
            .content_radii_px
            .iter()
            .any(|&r| r > 0.0)
            .then(|| RoundedClipRect::with_radii(prep.content_rect, prep.content_radii_px));
        let needs_clear_base = self
            .wallpaper_blur_layers
            .first()
            .is_none_or(|layer| layer.alpha < 0.999);
        if needs_clear_base {
            items.push(SceneItem::SolidRect {
                pose: child_pose_sharing_pivot(&prep.pose, clipped),
                corner_radius_px: 0.0,
                color: self.clear_color,
                clip_rect,
                color_uniforms: None,
            });
        }
        if !self.wallpaper_blur_layers.is_empty() {
            self.emit_blurred_wallpaper_quads(items, prep, (clipped, clip_rect));
        }
    }

    fn push_floating_window_backdrop(
        &self,
        backdrop_ctx: &PanelLayerPlanCtx<'_>,
        item: &OrderedVisibleWindow,
        prep: &WindowGeometryPrep<'_>,
        prior_items: &[SceneItem<'_>],
        planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
    ) {
        let axis_aligned_unscaled = prep.pose.is_identity_transform();
        let has_area = prep.content_rect.width > 0.0 && prep.content_rect.height > 0.0;
        let effective_opacity = item.transparency.combined_opacity(prep.pose.opacity);
        if !axis_aligned_unscaled || !has_area || effective_opacity <= 0.01 {
            return;
        }
        let geom = &backdrop_ctx.geometry;
        let blur_region = BackdropBlurRegion {
            rect: prep.content_rect,
            corner_radii_px: prep.content_radii_px,
            blur_px: item.transparency.blur_px,
            opacity_u8: 0,
            tint_rgba: [0.0; 4],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0; 4],
        };
        let cache_key = BackdropCacheKey::with_region(
            backdrop_ctx.cache_output_id,
            window_backdrop_panel_id(item.id),
            0,
        );
        let phys_region = blur_region.to_physical_transformed(
            geom.src_logical_size,
            geom.scene_phys_size,
            geom.scene_scale,
            geom.scene_transform,
        );
        let logical_halo_rect =
            compute_panel_logical_halo_rect(&blur_region, phys_region.blur_px, geom);
        let caches = BackdropFingerprintCaches {
            dmabuf_cache: &backdrop_ctx.host.dmabuf_cache,
            shm_cache: &backdrop_ctx.host.shm_cache,
            buffer_commit_revs: &backdrop_ctx.host.buffer_commit_revs,
            wallpaper_slots: backdrop_ctx
                .host
                .wallpapers
                .slots(kylver_core::OutputId(backdrop_ctx.output_id_raw)),
            cursor_generation: backdrop_ctx.host.cursor_generation,
            panel_host: backdrop_ctx.panel_host,
            deco_external_gens: backdrop_ctx.deco_external_gens,
            deco_content_revs: &backdrop_ctx.host.deco_content_revs,
            panel_specs: backdrop_ctx.panel_specs,
        };
        let target = BackdropFingerprintTarget {
            phys_region: &phys_region,
            logical_halo_rect,
            prior_items,
            prior_backdrops: planned_backdrops,
        };
        let fingerprint = compute_panel_backdrop_fingerprint(geom, &target, &caches);
        let cached_hit = backdrop_ctx.host.backdrop_blur.lookup_cached_backdrop(
            cache_key,
            geom.target_format,
            geom.scene_phys_size,
            &phys_region,
            fingerprint,
        );
        planned_backdrops.push(PlannedPanelBackdrop {
            insert_before_item: prior_items.len(),
            cache_key,
            phys_region,
            logical_output_bounds: panel_backdrop_logical_bounds(&blur_region),
            fingerprint,
            cached_hit,
        });
    }

    fn window_clip_for_pose(
        &self,
        pose: &WindowPose,
    ) -> (Option<Rect>, Option<Rect>, Option<Rect>) {
        let screen_clip = self
            .viewport_clip
            .filter(|_| pose_is_rotated_or_tilted(pose));
        let deco_clip = if screen_clip.is_some() {
            None
        } else {
            self.viewport_clip
        };
        let content_clip = deco_clip.map(|vp| unscale_clip_for_pose(vp, pose));
        (screen_clip, deco_clip, content_clip)
    }

    fn emit_window_content_and_blur(
        &self,
        contents: Option<&mut crate::presentation::FrameContents>,
        items: &mut Vec<SceneItem<'a>>,
        item_and_prep: (&OrderedVisibleWindow, &WindowGeometryPrep<'s>, Rect),
        backdrops: (&PanelLayerPlanCtx<'_>, &mut Vec<PlannedPanelBackdrop>),
    ) {
        let (item, prep, clipped) = item_and_prep;
        let (backdrop_ctx, planned_backdrops) = backdrops;
        let wants_blur = !item.in_overview
            && !self.isolating_window
            && item.transparency.blur_enabled
            && item.transparency.blur_px > 0;
        if wants_blur {
            let has_layer_underlay = self
                .state
                .layer_shell
                .has_mapped_underlay_on_output(self.viewport.scene_output_id);
            if super::layer_surfaces::uses_tier2_window_backdrop(item.floating, has_layer_underlay)
            {
                self.push_floating_window_backdrop(
                    backdrop_ctx,
                    item,
                    prep,
                    items,
                    planned_backdrops,
                );
            } else {
                self.push_tiled_wallpaper_blur_quad(items, prep, clipped);
            }
        }
        let mut surface_pose = prep.pose.clone();
        surface_pose.opacity = item.transparency.combined_opacity(surface_pose.opacity);
        let client_blur_px = if !item.in_overview
            && !self.isolating_window
            && !item.compositor_blur_overrides_client
            && prep.pose.is_identity_transform()
            && surface_pose.opacity > 0.01
        {
            self.client_blur_px
        } else {
            0
        };
        let override_client_alpha = item.transparency.overrides_client_alpha_modifier();
        self.push_window_client_surfaces(
            contents,
            items,
            (item.id, item.committed_size, override_client_alpha),
            &surface_pose,
            (prep, clipped),
            (client_blur_px, backdrop_ctx, planned_backdrops),
        );
        self.push_window_resize_crossfade(
            items,
            (item.id, override_client_alpha),
            &surface_pose,
            (prep, clipped),
        );
    }

    fn emit_single_managed_window(
        &self,
        contents: Option<&mut crate::presentation::FrameContents>,
        items: &mut Vec<SceneItem<'a>>,
        item: &OrderedVisibleWindow,
        drop_preview_emitted: &mut bool,
        backdrop_ctx: &PanelLayerPlanCtx<'_>,
        planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
    ) {
        let Some(prep) = self.prepare_window_geometry(item) else {
            return;
        };
        self.maybe_emit_drop_preview(items, item, drop_preview_emitted);
        let (screen_clip, deco_viewport_clip, content_viewport_clip) =
            self.window_clip_for_pose(&prep.pose);
        if let Some(vp) = screen_clip {
            items.push(SceneItem::SetScreenClip(Some(vp)));
        }
        if let Some(plan) = prep.deco_plan {
            self.push_window_deco_pass(
                items,
                plan.underlay,
                (
                    self.deco_anchor_rect(&prep),
                    prep.pose.opacity,
                    Some(&prep.pose),
                    deco_viewport_clip,
                ),
            );
        }
        self.push_grow_pad_strips(
            items,
            (item.id, item.committed_size),
            (&prep, content_viewport_clip),
        );
        if let Some(clipped) = clip_rect_optional(prep.content_rect, content_viewport_clip) {
            self.emit_window_content_and_blur(
                contents,
                items,
                (item, &prep, clipped),
                (backdrop_ctx, planned_backdrops),
            );
        }
        self.push_window_chrome_and_modal_scrim(
            items,
            item,
            (&prep, content_viewport_clip, deco_viewport_clip),
        );
        if screen_clip.is_some() {
            items.push(SceneItem::SetScreenClip(None));
        }
    }

    pub(super) fn emit_managed_windows(
        &self,
        mut contents: Option<&mut crate::presentation::FrameContents>,
        items: &mut Vec<SceneItem<'a>>,
        ordered_windows: &[OrderedVisibleWindow],
        backdrop_ctx: &PanelLayerPlanCtx<'_>,
        planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
    ) -> bool {
        let mut drop_preview_emitted = false;
        for item in ordered_windows {
            self.emit_single_managed_window(
                contents.as_deref_mut(),
                items,
                item,
                &mut drop_preview_emitted,
                backdrop_ctx,
                planned_backdrops,
            );
        }
        drop_preview_emitted
    }

    pub(super) fn emit_xdg_popups(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        ordered_windows: &[OrderedVisibleWindow],
        backdrop_ctx: &PanelLayerPlanCtx<'_>,
        planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
    ) {
        if self.overview_active {
            return;
        }
        for item in ordered_windows {
            if item.outgoing || item.pose.projected_corners().is_none() {
                continue;
            }
            let Some(ManagedWindow::Wayland(toplevel)) = self.state.windows.get(&item.id) else {
                continue;
            };
            let insets = self
                .window_ssd_specs
                .get(&item.id)
                .and_then(|(spec, pending)| {
                    pending.as_ref().map(|draw| {
                        resolve_window_ssd_metrics(self.ssd_metrics, spec, draw)
                            .insets(spec.chrome_mode, spec.state)
                    })
                })
                .unwrap_or(SsdInsets::ZERO);
            let popup_blur_px = if !self.isolating_window && item.pose.opacity > 0.01 {
                self.client_blur_px
            } else {
                0
            };
            for (popup, popup_loc) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                let Some(origin) =
                    project_popup_origin(&item.pose, insets, popup_loc, popup.geometry().loc)
                else {
                    continue;
                };
                if popup_blur_px == 0 {
                    push_surface_tree_items_with_hdr(
                        items,
                        popup.wl_surface(),
                        (origin, item.pose.opacity),
                        self.synced,
                        (self.hdr_ctx, self.state, Some(item.id)),
                    );
                    continue;
                }
                for (surf, loc) in collect_surface_tree_back_to_front(popup.wl_surface(), origin) {
                    let Some(resolved) = self.synced.get(&surf) else {
                        continue;
                    };
                    let draw_rect = Rect::new(
                        loc.x as f32,
                        loc.y as f32,
                        resolved.surface_size.0.max(1) as f32,
                        resolved.surface_size.1.max(1) as f32,
                    );
                    let eff_opacity = crate::alpha_modifier::multiply_opacity(
                        item.pose.opacity,
                        crate::alpha_modifier::surface_alpha_multiplier(&surf),
                    );
                    if eff_opacity > 0.01 {
                        let plans = super::client_blur::rect_surface_client_blur_plans(
                            &surf,
                            resolved,
                            draw_rect,
                            popup_blur_px,
                        );
                        super::client_blur::push_planned_client_backdrops(
                            backdrop_ctx,
                            &plans,
                            items,
                            planned_backdrops,
                        );
                    }
                    let mut quad = SceneQuad::new(screen_pose(draw_rect, eff_opacity));
                    quad.uv_rect = resolved.src_uv;
                    let is_10bit = is_10bit_resolved_buffer(resolved);
                    let color = self.hdr_ctx.surface_color_and_icc(
                        self.state,
                        Some(item.id),
                        &surf,
                        is_10bit,
                    );
                    quad.color_uniforms = color.uniforms;
                    quad.icc_digest = color.icc_digest;
                    let is_hdr = surface_desc_is_hdr(&surf);
                    items.push(build_surface_scene_item(resolved, quad, is_hdr));
                }
            }
        }
    }

    fn emit_single_override_redirect(
        &self,
        items: &mut Vec<SceneItem<'_>>,
        or_win: &smithay::xwayland::X11Surface,
    ) {
        if !or_win.alive() {
            return;
        }
        let Some(wl_surface) = or_win.wl_surface() else {
            return;
        };
        let geo = self.state.x11_surface_logical_rect(or_win);
        let local_x =
            snap_coord_to_physical_grid(geo.x - self.viewport.src_origin.0, self.px_per_logical.0);
        let local_y =
            snap_coord_to_physical_grid(geo.y - self.viewport.src_origin.1, self.px_per_logical.1);
        let or_rect = Rect::new(local_x, local_y, geo.width.max(1.0), geo.height.max(1.0));
        if self.viewport.multi_output
            && or_rect_outside_output(or_rect, self.viewport.src_logical_size)
        {
            return;
        }
        let parent_win = self.state.resolve_override_redirect_parent_window(or_win);
        for (surf, sub_offset) in collect_surface_tree_back_to_front(&wl_surface, (0, 0)) {
            let Some(resolved) = self.synced.get(&surf) else {
                continue;
            };
            let (eff_w, eff_h, _, _) =
                resolve_surface_logical_draw_size(resolved, self.px_per_logical, true);
            let eff_opacity = crate::alpha_modifier::surface_alpha_multiplier(&surf);
            let mut quad = SceneQuad::new(screen_pose(
                Rect::new(
                    local_x + sub_offset.x as f32,
                    local_y + sub_offset.y as f32,
                    eff_w,
                    eff_h,
                ),
                eff_opacity,
            ));
            quad.uv_rect = resolved.src_uv;
            let is_10bit = is_10bit_resolved_buffer(resolved);
            let color = self
                .hdr_ctx
                .surface_color_and_icc(self.state, parent_win, &surf, is_10bit);
            quad.color_uniforms = color.uniforms;
            quad.icc_digest = color.icc_digest;
            let is_hdr = surface_desc_is_hdr(&surf);
            items.push(build_surface_scene_item(resolved, quad, is_hdr));
        }
    }

    pub(super) fn emit_override_redirects(&self, items: &mut Vec<SceneItem<'_>>) {
        if self.isolating_window || self.overview_active {
            return;
        }
        for or_win in &self.state.override_redirect_windows {
            self.emit_single_override_redirect(items, or_win);
        }
    }
}

pub(super) fn resolve_window_ssd_metrics(
    base: SsdMetrics,
    spec: &SsdWindowSpec,
    pending: &PendingSsdDraw,
) -> SsdMetrics {
    let resolved = metrics_with_chrome(base, &spec.chrome);
    if pending.draw_border {
        resolved
    } else {
        resolved.without_border()
    }
}

fn metrics_with_chrome(base: SsdMetrics, chrome: &kylver_core::ChromeSpec) -> SsdMetrics {
    let tb = &chrome.titlebar;
    let ts = &chrome.tab_strip;
    let titlebar_height = if tb.enabled {
        tb.height.unwrap_or(base.titlebar_height).clamp(24.0, 64.0)
    } else {
        0.0
    };
    let tab_strip_height = if ts.enabled {
        ts.height.unwrap_or(base.tab_strip_height).clamp(24.0, 64.0)
    } else {
        0.0
    };
    SsdMetrics {
        titlebar_height,
        tab_strip_height,
        ..base
    }
}

pub(super) fn resolve_window_ssd_geometry(
    base_metrics: SsdMetrics,
    entry: (&SsdWindowSpec, Option<&PendingSsdDraw>),
    is_fullscreen: bool,
    has_deco_plan: bool,
) -> (SsdInsets, [f32; 4], SsdInsets) {
    let (spec, pending) = entry;
    let metrics = pending.map_or_else(
        || metrics_with_chrome(base_metrics, &spec.chrome),
        |draw| resolve_window_ssd_metrics(base_metrics, spec, draw),
    );
    let insets = if pending.is_some() {
        metrics.insets(spec.chrome_mode, spec.state)
    } else {
        SsdInsets::ZERO
    };
    let chrome_insets = if pending.is_some() && !is_fullscreen {
        metrics.chrome_insets(spec.chrome_mode)
    } else {
        SsdInsets::ZERO
    };
    let deco_owns_radius =
        spec.chrome_mode == kylver_core::ChromeMode::None && has_deco_plan && pending.is_none();
    let radius = if is_fullscreen || deco_owns_radius {
        0.0
    } else {
        metrics.content_radius(spec.chrome_mode, spec.state)
    };
    (insets, [radius; 4], chrome_insets)
}

pub(super) fn project_popup_origin(
    pose: &WindowPose,
    insets: SsdInsets,
    popup_loc: Point<i32, Logical>,
    popup_geo_loc: Point<i32, Logical>,
) -> Option<(i32, i32)> {
    let (sx, sy) = pose.project_point(
        insets.left + popup_loc.x as f32,
        insets.top + popup_loc.y as f32,
    )?;
    Some((
        sx.round() as i32 - popup_geo_loc.x,
        sy.round() as i32 - popup_geo_loc.y,
    ))
}

pub(super) fn compute_deco_radii(
    deco_plan: Option<WindowDecorationPlan>,
    pose_scale: f32,
    is_fullscreen: bool,
) -> [f32; 4] {
    if is_fullscreen {
        return [0.0; 4];
    }
    let Some(plan) = deco_plan else {
        return [0.0; 4];
    };
    let scale = if pose_scale < 0.999 {
        pose_scale.clamp(0.35, 1.0)
    } else {
        1.0
    };
    plan.client_radii.map(|r| r.max(0.0) * scale)
}

pub(super) fn resolve_window_radii(
    ssd_radii_px: [f32; 4],
    deco_radii_px: [f32; 4],
    chrome_insets: SsdInsets,
) -> ([f32; 4], [f32; 4]) {
    let frame_radii_px = [
        ssd_radii_px[0].max(deco_radii_px[0]),
        ssd_radii_px[1].max(deco_radii_px[1]),
        ssd_radii_px[2].max(deco_radii_px[2]),
        ssd_radii_px[3].max(deco_radii_px[3]),
    ];
    let content_radii_px = chrome_insets.mask_corner_radii(frame_radii_px);
    (frame_radii_px, content_radii_px)
}

fn clip_rect_optional(rect: Rect, clip: Option<Rect>) -> Option<Rect> {
    match clip {
        Some(vp) => clip_rect_with_uv(rect, Rect::new(0.0, 0.0, 1.0, 1.0), vp).map(|(r, _)| r),
        None => Some(rect),
    }
}

fn tiled_blur_uv_rect(clipped: Rect, output_logical: [f32; 2], use_screen_uv: bool) -> Rect {
    if use_screen_uv {
        return Rect::new(0.0, 0.0, 1.0, 1.0);
    }
    let inv_w = 1.0 / output_logical[0].max(1.0);
    let inv_h = 1.0 / output_logical[1].max(1.0);
    let uv_x = (clipped.x * inv_w).clamp(0.0, 1.0);
    let uv_y = (clipped.y * inv_h).clamp(0.0, 1.0);
    let uv_w = (clipped.width * inv_w).clamp(0.0, (1.0 - uv_x).max(0.0));
    let uv_h = (clipped.height * inv_h).clamp(0.0, (1.0 - uv_y).max(0.0));
    Rect::new(uv_x, uv_y, uv_w, uv_h)
}

fn or_rect_outside_output(rect: Rect, logical_size: [f32; 2]) -> bool {
    let out_x = rect.x >= logical_size[0] || rect.x + rect.width <= 0.0;
    let out_y = rect.y >= logical_size[1] || rect.y + rect.height <= 0.0;
    out_x || out_y
}

pub(super) fn emit_managed_windows_layer<'a>(
    contents: Option<&mut crate::presentation::FrameContents>,
    items: &mut Vec<SceneItem<'a>>,
    ctx: &WindowEmitCtx<'a, '_>,
    ordered_windows: &[OrderedVisibleWindow],
    backdrop_ctx: &PanelLayerPlanCtx<'_>,
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) -> bool {
    ctx.emit_managed_windows(
        contents,
        items,
        ordered_windows,
        backdrop_ctx,
        planned_backdrops,
    )
}

pub(super) fn emit_xdg_popups_layer(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &WindowEmitCtx<'_, '_>,
    ordered_windows: &[OrderedVisibleWindow],
    backdrop_ctx: &PanelLayerPlanCtx<'_>,
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) {
    ctx.emit_xdg_popups(items, ordered_windows, backdrop_ctx, planned_backdrops);
}

pub(super) fn emit_override_redirect_layer(
    items: &mut Vec<SceneItem<'_>>,
    ctx: &WindowEmitCtx<'_, '_>,
) {
    ctx.emit_override_redirects(items);
}
